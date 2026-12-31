//! #212: opt-in retained fixed-generation GET /api/v1/xref/spans HTTP adapter
//! over real Git A/B/C C/Python fixtures, independent SQLite/raw Git blob
//! UTF-16/byte/range/work oracle, default HTTP byte parity, L1 + two SCIP
//! origins with merged/overlapping evidence, include decoration duplicate/invalid
//! columns, real evidence/segment/include budgets and deterministic ownership barriers.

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
use rusqlite::{params, Connection, OpenFlags};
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
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router_with_deadline,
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

const SPANS_ROUTE: &str = "/api/v1/xref/spans";
const FILE_ROUTE: &str = "/api/v1/file";
const SPANS_C: &str = "src/spans.c";
const UNICODE_C: &str = "src/unicode.c";
const NO_COVERAGE_C: &str = "src/no_coverage.c";
const COVERED_C: &str = "src/covered.c";
const DUP_PY: &str = "src/dup.py";
const PLUS_C: &str = "src/adj/use+plus.c";
const SPACE_C: &str = "src/adj/use plus.c";
const PERCENT_C: &str = "src/adj/use%2B.c";
const MIXED_C: &str = "src/adj/use+%2B.c";
const EMPTY_C: &str = "src/empty.c";
const LONG_C: &str = "src/long.c";
const H_A: &str = "src/h_a.h";
const H_B: &str = "src/h_b.h";
const H_C: &str = "src/h_c.h";
const RESPONSE_BUDGET: usize = 2 * 1024 * 1024;
const SPANS_BUDGET_REASON: &str =
    "spans_budget: span cap, overlap segment budget, or evidence row budget reached";
const SPANS_BYTE_REASON: &str =
    "spans_budget: response byte budget reached while serializing spans";
const INCLUDES_BUDGET_REASON: &str = "includes_budget: include row/byte budget reached";
const INCLUDES_BYTE_REASON: &str =
    "includes_budget: response byte budget reached while serializing includes";

fn line_col_1based(raw: &[u8], byte: usize) -> (u32, u32) {
    let prefix = &raw[..byte];
    let line = prefix.iter().filter(|b| **b == b'\n').count() + 1;
    let line_start = prefix
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(0, |index| index + 1);
    (line as u32, (byte - line_start + 1) as u32)
}

type DefRow = (
    i64,
    String,
    String,
    String,
    u32,
    u32,
    String,
    String,
    String,
);
type RefRow = (
    i64,
    u32,
    u32,
    String,
    String,
    String,
    Option<i64>,
    bool,
    String,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<String>,
);

struct SpansFixture {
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

impl SpansFixture {
    fn spans_c(variant: &str) -> String {
        match variant {
            "A" => "#include \"h_a.h\"\r\n/* 中文 😀 A */\r\nint alpha_add(int a, int b) { return a + b; }\r\nint caller(void) { return alpha_add(1, 2); }\r\n".to_string(),
            "B" => "// B shift\r\n#include \"h_b.h\"\r\n/* 中文 😀 B */\r\nint alpha_add(int a, int b) { return a + b + 1; }\r\nint b_only(void) { return 7; }\r\nint caller(void) { return alpha_add(2, 3); }\r\n".to_string(),
            "C" => "/* C */\n#include \"h_c.h\"\nint alpha_add(int a, int b) { return a + b + 2; }\nint c_only(void) { return 9; }\nint caller(void) { return alpha_add(3, 4); }\n".to_string(),
            _ => panic!("unknown variant"),
        }
    }

    fn unicode_c() -> String {
        "/* 😀中文 */ int unicode_fn(void) { return 0; }\r\n/* 末尾 😀 */".to_string()
    }

    fn no_coverage_c(variant: &str) -> String {
        match variant {
            "A" => "int free_fn(void) { return 1; }\nint use_free(void) { return free_fn(); }\n".to_string(),
            "B" => "// B line\nint free_fn(void) { return 2; }\nint b_added(void) { return free_fn(); }\n".to_string(),
            "C" => "int free_fn(void) { return 3; }\n".to_string(),
            _ => panic!("unknown variant"),
        }
    }

    fn covered_c(variant: &str) -> String {
        match variant {
            "A" => "int l1_visible(void) { return 1; }\n/* alpha */\n/* beta */\n/* alpha beta alpha beta */\n".to_string(),
            "B" => "// B covered\nint l1_visible(void) { return 2; }\n/* alpha */\n/* beta */\n/* alpha beta alpha beta */\n".to_string(),
            "C" => "/* C 1 */\n/* C 2 */\nint l1_visible(void) { return 3; }\n/* alpha */\n/* beta */\n/* alpha beta alpha beta */\n".to_string(),
            _ => panic!("unknown variant"),
        }
    }

    fn dup_py() -> String {
        "import foo, foo\nvalue = foo(1)\n".to_string()
    }

    fn long_c() -> String {
        let mut source = String::from("int long_fn(void) { return 0; }\n");
        for index in 0..6_004 {
            source.push_str(&format!("// filler {index}\n"));
        }
        source
    }

    fn write_initial(repo: &Path) {
        write(repo, SPANS_C, &Self::spans_c("A"));
        write(repo, H_A, "int h_a;\n");
        write(repo, UNICODE_C, &Self::unicode_c());
        write(repo, NO_COVERAGE_C, &Self::no_coverage_c("A"));
        write(repo, COVERED_C, &Self::covered_c("A"));
        write(repo, DUP_PY, &Self::dup_py());
        write(repo, PLUS_C, "int plus_path_fn(void) { return 1; }\n");
        write(repo, SPACE_C, "int space_path_fn(void) { return 2; }\n");
        write(repo, PERCENT_C, "int percent_path_fn(void) { return 3; }\n");
        write(repo, MIXED_C, "int mixed_path_fn(void) { return 4; }\n");
        write(repo, EMPTY_C, "");
        write(repo, LONG_C, &Self::long_c());
    }

    fn apply_b(repo: &Path) {
        write(repo, H_B, "int h_b;\n");
        write(repo, SPANS_C, &Self::spans_c("B"));
        write(repo, NO_COVERAGE_C, &Self::no_coverage_c("B"));
        write(repo, COVERED_C, &Self::covered_c("B"));
    }

    fn apply_c(repo: &Path) {
        write(repo, H_C, "int h_c;\n");
        write(repo, SPANS_C, &Self::spans_c("C"));
        write(repo, NO_COVERAGE_C, &Self::no_coverage_c("C"));
        write(repo, COVERED_C, &Self::covered_c("C"));
    }

    fn mutate_scip_evidence(index: &Path, gen: &str, variant: &str) {
        let db = index.join("generations").join(gen).join("index.sqlite");
        let conn = Connection::open(&db).unwrap();
        let raw_text = Self::covered_c(variant);
        let raw = raw_text.as_bytes();
        let fid: i64 = conn
            .query_row("SELECT id FROM files WHERE path=?1", [COVERED_C], |row| {
                row.get(0)
            })
            .unwrap();
        conn.execute(
            "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence)
             VALUES('scip','scip|alpha',NULL,'c','alpha','function','scip-a','exact')",
            [],
        )
        .unwrap();
        let alpha_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence)
             VALUES('scip','scip|beta',NULL,'c','beta','function','scip-b','heuristic')",
            [],
        )
        .unwrap();
        let beta_id = conn.last_insert_rowid();
        let alphas: Vec<usize> = raw_text.match_indices("alpha").map(|(i, _)| i).collect();
        let betas: Vec<usize> = raw_text.match_indices("beta").map(|(i, _)| i).collect();
        assert_eq!(alphas.len(), 3);
        assert_eq!(betas.len(), 3);
        let insert_location = |symbol_id: i64,
                               pos: usize,
                               len: usize,
                               origin: &str,
                               confidence: &str| {
            let (line, col) = line_col_1based(raw, pos);
            let (end_line, end_col) = line_col_1based(raw, pos + len);
            conn.execute(
                "INSERT INTO symbol_locations(symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin,confidence)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'definition',?9,?10)",
                params![
                    symbol_id,
                    fid,
                    pos as u32,
                    (pos + len) as u32,
                    line,
                    col,
                    end_line,
                    end_col,
                    origin,
                    confidence
                ],
            )
            .unwrap();
        };
        insert_location(alpha_id, alphas[0], 5, "scip-a", "exact");
        insert_location(beta_id, betas[0], 4, "scip-b", "heuristic");
        let insert_ref = |start: usize,
                          end: usize,
                          name: &str,
                          status: &str,
                          candidate_count: Option<i64>,
                          truncated: bool,
                          origin: &str,
                          target: i64,
                          confidence: &str| {
            let (line, col) = line_col_1based(raw, start);
            let (end_line, end_col) = line_col_1based(raw, end);
            conn.execute(
                "INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,name,kind,resolution_status,candidate_count,candidates_truncated,origin)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'function',?9,?10,?11,?12)",
                params![
                    fid,
                    start as u32,
                    end as u32,
                    line,
                    col,
                    end_line,
                    end_col,
                    name,
                    status,
                    candidate_count,
                    i64::from(truncated),
                    origin
                ],
            )
            .unwrap();
            let ref_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 VALUES(?1,?2,0,?3,?4)",
                params![ref_id, target, origin, confidence],
            )
            .unwrap();
        };
        let a2 = alphas[1];
        insert_ref(
            a2,
            a2 + 5,
            "alpha",
            "resolved",
            Some(1),
            false,
            "scip-a",
            alpha_id,
            "exact",
        );
        insert_ref(
            a2,
            a2 + 5,
            "alpha",
            "resolved",
            Some(1),
            false,
            "scip-b",
            beta_id,
            "heuristic",
        );
        let b2 = betas[1];
        insert_ref(
            b2,
            b2 + 4,
            "beta",
            "resolved",
            Some(3),
            true,
            "scip-b",
            beta_id,
            "heuristic",
        );
        let b3 = betas[2];
        insert_ref(
            b2,
            b3 + 4,
            "alpha",
            "resolved",
            Some(1),
            false,
            "scip-a",
            alpha_id,
            "exact",
        );
        conn.execute(
            "INSERT INTO document_coverage(file_id,origin,state)
             VALUES(?1,'scip-a','covered'),(?1,'scip-b','covered')",
            params![fid],
        )
        .unwrap();
    }

    fn mutate_invalid_dup_include(index: &Path, gen: &str) {
        let db = index.join("generations").join(gen).join("index.sqlite");
        let conn = Connection::open(&db).unwrap();
        let fid: i64 = conn
            .query_row("SELECT id FROM files WHERE path=?1", [DUP_PY], |row| {
                row.get(0)
            })
            .unwrap();
        let rowids: Vec<i64> = {
            let mut stmt = conn
                .prepare("SELECT rowid FROM includes WHERE file_id=?1 ORDER BY line, col")
                .unwrap();
            stmt.query_map([fid], |row| row.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        assert_eq!(rowids.len(), 2);
        conn.execute("UPDATE includes SET col=1 WHERE rowid=?1", [rowids[1]])
            .unwrap();
    }

    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        init_repo(&repo);
        Self::write_initial(&repo);
        let commit_a = commit_all(&repo, "spans A");
        let (gen_a, manifest_a) = build_generation(&repo, &index);
        assert_eq!(manifest_a["source_revision"]["commit"], commit_a.as_str());
        Self::mutate_scip_evidence(&index, &gen_a, "A");
        std::thread::sleep(Duration::from_millis(15));

        Self::apply_b(&repo);
        let commit_b = commit_all(&repo, "spans B");
        let (gen_b, manifest_b) = build_generation(&repo, &index);
        assert_eq!(manifest_b["source_revision"]["commit"], commit_b.as_str());
        Self::mutate_scip_evidence(&index, &gen_b, "B");
        Self::mutate_invalid_dup_include(&index, &gen_b);
        std::thread::sleep(Duration::from_millis(15));

        Self::apply_c(&repo);
        let commit_c = commit_all(&repo, "spans C");
        let (gen_c, manifest_c) = build_generation(&repo, &index);
        assert_eq!(manifest_c["source_revision"]["commit"], commit_c.as_str());
        Self::mutate_scip_evidence(&index, &gen_c, "C");
        assert_ne!(gen_a, gen_b);
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), commit_c);
        write(&repo, SPANS_C, "int live_dirty_only(void) { return 99; }\n");
        write(&repo, DUP_PY, "import live_dirty\n");
        write(
            &repo,
            "src/live_untracked.c",
            "int untracked(void) { return 0; }\n",
        );
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        assert_eq!(String::from_utf8_lossy(&current_before).trim(), gen_c);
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

    fn raw_text(&self, gen: &str, path: &str) -> String {
        String::from_utf8_lossy(&self.raw_blob(gen, path)).into_owned()
    }

    fn sqlite(&self, gen: &str) -> Connection {
        let db = self
            .index
            .join("generations")
            .join(gen)
            .join("index.sqlite");
        Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    fn file_id(&self, gen: &str, path: &str) -> Option<i64> {
        self.sqlite(gen)
            .query_row("SELECT id FROM files WHERE path=?1", [path], |row| {
                row.get(0)
            })
            .ok()
    }

    fn symbol_id(&self, gen: &str, scheme: &str, name: &str) -> i64 {
        self.sqlite(gen)
            .query_row(
                "SELECT id FROM symbols WHERE scheme=?1 AND name=?2 ORDER BY id LIMIT 1",
                params![scheme, name],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn mode_for(
        &self,
        conn: &Connection,
        file_id: i64,
        origin: Option<&str>,
    ) -> (i64, Option<String>) {
        match origin {
            Some(o) => {
                let covered: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM document_coverage WHERE file_id=?1 AND origin=?2)",
                        params![file_id, o],
                        |row| row.get::<_, i64>(0),
                    )
                    .map(|v| v != 0)
                    .unwrap();
                if covered {
                    (1, Some(o.to_string()))
                } else {
                    (0, None)
                }
            }
            None => {
                let covered: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM document_coverage WHERE file_id=?1)",
                        params![file_id],
                        |row| row.get::<_, i64>(0),
                    )
                    .map(|v| v != 0)
                    .unwrap();
                if covered {
                    (2, None)
                } else {
                    (0, None)
                }
            }
        }
    }

    fn oracle_includes(
        &self,
        gen: &str,
        path: &str,
        start: usize,
        want_end: usize,
    ) -> (Vec<Value>, usize, bool, usize, usize) {
        if want_end <= start {
            return (Vec::new(), 0, false, 0, 0);
        }
        let text = self.raw_text(gen, path);
        let lines: Vec<&str> = text.split('\n').collect();
        let fid = self.file_id(gen, path).unwrap();
        let conn = self.sqlite(gen);
        let mut stmt = conn
            .prepare(
                "SELECT target, quoted, line, col FROM includes
                 WHERE file_id=?1 AND line>=?2 AND line<=?3
                 ORDER BY line, col LIMIT 4097",
            )
            .unwrap();
        let rows: Vec<(String, i32, u32, u32)> = stmt
            .query_map(
                params![fid, (start as u32).saturating_add(1), want_end as u32],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let mut values = Vec::new();
        let mut invalid = 0usize;
        let mut rows_scanned = 0usize;
        let mut target_bytes = 0usize;
        let mut truncated = false;
        for (target, quoted_raw, line, col) in rows {
            rows_scanned += 1;
            target_bytes = target_bytes.saturating_add(target.len());
            if values.len() >= 4_096 || target_bytes > 2 * 1024 * 1024 {
                truncated = true;
                break;
            }
            let Some(line_text) = lines.get((line.saturating_sub(1)) as usize) else {
                invalid += 1;
                continue;
            };
            let recorded = col.saturating_sub(1) as usize;
            let Some(rest) = line_text.get(recorded..) else {
                invalid += 1;
                continue;
            };
            if !rest.starts_with(&target) {
                invalid += 1;
                continue;
            }
            let sc = line_text[..recorded].encode_utf16().count() as u32;
            let ec = sc + target.encode_utf16().count() as u32;
            values.push(json!({
                "start_line": line.saturating_sub(1),
                "start_character": sc,
                "end_line": line.saturating_sub(1),
                "end_character": ec,
                "target": target,
                "quoted": quoted_raw != 0,
            }));
        }
        (values, invalid, truncated, rows_scanned, target_bytes)
    }

    #[allow(clippy::too_many_arguments)]
    fn assert_core_response(
        &self,
        payload: &Value,
        gen: &str,
        path: &str,
        start_line: Option<usize>,
        end_line: Option<usize>,
        origin: Option<&str>,
        cap: Option<usize>,
        http_body: &[u8],
    ) {
        let raw = self.raw_blob(gen, path);
        let text = String::from_utf8_lossy(&raw).into_owned();
        let lines: Vec<&str> = text.split('\n').collect();
        let start = start_line.unwrap_or(0);
        let requested_end = end_line.unwrap_or_else(|| start.saturating_add(2000));
        let want_end = requested_end
            .min(start.saturating_add(5000))
            .min(lines.len());
        let span_cap = cap.unwrap_or(20_000).clamp(1, 20_000);
        let raw_limit = span_cap + 1;
        let object = payload.as_object().unwrap();
        let mut top_keys: Vec<&str> = object.keys().map(String::as_str).collect();
        top_keys.sort_unstable();
        assert_eq!(
            top_keys,
            [
                "complete",
                "end_line",
                "includes",
                "includes_skipped_invalid",
                "includes_truncated",
                "partial_reason",
                "path",
                "response_bytes",
                "snapshot_id",
                "spans",
                "spans_truncated",
                "start_line",
                "truncated",
                "work"
            ],
            "{payload}"
        );
        let work = payload["work"].as_object().unwrap();
        let mut work_keys: Vec<&str> = work.keys().map(String::as_str).collect();
        work_keys.sort_unstable();
        assert_eq!(
            work_keys,
            [
                "definition_rows",
                "include_rows",
                "include_target_bytes",
                "reference_rows"
            ]
        );
        assert_eq!(payload["snapshot_id"], gen);
        assert_eq!(payload["path"], path);
        assert_eq!(payload["start_line"].as_u64(), Some(start as u64));
        assert_eq!(payload["end_line"].as_u64(), Some(want_end as u64));
        let fid = self.require_file_id(gen, path);
        let conn = self.sqlite(gen);
        let (mode, origin_arg) = self.mode_for(&conn, fid, origin);
        let (mut defs_all, mut refs_all) = if want_end <= start {
            (Vec::new(), Vec::new())
        } else {
            let start_db = (start as u32).saturating_add(1);
            let end_db = want_end as u32;
            let defs: Vec<DefRow> = {
                let mut stmt = conn.prepare("SELECT s.id, s.name, s.kind, s.scheme, l.start_byte, l.end_byte, l.role, l.origin, l.confidence
                    FROM symbol_locations l JOIN symbols s ON s.id=l.symbol_id
                    WHERE l.file_id=?1 AND l.end_line>=?2 AND l.line<=?3
                      AND ((?4=0 AND l.origin='l1') OR (?4=1 AND l.origin=?5) OR (?4=2 AND l.origin!='l1'))
                    ORDER BY l.start_byte, l.end_byte, l.id").unwrap();
                stmt.query_map(params![fid, start_db, end_db, mode, origin_arg], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                    ))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect()
            };
            let refs: Vec<RefRow> = {
                let mut stmt = conn.prepare("SELECT r.id, r.start_byte, r.end_byte, r.name, r.kind, r.resolution_status,
                    r.candidate_count, r.candidates_truncated, r.origin, t.symbol_id, t.rank, t.confidence, s.scheme
                    FROM refs r LEFT JOIN ref_targets t ON t.ref_id=r.id
                    LEFT JOIN symbols s ON s.id=t.symbol_id
                    WHERE r.file_id=?1 AND r.end_line>=?2 AND r.line<=?3
                      AND ((?4=0 AND r.origin='l1') OR (?4=1 AND r.origin=?5) OR (?4=2 AND r.origin!='l1'))
                    ORDER BY r.start_byte, r.end_byte, r.id, t.rank").unwrap();
                stmt.query_map(params![fid, start_db, end_db, mode, origin_arg], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get::<_, i64>(7)? != 0,
                        r.get(8)?,
                        r.get(9)?,
                        r.get(10)?,
                        r.get(11)?,
                        r.get(12)?,
                    ))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect()
            };
            (defs, refs)
        };
        let mut def_keys_all: Vec<(u32, u32)> = defs_all.iter().map(|r| (r.4, r.5)).collect();
        def_keys_all.sort_unstable();
        def_keys_all.dedup();
        let mut ref_keys_all: Vec<(u32, u32)> = refs_all.iter().map(|r| (r.1, r.2)).collect();
        ref_keys_all.sort_unstable();
        ref_keys_all.dedup();
        let def_selected: Vec<(u32, u32)> = def_keys_all.iter().take(raw_limit).copied().collect();
        let ref_selected: Vec<(u32, u32)> = ref_keys_all.iter().take(raw_limit).copied().collect();
        defs_all.retain(|r| def_selected.contains(&(r.4, r.5)));
        refs_all.retain(|r| ref_selected.contains(&(r.1, r.2)));
        let mut keys: Vec<(u32, u32)> = def_selected.into_iter().chain(ref_selected).collect();
        keys.sort_unstable();
        keys.dedup();
        let page_truncated = defs_all
            .iter()
            .map(|r| (r.4, r.5))
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            > span_cap
            || refs_all
                .iter()
                .map(|r| (r.1, r.2))
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                > span_cap
            || keys.len() > span_cap;
        let returned_keys: Vec<(u32, u32)> = keys.iter().take(span_cap).copied().collect();
        let (expected_includes, invalid, includes_truncated, include_rows, include_bytes) =
            self.oracle_includes(gen, path, start, want_end);
        assert_eq!(payload["includes"], json!(expected_includes));
        assert_eq!(
            payload["includes_skipped_invalid"].as_u64(),
            Some(invalid as u64)
        );
        assert_eq!(payload["includes_truncated"], includes_truncated);
        assert_eq!(payload["spans_truncated"], page_truncated);
        let truncated = includes_truncated || page_truncated;
        assert_eq!(payload["truncated"], truncated);
        assert_eq!(payload["complete"], !truncated);
        let mut reasons = Vec::new();
        if page_truncated {
            reasons.push(SPANS_BUDGET_REASON);
        }
        if includes_truncated {
            reasons.push(INCLUDES_BUDGET_REASON);
        }
        assert_eq!(
            payload["partial_reason"],
            if reasons.is_empty() {
                Value::Null
            } else {
                json!(reasons.join("; "))
            }
        );
        assert_eq!(
            payload["work"]["definition_rows"].as_u64(),
            Some(defs_all.len() as u64)
        );
        assert_eq!(
            payload["work"]["reference_rows"].as_u64(),
            Some(refs_all.len() as u64)
        );
        assert_eq!(
            payload["work"]["include_rows"].as_u64(),
            Some(include_rows as u64)
        );
        assert_eq!(
            payload["work"]["include_target_bytes"].as_u64(),
            Some(include_bytes as u64)
        );
        let starts = utf16_starts(&text);
        let spans = payload["spans"].as_array().unwrap();
        assert_eq!(spans.len(), returned_keys.len(), "{payload}");
        for (span, range) in spans.iter().zip(returned_keys.iter()) {
            let span_obj = span.as_object().unwrap();
            let mut span_keys: Vec<&str> = span_obj.keys().map(String::as_str).collect();
            span_keys.sort_unstable();
            assert_eq!(
                span_keys,
                [
                    "candidate_count",
                    "candidate_count_raw",
                    "candidates_truncated",
                    "confidence",
                    "confidence_scope",
                    "end_character",
                    "end_line",
                    "incomplete",
                    "kind",
                    "name",
                    "origins",
                    "partial_reason",
                    "primary_is_final",
                    "role",
                    "scheme",
                    "start_character",
                    "start_line",
                    "status",
                    "symbol_id"
                ],
                "{span}"
            );
            let (sl, sc) = utf16_position(&text, &starts, range.0 as usize);
            let (el, ec) = utf16_position(&text, &starts, range.1 as usize);
            assert_eq!(span["start_line"].as_u64(), Some(sl as u64), "{span}");
            assert_eq!(span["start_character"].as_u64(), Some(sc as u64), "{span}");
            assert_eq!(span["end_line"].as_u64(), Some(el as u64), "{span}");
            assert_eq!(span["end_character"].as_u64(), Some(ec as u64), "{span}");
            assert!(range.0 <= range.1 && range.1 as usize <= raw.len());
            let slice_text = &text[range.0 as usize..range.1 as usize];
            assert!(!slice_text.is_empty());
            let defs: Vec<_> = defs_all.iter().filter(|r| (r.4, r.5) == *range).collect();
            let refs: Vec<_> = refs_all.iter().filter(|r| (r.1, r.2) == *range).collect();
            if !defs.is_empty() {
                assert!(
                    defs.iter().any(|row| slice_text == row.1),
                    "raw Git byte slice {slice_text:?} must equal definition name in {defs:?}"
                );
            } else {
                assert!(
                    refs.iter().any(|row| slice_text.contains(&row.3)),
                    "raw Git byte slice {slice_text:?} must contain a recorded ref name"
                );
            }
            assert!(
                span["incomplete"] == false,
                "core fixture has no cuts: {span}"
            );
            assert!(span["partial_reason"].is_null(), "{span}");
            assert!(span["primary_is_final"] == true, "{span}");
            let mut origins: Vec<String> = if defs.is_empty() {
                refs.iter().map(|r| r.8.clone()).collect()
            } else {
                defs.iter().map(|r| r.7.clone()).collect()
            };
            origins.sort();
            origins.dedup();
            assert_eq!(span["origins"], json!(origins), "{span}");
            if !defs.is_empty() {
                assert_eq!(span["role"], "definition", "{span}");
                let mut ids: Vec<i64> = defs.iter().map(|r| r.0).collect();
                ids.sort_unstable();
                ids.dedup();
                assert_eq!(
                    span["candidate_count"].as_u64(),
                    Some(ids.len() as u64),
                    "{span}"
                );
                assert_eq!(
                    span["candidate_count_raw"].as_u64(),
                    Some(ids.len() as u64),
                    "{span}"
                );
                assert_eq!(span["candidates_truncated"], false);
                if ids.len() == 1 {
                    assert_eq!(span["status"], "resolved", "{span}");
                    assert_eq!(span["symbol_id"].as_i64(), Some(ids[0]), "{span}");
                    let (name, kind, scheme): (String, String, String) = conn
                        .query_row(
                            "SELECT name, kind, scheme FROM symbols WHERE id=?1",
                            [ids[0]],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                        )
                        .unwrap();
                    assert_eq!(span["name"], name);
                    assert_eq!(span["kind"], kind);
                    assert_eq!(span["scheme"], scheme);
                    let exact = defs.iter().any(|r| r.0 == ids[0] && r.8 == "exact");
                    assert_eq!(span["confidence"], "heuristic");
                    assert_eq!(
                        span["confidence_scope"],
                        if exact { "import" } else { "current" }
                    );
                } else {
                    assert_eq!(span["status"], "ambiguous", "{span}");
                    assert!(span["symbol_id"].is_null());
                    assert!(span["scheme"].is_null());
                    assert!(span["confidence"].is_null());
                    assert!(span["confidence_scope"].is_null());
                    assert_eq!(span["name"], defs[0].1);
                    assert_eq!(span["kind"], defs[0].2);
                }
            } else {
                assert_eq!(span["role"], "reference", "{span}");
                let overlapping: Vec<_> = refs_all
                    .iter()
                    .filter(|r| r.1 < range.1 && r.2 > range.0)
                    .collect();
                let expected_truncated = overlapping.iter().any(|r| r.7);
                assert_eq!(span["candidates_truncated"], expected_truncated, "{span}");
                assert!(span["candidate_count"].as_u64().is_some(), "{span}");
                assert!(span["candidate_count_raw"].as_u64().is_some(), "{span}");
                match span["status"].as_str().unwrap() {
                    "resolved" => {
                        let id = span["symbol_id"].as_i64().expect("resolved symbol_id");
                        let (name, kind, scheme): (String, String, String) = conn
                            .query_row(
                                "SELECT name, kind, scheme FROM symbols WHERE id=?1",
                                [id],
                                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                            )
                            .unwrap();
                        assert_eq!(span["name"], name);
                        assert_eq!(span["kind"], kind);
                        assert_eq!(span["scheme"], scheme);
                        let exact = defs_all.iter().any(|r| r.0 == id && r.8 == "exact")
                            || refs_all
                                .iter()
                                .any(|r| r.9 == Some(id) && r.11.as_deref() == Some("exact"));
                        assert_eq!(span["confidence"], "heuristic");
                        assert_eq!(
                            span["confidence_scope"],
                            if exact { "import" } else { "current" }
                        );
                    }
                    "ambiguous" => {
                        assert!(span["symbol_id"].is_null(), "{span}");
                        assert!(span["scheme"].is_null());
                        assert!(span["confidence"].is_null());
                        assert!(span["confidence_scope"].is_null());
                        assert!(span["candidate_count"].as_u64().unwrap() >= 2, "{span}");
                    }
                    "unresolved" => {
                        assert!(span["symbol_id"].is_null(), "{span}");
                        assert!(span["scheme"].is_null());
                        assert!(span["confidence"].is_null());
                        assert!(span["confidence_scope"].is_null());
                        assert_eq!(span["candidate_count"].as_u64(), Some(0), "{span}");
                        assert_eq!(span["candidate_count_raw"].as_u64(), Some(0), "{span}");
                    }
                    other => panic!("unexpected status {other}: {span}"),
                }
            }
        }
        let item_bytes: usize = spans
            .iter()
            .map(|item| serde_json::to_vec(item).unwrap().len())
            .sum::<usize>()
            + payload["includes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| serde_json::to_vec(item).unwrap().len())
                .sum::<usize>();
        assert_eq!(payload["response_bytes"].as_u64(), Some(item_bytes as u64));
        assert!(item_bytes <= RESPONSE_BUDGET);
        assert!(
            http_body.len() <= RESPONSE_BUDGET,
            "HTTP body {} exceeds strict budget",
            http_body.len()
        );
        assert!(http_body.len() > item_bytes);
    }

    fn require_file_id(&self, gen: &str, path: &str) -> i64 {
        self.file_id(gen, path)
            .unwrap_or_else(|| panic!("missing file {path} in {gen}"))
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

fn spans_url(
    snapshot_id: Option<&str>,
    path: Option<&str>,
    start_line: Option<usize>,
    end_line: Option<usize>,
    origin: Option<&str>,
    cap: Option<usize>,
    extra: &str,
) -> String {
    let mut params: Vec<String> = Vec::new();
    if let Some(pin) = snapshot_id {
        params.push(format!("snapshot_id={}", query_encode(pin)));
    }
    if let Some(path) = path {
        params.push(format!("path={}", query_encode(path)));
    }
    if let Some(start) = start_line {
        params.push(format!("start_line={start}"));
    }
    if let Some(end) = end_line {
        params.push(format!("end_line={end}"));
    }
    if let Some(origin) = origin {
        params.push(format!("origin={}", query_encode(origin)));
    }
    if let Some(cap) = cap {
        params.push(format!("cap={cap}"));
    }
    let mut url = if params.is_empty() {
        SPANS_ROUTE.to_string()
    } else {
        format!("{SPANS_ROUTE}?{}", params.join("&"))
    };
    url.push_str(extra);
    url
}

#[allow(clippy::too_many_arguments)]
async fn parity_spans(
    retained_port: u16,
    default_port: u16,
    fx: &SpansFixture,
    gen: &str,
    path: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
    origin: Option<&str>,
    cap: Option<usize>,
) -> Value {
    let url = spans_url(Some(gen), Some(path), start_line, end_line, origin, cap, "");
    let (status, payload, body) = parity_get(retained_port, default_port, &url).await;
    assert_eq!(status, 200, "{url}: {payload}");
    fx.assert_core_response(
        &payload, gen, path, start_line, end_line, origin, cap, &body,
    );
    payload
}

fn byte_coords(text: &str, byte: usize) -> (u64, u64) {
    let starts = utf16_starts(text);
    let (line, character) = utf16_position(text, &starts, byte);
    (u64::from(line), u64::from(character))
}

fn find_span_by_coords(payload: &Value, sl: u64, sc: u64, el: u64, ec: u64) -> Value {
    payload["spans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|span| {
            span["start_line"] == sl
                && span["start_character"] == sc
                && span["end_line"] == el
                && span["end_character"] == ec
        })
        .unwrap_or_else(|| panic!("span {sl}:{sc}-{el}:{ec} missing in {payload}"))
        .clone()
}

async fn assert_core_error(port: u16, query: &str, expected_status: u16, expected_code: &str) {
    let (status, headers, body) = http_raw(port, "GET", query).await;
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
    assert_error_envelope(status, &error, expected_status, expected_code);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_xref_spans_fixed_generations_oracle_routes_parity_and_chain() {
    let fx = SpansFixture::new();
    // Fixture sanity: real L1 builder rows and mutated SCIP evidence exist.
    assert!(fx.symbol_id(&fx.gen_a, "l1", "alpha_add") > 0);
    let alpha_a = fx.symbol_id(&fx.gen_a, "scip", "alpha");
    let beta_a = fx.symbol_id(&fx.gen_a, "scip", "beta");
    assert!(alpha_a > 0 && beta_a > 0 && alpha_a != beta_a);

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

    let probe = spans_url(
        Some(&fx.gen_a),
        Some(COVERED_C),
        Some(3),
        Some(4),
        Some("scip-a"),
        Some(5),
        "",
    );
    // All sixteen previous constructors keep their exact path sets.
    for (label, app) in [
        ("file_xref", retained_file_xref_router(Arc::clone(&service))),
        ("file_xref_history", retained_file_xref_history_router(Arc::clone(&service))),
        ("file_xref_history_refs", retained_file_xref_history_refs_router(Arc::clone(&service))),
        ("file_xref_history_refs_blame", retained_file_xref_history_refs_blame_router(Arc::clone(&service))),
        ("search_default", retained_file_xref_history_refs_blame_search_router(Arc::clone(&service))),
        ("search_deadline", retained_file_xref_history_refs_blame_search_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("symbols_default", retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&service))),
        ("symbols_deadline", retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("files_default", retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(&service))),
        ("files_deadline", retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("tree_default", retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(&service))),
        ("tree_deadline", retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("include_default", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(Arc::clone(&service))),
        ("include_deadline", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("file_symbols_default", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(Arc::clone(&service))),
        ("file_symbols_deadline", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
    ] {
        assert_eq!(oneshot_status(app, "GET", &probe).await, StatusCode::NOT_FOUND, "{label}");
    }

    let new_app = || {
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router(Arc::clone(&service))
    };
    for (label, uri, expected) in [
        (
            "file mounted",
            format!(
                "{FILE_ROUTE}?path={}&snapshot_id={}",
                query_encode(SPANS_C),
                query_encode(&fx.gen_a)
            ),
            StatusCode::OK,
        ),
        ("xref spans mounted", probe.clone(), StatusCode::OK),
        (
            "file symbols mounted",
            format!(
                "/api/v1/file/symbols?path={}&snapshot_id={}",
                query_encode(SPANS_C),
                query_encode(&fx.gen_a)
            ),
            StatusCode::OK,
        ),
        (
            "include mounted",
            format!(
                "/api/v1/include?path=src/dup.py&target=foo&line=0&quoted=false&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
            StatusCode::OK,
        ),
        (
            "tree mounted",
            format!(
                "/api/v1/tree?path=src&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
            StatusCode::OK,
        ),
        (
            "unknown pin",
            spans_url(
                Some("not-resident"),
                Some(SPANS_C),
                None,
                None,
                None,
                None,
                "",
            ),
            StatusCode::CONFLICT,
        ),
        (
            "tree descendants absent",
            format!(
                "/api/v1/tree/descendants?snapshot_id={}&directory=src",
                query_encode(&fx.gen_a)
            ),
            StatusCode::NOT_FOUND,
        ),
        (
            "health absent",
            "/api/v1/health".to_string(),
            StatusCode::NOT_FOUND,
        ),
    ] {
        assert_eq!(
            oneshot_status(new_app(), "GET", &uri).await,
            expected,
            "{label}"
        );
    }

    let (port, server) = start_router(new_app()).await;
    let (c_port, c_server) = start_router(retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router(Arc::clone(&c_service))).await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let (default_b_port, default_b) = start_default_http(&fx.index, &fx.gen_b).await;
    let (default_c_port, default_c) = start_default_http(&fx.index, &fx.gen_c).await;
    fs::write(fx.index.join("CURRENT"), b"gen-current-tombstone\n").unwrap();
    let port_for = |gen: &str| if gen == fx.gen_c { c_port } else { port };
    let default_for = |gen: &str| {
        if gen == fx.gen_a {
            default_a_port
        } else if gen == fx.gen_b {
            default_b_port
        } else {
            default_c_port
        }
    };

    // A/B/C same path changes, raw Git/UTF16 oracle, default HTTP byte parity.
    for gen in [fx.gen_a.clone(), fx.gen_b.clone(), fx.gen_c.clone()] {
        for (path, start, end, origin, cap) in [
            (SPANS_C, None, None, None, None),
            (SPANS_C, Some(0), Some(3), Some("l1"), Some(1)),
            (SPANS_C, Some(1), Some(3), Some("unknown"), Some(2)),
            (UNICODE_C, None, None, None, None),
            (NO_COVERAGE_C, None, None, None, None),
            (NO_COVERAGE_C, None, None, Some("scip-a"), None),
            (NO_COVERAGE_C, None, None, Some(""), None),
            (COVERED_C, None, None, None, None),
            (COVERED_C, None, None, Some("scip-a"), None),
            (COVERED_C, None, None, Some("scip-b"), None),
            (COVERED_C, Some(3), Some(4), None, None),
            (COVERED_C, Some(3), Some(4), None, Some(1)),
            (COVERED_C, Some(3), Some(4), None, Some(2)),
            (COVERED_C, Some(3), Some(4), Some("scip-a"), None),
            (COVERED_C, Some(3), Some(4), Some("scip-b"), None),
            (COVERED_C, None, None, Some("unknown"), None),
            (COVERED_C, None, None, Some(""), None),
            (DUP_PY, Some(0), Some(2), None, None),
            (PLUS_C, None, None, None, None),
            (SPACE_C, None, None, None, None),
            (PERCENT_C, None, None, None, None),
            (MIXED_C, None, None, None, None),
            (EMPTY_C, Some(0), Some(1), None, None),
            (EMPTY_C, Some(1), None, None, None),
        ] {
            let payload = parity_spans(
                port_for(&gen),
                default_for(&gen),
                &fx,
                &gen,
                path,
                start,
                end,
                origin,
                cap,
            )
            .await;
            assert_eq!(payload["snapshot_id"], gen);
        }
    }

    // A/B/C raw source and generated symbols differ; old pin A reads raw A even
    // while CURRENT is a tombstone and live worktree is dirty.
    for (gen, expected_names) in [
        (fx.gen_a.clone(), vec!["alpha_add", "caller"]),
        (fx.gen_b.clone(), vec!["alpha_add", "b_only", "caller"]),
        (fx.gen_c.clone(), vec!["alpha_add", "c_only", "caller"]),
    ] {
        let payload = parity_spans(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            SPANS_C,
            None,
            None,
            Some("l1"),
            None,
        )
        .await;
        let names: Vec<&str> = payload["spans"]
            .as_array()
            .unwrap()
            .iter()
            .map(|span| span["name"].as_str().unwrap())
            .collect();
        for expected in expected_names {
            assert!(names.contains(&expected), "{gen}: {names:?}");
        }
        let raw = fx.raw_text(&gen, SPANS_C);
        assert!(raw.contains("alpha_add"));
        let file_payload = {
            let url = format!(
                "{FILE_ROUTE}?path={}&snapshot_id={}",
                query_encode(SPANS_C),
                query_encode(&gen)
            );
            let (status, payload, body) = parity_get(port_for(&gen), default_for(&gen), &url).await;
            assert_eq!(status, 200, "{payload}");
            let _ = body;
            payload
        };
        let expected_lines: Vec<&str> = raw.split('\n').collect();
        let actual_lines: Vec<&str> = file_payload["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line.as_str().unwrap())
            .collect();
        assert_eq!(actual_lines, expected_lines);
    }
    assert!(!fx.raw_text(&fx.gen_a, SPANS_C).contains("live_dirty_only"));
    let clean_dup = parity_spans(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        DUP_PY,
        Some(0),
        Some(2),
        None,
        None,
    )
    .await;
    assert_eq!(clean_dup["includes_skipped_invalid"], 0);
    assert_eq!(clean_dup["includes"].as_array().unwrap().len(), 2);
    assert_eq!(clean_dup["includes"][0]["start_character"], 7);
    assert_eq!(clean_dup["includes"][1]["start_character"], 12);
    assert_eq!(clean_dup["includes"][0]["target"], "foo");
    assert_eq!(clean_dup["includes"][1]["target"], "foo");
    let invalid_dup = parity_spans(
        port,
        default_b_port,
        &fx,
        &fx.gen_b,
        DUP_PY,
        Some(0),
        Some(2),
        None,
        None,
    )
    .await;
    assert_eq!(invalid_dup["includes_skipped_invalid"], 1);
    assert_eq!(invalid_dup["includes"].as_array().unwrap().len(), 1);
    assert_eq!(invalid_dup["includes"][0]["start_character"], 7);
    assert_eq!(invalid_dup["includes_truncated"], false);

    // SCIP origin merged/overlap evidence independent field checks.
    for gen in [fx.gen_a.clone(), fx.gen_b.clone(), fx.gen_c.clone()] {
        let raw = fx.raw_text(&gen, COVERED_C);
        let alpha_pos: Vec<usize> = raw.match_indices("alpha").map(|(i, _)| i).collect();
        let beta_pos: Vec<usize> = raw.match_indices("beta").map(|(i, _)| i).collect();
        let alpha_id = fx.symbol_id(&gen, "scip", "alpha");
        let beta_id = fx.symbol_id(&gen, "scip", "beta");
        let coord = |start: usize, len: usize| {
            let (sl, sc) = byte_coords(&raw, start);
            let (el, ec) = byte_coords(&raw, start + len);
            (sl, sc, el, ec)
        };
        let a1 = coord(alpha_pos[0], 5);
        let b1 = coord(beta_pos[0], 4);
        let a2 = coord(alpha_pos[1], 5);
        let b2 = coord(beta_pos[1], 4);
        let long_range = coord(beta_pos[1], beta_pos[2] + 4 - beta_pos[1]);

        let none = parity_spans(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            COVERED_C,
            None,
            None,
            None,
            None,
        )
        .await;
        assert_eq!(none["spans"].as_array().unwrap().len(), 5, "{none}");
        let a1_span = find_span_by_coords(&none, a1.0, a1.1, a1.2, a1.3);
        assert_eq!(a1_span["status"], "resolved");
        assert_eq!(a1_span["symbol_id"], alpha_id);
        assert_eq!(a1_span["name"], "alpha");
        assert_eq!(a1_span["kind"], "function");
        assert_eq!(a1_span["scheme"], "scip");
        assert_eq!(a1_span["confidence"], "heuristic");
        assert_eq!(a1_span["confidence_scope"], "import");
        assert_eq!(a1_span["candidate_count"], 1);
        assert_eq!(a1_span["candidate_count_raw"], 1);
        assert_eq!(a1_span["candidates_truncated"], false);
        assert_eq!(a1_span["incomplete"], false);
        assert_eq!(a1_span["primary_is_final"], true);
        assert_eq!(a1_span["origins"], json!(["scip-a"]));
        let b1_span = find_span_by_coords(&none, b1.0, b1.1, b1.2, b1.3);
        assert_eq!(b1_span["status"], "resolved");
        assert_eq!(b1_span["symbol_id"], beta_id);
        assert_eq!(b1_span["confidence_scope"], "current");
        assert_eq!(b1_span["origins"], json!(["scip-b"]));
        let a2_span = find_span_by_coords(&none, a2.0, a2.1, a2.2, a2.3);
        assert_eq!(a2_span["status"], "ambiguous");
        assert!(a2_span["symbol_id"].is_null());
        assert_eq!(a2_span["candidate_count"], 2);
        assert_eq!(a2_span["candidate_count_raw"], 1);
        assert_eq!(a2_span["candidates_truncated"], false);
        assert_eq!(a2_span["origins"], json!(["scip-a", "scip-b"]));
        let b2_span = find_span_by_coords(&none, b2.0, b2.1, b2.2, b2.3);
        assert_eq!(b2_span["status"], "ambiguous");
        assert!(b2_span["symbol_id"].is_null());
        assert_eq!(b2_span["candidate_count"], 2);
        assert_eq!(b2_span["candidate_count_raw"], 3);
        assert_eq!(b2_span["candidates_truncated"], true);
        assert_eq!(b2_span["origins"], json!(["scip-b"]));
        let long_span = find_span_by_coords(
            &none,
            long_range.0,
            long_range.1,
            long_range.2,
            long_range.3,
        );
        assert_eq!(long_span["status"], "ambiguous");
        assert_eq!(long_span["candidate_count"], 2);
        assert_eq!(long_span["candidate_count_raw"], 3);
        assert_eq!(long_span["candidates_truncated"], true);
        assert_eq!(long_span["origins"], json!(["scip-a"]));
        let no_l1: Vec<_> = none["spans"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|span| span["name"] == "l1_visible")
            .collect();
        assert!(no_l1.is_empty());

        let scip_a = parity_spans(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            COVERED_C,
            None,
            None,
            Some("scip-a"),
            None,
        )
        .await;
        assert_eq!(scip_a["spans"].as_array().unwrap().len(), 3, "{scip_a}");
        let a2_resolved = find_span_by_coords(&scip_a, a2.0, a2.1, a2.2, a2.3);
        assert_eq!(a2_resolved["status"], "resolved");
        assert_eq!(a2_resolved["symbol_id"], alpha_id);
        assert_eq!(a2_resolved["confidence_scope"], "import");
        assert_eq!(a2_resolved["origins"], json!(["scip-a"]));
        let long_resolved = find_span_by_coords(
            &scip_a,
            long_range.0,
            long_range.1,
            long_range.2,
            long_range.3,
        );
        assert_eq!(long_resolved["status"], "resolved");
        assert_eq!(long_resolved["symbol_id"], alpha_id);
        assert_eq!(long_resolved["candidate_count"], 1);
        assert_eq!(long_resolved["origins"], json!(["scip-a"]));

        let scip_b = parity_spans(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            COVERED_C,
            None,
            None,
            Some("scip-b"),
            None,
        )
        .await;
        assert_eq!(scip_b["spans"].as_array().unwrap().len(), 3, "{scip_b}");
        let a2_beta = find_span_by_coords(&scip_b, a2.0, a2.1, a2.2, a2.3);
        assert_eq!(a2_beta["status"], "resolved");
        assert_eq!(a2_beta["symbol_id"], beta_id);
        assert_eq!(a2_beta["name"], "beta");
        assert_eq!(a2_beta["kind"], "function");
        assert_eq!(a2_beta["scheme"], "scip");
        assert_eq!(a2_beta["confidence_scope"], "current");
        assert_eq!(a2_beta["origins"], json!(["scip-b"]));
        let b2_beta = find_span_by_coords(&scip_b, b2.0, b2.1, b2.2, b2.3);
        assert_eq!(b2_beta["status"], "resolved");
        assert_eq!(b2_beta["symbol_id"], beta_id);
        assert_eq!(b2_beta["candidate_count"], 1);
        assert_eq!(b2_beta["candidate_count_raw"], 3);
        assert_eq!(b2_beta["candidates_truncated"], true);

        let fallback = parity_spans(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            COVERED_C,
            None,
            None,
            Some("unknown"),
            None,
        )
        .await;
        assert_eq!(fallback["spans"].as_array().unwrap().len(), 1, "{fallback}");
        assert_eq!(fallback["spans"][0]["name"], "l1_visible");
        assert_eq!(fallback["spans"][0]["origins"], json!(["l1"]));
        let empty_origin = parity_spans(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            COVERED_C,
            None,
            None,
            Some(""),
            None,
        )
        .await;
        assert_eq!(empty_origin, fallback);

        // cap selects distinct ranges and preserves complete merged evidence.
        let refs_line = raw
            .split('\n')
            .position(|line| line.contains("alpha beta alpha beta"))
            .unwrap();
        let cap1 = parity_spans(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            COVERED_C,
            Some(refs_line),
            Some(refs_line + 1),
            None,
            Some(1),
        )
        .await;
        assert_eq!(cap1["spans_truncated"], true);
        assert_eq!(cap1["spans"].as_array().unwrap().len(), 1);
        let cap1_span = &cap1["spans"][0];
        assert_eq!(cap1_span["status"], "ambiguous");
        assert_eq!(cap1_span["candidate_count"], 2);
        assert_eq!(cap1_span["origins"], json!(["scip-a", "scip-b"]));
        assert_eq!(cap1_span["incomplete"], false);
        let cap0 = parity_spans(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            COVERED_C,
            Some(refs_line),
            Some(refs_line + 1),
            None,
            Some(0),
        )
        .await;
        assert_eq!(cap0, cap1);
        let cap2 = parity_spans(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            COVERED_C,
            Some(refs_line),
            Some(refs_line + 1),
            None,
            Some(2),
        )
        .await;
        assert_eq!(cap2["spans"].as_array().unwrap().len(), 2);
        assert_eq!(cap2["spans_truncated"], true);
        let cap3 = parity_spans(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            COVERED_C,
            Some(refs_line),
            Some(refs_line + 1),
            None,
            Some(3),
        )
        .await;
        assert_eq!(cap3["spans"].as_array().unwrap().len(), 3);
        assert_eq!(cap3["spans_truncated"], false);
        assert_eq!(cap3["truncated"], false);
        let cap_huge = parity_spans(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            COVERED_C,
            Some(refs_line),
            Some(refs_line + 1),
            None,
            Some(999_999),
        )
        .await;
        assert_eq!(cap_huge, cap3);
    }

    // Raw URL once-decoded adjacent +/space/%2B/%252B paths.
    let special_cases = [
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id={}&path=src%2Fadj%2Fuse%2Bplus.c",
                query_encode(&fx.gen_a)
            ),
            PLUS_C,
            "plus_path_fn",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id={}&path=src%2Fadj%2Fuse+plus.c",
                query_encode(&fx.gen_a)
            ),
            SPACE_C,
            "space_path_fn",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id={}&path=src%2Fadj%2Fuse%252B.c",
                query_encode(&fx.gen_a)
            ),
            PERCENT_C,
            "percent_path_fn",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id={}&path=src%2Fadj%2Fuse%2B%252B.c",
                query_encode(&fx.gen_a)
            ),
            MIXED_C,
            "mixed_path_fn",
        ),
    ];
    for (url, path, expected_name) in special_cases {
        let (status, _headers, body) = http_raw(port, "GET", &url).await;
        assert_eq!(status, 200, "{}: {}", url, String::from_utf8_lossy(&body));
        let payload: Value = serde_json::from_slice(&body).unwrap();
        fx.assert_core_response(&payload, &fx.gen_a, path, None, None, None, None, &body);
        assert_eq!(payload["path"], path);
        assert_eq!(payload["spans"][0]["name"], expected_name);
        let encoded_url = spans_url(Some(&fx.gen_a), Some(path), None, None, None, None, "");
        let (_, encoded_payload, encoded_body) =
            parity_get(port, default_a_port, &encoded_url).await;
        assert_eq!(payload, encoded_payload);
        assert_eq!(body, encoded_body);
    }

    // Window boundaries: default 2000, explicit/end cap 5000, >5000-line file,
    // EOF-same empty window legal; start > lines.len / end < start typed 400.
    let long_text = fx.raw_text(&fx.gen_a, LONG_C);
    let long_lines = long_text.split('\n').count();
    assert!(long_lines > 6_000);
    let default_window = parity_spans(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        LONG_C,
        None,
        None,
        None,
        None,
    )
    .await;
    assert_eq!(default_window["start_line"], 0);
    assert_eq!(default_window["end_line"], 2000);
    let cap_window = parity_spans(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        LONG_C,
        Some(100),
        Some(6000),
        None,
        None,
    )
    .await;
    assert_eq!(cap_window["start_line"], 100);
    assert_eq!(cap_window["end_line"], 5100);
    let end_window = parity_spans(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        LONG_C,
        Some(5000),
        Some(7000),
        None,
        None,
    )
    .await;
    assert_eq!(end_window["end_line"], long_lines as u64);
    let exact_end = parity_spans(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        LONG_C,
        Some(long_lines),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(exact_end["start_line"], long_lines as u64);
    assert_eq!(exact_end["end_line"], long_lines as u64);
    assert_eq!(exact_end["spans"], json!([]));
    assert_eq!(exact_end["includes"], json!([]));
    assert_eq!(exact_end["complete"], true);
    assert_eq!(exact_end["truncated"], false);
    let empty_window = parity_spans(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        SPANS_C,
        Some(1),
        Some(1),
        None,
        None,
    )
    .await;
    assert_eq!(empty_window["spans"], json!([]));
    assert_eq!(empty_window["includes"], json!([]));
    assert_eq!(empty_window["work"]["definition_rows"], 0);
    assert_eq!(empty_window["work"]["reference_rows"], 0);
    assert_eq!(empty_window["work"]["include_rows"], 0);
    assert_eq!(empty_window["work"]["include_target_bytes"], 0);

    let long_ok = format!(
        "{SPANS_ROUTE}?snapshot_id={}&path={}&start_line=100&end_line=6000&cap=7",
        query_encode(&fx.gen_a),
        query_encode(LONG_C)
    );
    let base_long_url = format!(
        "{SPANS_ROUTE}?snapshot_id={}&path={}&start_line=100&end_line=6000&cap=7",
        query_encode(&fx.gen_a),
        query_encode(LONG_C)
    );
    let (base_status, _h, base_body) = http_raw(port, "GET", &base_long_url).await;
    assert_eq!(base_status, 200);
    for extra in [
        "&future=1",
        "&repo=/elsewhere",
        "&root=/etc/passwd",
        "&commit=deadbeef",
        "&max_bytes=1",
    ] {
        let (status, _headers, body) = http_raw(port, "GET", &format!("{long_ok}{extra}")).await;
        assert_eq!(status, 200, "{extra}");
        assert_eq!(body, base_body, "{extra}");
    }

    // Error matrix, origin/empty origin fallback, pin precedence, no-load.
    let pin_a = query_encode(&fx.gen_a);
    let error_cases = [
        (
            format!("{SPANS_ROUTE}?snapshot_id={pin_a}"),
            400,
            "bad_request",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id={pin_a}&path={}&start_line=abc",
                query_encode(SPANS_C)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id={pin_a}&path={}&start_line=-1",
                query_encode(SPANS_C)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id={pin_a}&path={}&end_line=abc",
                query_encode(SPANS_C)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id={pin_a}&path={}&cap=-1",
                query_encode(SPANS_C)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id={pin_a}&path={}&cap=abc",
                query_encode(SPANS_C)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id={pin_a}&path={}&cap=99999999999999999999999",
                query_encode(SPANS_C)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id={pin_a}&path={}&path={}",
                query_encode(SPANS_C),
                query_encode(SPANS_C)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id={pin_a}&path={}&start_line=0&start_line=1",
                query_encode(SPANS_C)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id={pin_a}&path={}&cap=1&cap=2",
                query_encode(SPANS_C)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id={pin_a}&path={}&origin=a&origin=b",
                query_encode(SPANS_C)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id={pin_a}&path={}&start_line=100000",
                query_encode(SPANS_C)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id={pin_a}&path={}&start_line=2&end_line=1",
                query_encode(SPANS_C)
            ),
            400,
            "bad_request",
        ),
        (
            format!("{SPANS_ROUTE}?snapshot_id={pin_a}&path=src/missing.c"),
            404,
            "not_found",
        ),
        (
            format!("{SPANS_ROUTE}?snapshot_id={pin_a}&path="),
            404,
            "not_found",
        ),
        (
            format!("{SPANS_ROUTE}?snapshot_id={pin_a}&path=%20"),
            404,
            "not_found",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id=wrong&path={}&start_line=999999",
                query_encode(SPANS_C)
            ),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{SPANS_ROUTE}?snapshot_id=wrong&path=src/missing.c"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{SPANS_ROUTE}?snapshot_id=&path={}", query_encode(SPANS_C)),
            409,
            "snapshot_mismatch",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id=%20{pin_a}&path={}",
                query_encode(SPANS_C)
            ),
            409,
            "snapshot_mismatch",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id=CURRENT&path={}",
                query_encode(SPANS_C)
            ),
            409,
            "snapshot_mismatch",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id=..%2Fgen&path={}",
                query_encode(SPANS_C)
            ),
            409,
            "snapshot_mismatch",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id={}&path={}",
                fx.gen_c,
                query_encode(SPANS_C)
            ),
            409,
            "snapshot_mismatch",
        ),
        (
            format!(
                "{SPANS_ROUTE}?snapshot_id=wrong&start_line=abc&path={}",
                query_encode(SPANS_C)
            ),
            400,
            "bad_request",
        ),
        (
            format!("{SPANS_ROUTE}?snapshot_id=wrong"),
            400,
            "bad_request",
        ),
    ];
    for (query, expected_status, expected_code) in error_cases {
        assert_core_error(port, &query, expected_status, expected_code).await;
    }
    let load_before = service.registry_status().load_attempts_total;
    for bad_pin in ["", "   ", "CURRENT", "../gen", "/etc/passwd", "gen-unknown"] {
        let before = service.admission_stats();
        let url = spans_url(
            Some(bad_pin),
            Some(COVERED_C),
            None,
            None,
            Some("scip-a"),
            Some(5),
            "",
        );
        let (status, headers, body) = http_raw(port, "GET", &url).await;
        assert_eq!(status, 409, "{bad_pin}");
        assert_eq!(header_value(&headers, "retry-after"), None);
        let error: Value = serde_json::from_slice(&body).unwrap();
        assert_error_envelope(status, &error, 409, "snapshot_mismatch");
        assert_eq!(
            service.admission_stats().executions_started_total,
            before.executions_started_total
        );
    }
    assert_eq!(service.registry_status().load_attempts_total, load_before);
    assert!(matches!(
        service
            .prepare_request(RequestGenerationSelector::Pinned(fx.gen_c.clone()))
            .unwrap_err(),
        RetainedServiceError::PinNotResident { .. }
    ));

    // HEAD fallback/405 for success and errors.
    for target in [
        spans_url(
            Some(&fx.gen_a),
            Some(COVERED_C),
            Some(3),
            Some(4),
            Some("scip-a"),
            Some(5),
            "",
        ),
        spans_url(None, Some(SPANS_C), None, None, None, None, ""),
        spans_url(
            Some(&fx.gen_a),
            Some("src/missing.c"),
            None,
            None,
            None,
            None,
            "",
        ),
        spans_url(Some("wrong"), Some(SPANS_C), None, None, None, None, ""),
        spans_url(
            Some(&fx.gen_a),
            Some(SPANS_C),
            Some(999999),
            None,
            None,
            None,
            "",
        ),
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
            &spans_url(Some(&fx.gen_a), Some(COVERED_C), None, None, None, None, ""),
        )
        .await;
        assert_eq!(status, 405, "{method}");
    }

    // Also verify invalid pin precedence via default HTTP parity for extraction
    // errors with valid pin, and error content-type/length.
    let parity_error = spans_url(
        Some(&fx.gen_a),
        Some(SPANS_C),
        Some(2),
        Some(1),
        None,
        None,
        "",
    );
    let (s1, v1, b1) = parity_get(port, default_a_port, &parity_error).await;
    assert_eq!(s1, 400, "{v1}");
    assert!(!b1.is_empty());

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
async fn retained_http_xref_spans_deadline_constructor_compatibility_and_no_default() {
    let fx = SpansFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (normal_port, normal_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router(Arc::clone(&service)),
    ).await;
    let (zero_port, zero_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router_with_deadline(
            Arc::clone(&service),
            Duration::ZERO,
        ),
    ).await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let spans_request = spans_url(
        Some(&fx.gen_a),
        Some(COVERED_C),
        Some(0),
        None,
        Some("scip-a"),
        Some(5),
        "",
    );
    let (status, payload, body) = parity_get(normal_port, default_a_port, &spans_request).await;
    assert_eq!(status, 200, "{payload}");
    fx.assert_core_response(
        &payload,
        &fx.gen_a,
        COVERED_C,
        Some(0),
        None,
        Some("scip-a"),
        Some(5),
        &body,
    );
    let search_url = format!(
        "/api/v1/search?q={}&snapshot_id={}",
        query_encode("alpha_add"),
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
    assert_eq!(after.executing_now, 0);
    assert_eq!(after.in_flight_now, 0);
    assert_eq!(after.available_permits, 1);
    assert_eq!(service.history_stats().active_sessions, 0);

    let (status, zero_payload, zero_body) =
        parity_get(zero_port, default_a_port, &spans_request).await;
    assert_eq!(status, 200, "{zero_payload}");
    assert_eq!(zero_payload, payload);
    assert_eq!(zero_body, body);
    for (url, label) in [
        (
            format!(
                "/api/v1/files?path=src&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
            "files",
        ),
        (
            format!(
                "/api/v1/symbols?name=alpha_add&snapshot_id={}",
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
                "/api/v1/file/symbols?path={}&snapshot_id={}",
                query_encode(SPANS_C),
                query_encode(&fx.gen_a)
            ),
            "file_symbols",
        ),
        (
            format!(
                "/api/v1/include?path={}&line=0&target=h_a.h&quoted=true&snapshot_id={}",
                query_encode(SPANS_C),
                query_encode(&fx.gen_a)
            ),
            "include",
        ),
    ] {
        let (status, payload, _) = parity_get(zero_port, default_a_port, &url).await;
        assert_eq!(status, 200, "{label}: {payload}");
    }

    for (label, app) in [
        ("old_search_default", retained_file_xref_history_refs_blame_search_router(Arc::clone(&service))),
        ("old_search_deadline", retained_file_xref_history_refs_blame_search_router_with_deadline(Arc::clone(&service), Duration::ZERO)),
        ("old_symbols_default", retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&service))),
        ("old_symbols_deadline", retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(Arc::clone(&service), Duration::ZERO)),
        ("old_files_default", retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(&service))),
        ("old_files_deadline", retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(Arc::clone(&service), Duration::ZERO)),
        ("old_tree_default", retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(&service))),
        ("old_tree_deadline", retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline(Arc::clone(&service), Duration::ZERO)),
        ("old_include_default", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(Arc::clone(&service))),
        ("old_include_deadline", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline(Arc::clone(&service), Duration::ZERO)),
        ("old_file_symbols_default", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(Arc::clone(&service))),
        ("old_file_symbols_deadline", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline(Arc::clone(&service), Duration::ZERO)),
    ] {
        assert_eq!(oneshot_status(app, "GET", &spans_request).await, StatusCode::NOT_FOUND, "{label}");
    }

    let mut severe_errors = 0usize;
    for url in [
        format!("{SPANS_ROUTE}?snapshot_id={}", query_encode(&fx.gen_a)),
        format!(
            "{SPANS_ROUTE}?path={}&start_line=abc",
            query_encode(SPANS_C)
        ),
        format!("{SPANS_ROUTE}?path={}&cap=-1", query_encode(SPANS_C)),
        format!(
            "{SPANS_ROUTE}?path={}&start_line=2&end_line=1",
            query_encode(SPANS_C)
        ),
        format!(
            "{SPANS_ROUTE}?path={}&path={}",
            query_encode(SPANS_C),
            query_encode(SPANS_C)
        ),
        format!(
            "{SPANS_ROUTE}?path={}&start_line=999999",
            query_encode(SPANS_C)
        ),
    ] {
        let (status, error, _) = parity_get(zero_port, default_a_port, &url).await;
        assert_error_envelope(status, &error, 400, "bad_request");
        severe_errors += 1;
    }
    assert_eq!(severe_errors, 6);
    let (status, error, _) = parity_get(
        zero_port,
        default_a_port,
        &spans_url(
            Some(&fx.gen_a),
            Some("src/missing.c"),
            None,
            None,
            None,
            None,
            "",
        ),
    )
    .await;
    assert_error_envelope(status, &error, 404, "not_found");

    let before_bad_pin = service.admission_stats();
    let bad_pin_url = spans_url(
        Some("wrong-pin"),
        Some(SPANS_C),
        None,
        None,
        Some("test"),
        None,
        "",
    );
    let (status, headers, error, _) = http_json(zero_port, "GET", &bad_pin_url).await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    assert_eq!(header_value(&headers, "retry-after"), None);
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_bad_pin.executions_started_total
    );

    let no_default = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(no_default.pin_generation(&fx.gen_a).unwrap());
    let (no_default_port, no_default_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router(Arc::clone(&no_default)),
    ).await;
    let load_before = no_default.registry_status().load_attempts_total;
    let no_pin_url = spans_url(
        None,
        Some(COVERED_C),
        None,
        None,
        Some("scip-a"),
        Some(5),
        "",
    );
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
        load_before
    );

    let (status, _headers, pinned_payload, pinned_body) =
        http_json(no_default_port, "GET", &spans_request).await;
    assert_eq!(status, 200, "{pinned_payload}");
    assert_eq!(pinned_payload["snapshot_id"], fx.gen_a);
    assert_eq!(pinned_payload, payload);
    assert_eq!(pinned_body, body);
    let (status, _headers, error, _) = http_json(
        no_default_port,
        "GET",
        &spans_url(
            Some("gen_unknown"),
            Some(SPANS_C),
            None,
            None,
            None,
            None,
            "",
        ),
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        load_before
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
async fn retained_http_xref_spans_queue_saturation_timeout_queued_rst_and_recovery_over_real_tcp() {
    let fx = SpansFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router(Arc::clone(&service)),
    ).await;
    let queued_url = spans_url(
        None,
        Some(COVERED_C),
        Some(3),
        Some(4),
        Some("scip-a"),
        Some(5),
        "",
    );
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let holder_started = service.admission_stats().executions_started_total;
    let queued_task = {
        let queued_url = queued_url.clone();
        tokio::spawn(async move { http_json(port, "GET", &queued_url).await })
    };
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "HTTP xref spans request queued",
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
    let (queued_status, _, queued_payload, queued_body) = queued_task.await.unwrap();
    assert_eq!(queued_status, 200, "{queued_payload}");
    assert_eq!(queued_payload["snapshot_id"], fx.gen_a);
    fx.assert_core_response(
        &queued_payload,
        &fx.gen_a,
        COVERED_C,
        Some(3),
        Some(4),
        Some("scip-a"),
        Some(5),
        &queued_body,
    );
    assert_eq!(service.status().waiting_queued_requests, 0);
    assert_eq!(
        service.admission_stats().executions_started_total,
        holder_started + 1
    );

    let (status, _, unpinned_b, unpinned_body) = http_json(port, "GET", &queued_url).await;
    assert_eq!(status, 200, "{unpinned_b}");
    assert_eq!(unpinned_b["snapshot_id"], fx.gen_b);
    fx.assert_core_response(
        &unpinned_b,
        &fx.gen_b,
        COVERED_C,
        Some(3),
        Some(4),
        Some("scip-a"),
        Some(5),
        &unpinned_body,
    );
    assert_ne!(unpinned_b, queued_payload);
    let (status, _, explicit_a, explicit_body) = http_json(
        port,
        "GET",
        &spans_url(
            Some(&fx.gen_a),
            Some(COVERED_C),
            Some(3),
            Some(4),
            Some("scip-a"),
            Some(5),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{explicit_a}");
    assert_eq!(explicit_a, queued_payload);
    assert_eq!(explicit_body, queued_body);

    let prepared_a = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let checkout = prepared_a.acquire_checkout().unwrap();
    let admission_before_no_idle = service.admission_stats();
    let (status, headers, error, _) = http_json(
        port,
        "GET",
        &spans_url(
            Some(&fx.gen_a),
            Some(COVERED_C),
            Some(3),
            Some(4),
            Some("scip-a"),
            Some(5),
            "",
        ),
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
    let (status, _, still_b, _) = http_json(
        port,
        "GET",
        &spans_url(
            Some(&fx.gen_b),
            Some(COVERED_C),
            Some(3),
            Some(4),
            Some("scip-a"),
            Some(5),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{still_b}");
    assert_eq!(still_b["snapshot_id"], fx.gen_b);
    drop(checkout);
    drop(prepared_a);
    let (status, _, recovered_a, _) = http_json(
        port,
        "GET",
        &spans_url(
            Some(&fx.gen_a),
            Some(COVERED_C),
            Some(3),
            Some(4),
            Some("scip-a"),
            Some(5),
            "",
        ),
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
        spans_url(Some(&fx.gen_a), Some(COVERED_C), Some(3), Some(4), Some("scip-a"), Some(5), "")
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
        stats_holder_rst.executions_started_total
    );
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    wait_admission_idle(&service).await;
    let (status, _, after_rst_b, _) = http_json(
        port,
        "GET",
        &spans_url(
            Some(&fx.gen_b),
            Some(COVERED_C),
            Some(3),
            Some(4),
            Some("scip-a"),
            Some(5),
            "",
        ),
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
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router_with_deadline(
            Arc::clone(&timeout_service),
            Duration::from_secs(5),
        ),
    ).await;
    let (timeout_holder, release_timeout_holder) =
        start_blocking_holder(Arc::clone(&timeout_service)).await;
    let timeout_started = timeout_service.admission_stats().executions_started_total;
    let timeout_result = tokio::time::timeout(
        Duration::from_secs(5),
        http_json(
            timeout_port,
            "GET",
            &spans_url(
                Some(&fx.gen_a),
                Some(COVERED_C),
                Some(3),
                Some(4),
                Some("scip-a"),
                Some(5),
                "",
            ),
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
        &spans_url(
            Some(&fx.gen_b),
            Some(COVERED_C),
            Some(3),
            Some(4),
            Some("scip-a"),
            Some(5),
            "",
        ),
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
async fn retained_http_xref_spans_body_gate_head_direct_drop_and_rst_ownership_release() {
    let fx = SpansFixture::new();
    let held_url = spans_url(
        Some(&fx.gen_a),
        Some(COVERED_C),
        Some(0),
        None,
        Some("scip-a"),
        Some(20),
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
    let app = retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router(Arc::clone(&service))
        .layer(axum::middleware::from_fn_with_state(gate.clone(), gate_xref_spans_body_first_frame));
    let (port, server) = start_router(app).await;
    let (normal_status, normal_headers, normal_payload, normal_body) =
        http_json(port, "GET", &held_url).await;
    assert_eq!(normal_status, 200, "{normal_payload}");
    assert_eq!(
        header_value(&normal_headers, "content-type"),
        Some("application/json")
    );
    fx.assert_core_response(
        &normal_payload,
        &fx.gen_a,
        COVERED_C,
        Some(0),
        None,
        Some("scip-a"),
        Some(20),
        &normal_body,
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
        .expect("gated spans response must produce its first real body frame");
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.executing_now, 0);
    assert_eq!(stats.available_permits, 1);
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let (status, _, b_payload, b_body) = http_json(
        port,
        "GET",
        &spans_url(
            Some(&fx.gen_b),
            Some(COVERED_C),
            Some(0),
            None,
            Some("scip-a"),
            Some(20),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(b_payload["snapshot_id"], fx.gen_b);
    fx.assert_core_response(
        &b_payload,
        &fx.gen_b,
        COVERED_C,
        Some(0),
        None,
        Some("scip-a"),
        Some(20),
        &b_body,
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
    .expect("draining gated spans response must complete")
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
        "A release after gated spans body drain",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, c_payload, c_body) = http_json(
        port,
        "GET",
        &spans_url(
            Some(&fx.gen_c),
            Some(COVERED_C),
            Some(0),
            None,
            Some("scip-a"),
            Some(20),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{c_payload}");
    assert_eq!(c_payload["snapshot_id"], fx.gen_c);
    fx.assert_core_response(
        &c_payload,
        &fx.gen_c,
        COVERED_C,
        Some(0),
        None,
        Some("scip-a"),
        Some(20),
        &c_body,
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
    let direct_app = retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router_with_deadline(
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
    let (status, _, direct_c, direct_body) = http_json(
        direct_port,
        "GET",
        &spans_url(
            Some(&fx.gen_c),
            Some(COVERED_C),
            Some(0),
            None,
            Some("scip-a"),
            Some(20),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{direct_c}");
    assert_eq!(direct_c["snapshot_id"], fx.gen_c);
    fx.assert_core_response(
        &direct_c,
        &fx.gen_c,
        COVERED_C,
        Some(0),
        None,
        Some("scip-a"),
        Some(20),
        &direct_body,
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
    let rst_app = retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router(Arc::clone(&rst_service))
        .layer(axum::middleware::from_fn_with_state(rst_gate.clone(), gate_xref_spans_body_first_frame));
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
        .expect("round2 gated spans response must produce first body frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger client RST at spans body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, rst_c, _) = http_json(
        rst_port,
        "GET",
        &spans_url(
            Some(&fx.gen_c),
            Some(COVERED_C),
            Some(0),
            None,
            Some("scip-a"),
            Some(20),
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

struct LimitsFixture {
    _tmp: TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen: String,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    repo_baseline: BTreeMap<String, String>,
}

impl LimitsFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        init_repo(&repo);
        write(
            &repo,
            "src/dense.c",
            &format!(
                "int anchor_dense(void) {{ return 0; }}\n{}",
                ";\n".repeat(4_999)
            ),
        );
        write(
            &repo,
            "src/segment_cap.c",
            &format!("/*{}*/\n", "x".repeat(19_998)),
        );
        write(
            &repo,
            "src/segment_budget.c",
            &format!("/*{}*/\n", "x".repeat(49_998)),
        );
        let mut include_rows = String::new();
        for index in 0..4_100 {
            include_rows.push_str(&format!("#include \"h{index}.h\"\n"));
        }
        write(&repo, "src/include_rows.c", &include_rows);
        let long_target = "a".repeat(2_000);
        let mut include_bytes = String::new();
        for _ in 0..1_100 {
            include_bytes.push_str(&format!("#include \"{long_target}\"\n"));
        }
        write(&repo, "src/include_bytes.c", &include_bytes);
        let mut priority = String::new();
        let priority_target = "p".repeat(2_000);
        for _ in 0..1_024 {
            priority.push_str(&format!("#include \"{priority_target}\"\n"));
        }
        priority.push_str("int priority_fn(void) { return 0; }\n");
        write(&repo, "src/priority.c", &priority);
        write(&repo, "src/span_byte.c", &";\n".repeat(5_000));
        commit_all(&repo, "spans limits");
        let (gen, _manifest) = build_generation(&repo, &index);
        let db = index.join("generations").join(&gen).join("index.sqlite");
        {
            let conn = Connection::open(&db).unwrap();
            // dense: evidence row budget with 4096 sentinel limit.
            let dense_fid: i64 = conn
                .query_row("SELECT id FROM files WHERE path='src/dense.c'", [], |r| {
                    r.get(0)
                })
                .unwrap();
            let dense_sym: i64 = conn
                .query_row(
                    "SELECT id FROM symbols WHERE scheme='l1' AND name='anchor_dense' LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            conn.execute(
                "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<4097)
                 INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,candidate_count,candidates_truncated,origin)
                 SELECT ?1,0,1,1,1,1,2,'anchor_dense','function','resolved',1,0,'l1' FROM n",
                params![dense_fid],
            ).unwrap();
            conn.execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT id,?1,0,'l1','heuristic' FROM refs WHERE file_id=?2",
                params![dense_sym, dense_fid],
            )
            .unwrap();

            // segment cap: one long span + 40 narrow overlapping refs.
            conn.execute(
                "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence)
                 VALUES('scip','scip|segcap',NULL,'c','a','function','scip-a','heuristic')",
                [],
            )
            .unwrap();
            let segcap_sym = conn.last_insert_rowid();
            let segcap_fid: i64 = conn
                .query_row(
                    "SELECT id FROM files WHERE path='src/segment_cap.c'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let insert_ref = |start: u32, end: u32, file_id: i64, symbol_id: i64, name: &str| {
                conn.execute(
                    "INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                      name,kind,resolution_status,candidate_count,candidates_truncated,origin)
                     VALUES(?1,?2,?3,1,1,1,?4,?5,'function','resolved',1,0,'l1')",
                    params![file_id, start, end, end, name],
                ).unwrap();
                let rid = conn.last_insert_rowid();
                conn.execute(
                    "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                     VALUES(?1,?2,0,'l1','heuristic')",
                    params![rid, symbol_id],
                )
                .unwrap();
            };
            insert_ref(0, 1_000, segcap_fid, segcap_sym, "a");
            for i in 0..40u32 {
                let start = 10 + i * 4;
                insert_ref(start, start + 2, segcap_fid, segcap_sym, "a");
            }

            // aggregate segment budget: 129 nested groups of 32 ranges.
            conn.execute(
                "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence)
                 VALUES('scip','scip|segbudget',NULL,'c','x','function','scip-a','heuristic')",
                [],
            )
            .unwrap();
            let segbudget_sym = conn.last_insert_rowid();
            let segbudget_fid: i64 = conn
                .query_row(
                    "SELECT id FROM files WHERE path='src/segment_budget.c'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            for group in 0..129u32 {
                let base = group * 128;
                for inner in 0..32u32 {
                    insert_ref(
                        base + inner,
                        base + 64 - inner,
                        segbudget_fid,
                        segbudget_sym,
                        "x",
                    );
                }
            }

            // span response byte budget: 5000 long-named refs, one per line.
            let span_fid: i64 = conn
                .query_row(
                    "SELECT id FROM files WHERE path='src/span_byte.c'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let long_name = "n".repeat(600);
            conn.execute(
                "WITH RECURSIVE n(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM n WHERE x<4999)
                 INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,candidate_count,candidates_truncated,origin)
                 SELECT ?1,x*2,x*2+1,x+1,1,x+1,2,?2,'function','unresolved',NULL,0,'l1' FROM n",
                params![span_fid, long_name],
            ).unwrap();
        }
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        let index_baseline = fingerprint_tree(&index);
        let repo_baseline = tree_snapshot(&repo);
        Self {
            _tmp: tmp,
            repo,
            index,
            gen,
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
        assert_eq!(tree_snapshot(&self.repo), self.repo_baseline);
    }
}

fn assert_item_budget(payload: &Value, body: &[u8]) {
    let spans = payload["spans"].as_array().unwrap();
    let includes = payload["includes"].as_array().unwrap();
    let item_bytes: usize = spans
        .iter()
        .map(|item| serde_json::to_vec(item).unwrap().len())
        .sum::<usize>()
        + includes
            .iter()
            .map(|item| serde_json::to_vec(item).unwrap().len())
            .sum::<usize>();
    assert_eq!(payload["response_bytes"].as_u64(), Some(item_bytes as u64));
    assert!(item_bytes <= RESPONSE_BUDGET, "item bytes {item_bytes}");
    assert!(
        body.len() <= RESPONSE_BUDGET,
        "HTTP body {} exceeds budget",
        body.len()
    );
    assert!(body.len() > item_bytes);
    assert_eq!(
        payload["complete"],
        !payload["truncated"].as_bool().unwrap()
    );
    assert_eq!(
        payload["truncated"],
        payload["spans_truncated"].as_bool().unwrap()
            || payload["includes_truncated"].as_bool().unwrap()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_xref_spans_limits_evidence_budgets_and_response_byte_budget() {
    let fx = LimitsFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen).unwrap());
    let (port, server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router(Arc::clone(&service)),
    ).await;
    let (default_port, default_server) = start_default_http(&fx.index, &fx.gen).await;

    // 4096-row evidence budget + cap: sentinel row scanned (4097), span marked
    // incomplete with observed counts, low cap trims later keys.
    let dense_url = spans_url(
        Some(&fx.gen),
        Some("src/dense.c"),
        Some(0),
        Some(1),
        None,
        Some(1),
        "",
    );
    let (status, dense, dense_body) = parity_get(port, default_port, &dense_url).await;
    assert_eq!(status, 200, "{dense}");
    assert_item_budget(&dense, &dense_body);
    assert_eq!(dense["work"]["reference_rows"], 4_097);
    assert_eq!(dense["work"]["definition_rows"], 1);
    assert_eq!(dense["spans_truncated"], true);
    assert_eq!(dense["includes_truncated"], false);
    assert_eq!(dense["partial_reason"], SPANS_BUDGET_REASON);
    let dense_spans = dense["spans"].as_array().unwrap();
    assert_eq!(dense_spans.len(), 1);
    assert_eq!(dense_spans[0]["start_line"], 0);
    assert_eq!(dense_spans[0]["start_character"], 0);
    assert_eq!(dense_spans[0]["end_character"], 1);
    assert_eq!(dense_spans[0]["incomplete"], true);
    assert_eq!(dense_spans[0]["primary_is_final"], false);
    assert!(dense_spans[0]["partial_reason"]
        .as_str()
        .unwrap()
        .contains("span evidence row budget reached"));
    assert_eq!(dense_spans[0]["candidate_count"], 1);
    assert_eq!(dense_spans[0]["candidate_count_raw"], 1);
    assert_eq!(dense_spans[0]["origins"], json!(["l1"]));
    assert_eq!(dense_spans[0]["status"], "ambiguous");
    assert_eq!(dense_spans[0]["name"], "anchor_dense");

    // cap=100 raises the per-layer evidence limit from 4096 to 6464, so the
    // same 4097 real rows fit completely and the span is final/resolved.
    let dense_high_url = spans_url(
        Some(&fx.gen),
        Some("src/dense.c"),
        Some(0),
        Some(1),
        None,
        Some(100),
        "",
    );
    let (status, dense_high, dense_high_body) =
        parity_get(port, default_port, &dense_high_url).await;
    assert_eq!(status, 200, "{dense_high}");
    assert_item_budget(&dense_high, &dense_high_body);
    assert_eq!(dense_high["work"]["reference_rows"], 4_097);
    assert_eq!(dense_high["spans_truncated"], false);
    assert_eq!(dense_high["truncated"], false);
    assert_eq!(dense_high["complete"], true);
    assert!(dense_high["partial_reason"].is_null());
    let dense_high_spans = dense_high["spans"].as_array().unwrap();
    assert_eq!(dense_high_spans.len(), 2);
    let dense_ref = dense_high_spans
        .iter()
        .find(|span| span["role"] == "reference")
        .unwrap();
    assert_eq!(dense_ref["status"], "resolved");
    assert_eq!(dense_ref["name"], "anchor_dense");
    assert_eq!(dense_ref["incomplete"], false);
    assert!(dense_ref["partial_reason"].is_null());
    assert_eq!(dense_ref["primary_is_final"], true);
    assert_eq!(dense_ref["candidate_count"], 1);
    assert_eq!(dense_ref["candidate_count_raw"], 1);

    // 64 segment cap on the base span; narrow spans stay resolved/complete.
    let segcap_url = spans_url(
        Some(&fx.gen),
        Some("src/segment_cap.c"),
        Some(0),
        Some(1),
        None,
        Some(100),
        "",
    );
    let (status, segcap, segcap_body) = parity_get(port, default_port, &segcap_url).await;
    assert_eq!(status, 200, "{segcap}");
    assert_item_budget(&segcap, &segcap_body);
    assert_eq!(segcap["work"]["reference_rows"], 41);
    assert_eq!(segcap["spans_truncated"], true);
    assert_eq!(segcap["partial_reason"], SPANS_BUDGET_REASON);
    let segcap_spans = segcap["spans"].as_array().unwrap();
    assert_eq!(segcap_spans.len(), 41);
    let long_span = &segcap_spans[0];
    assert_eq!(long_span["start_character"], 0);
    assert_eq!(long_span["end_character"], 1_000);
    assert_eq!(long_span["status"], "ambiguous");
    assert!(long_span["symbol_id"].is_null());
    assert_eq!(long_span["incomplete"], true);
    assert_eq!(long_span["candidates_truncated"], true);
    assert_eq!(long_span["primary_is_final"], false);
    assert!(long_span["partial_reason"]
        .as_str()
        .unwrap()
        .contains("segment cap"));
    assert_eq!(long_span["candidate_count"], 1);
    assert_eq!(long_span["candidate_count_raw"], 1);
    let small = segcap_spans
        .iter()
        .find(|span| span["start_character"] == 10 && span["end_character"] == 12)
        .unwrap();
    assert_eq!(small["status"], "resolved");
    assert_eq!(small["name"], "a");
    assert_eq!(small["incomplete"], false);
    assert_eq!(small["primary_is_final"], true);
    assert!(small["symbol_id"].is_number());

    // Aggregate 131072 segment budget: 128 nested groups consume exactly
    // 128 * 1024 segments; the final 32 spans degrade conservatively.
    let segbudget_url = spans_url(
        Some(&fx.gen),
        Some("src/segment_budget.c"),
        Some(0),
        Some(1),
        None,
        Some(20_000),
        "",
    );
    let (status, segbudget, segbudget_body) = parity_get(port, default_port, &segbudget_url).await;
    assert_eq!(status, 200, "{segbudget}");
    assert_item_budget(&segbudget, &segbudget_body);
    assert_eq!(segbudget["work"]["reference_rows"], 4_128);
    assert_eq!(segbudget["spans"].as_array().unwrap().len(), 4_128);
    let incomplete: Vec<&Value> = segbudget["spans"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|span| span["incomplete"] == true)
        .collect();
    assert_eq!(incomplete.len(), 32, "{segbudget}");
    assert!(incomplete.iter().all(|span| span["status"] == "ambiguous"
        && span["symbol_id"].is_null()
        && span["candidates_truncated"] == true
        && span["primary_is_final"] == false
        && span["partial_reason"]
            .as_str()
            .unwrap()
            .contains("segment budget")));
    let first_span = &segbudget["spans"][0];
    assert_eq!(first_span["status"], "resolved");
    assert_eq!(first_span["incomplete"], false);
    assert_eq!(segbudget["spans_truncated"], true);
    assert_eq!(segbudget["partial_reason"], SPANS_BUDGET_REASON);

    // Include row budget 4096 + sentinel 4097.
    let incrows_url = spans_url(
        Some(&fx.gen),
        Some("src/include_rows.c"),
        Some(0),
        Some(4_100),
        None,
        Some(10),
        "",
    );
    let (status, incrows, incrows_body) = parity_get(port, default_port, &incrows_url).await;
    assert_eq!(status, 200, "{incrows}");
    assert_item_budget(&incrows, &incrows_body);
    assert_eq!(incrows["spans"], json!([]));
    assert_eq!(incrows["spans_truncated"], false);
    assert_eq!(incrows["includes_truncated"], true);
    assert_eq!(incrows["partial_reason"], INCLUDES_BUDGET_REASON);
    assert_eq!(incrows["includes"].as_array().unwrap().len(), 4_096);
    assert_eq!(incrows["includes"][0]["start_line"], 0);
    assert_eq!(incrows["includes"][0]["start_character"], 10);
    assert_eq!(incrows["includes"][0]["target"], "h0.h");
    assert_eq!(incrows["includes"][4095]["start_line"], 4_095);
    assert_eq!(incrows["includes"][4095]["target"], "h4095.h");
    assert_eq!(incrows["work"]["include_rows"], 4_097);
    let expected_target_bytes: usize = {
        let conn = fx.sqlite_for_gen();
        let fid: i64 = conn
            .query_row(
                "SELECT id FROM files WHERE path='src/include_rows.c'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let mut stmt = conn
            .prepare("SELECT target FROM includes WHERE file_id=?1 ORDER BY line,col LIMIT 4097")
            .unwrap();
        stmt.query_map([fid], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .map(|t| t.len())
            .sum()
    };
    assert_eq!(
        incrows["work"]["include_target_bytes"].as_u64(),
        Some(expected_target_bytes as u64)
    );

    // Include target byte budget + response byte budget + span priority file.
    let incbytes_url = spans_url(
        Some(&fx.gen),
        Some("src/include_bytes.c"),
        Some(0),
        Some(1_100),
        None,
        Some(10),
        "",
    );
    let (status, incbytes, incbytes_body) = parity_get(port, default_port, &incbytes_url).await;
    assert_eq!(status, 200, "{incbytes}");
    assert_item_budget(&incbytes, &incbytes_body);
    assert_eq!(incbytes["spans"], json!([]));
    assert_eq!(incbytes["includes_truncated"], true);
    assert_eq!(incbytes["spans_truncated"], false);
    let reason = incbytes["partial_reason"].as_str().unwrap();
    assert!(
        reason.contains(INCLUDES_BUDGET_REASON) && reason.contains(INCLUDES_BYTE_REASON),
        "{reason}"
    );
    let incbytes_items = incbytes["includes"].as_array().unwrap();
    assert!(
        !incbytes_items.is_empty() && incbytes_items.len() < 1_048,
        "{}",
        incbytes_items.len()
    );
    for (index, item) in incbytes_items.iter().enumerate() {
        assert_eq!(item["start_line"], index);
        assert_eq!(item["start_character"], 10);
        assert_eq!(item["end_character"], 2_010);
        assert_eq!(item["target"].as_str().unwrap().len(), 2_000);
        assert_eq!(item["quoted"], true);
    }
    assert_eq!(incbytes["work"]["include_rows"], 1_049);
    assert_eq!(incbytes["work"]["include_target_bytes"], 1_049 * 2_000);

    let spanbyte_url = spans_url(
        Some(&fx.gen),
        Some("src/span_byte.c"),
        Some(0),
        Some(5_000),
        None,
        Some(20_000),
        "",
    );
    let (status, spanbyte, spanbyte_body) = parity_get(port, default_port, &spanbyte_url).await;
    assert_eq!(status, 200, "{spanbyte}");
    assert_item_budget(&spanbyte, &spanbyte_body);
    assert_eq!(spanbyte["work"]["reference_rows"], 5_000);
    assert_eq!(spanbyte["spans_truncated"], true);
    assert_eq!(spanbyte["includes_truncated"], false);
    assert_eq!(spanbyte["partial_reason"], SPANS_BYTE_REASON);
    let spanbyte_items = spanbyte["spans"].as_array().unwrap();
    assert!(!spanbyte_items.is_empty() && spanbyte_items.len() < 5_000);
    let long_name = "n".repeat(600);
    for (index, span) in spanbyte_items.iter().enumerate() {
        assert_eq!(span["start_line"], index);
        assert_eq!(span["start_character"], 0);
        assert_eq!(span["end_character"], 1);
        assert_eq!(span["name"], long_name);
        assert_eq!(span["kind"], "function");
        assert_eq!(span["role"], "reference");
        assert_eq!(span["status"], "unresolved");
        assert!(span["symbol_id"].is_null());
        assert_eq!(span["candidate_count"], 0);
        assert_eq!(span["candidate_count_raw"], 0);
        assert_eq!(span["origins"], json!(["l1"]));
        assert!(span["scheme"].is_null());
        assert!(span["confidence"].is_null());
        assert!(span["confidence_scope"].is_null());
        assert_eq!(span["incomplete"], false);
        assert!(span["partial_reason"].is_null());
        assert_eq!(span["primary_is_final"], true);
        assert_eq!(span["candidates_truncated"], false);
    }

    let priority_url = spans_url(
        Some(&fx.gen),
        Some("src/priority.c"),
        Some(0),
        Some(1_025),
        None,
        Some(20_000),
        "",
    );
    let (status, priority, priority_body) = parity_get(port, default_port, &priority_url).await;
    assert_eq!(status, 200, "{priority}");
    assert_item_budget(&priority, &priority_body);
    assert_eq!(priority["spans"].as_array().unwrap().len(), 1);
    assert_eq!(priority["spans"][0]["name"], "priority_fn");
    assert_eq!(priority["spans"][0]["status"], "resolved");
    assert_eq!(priority["spans_truncated"], false);
    assert_eq!(priority["includes_truncated"], true);
    assert_eq!(priority["partial_reason"], INCLUDES_BYTE_REASON);
    let priority_includes = priority["includes"].as_array().unwrap();
    assert!(!priority_includes.is_empty() && priority_includes.len() < 1_024);
    for (index, item) in priority_includes.iter().enumerate() {
        assert_eq!(item["start_line"], index);
        assert_eq!(item["start_character"], 10);
        assert_eq!(item["end_character"], 2_010);
        assert_eq!(item["target"].as_str().unwrap().len(), 2_000);
        assert_eq!(item["quoted"], true);
    }
    assert_eq!(priority["work"]["include_rows"], 1_024);
    assert_eq!(priority["work"]["include_target_bytes"], 1_024 * 2_000);

    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(default_server).await;
}

impl LimitsFixture {
    fn sqlite_for_gen(&self) -> Connection {
        let db = self
            .index
            .join("generations")
            .join(&self.gen)
            .join("index.sqlite");
        Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }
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

async fn gate_xref_spans_body_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == SPANS_ROUTE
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
