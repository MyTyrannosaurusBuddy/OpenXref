//! #196: opt-in retained fixed-generation GET /api/v1/refs HTTP adapter over
//! real Git A/B/C + two SCIP origins, real TCP, raw Git/SQLite oracle and
//! deterministic ownership gates. Reuses the existing legacy v1 and #143
//! exact_path v2 stateless refs protocol without history sessions/tokens.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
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
use http_body_util::BodyExt;
use protobuf::EnumOrUnknown;
use protobuf::Message;
use rusqlite::{Connection, OpenFlags};
use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use tower::ServiceExt;

use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
use xref_index::search::SearcherPool;
use xref_index::{PoolRegistryError, RetainedPoolRegistryOptions};
use xref_server::{
    retained_file_xref_history_refs_router, retained_file_xref_history_router,
    retained_file_xref_router, FileHistoryPagesOptions, RequestGenerationSelector, RetainedService,
    RetainedServiceError, RetainedServiceOptions,
};

const MAIN_PATH: &str = "src/main path.txt";
const CJK_PATH: &str = "src/中文 空格+100%.txt";
const CAFE_NFC_PATH: &str = "src/café.txt";
const CAFE_NFD_PATH: &str = "src/nfd/cafe\u{0301}.txt";
const OTHER_PATH: &str = "src/other.txt";
const MAIN_KEY: &str = "cxx clang pkg-a 1.0 shared_target#";
const OTHER_KEY: &str = "cxx clang pkg-b 1.0 shared_target#";
const ORIGIN_A: &str = "scip-a";
const ORIGIN_B: &str = "scip-b";
const TOKEN: &str = "shared_target";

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
    git(root, &["config", "user.email", "retained-refs@example.com"]);
    git(root, &["config", "user.name", "Retained Refs Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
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

fn git_blob(repo: &Path, commit: &str, path: &str) -> Vec<u8> {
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

fn build_generation(repo: &Path, index: &Path) -> String {
    let report = build_index(&IndexOptions::new(repo, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn current_generation(index: &Path) -> String {
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn generation_db_path(index: &Path, generation: &str) -> PathBuf {
    index
        .join("generations")
        .join(generation)
        .join("index.sqlite")
}

fn open_generation_db(index: &Path, generation: &str) -> Connection {
    Connection::open_with_flags(
        generation_db_path(index, generation),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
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

fn flip_cafe_normalization(path: &str) -> String {
    if path.contains("caf\u{00e9}") {
        path.replace("caf\u{00e9}", "cafe\u{0301}")
    } else {
        path.replace("cafe\u{0301}", "caf\u{00e9}")
    }
}

struct RawContents {
    main: String,
    cjk: String,
    cafe_nfc: String,
    cafe_nfd: String,
    other: String,
}

fn generation_contents(version: &str, padding: usize) -> RawContents {
    let mut main = format!("// generation {version}\n");
    for index in 0..padding {
        main.push_str(&format!("// {version} padding line {index}\n"));
    }
    main.push_str(&format!("/* 中文😀 */ define shared_target in {version}\n"));
    main.push_str(&format!("/* 中文😀 */ call shared_target({version}1);\n"));
    main.push_str(&format!("call shared_target({version}2);\n"));
    let cjk = format!(
        "// 中文 空格+100% {version}\n/* café😀 */ call shared_target({version}C1);\ncall shared_target({version}C2);\n"
    );
    let cafe_nfc = format!(
        "// NFC café {version}\n/* 中文 */ call shared_target({version}NFC1);\ncall shared_target({version}NFC2);\n"
    );
    let cafe_nfd = format!(
        "// NFD cafe\u{0301} {version}\n/* 中文😀 */ call shared_target({version}NFD1);\ncall shared_target({version}NFD2);\n"
    );
    let other = format!(
        "// other {version}\n/* 中文 */ define shared_target in other\n/* 😀 */ call shared_target({version}O1);\ncall shared_target({version}O2);\ncall shared_target({version}OM);\n"
    );
    RawContents {
        main,
        cjk,
        cafe_nfc,
        cafe_nfd,
        other,
    }
}

#[derive(Clone)]
struct Paths {
    main: String,
    cjk: String,
    cafe_nfc: String,
    cafe_nfd: String,
    other: String,
}

#[derive(Clone, Copy)]
enum PlannedSym {
    Main,
    Other,
}

#[derive(Clone, Copy)]
struct PlannedOccurrence {
    token: usize,
    symbol: PlannedSym,
    definition: bool,
    in_a: bool,
    in_b: bool,
}

#[derive(Clone)]
struct PathPlan {
    path: String,
    content: String,
    occurrences: Vec<PlannedOccurrence>,
}

fn token_offsets(content: &str, needle: &str) -> Vec<usize> {
    content
        .match_indices(needle)
        .map(|(offset, _)| offset)
        .collect()
}

fn path_plans(paths: &Paths, version: &str, padding: usize) -> Vec<PathPlan> {
    let raw = generation_contents(version, padding);
    let plans = vec![
        PathPlan {
            path: paths.main.clone(),
            content: raw.main,
            occurrences: vec![
                PlannedOccurrence {
                    token: 0,
                    symbol: PlannedSym::Main,
                    definition: true,
                    in_a: true,
                    in_b: true,
                },
                PlannedOccurrence {
                    token: 1,
                    symbol: PlannedSym::Main,
                    definition: false,
                    in_a: true,
                    in_b: true,
                },
                PlannedOccurrence {
                    token: 2,
                    symbol: PlannedSym::Main,
                    definition: false,
                    in_a: true,
                    in_b: false,
                },
            ],
        },
        PathPlan {
            path: paths.cjk.clone(),
            content: raw.cjk,
            occurrences: vec![
                PlannedOccurrence {
                    token: 0,
                    symbol: PlannedSym::Main,
                    definition: false,
                    in_a: true,
                    in_b: true,
                },
                PlannedOccurrence {
                    token: 1,
                    symbol: PlannedSym::Main,
                    definition: false,
                    in_a: false,
                    in_b: true,
                },
            ],
        },
        PathPlan {
            path: paths.cafe_nfc.clone(),
            content: raw.cafe_nfc,
            occurrences: vec![
                PlannedOccurrence {
                    token: 0,
                    symbol: PlannedSym::Main,
                    definition: false,
                    in_a: true,
                    in_b: true,
                },
                PlannedOccurrence {
                    token: 1,
                    symbol: PlannedSym::Main,
                    definition: false,
                    in_a: true,
                    in_b: false,
                },
            ],
        },
        PathPlan {
            path: paths.cafe_nfd.clone(),
            content: raw.cafe_nfd,
            occurrences: vec![
                PlannedOccurrence {
                    token: 0,
                    symbol: PlannedSym::Main,
                    definition: false,
                    in_a: true,
                    in_b: true,
                },
                PlannedOccurrence {
                    token: 1,
                    symbol: PlannedSym::Main,
                    definition: false,
                    in_a: false,
                    in_b: true,
                },
            ],
        },
        PathPlan {
            path: paths.other.clone(),
            content: raw.other,
            occurrences: vec![
                PlannedOccurrence {
                    token: 0,
                    symbol: PlannedSym::Other,
                    definition: true,
                    in_a: true,
                    in_b: true,
                },
                PlannedOccurrence {
                    token: 1,
                    symbol: PlannedSym::Other,
                    definition: false,
                    in_a: true,
                    in_b: true,
                },
                PlannedOccurrence {
                    token: 2,
                    symbol: PlannedSym::Other,
                    definition: false,
                    in_a: false,
                    in_b: true,
                },
                PlannedOccurrence {
                    token: 3,
                    symbol: PlannedSym::Main,
                    definition: false,
                    in_a: true,
                    in_b: false,
                },
            ],
        },
    ];
    for plan in &plans {
        let offsets = token_offsets(&plan.content, TOKEN);
        for occurrence in &plan.occurrences {
            assert!(
                occurrence.token < offsets.len(),
                "{} missing planned {TOKEN} token {} (found {})",
                plan.path,
                occurrence.token,
                offsets.len()
            );
        }
    }
    plans
}

fn write_plan(repo: &Path, plans: &[PathPlan]) {
    for plan in plans {
        write(repo, &plan.path, &plan.content);
    }
}

fn scip_occurrence(content: &str, offset: usize, raw_symbol: &str, definition: bool) -> Occurrence {
    let before = &content[..offset];
    let line = before.bytes().filter(|byte| *byte == b'\n').count() as i32;
    let line_start = before.rfind('\n').map(|index| index + 1).unwrap_or(0);
    let start_col = (offset - line_start) as i32;
    let end_col = start_col + TOKEN.len() as i32;
    Occurrence {
        range: vec![line, start_col, line, end_col],
        symbol: raw_symbol.to_string(),
        symbol_roles: if definition { 1 } else { 8 },
        ..Default::default()
    }
}

fn scip_document(plan: &PathPlan, origin: &str) -> Document {
    let offsets = token_offsets(&plan.content, TOKEN);
    let occurrences: Vec<Occurrence> = plan
        .occurrences
        .iter()
        .filter(|occurrence| {
            (origin == ORIGIN_A && occurrence.in_a) || (origin == ORIGIN_B && occurrence.in_b)
        })
        .map(|occurrence| {
            let raw_symbol = match occurrence.symbol {
                PlannedSym::Main => MAIN_KEY,
                PlannedSym::Other => OTHER_KEY,
            };
            scip_occurrence(
                &plan.content,
                offsets[occurrence.token],
                raw_symbol,
                occurrence.definition,
            )
        })
        .collect();
    assert!(
        !occurrences.is_empty(),
        "origin {origin} must cover {}",
        plan.path
    );
    Document {
        relative_path: plan.path.clone(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences,
        ..Default::default()
    }
}

fn import_both_origins(
    index: &Path,
    repo: &Path,
    scip_dir: &Path,
    version: &str,
    plans: &[PathPlan],
) {
    for origin in [ORIGIN_A, ORIGIN_B] {
        let documents: Vec<Document> = plans
            .iter()
            .map(|plan| scip_document(plan, origin))
            .collect();
        let scip_index = Index {
            metadata: Some(Metadata {
                project_root: format!("file://{}", repo.display()),
                ..Default::default()
            })
            .into(),
            documents,
            ..Default::default()
        };
        let scip_path = scip_dir.join(format!("{version}-{origin}.scip"));
        fs::write(&scip_path, scip_index.write_to_bytes().unwrap()).unwrap();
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
}

fn discover_paths(index: &Path, generation: &str) -> Paths {
    let conn = open_generation_db(index, generation);
    let mut stmt = conn
        .prepare("SELECT path FROM files ORDER BY path")
        .unwrap();
    let all: Vec<String> = stmt
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let exact = |wanted: &str| {
        all.iter()
            .find(|path| path.as_str() == wanted)
            .cloned()
            .unwrap_or_else(|| panic!("missing indexed path {wanted:?} in {all:?}"))
    };
    let cafe_nfc = all
        .iter()
        .find(|path| path.starts_with("src/caf"))
        .cloned()
        .unwrap_or_else(|| panic!("missing NFC café path in {all:?}"));
    let cafe_nfd = all
        .iter()
        .find(|path| path.starts_with("src/nfd/"))
        .cloned()
        .unwrap_or_else(|| panic!("missing NFD café path in {all:?}"));
    assert_ne!(cafe_nfc, cafe_nfd);
    Paths {
        main: exact(MAIN_PATH),
        cjk: exact(CJK_PATH),
        cafe_nfc,
        cafe_nfd,
        other: exact(OTHER_PATH),
    }
}

fn symbol_id_for_key(index: &Path, generation: &str, key: &str) -> i64 {
    let conn = open_generation_db(index, generation);
    let (id, name): (i64, String) = conn
        .query_row(
            "SELECT id, name FROM symbols WHERE scheme='scip' AND key=?1",
            [key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap_or_else(|error| panic!("missing SCIP symbol {key:?}: {error}"));
    assert_eq!(name, TOKEN);
    id
}

fn verify_raw_scip_fixture(
    index: &Path,
    generation: &str,
    plans: &[PathPlan],
    main_symbol: i64,
    other_symbol: i64,
) {
    let conn = open_generation_db(index, generation);
    let expected_refs: BTreeSet<(String, u32, u32, String, i64)> = {
        let mut set = BTreeSet::new();
        for plan in plans {
            let offsets = token_offsets(&plan.content, TOKEN);
            for occurrence in &plan.occurrences {
                if occurrence.definition {
                    continue;
                }
                let start = offsets[occurrence.token] as u32;
                let end = start + TOKEN.len() as u32;
                let symbol_id = match occurrence.symbol {
                    PlannedSym::Main => main_symbol,
                    PlannedSym::Other => other_symbol,
                };
                if occurrence.in_a {
                    set.insert((plan.path.clone(), start, end, ORIGIN_A.into(), symbol_id));
                }
                if occurrence.in_b {
                    set.insert((plan.path.clone(), start, end, ORIGIN_B.into(), symbol_id));
                }
            }
        }
        set
    };
    let actual_refs: BTreeSet<(String, u32, u32, String, i64)> = {
        let mut stmt = conn
            .prepare(
                "SELECT f.path, r.start_byte, r.end_byte, r.origin, t.symbol_id
                 FROM refs r
                 JOIN ref_targets t ON t.ref_id=r.id
                 JOIN files f ON f.id=r.file_id
                 WHERE r.origin IN (?1, ?2)",
            )
            .unwrap();
        stmt.query_map([ORIGIN_A, ORIGIN_B], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, u32>(1)?,
                row.get::<_, u32>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    };
    assert_eq!(actual_refs, expected_refs, "{generation}: raw SCIP refs");

    let expected_locs: BTreeSet<(String, u32, u32, String, i64)> = {
        let mut set = BTreeSet::new();
        for plan in plans {
            let offsets = token_offsets(&plan.content, TOKEN);
            for occurrence in &plan.occurrences {
                if !occurrence.definition {
                    continue;
                }
                let start = offsets[occurrence.token] as u32;
                let end = start + TOKEN.len() as u32;
                let symbol_id = match occurrence.symbol {
                    PlannedSym::Main => main_symbol,
                    PlannedSym::Other => other_symbol,
                };
                if occurrence.in_a {
                    set.insert((plan.path.clone(), start, end, ORIGIN_A.into(), symbol_id));
                }
                if occurrence.in_b {
                    set.insert((plan.path.clone(), start, end, ORIGIN_B.into(), symbol_id));
                }
            }
        }
        set
    };
    let actual_locs: BTreeSet<(String, u32, u32, String, i64)> = {
        let mut stmt = conn
            .prepare(
                "SELECT f.path, l.start_byte, l.end_byte, l.origin, l.symbol_id
                 FROM symbol_locations l
                 JOIN files f ON f.id=l.file_id
                 JOIN symbols s ON s.id=l.symbol_id
                 WHERE s.scheme='scip'",
            )
            .unwrap();
        stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, u32>(1)?,
                row.get::<_, u32>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    };
    assert_eq!(
        actual_locs, expected_locs,
        "{generation}: raw SCIP locations"
    );

    let same_name: Vec<(i64, String, String)> = {
        let mut stmt = conn
            .prepare(
                "SELECT id, key, name FROM symbols WHERE scheme='scip' AND name=?1 ORDER BY id",
            )
            .unwrap();
        stmt.query_map([TOKEN], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    };
    assert_eq!(
        same_name.len(),
        2,
        "{generation}: same-name identities: {same_name:?}"
    );
    assert_ne!(main_symbol, other_symbol);
    assert_eq!(same_name[0].2, TOKEN);
    assert_eq!(same_name[1].2, TOKEN);
    let keys: BTreeSet<&str> = same_name.iter().map(|row| row.1.as_str()).collect();
    assert_eq!(keys, BTreeSet::from([MAIN_KEY, OTHER_KEY]));

    for origin in [ORIGIN_A, ORIGIN_B] {
        let covered: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM document_coverage WHERE origin=?1 AND state='covered'",
                [origin],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            covered,
            plans.len() as i64,
            "{generation}: {origin} coverage"
        );
    }
}

#[derive(Clone)]
struct GenInfo {
    generation: String,
    commit: String,
    main_symbol: i64,
    other_symbol: i64,
}

struct Fixture {
    _tmp: TempDir,
    repo: PathBuf,
    index: PathBuf,
    paths: Paths,
    a: GenInfo,
    b: GenInfo,
    c: GenInfo,
    current_before: Vec<u8>,
    baseline: BTreeMap<String, String>,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        let scip_dir = tmp.path().join("scip");
        fs::create_dir_all(&scip_dir).unwrap();
        init_repo(&repo);

        let raw_a = generation_contents("A", 0);
        write(&repo, MAIN_PATH, &raw_a.main);
        write(&repo, CJK_PATH, &raw_a.cjk);
        write(&repo, CAFE_NFC_PATH, &raw_a.cafe_nfc);
        write(&repo, CAFE_NFD_PATH, &raw_a.cafe_nfd);
        write(&repo, OTHER_PATH, &raw_a.other);
        let commit_a = commit_all(&repo, "generation A");
        let built_a = build_generation(&repo, &index);
        let paths = discover_paths(&index, &built_a);
        let plans_a = path_plans(&paths, "A", 0);
        import_both_origins(&index, &repo, &scip_dir, "A", &plans_a);
        let gen_a = current_generation(&index);
        let main_a = symbol_id_for_key(&index, &gen_a, MAIN_KEY);
        let other_a = symbol_id_for_key(&index, &gen_a, OTHER_KEY);
        verify_raw_scip_fixture(&index, &gen_a, &plans_a, main_a, other_a);
        let a = GenInfo {
            generation: gen_a,
            commit: commit_a,
            main_symbol: main_a,
            other_symbol: other_a,
        };

        std::thread::sleep(Duration::from_millis(5));
        let plans_b = path_plans(&paths, "B", 1);
        write_plan(&repo, &plans_b);
        let commit_b = commit_all(&repo, "generation B");
        let _built_b = build_generation(&repo, &index);
        import_both_origins(&index, &repo, &scip_dir, "B", &plans_b);
        let gen_b = current_generation(&index);
        let main_b = symbol_id_for_key(&index, &gen_b, MAIN_KEY);
        let other_b = symbol_id_for_key(&index, &gen_b, OTHER_KEY);
        verify_raw_scip_fixture(&index, &gen_b, &plans_b, main_b, other_b);
        let b = GenInfo {
            generation: gen_b,
            commit: commit_b,
            main_symbol: main_b,
            other_symbol: other_b,
        };

        std::thread::sleep(Duration::from_millis(5));
        let plans_c = path_plans(&paths, "C", 3);
        write_plan(&repo, &plans_c);
        let commit_c = commit_all(&repo, "generation C");
        let _built_c = build_generation(&repo, &index);
        import_both_origins(&index, &repo, &scip_dir, "C", &plans_c);
        let gen_c = current_generation(&index);
        let main_c = symbol_id_for_key(&index, &gen_c, MAIN_KEY);
        let other_c = symbol_id_for_key(&index, &gen_c, OTHER_KEY);
        verify_raw_scip_fixture(&index, &gen_c, &plans_c, main_c, other_c);
        let c = GenInfo {
            generation: gen_c,
            commit: commit_c,
            main_symbol: main_c,
            other_symbol: other_c,
        };
        assert_ne!(a.generation, b.generation);
        assert_ne!(b.generation, c.generation);
        assert_ne!(a.generation, c.generation);

        write(
            &repo,
            MAIN_PATH,
            "// dirty future marker\ncall shared_target(FUTURE);\n",
        );
        write(
            &repo,
            "src/untracked_future.txt",
            "// future\ncall shared_target(FUTURE);\n",
        );
        assert_ne!(git(&repo, &["status", "--porcelain"]), "");
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&current_before).trim(),
            c.generation
        );
        let baseline = fingerprint_tree(&index);
        Self {
            _tmp: tmp,
            repo,
            index,
            paths,
            a,
            b,
            c,
            current_before,
            baseline,
        }
    }

    fn assert_index_unchanged(&self) {
        assert_eq!(
            fs::read(self.index.join("CURRENT")).unwrap(),
            self.current_before
        );
        assert_eq!(fingerprint_tree(&self.index), self.baseline);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RawRefRow {
    path: String,
    start: u32,
    end: u32,
    origin: String,
    kind: String,
    status: String,
    confidence: String,
    rank: i64,
    target_id: i64,
}

fn raw_refs_for_symbol(index: &Path, generation: &str, symbol_id: i64) -> Vec<RawRefRow> {
    let conn = open_generation_db(index, generation);
    let mut stmt = conn
        .prepare(
            "SELECT f.path, r.start_byte, r.end_byte, r.origin, r.kind,
                    r.resolution_status, t.confidence, t.rank, t.symbol_id
             FROM ref_targets t
             JOIN refs r ON r.id=t.ref_id
             JOIN files f ON f.id=r.file_id
             WHERE t.symbol_id=?1
             ORDER BY f.path, r.start_byte, r.end_byte, r.origin, r.id",
        )
        .unwrap();
    stmt.query_map([symbol_id], |row| {
        Ok(RawRefRow {
            path: row.get(0)?,
            start: row.get(1)?,
            end: row.get(2)?,
            origin: row.get(3)?,
            kind: row.get(4)?,
            status: row.get(5)?,
            confidence: row.get(6)?,
            rank: row.get(7)?,
            target_id: row.get(8)?,
        })
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn coverage_map(index: &Path, generation: &str) -> HashMap<String, HashSet<String>> {
    let conn = open_generation_db(index, generation);
    let mut stmt = conn
        .prepare(
            "SELECT f.path, dc.origin
             FROM document_coverage dc
             JOIN files f ON f.id=dc.file_id",
        )
        .unwrap();
    let mut map: HashMap<String, HashSet<String>> = HashMap::new();
    for row in stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .unwrap()
    {
        let (path, origin) = row.unwrap();
        map.entry(path).or_default().insert(origin);
    }
    map
}

fn utf16_position(raw: &[u8], byte: usize) -> (u64, u64) {
    let prefix = &raw[..byte];
    let line = prefix.iter().filter(|value| **value == b'\n').count() as u64;
    let line_start = prefix
        .iter()
        .rposition(|value| *value == b'\n')
        .map(|index| index + 1)
        .unwrap_or(0);
    let text = std::str::from_utf8(&raw[line_start..byte]).unwrap();
    let character =
        (text.chars().count() + text.chars().filter(|c| c.len_utf16() == 2).count()) as u64;
    (line, character)
}

fn oracle_expected_refs(
    fx: &Fixture,
    gen: &GenInfo,
    symbol_id: i64,
    origin_filter: Option<&str>,
    exact_path: Option<&str>,
    blob_cache: &mut HashMap<String, Vec<u8>>,
) -> Vec<Value> {
    let coverage = coverage_map(&fx.index, &gen.generation);
    let covered_any: HashSet<&str> = coverage.keys().map(String::as_str).collect();
    let mut rows: Vec<RawRefRow> = raw_refs_for_symbol(&fx.index, &gen.generation, symbol_id)
        .into_iter()
        .filter(|row| {
            let visible = match origin_filter {
                None => row.origin != "l1" || !covered_any.contains(row.path.as_str()),
                Some(origin) => {
                    row.origin == origin
                        || (row.origin == "l1"
                            && !coverage
                                .get(&row.path)
                                .is_some_and(|origins| origins.contains(origin)))
                }
            };
            visible && exact_path.map(|wanted| row.path == wanted).unwrap_or(true)
        })
        .collect();
    rows.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then(left.start.cmp(&right.start))
            .then(left.end.cmp(&right.end))
            .then(left.origin.cmp(&right.origin))
            .then(left.rank.cmp(&right.rank))
            .then(left.target_id.cmp(&right.target_id))
    });
    let mut grouped: BTreeMap<(String, u32, u32), Vec<RawRefRow>> = BTreeMap::new();
    for row in rows {
        grouped
            .entry((row.path.clone(), row.start, row.end))
            .or_default()
            .push(row);
    }
    let mut expected = Vec::new();
    for ((path, start_byte, end_byte), mut group) in grouped {
        group.sort_by(|left, right| {
            left.origin
                .cmp(&right.origin)
                .then(left.rank.cmp(&right.rank))
                .then(left.target_id.cmp(&right.target_id))
        });
        let cache_key = format!("{}:{path}", gen.commit);
        let raw = blob_cache
            .entry(cache_key)
            .or_insert_with(|| git_blob(&fx.repo, &gen.commit, &path));
        assert_eq!(
            &raw[start_byte as usize..end_byte as usize],
            TOKEN.as_bytes(),
            "{path}@{start_byte}: raw Git blob token mismatch"
        );
        let (start_line, start_character) = utf16_position(raw, start_byte as usize);
        let (end_line, end_character) = utf16_position(raw, end_byte as usize);
        let origins: Vec<String> = group
            .iter()
            .map(|row| row.origin.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let evidence: Vec<Value> = group
            .iter()
            .map(|row| {
                json!({
                    "origin": row.origin,
                    "target_symbol_id": row.target_id,
                    "raw_target_symbol_id": row.target_id,
                    "rank": row.rank,
                    "confidence": if row.confidence == "exact" { "heuristic" } else { row.confidence.as_str() },
                    "confidence_scope": if row.confidence == "exact" { "import" } else { "current" },
                    "status": row.status,
                    "relation": "primary",
                    "via_alias": false,
                })
            })
            .collect();
        let confidence = if group[0].confidence == "exact" {
            "heuristic"
        } else {
            group[0].confidence.as_str()
        };
        let confidence_scope = if group[0].confidence == "exact" {
            "import"
        } else {
            "current"
        };
        expected.push(json!({
            "path": path,
            "kind": group[0].kind,
            "status": "resolved",
            "relation": "primary",
            "target_symbol_id": symbol_id,
            "target_rank": 0,
            "origins": origins,
            "primary_conflict": false,
            "primary_is_final": true,
            "evidence": evidence,
            "evidence_partial": false,
            "partial_reason": Value::Null,
            "untargeted_origins": [],
            "candidates_truncated": false,
            "confidence": confidence,
            "confidence_scope": confidence_scope,
            "start_byte": start_byte,
            "end_byte": end_byte,
            "start_line": start_line,
            "start_character": start_character,
            "end_line": end_line,
            "end_character": end_character,
        }));
    }
    expected
}

fn assert_references_match_oracle(actual: &[Value], expected: &[Value], label: &str) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "{label}: count mismatch\nactual={actual:#?}\nexpected={expected:#?}"
    );
    for (index, (actual, expected)) in actual.iter().zip(expected.iter()).enumerate() {
        let actual_keys: BTreeSet<&str> = actual
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let expected_keys: BTreeSet<&str> = expected
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            actual_keys, expected_keys,
            "{label}[{index}]: key set mismatch: {actual}"
        );
        for key in expected_keys {
            assert_eq!(
                actual[key], expected[key],
                "{label}[{index}].{key}: mismatch\nactual={actual:#?}\nexpected={expected:#?}"
            );
        }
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

fn legacy_url(
    symbol_id: i64,
    snapshot: Option<&str>,
    origin: Option<&str>,
    limit: Option<usize>,
    offset: Option<usize>,
    cursor: Option<&str>,
) -> String {
    let mut url = format!("/api/v1/refs?symbol_id={symbol_id}");
    if let Some(snapshot) = snapshot {
        url.push_str(&format!("&snapshot_id={}", query_encode(snapshot)));
    }
    if let Some(origin) = origin {
        url.push_str(&format!("&origin={}", query_encode(origin)));
    }
    if let Some(limit) = limit {
        url.push_str(&format!("&limit={limit}"));
    }
    if let Some(offset) = offset {
        url.push_str(&format!("&offset={offset}"));
    }
    if let Some(cursor) = cursor {
        url.push_str(&format!("&cursor={}", query_encode(cursor)));
    }
    url
}

fn exact_url(
    symbol_id: i64,
    snapshot: &str,
    exact_path: &str,
    origin: Option<&str>,
    limit: Option<usize>,
    cursor: Option<&str>,
) -> String {
    let mut url = format!(
        "/api/v1/refs?snapshot_id={}&symbol_id={symbol_id}&exact_path={}",
        query_encode(snapshot),
        query_encode(exact_path)
    );
    if let Some(origin) = origin {
        url.push_str(&format!("&origin={}", query_encode(origin)));
    }
    if let Some(limit) = limit {
        url.push_str(&format!("&limit={limit}"));
    }
    if let Some(cursor) = cursor {
        url.push_str(&format!("&cursor={}", query_encode(cursor)));
    }
    url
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

async fn start_retained_refs_http(
    service: Arc<RetainedService>,
) -> (u16, tokio::task::JoinHandle<()>) {
    start_router(retained_file_xref_history_refs_router(service)).await
}

async fn start_default_http(index: &Path, generation: &str) -> (u16, tokio::task::JoinHandle<()>) {
    let pool = SearcherPool::open_generation(index, generation, 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    start_router(app).await
}

async fn start_default_generation_http(
    fx: &Fixture,
    generation: &str,
) -> (u16, tokio::task::JoinHandle<()>) {
    start_default_http(&fx.index, generation).await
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

/// Deterministically pause a marked refs response before its first body frame
/// is delivered to the transport. The response ownership guard lives inside
/// the original body stream, so it stays held while gated and drops on normal
/// drain, cancellation or RST.
async fn gate_refs_body_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == "/api/v1/refs"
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
        "{target}: status mismatch retained={} default={} retained_body={} default_body={}",
        status,
        default_status,
        String::from_utf8_lossy(&body),
        String::from_utf8_lossy(&default_body)
    );
    assert_eq!(
        header_value(&headers, "content-type"),
        header_value(&default_headers, "content-type"),
        "{target}: content-type mismatch"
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

async fn traverse_legacy_legacy(
    port: u16,
    default_port: u16,
    snapshot: Option<&str>,
    symbol_id: i64,
    origin: Option<&str>,
    limit: usize,
) -> (Vec<Value>, usize) {
    let mut cursor: Option<String> = None;
    let mut all = Vec::new();
    let mut pages = 0usize;
    loop {
        let target = legacy_url(
            symbol_id,
            snapshot,
            origin,
            Some(limit),
            None,
            cursor.as_deref(),
        );
        let (status, value, _) = parity_get(port, default_port, &target).await;
        assert_eq!(status, 200, "{target}: {value}");
        if let Some(snapshot) = snapshot {
            assert_eq!(value["snapshot_id"], snapshot, "{target}: {value}");
        }
        pages += 1;
        assert!(pages < 50, "pagination must terminate: {target}");
        let references = value["references"].as_array().unwrap();
        assert!(references.len() <= limit, "{target}: {value}");
        all.extend(references.iter().cloned());
        if value["complete"] == true {
            assert!(value["next_cursor"].is_null(), "{target}: {value}");
            break;
        }
        assert_eq!(value["complete"], false, "{target}: {value}");
        let next = value["next_cursor"]
            .as_str()
            .unwrap_or_else(|| panic!("missing next_cursor: {value}"))
            .to_string();
        if cursor.is_none() {
            assert!(
                value["next_offset"].as_u64().is_some(),
                "first legacy page should expose next_offset: {value}"
            );
        } else {
            assert!(value["next_offset"].is_null(), "{target}: {value}");
        }
        cursor = Some(next);
    }
    (all, pages)
}

async fn traverse_exact_path(
    port: u16,
    default_port: u16,
    snapshot: &str,
    symbol_id: i64,
    exact_path: &str,
    origin: Option<&str>,
    limit: usize,
) -> (Vec<Value>, usize) {
    let mut cursor: Option<String> = None;
    let mut all = Vec::new();
    let mut pages = 0usize;
    loop {
        let target = exact_url(
            symbol_id,
            snapshot,
            exact_path,
            origin,
            Some(limit),
            cursor.as_deref(),
        );
        let (status, value, _) = parity_get(port, default_port, &target).await;
        assert_eq!(status, 200, "{target}: {value}");
        pages += 1;
        assert!(pages < 50, "exact pagination must terminate: {target}");
        assert_eq!(value["snapshot_id"], snapshot, "{target}: {value}");
        assert_eq!(value["requested_symbol_id"], symbol_id, "{target}: {value}");
        assert_eq!(value["exact_path"], exact_path, "{target}: {value}");
        assert_eq!(
            value["origin"],
            origin.map(Value::from).unwrap_or(Value::Null),
            "{target}: {value}"
        );
        assert_eq!(value["limit"], limit, "{target}: {value}");
        assert!(
            value.get("next_offset").is_none(),
            "exact path must not emit next_offset: {value}"
        );
        let references = value["references"].as_array().unwrap();
        assert!(references.len() <= limit, "{target}: {value}");
        all.extend(references.iter().cloned());
        if value["terminal"] == true {
            assert_eq!(value["complete"], true, "{target}: {value}");
            assert!(value["next_cursor"].is_null(), "{target}: {value}");
            break;
        }
        assert_eq!(value["terminal"], false, "{target}: {value}");
        assert_eq!(value["complete"], false, "{target}: {value}");
        cursor = Some(
            value["next_cursor"]
                .as_str()
                .unwrap_or_else(|| panic!("missing next_cursor: {value}"))
                .to_string(),
        );
    }
    (all, pages)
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

async fn oneshot_response(
    app: axum::Router,
    method: &str,
    uri: &str,
) -> (StatusCode, Option<String>, Option<String>, Vec<u8>) {
    let response = app
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let allow = response
        .headers()
        .get("allow")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let body = response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    (status, allow, content_type, body)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_refs_fixed_generations_pins_stateless_cursors_and_parity() {
    let fx = Fixture::new();
    // Prove the retained refs path never consults CURRENT: replace it with a
    // tombstone for the whole request run and restore it only before the final
    // baseline fingerprint assertion.
    let current_tombstone = b"gen-current-must-never-be-read\n";
    fs::write(fx.index.join("CURRENT"), current_tombstone).unwrap();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.a.generation).unwrap());
    let (port, server) = start_retained_refs_http(Arc::clone(&service)).await;
    let (default_a_port, default_a) = start_default_generation_http(&fx, &fx.a.generation).await;
    let (default_b_port, default_b) = start_default_generation_http(&fx, &fx.b.generation).await;
    let (default_c_port, default_c) = start_default_generation_http(&fx, &fx.c.generation).await;

    let mut blob_cache: HashMap<String, Vec<u8>> = HashMap::new();
    let expected_a_main =
        oracle_expected_refs(&fx, &fx.a, fx.a.main_symbol, None, None, &mut blob_cache);
    let expected_a_other =
        oracle_expected_refs(&fx, &fx.a, fx.a.other_symbol, None, None, &mut blob_cache);
    let expected_a_main_origin_a = oracle_expected_refs(
        &fx,
        &fx.a,
        fx.a.main_symbol,
        Some(ORIGIN_A),
        None,
        &mut blob_cache,
    );
    let expected_a_main_origin_b = oracle_expected_refs(
        &fx,
        &fx.a,
        fx.a.main_symbol,
        Some(ORIGIN_B),
        None,
        &mut blob_cache,
    );
    assert_eq!(expected_a_main.len(), 9, "fixture MAIN occurrences");
    assert_eq!(expected_a_other.len(), 2, "fixture OTHER occurrences");
    assert_eq!(expected_a_main_origin_a.len(), 7);
    assert_eq!(expected_a_main_origin_b.len(), 6);
    assert!(
        expected_a_main
            .iter()
            .any(|reference| { reference["start_byte"] != reference["start_character"] }),
        "fixture must include non-ASCII UTF-16 character offsets"
    );
    assert!(
        expected_a_main
            .iter()
            .any(|reference| { reference["origins"] == json!([ORIGIN_A, ORIGIN_B]) }),
        "fixture must include overlapping refs from both SCIP origins"
    );

    // C is built but not resident: pinning it fails typed before admission and
    // never cold-loads, reads CURRENT or falls back to default A.
    let load_before = service.registry_status().load_attempts_total;
    let admission_before = service.admission_stats();
    let c_uri = legacy_url(
        fx.c.main_symbol,
        Some(&fx.c.generation),
        None,
        Some(2),
        None,
        None,
    );
    let (status, _, c_error, _) = http_json(port, "GET", &c_uri).await;
    assert_error_envelope(status, &c_error, 409, "snapshot_mismatch");
    let (status, _, c_error, _) = http_json(
        port,
        "GET",
        &exact_url(
            fx.c.main_symbol,
            &fx.c.generation,
            &fx.paths.main,
            None,
            Some(2),
            None,
        ),
    )
    .await;
    assert_error_envelope(status, &c_error, 409, "snapshot_mismatch");
    let admission_after = service.admission_stats();
    assert_eq!(
        service.registry_status().load_attempts_total,
        load_before,
        "nonresident pin must not load"
    );
    assert_eq!(
        admission_after.executions_started_total, admission_before.executions_started_total,
        "nonresident pin must fail before admission"
    );
    assert_eq!(service.registry_status().resident_pools.len(), 1);
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.a.generation.as_str())
    );

    drop(service.pin_generation(&fx.b.generation).unwrap());
    assert_eq!(service.registry_status().resident_pools.len(), 2);

    // Full legacy and exact responses match the raw SQLite/Git oracle and the
    // single-generation default HTTP route byte-for-byte.
    let (all_a, pages_a) =
        traverse_legacy_legacy(port, default_a_port, None, fx.a.main_symbol, None, 2).await;
    assert!(
        pages_a >= 5,
        "expected multi-page A traversal, got {pages_a}"
    );
    assert_references_match_oracle(&all_a, &expected_a_main, "A legacy unpinned full");

    let (complete_status, complete_a, _) = parity_get(
        port,
        default_a_port,
        &legacy_url(fx.a.main_symbol, None, None, Some(1000), None, None),
    )
    .await;
    assert_eq!(complete_status, 200, "{complete_a}");
    assert_eq!(complete_a["complete"], true);
    assert_eq!(
        complete_a["references"].as_array().unwrap(),
        &expected_a_main
    );

    let (origin_a, _) = traverse_legacy_legacy(
        port,
        default_a_port,
        Some(&fx.a.generation),
        fx.a.main_symbol,
        Some(ORIGIN_A),
        2,
    )
    .await;
    assert_references_match_oracle(&origin_a, &expected_a_main_origin_a, "A legacy origin A");
    let (origin_b, _) = traverse_legacy_legacy(
        port,
        default_a_port,
        Some(&fx.a.generation),
        fx.a.main_symbol,
        Some(ORIGIN_B),
        2,
    )
    .await;
    assert_references_match_oracle(&origin_b, &expected_a_main_origin_b, "A legacy origin B");

    let (other_a, _) = traverse_legacy_legacy(
        port,
        default_a_port,
        Some(&fx.a.generation),
        fx.a.other_symbol,
        None,
        1,
    )
    .await;
    assert_references_match_oracle(&other_a, &expected_a_other, "A same-name OTHER symbol");
    assert!(other_a.iter().all(|reference| {
        reference["target_symbol_id"] == fx.a.other_symbol
            && reference["evidence"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| e["target_symbol_id"] == fx.a.other_symbol)
    }));
    assert!(
        all_a.iter().all(|reference| {
            reference["target_symbol_id"] == fx.a.main_symbol
                && reference["evidence"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|e| e["target_symbol_id"] == fx.a.main_symbol)
        }),
        "same display name must not mix distinct symbol identities"
    );

    // Exact-path v2 over every concrete path (space, CJK/+/%, NFC and NFD)
    // plus an explicit origin, all byte-identical to the single-gen route.
    for path in [
        &fx.paths.main,
        &fx.paths.cjk,
        &fx.paths.cafe_nfc,
        &fx.paths.cafe_nfd,
        &fx.paths.other,
    ] {
        let expected_path: Vec<Value> = expected_a_main
            .iter()
            .filter(|reference| reference["path"] == path.as_str())
            .cloned()
            .collect();
        assert!(
            !expected_path.is_empty(),
            "fixture path {path} must have refs"
        );
        let (exact_refs, pages) = traverse_exact_path(
            port,
            default_a_port,
            &fx.a.generation,
            fx.a.main_symbol,
            path,
            None,
            1,
        )
        .await;
        assert!(pages >= 1);
        assert_references_match_oracle(
            &exact_refs,
            &expected_path,
            &format!("A exact full path {path}"),
        );
        let mut alias = flip_cafe_normalization(path);
        if alias == *path {
            alias = format!("{path}.missing");
        }
        let (status, empty_page, _) = parity_get(
            port,
            default_a_port,
            &exact_url(
                fx.a.main_symbol,
                &fx.a.generation,
                &alias,
                None,
                Some(10),
                None,
            ),
        )
        .await;
        assert_eq!(status, 200, "{alias}: {empty_page}");
        assert_eq!(empty_page["references"], json!([]));
        assert_eq!(empty_page["terminal"], true);
        assert_eq!(empty_page["complete"], true);
        assert!(empty_page["next_cursor"].is_null());
    }
    let expected_main_origin_a_path: Vec<Value> = expected_a_main_origin_a
        .iter()
        .filter(|reference| reference["path"] == fx.paths.main.as_str())
        .cloned()
        .collect();
    let (exact_origin_a, _) = traverse_exact_path(
        port,
        default_a_port,
        &fx.a.generation,
        fx.a.main_symbol,
        &fx.paths.main,
        Some(ORIGIN_A),
        1,
    )
    .await;
    assert_references_match_oracle(
        &exact_origin_a,
        &expected_main_origin_a_path,
        "A exact origin A main",
    );

    // Capture stateless v1 and v2 cursors and verify replay returns identical
    // pages without creating any implicit history session/lease.
    let (status, first_page, first_bytes) = parity_get(
        port,
        default_a_port,
        &legacy_url(fx.a.main_symbol, None, None, Some(2), None, None),
    )
    .await;
    assert_eq!(status, 200, "{first_page}");
    let v1_cursor = first_page["next_cursor"].as_str().unwrap().to_string();
    let v1_page2 = legacy_url(
        fx.a.main_symbol,
        Some(&fx.a.generation),
        None,
        Some(2),
        None,
        Some(&v1_cursor),
    );
    let (status, continuation1, continuation_bytes1) =
        parity_get(port, default_a_port, &v1_page2).await;
    assert_eq!(status, 200, "{continuation1}");
    let (status, continuation2, continuation_bytes2) =
        parity_get(port, default_a_port, &v1_page2).await;
    assert_eq!(status, 200, "{continuation2}");
    assert_eq!(continuation1, continuation2);
    assert_eq!(continuation_bytes1, continuation_bytes2);
    assert_ne!(first_bytes, continuation_bytes1);
    assert_eq!(
        service.history_stats().active_sessions,
        0,
        "refs cursor must not create history sessions"
    );
    assert_eq!(service.history_stats().pending_initial, 0);

    let (status, exact_first, _) = parity_get(
        port,
        default_a_port,
        &exact_url(
            fx.a.main_symbol,
            &fx.a.generation,
            &fx.paths.main,
            None,
            Some(1),
            None,
        ),
    )
    .await;
    assert_eq!(status, 200, "{exact_first}");
    let v2_cursor = exact_first["next_cursor"].as_str().unwrap().to_string();
    let exact_page2 = exact_url(
        fx.a.main_symbol,
        &fx.a.generation,
        &fx.paths.main,
        None,
        Some(1),
        Some(&v2_cursor),
    );
    let (status, exact_cont1, exact_bytes1) = parity_get(port, default_a_port, &exact_page2).await;
    assert_eq!(status, 200, "{exact_cont1}");
    let (status, exact_cont2, exact_bytes2) = parity_get(port, default_a_port, &exact_page2).await;
    assert_eq!(status, 200, "{exact_cont2}");
    assert_eq!(exact_cont1, exact_cont2);
    assert_eq!(exact_bytes1, exact_bytes2);

    // Query/cursor validation parity with the default single-generation route.
    let malformed_queries = vec![
        "/api/v1/refs?symbol_id=abc".to_string(),
        legacy_url(fx.a.main_symbol, None, None, None, None, Some("refs1:zz")),
        legacy_url(
            fx.a.main_symbol,
            None,
            None,
            Some(2),
            Some(10),
            Some(&v1_cursor),
        ),
        legacy_url(fx.a.main_symbol, None, None, None, Some(10_001), None),
        legacy_url(999_999, None, None, None, None, None),
        legacy_url(
            fx.a.other_symbol,
            Some(&fx.a.generation),
            None,
            Some(2),
            None,
            Some(&v1_cursor),
        ),
        legacy_url(
            fx.a.main_symbol,
            Some(&fx.a.generation),
            Some(ORIGIN_A),
            Some(2),
            None,
            Some(&v1_cursor),
        ),
        exact_url(
            fx.a.main_symbol,
            &fx.a.generation,
            &fx.paths.main,
            None,
            Some(1),
            Some(&v1_cursor),
        ),
        legacy_url(
            fx.a.main_symbol,
            Some(&fx.a.generation),
            None,
            Some(1),
            None,
            Some(&v2_cursor),
        ),
        exact_url(
            fx.a.main_symbol,
            &fx.a.generation,
            &fx.paths.other,
            None,
            Some(1),
            Some(&v2_cursor),
        ),
        exact_url(
            fx.a.main_symbol,
            &fx.a.generation,
            &fx.paths.main,
            Some(ORIGIN_A),
            Some(1),
            Some(&v2_cursor),
        ),
        exact_url(
            fx.a.other_symbol,
            &fx.a.generation,
            &fx.paths.main,
            None,
            Some(1),
            Some(&v2_cursor),
        ),
        format!(
            "/api/v1/refs?symbol_id={}&snapshot_id={}&exact_path={}&offset=1",
            fx.a.main_symbol,
            fx.a.generation,
            query_encode(&fx.paths.main)
        ),
        format!(
            "/api/v1/refs?symbol_id={}&snapshot_id={}&exact_path={}&extra=1",
            fx.a.main_symbol,
            fx.a.generation,
            query_encode(&fx.paths.main)
        ),
        format!(
            "/api/v1/refs?symbol_id={}&snapshot_id={}&exact_path={}&limit=0",
            fx.a.main_symbol,
            fx.a.generation,
            query_encode(&fx.paths.main)
        ),
        format!(
            "/api/v1/refs?symbol_id={}&snapshot_id={}&exact_path={}&limit=1001",
            fx.a.main_symbol,
            fx.a.generation,
            query_encode(&fx.paths.main)
        ),
        format!(
            "/api/v1/refs?symbol_id={}&snapshot_id={}&exact_path={}&limit=abc",
            fx.a.main_symbol,
            fx.a.generation,
            query_encode(&fx.paths.main)
        ),
        format!(
            "/api/v1/refs?symbol_id={}&snapshot_id={}&exact_path={}&exact_path={}",
            fx.a.main_symbol,
            fx.a.generation,
            query_encode(&fx.paths.main),
            query_encode(&fx.paths.main)
        ),
        format!(
            "/api/v1/refs?symbol_id={}&snapshot_id={}&snapshot_id={}&exact_path={}",
            fx.a.main_symbol,
            fx.a.generation,
            fx.a.generation,
            query_encode(&fx.paths.main)
        ),
        format!(
            "/api/v1/refs?symbol_id={}&snapshot_id={}&exact_path=/abs/path.txt",
            fx.a.main_symbol, fx.a.generation
        ),
        format!(
            "/api/v1/refs?symbol_id={}&snapshot_id={}&exact_path=../escape.txt",
            fx.a.main_symbol, fx.a.generation
        ),
        format!(
            "/api/v1/refs?symbol_id={}&snapshot_id={}&exact_path=a//b.txt",
            fx.a.main_symbol, fx.a.generation
        ),
        format!(
            "/api/v1/refs?symbol_id={}&snapshot_id={}&exact_path=a%5Cb.txt",
            fx.a.main_symbol, fx.a.generation
        ),
        format!(
            "/api/v1/refs?symbol_id={}&snapshot_id={}&exact_path=src%2Fa.txt%00",
            fx.a.main_symbol, fx.a.generation
        ),
        format!(
            "/api/v1/refs?symbol_id={}&snapshot_id={}&exact_path=src/a%ZZ.txt",
            fx.a.main_symbol, fx.a.generation
        ),
        format!(
            "/api/v1/refs?symbol_id={}&snapshot_id={}&exact_path=src/a%FF.txt",
            fx.a.main_symbol, fx.a.generation
        ),
    ];
    for target in malformed_queries {
        let (status, value, _) = parity_get(port, default_a_port, &target).await;
        assert!(
            status >= 400,
            "{target}: expected error parity, got {status}: {value}"
        );
    }

    // Legacy permissive params/limit clamp and cursor+offset strictness remain
    // exactly as the default route.
    for (target, expected_len) in [
        (
            format!(
                "/api/v1/refs?symbol_id={}&limit=0&future=1",
                fx.a.main_symbol
            ),
            1usize,
        ),
        (
            format!("/api/v1/refs?symbol_id={}&limit=5000", fx.a.main_symbol),
            expected_a_main.len(),
        ),
    ] {
        let (status, value, _) = parity_get(port, default_a_port, &target).await;
        assert_eq!(status, 200, "{target}: {value}");
        assert_eq!(value["references"].as_array().unwrap().len(), expected_len);
    }
    let (status, offset_page, _) = parity_get(
        port,
        default_a_port,
        &legacy_url(fx.a.main_symbol, None, None, Some(2), Some(2), None),
    )
    .await;
    assert_eq!(status, 200, "{offset_page}");
    assert_eq!(
        offset_page["references"].as_array().unwrap(),
        &expected_a_main[2..4]
    );
    assert_eq!(offset_page["next_offset"], 4);
    let (status, unknown_origin, _) = parity_get(
        port,
        default_a_port,
        &legacy_url(
            fx.a.main_symbol,
            None,
            Some("unknown-origin"),
            Some(2),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, 200, "{unknown_origin}");
    assert_eq!(unknown_origin["references"], json!([]));
    assert_eq!(unknown_origin["complete"], true);

    // Exact mode requires explicit non-empty pin; whitespace-only is the same
    // 400 as default, padded/wrong/empty legacy/current/traversal pins reject
    // typed without fallback, load or admission side effects.
    let missing_pin = format!(
        "/api/v1/refs?symbol_id={}&limit=10&exact_path={}",
        fx.a.main_symbol,
        query_encode(&fx.paths.main)
    );
    let (status, error, _) = parity_get(port, default_a_port, &missing_pin).await;
    assert_eq!(status, 400, "{error}");
    let blank_pin = format!(
        "/api/v1/refs?symbol_id={}&snapshot_id={}&limit=10&exact_path={}",
        fx.a.main_symbol,
        query_encode("   \t"),
        query_encode(&fx.paths.main)
    );
    let (status, error, _) = parity_get(port, default_a_port, &blank_pin).await;
    assert_eq!(status, 400, "{error}");
    let load_before_invalid = service.registry_status().load_attempts_total;
    let admission_before_invalid = service.admission_stats();
    for raw_pin in [
        String::new(),
        "   ".to_string(),
        "CURRENT".to_string(),
        format!("../{}", fx.a.generation),
        "missing-generation".to_string(),
        fx.c.generation.clone(),
        format!(" {} ", fx.a.generation),
    ] {
        let uri = legacy_url(fx.a.main_symbol, Some(&raw_pin), None, Some(2), None, None);
        let (status, _, error, _) = http_json(port, "GET", &uri).await;
        assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    }
    for raw_pin in [
        "CURRENT".to_string(),
        format!("../{}", fx.a.generation),
        "missing-generation".to_string(),
        fx.c.generation.clone(),
        format!(" {} ", fx.a.generation),
    ] {
        let uri = exact_url(
            fx.a.main_symbol,
            &raw_pin,
            &fx.paths.main,
            None,
            Some(2),
            None,
        );
        let (status, _, error, _) = http_json(port, "GET", &uri).await;
        assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    }
    let admission_after_invalid = service.admission_stats();
    assert_eq!(
        admission_after_invalid.executions_started_total,
        admission_before_invalid.executions_started_total,
        "invalid pin must fail before admission"
    );
    assert_eq!(
        service.registry_status().load_attempts_total,
        load_before_invalid
    );
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.a.generation.as_str())
    );

    // Switch default A->B and rollback B->A: unpinned requests select B then A,
    // old A cursor now only continues with explicit A; B/C never consume it.
    let switch_report = service
        .switch_default(&fx.a.generation, &fx.b.generation)
        .unwrap();
    assert_eq!(switch_report.previous_generation, fx.a.generation);
    assert_eq!(switch_report.new_generation, fx.b.generation);
    let expected_b_main =
        oracle_expected_refs(&fx, &fx.b, fx.b.main_symbol, None, None, &mut blob_cache);
    assert_ne!(expected_a_main, expected_b_main, "generations must differ");
    let (all_b, pages_b) =
        traverse_legacy_legacy(port, default_b_port, None, fx.b.main_symbol, None, 2).await;
    assert!(pages_b >= 2);
    assert_references_match_oracle(&all_b, &expected_b_main, "B legacy unpinned full");
    let (status, value, _) = parity_get(
        port,
        default_b_port,
        &legacy_url(
            fx.b.main_symbol,
            None,
            None,
            Some(2),
            None,
            Some(&v1_cursor),
        ),
    )
    .await;
    assert_error_envelope(status, &value, 409, "snapshot_mismatch");
    let (status, value, _) = parity_get(
        port,
        default_b_port,
        &legacy_url(
            fx.b.main_symbol,
            Some(&fx.b.generation),
            None,
            Some(2),
            None,
            Some(&v1_cursor),
        ),
    )
    .await;
    assert_error_envelope(status, &value, 409, "snapshot_mismatch");

    // Explicit A continues the A cursor traversal across default switch and
    // matches A's single-gen response on every page.
    let (all_a_pinned, pages_a_pinned) = traverse_legacy_legacy(
        port,
        default_a_port,
        Some(&fx.a.generation),
        fx.a.main_symbol,
        None,
        2,
    )
    .await;
    assert!(pages_a_pinned >= 5);
    assert_references_match_oracle(
        &all_a_pinned,
        &expected_a_main,
        "A legacy pinned full after switch",
    );
    let mut combined_a_cursor = first_page["references"].as_array().unwrap().clone();
    let mut cursor_after_switch = Some(v1_cursor.clone());
    while let Some(cursor) = cursor_after_switch.take() {
        let (status, page, _) = parity_get(
            port,
            default_a_port,
            &legacy_url(
                fx.a.main_symbol,
                Some(&fx.a.generation),
                None,
                Some(2),
                None,
                Some(&cursor),
            ),
        )
        .await;
        assert_eq!(status, 200, "{page}");
        assert_eq!(page["snapshot_id"], fx.a.generation);
        combined_a_cursor.extend(page["references"].as_array().unwrap().iter().cloned());
        if page["complete"] == true {
            assert!(page["next_cursor"].is_null(), "{page}");
            break;
        }
        cursor_after_switch = Some(page["next_cursor"].as_str().unwrap().to_string());
    }
    assert_references_match_oracle(
        &combined_a_cursor,
        &expected_a_main,
        "A legacy cursor continuation after default switch B",
    );

    // Exact v2 cursor ownership after default switch: no pin is 400, pin B is
    // 409 snapshot conflict, pin A continues A's exact page; default single-gen
    // parity covers the same error bytes for matching generation pins.
    let exact_a_cursor_uri = exact_url(
        fx.a.main_symbol,
        &fx.a.generation,
        &fx.paths.main,
        None,
        Some(1),
        Some(&v2_cursor),
    );
    let no_pin_exact_cursor = format!(
        "/api/v1/refs?symbol_id={}&limit=1&exact_path={}&cursor={}",
        fx.a.main_symbol,
        query_encode(&fx.paths.main),
        query_encode(&v2_cursor)
    );
    let (status, value, _) = parity_get(port, default_b_port, &no_pin_exact_cursor).await;
    assert_error_envelope(status, &value, 400, "bad_request");
    let (status, value, _) = parity_get(
        port,
        default_b_port,
        &exact_url(
            fx.a.main_symbol,
            &fx.b.generation,
            &fx.paths.main,
            None,
            Some(1),
            Some(&v2_cursor),
        ),
    )
    .await;
    assert_error_envelope(status, &value, 409, "snapshot_mismatch");
    let expected_a_main_path: Vec<Value> = expected_a_main
        .iter()
        .filter(|reference| reference["path"] == fx.paths.main.as_str())
        .cloned()
        .collect();
    let (status, exact_page_after_switch, _) =
        parity_get(port, default_a_port, &exact_a_cursor_uri).await;
    assert_eq!(status, 200, "{exact_page_after_switch}");
    assert_eq!(exact_page_after_switch["snapshot_id"], fx.a.generation);
    let mut combined_exact_cursor = exact_first["references"].as_array().unwrap().clone();
    combined_exact_cursor.extend(
        exact_page_after_switch["references"]
            .as_array()
            .unwrap()
            .iter()
            .cloned(),
    );
    let mut exact_cursor_after_switch = if exact_page_after_switch["terminal"] == true {
        None
    } else {
        Some(
            exact_page_after_switch["next_cursor"]
                .as_str()
                .unwrap()
                .to_string(),
        )
    };
    while let Some(cursor) = exact_cursor_after_switch.take() {
        let (status, page, _) = parity_get(
            port,
            default_a_port,
            &exact_url(
                fx.a.main_symbol,
                &fx.a.generation,
                &fx.paths.main,
                None,
                Some(1),
                Some(&cursor),
            ),
        )
        .await;
        assert_eq!(status, 200, "{page}");
        assert_eq!(page["snapshot_id"], fx.a.generation);
        combined_exact_cursor.extend(page["references"].as_array().unwrap().iter().cloned());
        if page["terminal"] == true {
            assert!(page["next_cursor"].is_null(), "{page}");
            break;
        }
        exact_cursor_after_switch = Some(page["next_cursor"].as_str().unwrap().to_string());
    }
    assert_references_match_oracle(
        &combined_exact_cursor,
        &expected_a_main_path,
        "A exact v2 cursor continuation after default switch B",
    );

    // Produce B cursors while default is B.
    let (status, b_first, _) = parity_get(
        port,
        default_b_port,
        &legacy_url(fx.b.main_symbol, None, None, Some(2), None, None),
    )
    .await;
    assert_eq!(status, 200, "{b_first}");
    let b_v1_cursor = b_first["next_cursor"].as_str().unwrap().to_string();
    let (status, b_exact_first, _) = parity_get(
        port,
        default_b_port,
        &exact_url(
            fx.b.main_symbol,
            &fx.b.generation,
            &fx.paths.main,
            None,
            Some(1),
            None,
        ),
    )
    .await;
    assert_eq!(status, 200, "{b_exact_first}");
    let b_v2_cursor = b_exact_first["next_cursor"].as_str().unwrap().to_string();

    // Rollback default B->A: unpinned new query selects A; B cursor must be
    // rejected unpinned and by explicit A; explicit B still continues B.
    service
        .switch_default(&fx.b.generation, &fx.a.generation)
        .unwrap();
    let (status, rolled_back, _) = parity_get(
        port,
        default_a_port,
        &legacy_url(fx.a.main_symbol, None, None, Some(3), None, None),
    )
    .await;
    assert_eq!(status, 200, "{rolled_back}");
    assert_eq!(rolled_back["snapshot_id"], fx.a.generation);
    let (status, value, _) = parity_get(
        port,
        default_a_port,
        &legacy_url(
            fx.a.main_symbol,
            None,
            None,
            Some(2),
            None,
            Some(&b_v1_cursor),
        ),
    )
    .await;
    assert_error_envelope(status, &value, 409, "snapshot_mismatch");
    let (status, value, _) = parity_get(
        port,
        default_a_port,
        &legacy_url(
            fx.b.main_symbol,
            Some(&fx.a.generation),
            None,
            Some(2),
            None,
            Some(&b_v1_cursor),
        ),
    )
    .await;
    assert_error_envelope(status, &value, 409, "snapshot_mismatch");
    let (status, value, _) = parity_get(
        port,
        default_b_port,
        &legacy_url(
            fx.b.main_symbol,
            Some(&fx.b.generation),
            None,
            Some(2),
            None,
            Some(&b_v1_cursor),
        ),
    )
    .await;
    assert_eq!(status, 200, "{value}");
    assert_eq!(value["snapshot_id"], fx.b.generation);
    let (status, value, _) = parity_get(
        port,
        default_b_port,
        &exact_url(
            fx.b.main_symbol,
            &fx.b.generation,
            &fx.paths.main,
            None,
            Some(1),
            Some(&b_v2_cursor),
        ),
    )
    .await;
    assert_eq!(status, 200, "{value}");
    assert_eq!(value["snapshot_id"], fx.b.generation);

    // A+B occupy both resident slots: operator pin C fails capacity without
    // changing default/residents. Then switch default A->B so non-default A
    // can be released after drained responses; C can then be pinned and read.
    let capacity_before = service.registry_status().capacity_rejections_total;
    let resident_before = service.registry_status().resident_pools.len();
    let capacity_error = service.pin_generation(&fx.c.generation).unwrap_err();
    assert!(
        matches!(
            capacity_error,
            RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
        ),
        "{capacity_error:?}"
    );
    assert_eq!(
        service.registry_status().capacity_rejections_total,
        capacity_before + 1
    );
    assert_eq!(
        service.registry_status().resident_pools.len(),
        resident_before
    );
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.a.generation.as_str())
    );
    service
        .switch_default(&fx.a.generation, &fx.b.generation)
        .unwrap();
    wait_until(
        Duration::from_secs(5),
        || {
            let stats = service.admission_stats();
            stats.in_flight_now == 0 && stats.executing_now == 0
        },
        "admission idle before releasing A",
    )
    .await;
    wait_until(
        Duration::from_secs(5),
        || matches!(service.release_resident(&fx.a.generation), Ok(true)),
        "release A after drained refs responses",
    )
    .await;
    drop(service.pin_generation(&fx.c.generation).unwrap());
    let expected_c_main =
        oracle_expected_refs(&fx, &fx.c, fx.c.main_symbol, None, None, &mut blob_cache);
    let (all_c, pages_c) = traverse_legacy_legacy(
        port,
        default_c_port,
        Some(&fx.c.generation),
        fx.c.main_symbol,
        None,
        3,
    )
    .await;
    assert!(pages_c >= 2);
    assert_references_match_oracle(&all_c, &expected_c_main, "C legacy pinned full");
    let expected_c_main_path: Vec<Value> = expected_c_main
        .iter()
        .filter(|reference| reference["path"] == fx.paths.main.as_str())
        .cloned()
        .collect();
    let (exact_c, _) = traverse_exact_path(
        port,
        default_c_port,
        &fx.c.generation,
        fx.c.main_symbol,
        &fx.paths.main,
        None,
        1,
    )
    .await;
    assert_references_match_oracle(&exact_c, &expected_c_main_path, "C exact main full");

    let (status, value, _) = parity_get(
        port,
        default_c_port,
        &legacy_url(
            fx.c.main_symbol,
            Some(&fx.c.generation),
            None,
            Some(2),
            None,
            Some(&v1_cursor),
        ),
    )
    .await;
    assert_error_envelope(status, &value, 409, "snapshot_mismatch");
    let (status, value, _) = parity_get(
        port,
        default_c_port,
        &exact_url(
            fx.c.main_symbol,
            &fx.c.generation,
            &fx.paths.main,
            None,
            Some(1),
            Some(&v2_cursor),
        ),
    )
    .await;
    assert_error_envelope(status, &value, 409, "snapshot_mismatch");
    let (status, c_first, _) = parity_get(
        port,
        default_c_port,
        &legacy_url(
            fx.c.main_symbol,
            Some(&fx.c.generation),
            None,
            Some(2),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, 200, "{c_first}");
    let c_v1_cursor = c_first["next_cursor"].as_str().unwrap().to_string();
    let (status, value, _) = parity_get(
        port,
        default_b_port,
        &legacy_url(
            fx.b.main_symbol,
            Some(&fx.b.generation),
            None,
            Some(2),
            None,
            Some(&c_v1_cursor),
        ),
    )
    .await;
    assert_error_envelope(status, &value, 409, "snapshot_mismatch");
    let (status, _, error, _) = http_json(
        port,
        "GET",
        &legacy_url(
            fx.a.main_symbol,
            Some(&fx.a.generation),
            None,
            Some(2),
            None,
            None,
        ),
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");

    // HEAD is explicitly 405 + Allow: GET (same as default refs route), empty
    // body, no content-type, no admission, no refs work/ownership. Other
    // methods 405; un-mounted routes remain 404.
    let admission_before_head = service.admission_stats();
    for raw in [
        legacy_url(fx.a.main_symbol, None, None, Some(1), None, None),
        exact_url(
            fx.a.main_symbol,
            &fx.b.generation,
            &fx.paths.main,
            None,
            Some(1),
            None,
        ),
        "/api/v1/refs?symbol_id=abc&exact_path=../bad".to_string(),
    ] {
        let (status, headers, body) = http_raw(port, "HEAD", &raw).await;
        assert_eq!(status, 405, "{raw}");
        assert_eq!(header_value(&headers, "allow"), Some("GET"), "{raw}");
        assert_eq!(header_value(&headers, "content-type"), None, "{raw}");
        assert!(body.is_empty(), "{raw}");
    }
    for method in ["POST", "PUT", "DELETE", "PATCH"] {
        let (status, _, _) = http_raw(
            port,
            method,
            &legacy_url(fx.b.main_symbol, None, None, Some(1), None, None),
        )
        .await;
        assert_eq!(status, 405, "{method}");
    }
    assert_eq!(
        service.admission_stats().executions_started_total,
        admission_before_head.executions_started_total,
        "HEAD/non-GET must not enter refs admission"
    );

    let (status, _, body) = http_raw(port, "GET", "/api/v1/health").await;
    assert_eq!(status, 404);
    assert!(!body.starts_with(b"{"));
    let (status, _, _) = http_raw(port, "GET", "/api/v1/search?q=x").await;
    assert_eq!(status, 404);
    let (status, _, file_payload, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/file?path={}&snapshot_id={}",
            query_encode(&fx.paths.main),
            query_encode(&fx.b.generation)
        ),
    )
    .await;
    assert_eq!(status, 200, "{file_payload}");
    assert_eq!(file_payload["snapshot_id"], fx.b.generation);
    let (status, headers, body) = http_raw(
        port,
        "HEAD",
        "/api/v1/file/history/pages?snapshot_id=x&path=missing.txt",
    )
    .await;
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());

    // Existing #191/#194 constructors keep their exact path sets (refs 404).
    let old_file = retained_file_xref_router(Arc::clone(&service));
    let (status, _, _, body) = oneshot_response(
        old_file.clone(),
        "GET",
        &legacy_url(fx.a.main_symbol, None, None, Some(1), None, None),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!body.starts_with(b"{"));
    let (status, _, _, _) = oneshot_response(
        old_file,
        "HEAD",
        "/api/v1/file/history/pages?snapshot_id=x&path=missing.txt",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let old_history = retained_file_xref_history_router(Arc::clone(&service));
    let (status, _, _, body) = oneshot_response(
        old_history.clone(),
        "GET",
        &legacy_url(fx.a.main_symbol, None, None, Some(1), None, None),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!body.starts_with(b"{"));
    let (status, allow, content_type, body) = oneshot_response(
        old_history,
        "HEAD",
        "/api/v1/file/history/pages?snapshot_id=x&path=missing.txt",
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(allow.as_deref(), Some("GET"));
    assert_eq!(content_type, None);
    assert!(body.is_empty());

    wait_until(
        Duration::from_secs(5),
        || {
            let stats = service.admission_stats();
            stats.in_flight_now == 0 && stats.executing_now == 0 && stats.waiting_now == 0
        },
        "admission idle at end",
    )
    .await;
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.b.generation.as_str())
    );
    assert_eq!(
        fs::read(fx.index.join("CURRENT")).unwrap(),
        current_tombstone,
        "refs requests must neither read nor rewrite CURRENT"
    );
    fs::write(fx.index.join("CURRENT"), &fx.current_before).unwrap();
    fx.assert_index_unchanged();
    stop_router(server).await;
    stop_router(default_a).await;
    stop_router(default_b).await;
    stop_router(default_c).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_refs_queue_checkout_and_body_gate_ownership_release_over_real_tcp() {
    let fx = Fixture::new();
    let mut blob_cache: HashMap<String, Vec<u8>> = HashMap::new();
    let expected_a_all =
        oracle_expected_refs(&fx, &fx.a, fx.a.main_symbol, None, None, &mut blob_cache);
    let expected_b_all =
        oracle_expected_refs(&fx, &fx.b, fx.b.main_symbol, None, None, &mut blob_cache);
    let expected_c_all =
        oracle_expected_refs(&fx, &fx.c, fx.c.main_symbol, None, None, &mut blob_cache);
    assert!(expected_a_all.len() >= 3);
    assert!(expected_b_all.len() >= 3);
    assert!(expected_c_all.len() >= 3);

    // Round 1: single-worker deterministic queue, bounded checkout and body
    // gate ownership over real TCP + in-process unpolled Response.
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.a.generation).unwrap());
    drop(service.pin_generation(&fx.b.generation).unwrap());
    let gate = BodyGate::new();
    let app = retained_file_xref_history_refs_router(Arc::clone(&service)).layer(
        axum::middleware::from_fn_with_state(gate.clone(), gate_refs_body_first_frame),
    );
    let (port, server) = start_router(app).await;

    // Occupy the only admitted worker. A real HTTP refs request prepares the
    // in-memory default A before admission and waits; switching default to B
    // while queued must not change its already-captured A generation.
    let prepared = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_holder_tx, release_holder_rx) = std::sync::mpsc::channel::<()>();
    let holder_service = Arc::clone(&service);
    let holder = tokio::spawn(async move {
        holder_service
            .execute_prepared(prepared, move |_searcher| {
                let _ = entered_tx.send(());
                release_holder_rx.recv().expect("holder release");
                Ok(json!({"holder": true}))
            })
            .await
    });
    entered_rx.await.expect("blocking holder must enter worker");
    let queued_url = legacy_url(fx.a.main_symbol, None, None, Some(3), None, None);
    let queued_port = port;
    let queued_url_for_task = queued_url.clone();
    let queued_task =
        tokio::spawn(async move { http_json(queued_port, "GET", &queued_url_for_task).await });
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "HTTP refs request queued",
    )
    .await;
    service
        .switch_default(&fx.a.generation, &fx.b.generation)
        .unwrap();
    let release_error = service.release_resident(&fx.a.generation).unwrap_err();
    assert!(matches!(
        release_error,
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    let admission_before_saturated = service.admission_stats();
    let (sat_status, sat_headers, sat_error, _) = http_json(
        port,
        "GET",
        &legacy_url(fx.b.main_symbol, None, None, Some(1), None, None),
    )
    .await;
    assert_error_envelope(sat_status, &sat_error, 503, "busy");
    assert_eq!(header_value(&sat_headers, "retry-after"), Some("1"));
    assert!(
        sat_error["error"].as_str().unwrap().contains("saturated"),
        "{sat_error}"
    );
    assert_eq!(
        service.admission_stats().executions_started_total,
        admission_before_saturated.executions_started_total
    );
    release_holder_tx.send(()).unwrap();
    drop(holder.await.unwrap().unwrap());
    let (queued_status, _, queued_payload, _) = queued_task.await.unwrap();
    assert_eq!(queued_status, 200, "{queued_payload}");
    assert_eq!(queued_payload["snapshot_id"], fx.a.generation);
    assert_references_match_oracle(
        queued_payload["references"].as_array().unwrap(),
        &expected_a_all[..3],
        "queued HTTP refs selects prepared A",
    );
    assert_eq!(service.status().waiting_queued_requests, 0);

    let (status, _, unpinned_b, _) = http_json(
        port,
        "GET",
        &legacy_url(fx.b.main_symbol, None, None, Some(3), None, None),
    )
    .await;
    assert_eq!(status, 200, "{unpinned_b}");
    assert_eq!(unpinned_b["snapshot_id"], fx.b.generation);
    assert_references_match_oracle(
        unpinned_b["references"].as_array().unwrap(),
        &expected_b_all[..3],
        "new unpinned refs after default B",
    );
    let (status, _, explicit_a, _) = http_json(
        port,
        "GET",
        &legacy_url(
            fx.a.main_symbol,
            Some(&fx.a.generation),
            None,
            Some(3),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, 200, "{explicit_a}");
    assert_eq!(explicit_a["snapshot_id"], fx.a.generation);
    assert_references_match_oracle(
        explicit_a["references"].as_array().unwrap(),
        &expected_a_all[..3],
        "explicit A refs while default B",
    );

    // Switch back to default A for checkout/body-gate ownership checks.
    service
        .switch_default(&fx.b.generation, &fx.a.generation)
        .unwrap();

    // A single external checkout occupies A's only SQLite connection: pinned A
    // refs gets typed retryable 503 busy without preemption/fallback while B
    // stays independently readable; dropping the checkout recovers A.
    let prepared_a = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.a.generation.clone()))
        .unwrap();
    let checkout = prepared_a.acquire_checkout().unwrap();
    let admission_before_no_idle = service.admission_stats();
    let (status, headers, error, _) = http_json(
        port,
        "GET",
        &legacy_url(
            fx.a.main_symbol,
            Some(&fx.a.generation),
            None,
            Some(2),
            None,
            None,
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
    assert!(
        service.admission_stats().executions_never_started_total
            > admission_before_no_idle.executions_never_started_total
    );
    let (status, _, payload_b, _) = http_json(
        port,
        "GET",
        &legacy_url(
            fx.b.main_symbol,
            Some(&fx.b.generation),
            None,
            Some(2),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, 200, "{payload_b}");
    assert_references_match_oracle(
        payload_b["references"].as_array().unwrap(),
        &expected_b_all[..2],
        "B readable while A checkout occupied",
    );
    drop(checkout);
    drop(prepared_a);
    let (status, _, recovered_a, _) = http_json(
        port,
        "GET",
        &legacy_url(
            fx.a.main_symbol,
            Some(&fx.a.generation),
            None,
            Some(2),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, 200, "{recovered_a}");
    assert_references_match_oracle(
        recovered_a["references"].as_array().unwrap(),
        &expected_a_all[..2],
        "A recovers after checkout drop",
    );

    // Deterministic first-frame body gate: an A response is held after the
    // worker returned; B is readable, default switches to B, A cannot release,
    // C cannot load, HEAD is explicit 405 with zero admission, and a direct
    // Router unpolled Response also holds A until dropped.
    let held_url = legacy_url(
        fx.a.main_symbol,
        Some(&fx.a.generation),
        None,
        Some(2),
        None,
        None,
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
        .expect("gated refs response must produce its first real body frame");
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.executing_now, 0);
    service
        .switch_default(&fx.a.generation, &fx.b.generation)
        .unwrap();
    let (status, _, now_b, _) = http_json(
        port,
        "GET",
        &legacy_url(fx.b.main_symbol, None, None, Some(2), None, None),
    )
    .await;
    assert_eq!(status, 200, "{now_b}");
    assert_eq!(now_b["snapshot_id"], fx.b.generation);
    assert_references_match_oracle(
        now_b["references"].as_array().unwrap(),
        &expected_b_all[..2],
        "B readable while A response body held",
    );
    let release_error = service.release_resident(&fx.a.generation).unwrap_err();
    assert!(matches!(
        release_error,
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    let pin_error = service.pin_generation(&fx.c.generation).unwrap_err();
    assert!(matches!(
        pin_error,
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);

    let admission_before_head = service.admission_stats();
    let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &held_url).await;
    assert_eq!(head_status, 405);
    assert_eq!(header_value(&head_headers, "allow"), Some("GET"));
    assert_eq!(header_value(&head_headers, "content-type"), None);
    assert!(head_body.is_empty());
    assert_eq!(
        service.admission_stats().executions_started_total,
        admission_before_head.executions_started_total
    );

    let direct_app = retained_file_xref_history_refs_router(Arc::clone(&service));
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
        service.release_resident(&fx.a.generation).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(held_direct);
    assert!(matches!(
        service.release_resident(&fx.a.generation).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));

    gate.resume.notify_one();
    let mut held_raw = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(15),
        held_client.read_to_end(&mut held_raw),
    )
    .await
    .expect("draining gated response must complete")
    .unwrap();
    let (held_status, held_headers, held_body) = parse_http_response("GET", &held_raw);
    assert_eq!(held_status, 200);
    assert_eq!(
        header_value(&held_headers, "content-type"),
        Some("application/json")
    );
    let held_payload: Value = serde_json::from_slice(&held_body).unwrap();
    assert_eq!(held_payload["snapshot_id"], fx.a.generation);
    assert_references_match_oracle(
        held_payload["references"].as_array().unwrap(),
        &expected_a_all[..2],
        "drained gated A response",
    );
    wait_until(
        Duration::from_secs(10),
        || matches!(service.release_resident(&fx.a.generation), Ok(true)),
        "A release after gated body drain and dropped direct Response",
    )
    .await;
    drop(service.pin_generation(&fx.c.generation).unwrap());
    let (status, _, payload_c, _) = http_json(
        port,
        "GET",
        &legacy_url(
            fx.c.main_symbol,
            Some(&fx.c.generation),
            None,
            Some(3),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, 200, "{payload_c}");
    assert_eq!(payload_c["snapshot_id"], fx.c.generation);
    assert_references_match_oracle(
        payload_c["references"].as_array().unwrap(),
        &expected_c_all[..3],
        "C readable after A release",
    );
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    fx.assert_index_unchanged();
    stop_router(server).await;

    // Round 2: zero-linger client RST while the deterministic body gate holds
    // the first frame must drop the response ownership and let C load.
    let rst_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(rst_service.initialize_default(&fx.a.generation).unwrap());
    drop(rst_service.pin_generation(&fx.b.generation).unwrap());
    let rst_gate = BodyGate::new();
    let rst_app = retained_file_xref_history_refs_router(Arc::clone(&rst_service)).layer(
        axum::middleware::from_fn_with_state(rst_gate.clone(), gate_refs_body_first_frame),
    );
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
        .expect("round2 gated refs response must produce first body frame");
    rst_service
        .switch_default(&fx.a.generation, &fx.b.generation)
        .unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.a.generation).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.a.generation), Ok(true)),
        "A release after zero-linger client RST at refs body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.c.generation).unwrap());
    let (status, _, payload_c, _) = http_json(
        rst_port,
        "GET",
        &legacy_url(
            fx.c.main_symbol,
            Some(&fx.c.generation),
            None,
            Some(3),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, 200, "{payload_c}");
    assert_eq!(payload_c["snapshot_id"], fx.c.generation);
    assert_references_match_oracle(
        payload_c["references"].as_array().unwrap(),
        &expected_c_all[..3],
        "C readable after RST release",
    );
    assert_eq!(rst_service.history_stats().active_sessions, 0);
    assert_eq!(rst_service.history_stats().pending_initial, 0);
    fx.assert_index_unchanged();
    stop_router(rst_server).await;
}

struct DenseFixture {
    _tmp: TempDir,
    repo: PathBuf,
    index: PathBuf,
    generation: String,
    symbol_id: i64,
    path: String,
    span_start: u32,
    span_end: u32,
    start_line: u64,
    start_character: u64,
    end_line: u64,
    end_character: u64,
    current_before: Vec<u8>,
    baseline: BTreeMap<String, String>,
}

impl DenseFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        let scip_dir = tmp.path().join("scip");
        fs::create_dir_all(&scip_dir).unwrap();
        init_repo(&repo);
        let path = "src/dense.txt";
        let content = "// dense 中文😀\n/* 中文😀 */ call shared_target;\n";
        write(&repo, path, content);
        let commit = commit_all(&repo, "dense partial fixture");
        let built = build_generation(&repo, &index);
        let offsets = token_offsets(content, TOKEN);
        assert_eq!(offsets.len(), 1);
        let doc = Document {
            relative_path: path.to_string(),
            position_encoding: EnumOrUnknown::new(
                PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
            ),
            occurrences: vec![scip_occurrence(content, offsets[0], MAIN_KEY, false)],
            ..Default::default()
        };
        let scip_index = Index {
            metadata: Some(Metadata {
                project_root: format!("file://{}", repo.display()),
                ..Default::default()
            })
            .into(),
            documents: vec![doc],
            ..Default::default()
        };
        let scip_path = scip_dir.join("dense.scip");
        fs::write(&scip_path, scip_index.write_to_bytes().unwrap()).unwrap();
        import_scip(&ScipImportOptions {
            index_dir: index.clone(),
            scip_path,
            origin: ORIGIN_A.to_string(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
        .unwrap();
        let generation = current_generation(&index);
        assert_ne!(generation, built);
        let symbol_id = symbol_id_for_key(&index, &generation, MAIN_KEY);
        let db = generation_db_path(&index, &generation);
        let conn = Connection::open(&db).unwrap();
        let ref_id: i64 = conn
            .query_row(
                "SELECT r.id
                 FROM refs r JOIN ref_targets t ON t.ref_id=r.id
                 WHERE t.symbol_id=?1 AND r.origin=?2 LIMIT 1",
                rusqlite::params![symbol_id, ORIGIN_A],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<1100)
             INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                              name,kind,resolution_status,origin)
             SELECT r.file_id, r.start_byte, r.end_byte, r.line, r.col, r.end_line, r.end_col,
                    'untargeted', 'reference', 'unresolved', r.origin
             FROM refs r CROSS JOIN n WHERE r.id=?1",
            [ref_id],
        )
        .unwrap();
        let (span_start, span_end): (u32, u32) = conn
            .query_row(
                "SELECT start_byte, end_byte FROM refs WHERE id=?1",
                [ref_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        drop(conn);
        let blob = git_blob(&repo, &commit, path);
        assert_eq!(
            &blob[span_start as usize..span_end as usize],
            TOKEN.as_bytes()
        );
        let (start_line, start_character) = utf16_position(&blob, span_start as usize);
        let (end_line, end_character) = utf16_position(&blob, span_end as usize);
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        let baseline = fingerprint_tree(&index);
        Self {
            _tmp: tmp,
            repo,
            index,
            generation,
            symbol_id,
            path: path.to_string(),
            span_start,
            span_end,
            start_line,
            start_character,
            end_line,
            end_character,
            current_before,
            baseline,
        }
    }

    fn assert_index_unchanged(&self) {
        assert_eq!(
            fs::read(self.index.join("CURRENT")).unwrap(),
            self.current_before
        );
        assert_eq!(fingerprint_tree(&self.index), self.baseline);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_refs_partial_evidence_and_limit_contract_parity() {
    let fx = DenseFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.generation).unwrap());
    let (port, server) = start_retained_refs_http(Arc::clone(&service)).await;
    let (default_port, default_server) = start_default_http(&fx.index, &fx.generation).await;

    let first_url = legacy_url(
        fx.symbol_id,
        Some(&fx.generation),
        None,
        Some(2),
        None,
        None,
    );
    let (status, first, _) = parity_get(port, default_port, &first_url).await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["snapshot_id"], fx.generation);
    let references = first["references"].as_array().unwrap();
    assert_eq!(references.len(), 1, "{first}");
    let reference = &references[0];
    assert_eq!(reference["path"], fx.path);
    assert_eq!(reference["start_byte"], fx.span_start);
    assert_eq!(reference["end_byte"], fx.span_end);
    assert_eq!(reference["start_line"], fx.start_line);
    assert_eq!(reference["start_character"], fx.start_character);
    assert_eq!(reference["end_line"], fx.end_line);
    assert_eq!(reference["end_character"], fx.end_character);
    assert_eq!(reference["evidence"].as_array().unwrap().len(), 1);
    assert_eq!(reference["evidence_partial"], true);
    assert_eq!(reference["primary_is_final"], false);
    assert_eq!(reference["origins"], json!([ORIGIN_A]));
    assert_eq!(reference["untargeted_origins"], json!([ORIGIN_A]));
    assert!(
        reference["partial_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("ref-row budget")),
        "{reference}"
    );
    // An intrinsically over-limit occurrence is returned as partial evidence;
    // it is the only occurrence key so pagination itself is complete and has
    // no continuation, while evidence_budget_reached stays true.
    assert_eq!(first["complete"], true);
    assert_eq!(first["evidence_budget_reached"], true);
    assert!(first["next_cursor"].is_null(), "{first}");

    for target in [
        legacy_url(
            fx.symbol_id,
            Some(&fx.generation),
            Some(ORIGIN_A),
            Some(2),
            None,
            None,
        ),
        legacy_url(fx.symbol_id, None, None, Some(2), None, None),
    ] {
        let (status, value, _) = parity_get(port, default_port, &target).await;
        assert_eq!(status, 200, "{target}: {value}");
        let row = &value["references"][0];
        assert_eq!(row["evidence_partial"], true);
        assert_eq!(row["primary_is_final"], false);
        assert_eq!(row["untargeted_origins"], json!([ORIGIN_A]));
    }

    let exact_first = exact_url(fx.symbol_id, &fx.generation, &fx.path, None, Some(2), None);
    let (status, value, _) = parity_get(port, default_port, &exact_first).await;
    assert_eq!(status, 200, "{exact_first}: {value}");
    let row = &value["references"][0];
    assert_eq!(row["start_byte"], fx.span_start);
    assert_eq!(row["evidence_partial"], true);
    assert_eq!(row["primary_is_final"], false);
    assert_eq!(row["untargeted_origins"], json!([ORIGIN_A]));

    fx.assert_index_unchanged();
    stop_router(server).await;
    stop_router(default_server).await;
}

struct OldLayoutFixture {
    _tmp: TempDir,
    repo: PathBuf,
    index: PathBuf,
    generation: String,
    symbol_id: i64,
    path: String,
    ref_start: u32,
    ref_end: u32,
    dropped_table: &'static str,
    current_before: Vec<u8>,
    baseline: BTreeMap<String, String>,
}

impl OldLayoutFixture {
    fn new(drop_origin_postings: bool) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        let scip_dir = tmp.path().join("scip");
        fs::create_dir_all(&scip_dir).unwrap();
        init_repo(&repo);
        let path = "src/old.txt";
        let content =
            "// old layout 中文😀\n/* 中文😀 */ define shared_target\ncall shared_target;\n";
        write(&repo, path, content);
        let _commit = commit_all(&repo, "old layout fixture");
        let _built = build_generation(&repo, &index);
        let offsets = token_offsets(content, TOKEN);
        assert_eq!(offsets.len(), 2);
        let doc = Document {
            relative_path: path.to_string(),
            position_encoding: EnumOrUnknown::new(
                PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
            ),
            occurrences: vec![
                scip_occurrence(content, offsets[0], MAIN_KEY, true),
                scip_occurrence(content, offsets[1], MAIN_KEY, false),
            ],
            ..Default::default()
        };
        let scip_index = Index {
            metadata: Some(Metadata {
                project_root: format!("file://{}", repo.display()),
                ..Default::default()
            })
            .into(),
            documents: vec![doc],
            ..Default::default()
        };
        let scip_path = scip_dir.join("old.scip");
        fs::write(&scip_path, scip_index.write_to_bytes().unwrap()).unwrap();
        import_scip(&ScipImportOptions {
            index_dir: index.clone(),
            scip_path,
            origin: ORIGIN_A.to_string(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
        .unwrap();
        let generation = current_generation(&index);
        let symbol_id = symbol_id_for_key(&index, &generation, MAIN_KEY);
        let ref_start = offsets[1] as u32;
        let ref_end = ref_start + TOKEN.len() as u32;
        let dropped_table = if drop_origin_postings {
            "ref_origin_occurrence_keys"
        } else {
            "ref_occurrence_keys"
        };
        {
            let conn = Connection::open(generation_db_path(&index, &generation)).unwrap();
            let table_before: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
                    [dropped_table],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(table_before, 1, "fixture postings table must exist");
            let meta_before: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM meta WHERE key=?1",
                    [dropped_table],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(meta_before, 1, "fixture postings meta must exist");
            conn.execute("DELETE FROM meta WHERE key=?1", [dropped_table])
                .unwrap();
            conn.execute(&format!("DROP TABLE {dropped_table}"), [])
                .unwrap();
        }
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        let baseline = fingerprint_tree(&index);
        Self {
            _tmp: tmp,
            repo,
            index,
            generation,
            symbol_id,
            path: path.to_string(),
            ref_start,
            ref_end,
            dropped_table,
            current_before,
            baseline,
        }
    }

    fn assert_index_unchanged(&self) {
        assert_eq!(
            fs::read(self.index.join("CURRENT")).unwrap(),
            self.current_before
        );
        assert_eq!(fingerprint_tree(&self.index), self.baseline);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_refs_old_layout_exact_path_typed_409_no_rebuild() {
    for drop_origin_postings in [true, false] {
        let fx = OldLayoutFixture::new(drop_origin_postings);
        let service = RetainedService::new(
            &fx.index,
            &fx.repo,
            service_options(1, 2, Duration::from_secs(2)),
        )
        .unwrap();
        drop(service.initialize_default(&fx.generation).unwrap());
        let (port, server) = start_retained_refs_http(Arc::clone(&service)).await;
        let (default_port, default_server) = start_default_http(&fx.index, &fx.generation).await;

        for legacy in [
            legacy_url(
                fx.symbol_id,
                Some(&fx.generation),
                None,
                Some(10),
                None,
                None,
            ),
            legacy_url(
                fx.symbol_id,
                Some(&fx.generation),
                Some(ORIGIN_A),
                Some(10),
                None,
                None,
            ),
        ] {
            let (status, value, _) = parity_get(port, default_port, &legacy).await;
            assert_eq!(status, 200, "{legacy}: {value}");
            let references = value["references"].as_array().unwrap();
            assert_eq!(references.len(), 1, "{legacy}: {value}");
            assert_eq!(references[0]["start_byte"], fx.ref_start);
            assert_eq!(references[0]["end_byte"], fx.ref_end);
            assert_eq!(references[0]["evidence_partial"], false);
        }

        let exact_default = exact_url(fx.symbol_id, &fx.generation, &fx.path, None, Some(10), None);
        let exact_origin = exact_url(
            fx.symbol_id,
            &fx.generation,
            &fx.path,
            Some(ORIGIN_A),
            Some(10),
            None,
        );
        let (status, value, _) = parity_get(port, default_port, &exact_default).await;
        if drop_origin_postings {
            assert_eq!(status, 200, "{exact_default}: {value}");
            assert_eq!(value["references"].as_array().unwrap().len(), 1);
            assert_eq!(value["terminal"], true);
            assert_eq!(value["complete"], true);
        } else {
            assert_error_envelope(status, &value, 409, "refs_exact_path_unavailable");
            assert!(
                value["error"]
                    .as_str()
                    .unwrap()
                    .contains("ref_occurrence_keys"),
                "{value}"
            );
            assert!(
                value["error"].as_str().unwrap().contains("rebuild"),
                "{value}"
            );
            assert!(
                value["error"]
                    .as_str()
                    .unwrap()
                    .contains("new output directory"),
                "{value}"
            );
        }
        let (status, value, _) = parity_get(port, default_port, &exact_origin).await;
        if drop_origin_postings {
            assert_error_envelope(status, &value, 409, "refs_exact_path_unavailable");
            assert!(
                value["error"]
                    .as_str()
                    .unwrap()
                    .contains("ref_origin_occurrence_keys"),
                "{value}"
            );
            assert!(
                value["error"].as_str().unwrap().contains("rebuild"),
                "{value}"
            );
            assert!(
                value["error"]
                    .as_str()
                    .unwrap()
                    .contains("new output directory"),
                "{value}"
            );
        } else {
            assert_eq!(status, 200, "{exact_origin}: {value}");
            assert_eq!(value["references"].as_array().unwrap().len(), 1);
            assert_eq!(value["terminal"], true);
        }

        let admission_before = service.admission_stats();
        let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &exact_origin).await;
        assert_eq!(head_status, 405);
        assert_eq!(header_value(&head_headers, "allow"), Some("GET"));
        assert_eq!(header_value(&head_headers, "content-type"), None);
        assert!(head_body.is_empty());
        assert_eq!(
            service.admission_stats().executions_started_total,
            admission_before.executions_started_total
        );

        // The dropped old-layout table/marker stays absent; serving never
        // implicitly rebuilds postings or writes the fixed generation.
        let conn = open_generation_db(&fx.index, &fx.generation);
        let table_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
                [fx.dropped_table],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(table_exists, 0, "{}", fx.dropped_table);
        let meta_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM meta WHERE key=?1",
                [fx.dropped_table],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(meta_exists, 0, "{}", fx.dropped_table);
        drop(conn);
        fx.assert_index_unchanged();
        stop_router(server).await;
        stop_router(default_server).await;
    }
}
