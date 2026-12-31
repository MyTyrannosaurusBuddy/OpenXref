//! #208: opt-in retained fixed-generation GET /api/v1/include HTTP adapter
//! over real Git A/B/C source/header + Java/Kotlin fixtures, independent
//! SQLite include rows/files rows + raw blob source/line/target/quoted oracle,
//! default HTTP byte parity, candidate truncation 64/65/70, fixed pin chain,
//! deterministic ownership/admission barriers and read-only fingerprints.

use std::collections::{BTreeMap, HashMap};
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

const INCLUDE_ROUTE: &str = "/api/v1/include";
const FILE_ROUTE: &str = "/api/v1/file";
const USE_C: &str = "src/use.c";
const WIN_C: &str = "src/win.c";
const MAIN_JAVA: &str = "app/Main.java";
const MAIN_KT: &str = "app/Main.kt";
const DIRTY_LOCAL: &str = "src/local.h";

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

const MAX_INCLUDE_CANDIDATES: usize = 64;

#[derive(Debug, Clone)]
struct FileInfo {
    path: String,
    lang: String,
}

#[derive(Debug, Clone)]
struct IncludeRow {
    file_path: String,
    target: String,
    quoted: bool,
    kind: String,
    line: u32,
}

fn include_url(
    snapshot_id: Option<&str>,
    path: Option<&str>,
    line: Option<u32>,
    target: Option<&str>,
    quoted: Option<bool>,
    extra: &str,
) -> String {
    let mut params: Vec<String> = Vec::new();
    if let Some(pin) = snapshot_id {
        params.push(format!("snapshot_id={}", query_encode(pin)));
    }
    if let Some(path) = path {
        params.push(format!("path={}", query_encode(path)));
    }
    if let Some(line) = line {
        params.push(format!("line={line}"));
    }
    if let Some(target) = target {
        params.push(format!("target={}", query_encode(target)));
    }
    if let Some(quoted) = quoted {
        params.push(format!("quoted={quoted}"));
    }
    let mut url = if params.is_empty() {
        INCLUDE_ROUTE.to_string()
    } else {
        format!("{INCLUDE_ROUTE}?{}", params.join("&"))
    };
    url.push_str(extra);
    url
}

fn assert_include_shape(body: &Value) {
    let object = body
        .as_object()
        .unwrap_or_else(|| panic!("not object: {body}"));
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    if object.contains_key("reason") {
        assert_eq!(
            keys,
            [
                "line",
                "path",
                "reason",
                "snapshot_id",
                "status",
                "target",
                "targets",
                "truncated"
            ],
            "{body}"
        );
        assert_eq!(body["reason"], "no indexed include occurrence at this line");
        assert_eq!(body["status"], "unresolved");
        assert_eq!(body["truncated"], false);
        assert_eq!(body["targets"], json!([]));
    } else {
        assert_eq!(
            keys,
            [
                "line",
                "path",
                "snapshot_id",
                "status",
                "target",
                "targets",
                "truncated"
            ],
            "{body}"
        );
    }
    assert!(body["snapshot_id"].is_string());
    assert!(body["path"].is_string());
    assert!(body["line"].is_null() || body["line"].is_u64());
    assert!(body["target"].is_string());
    assert!(body["truncated"].is_boolean());
    let status = body["status"].as_str().expect("status string");
    assert!(
        matches!(status, "resolved" | "unresolved" | "ambiguous"),
        "{body}"
    );
    let targets = body["targets"].as_array().expect("targets array");
    if status == "unresolved" {
        assert!(targets.is_empty(), "{body}");
    }
    if targets.len() > 1 || body["truncated"] == true {
        assert_eq!(status, "ambiguous", "{body}");
    }
    if status == "resolved" {
        assert_eq!(targets.len(), 1, "{body}");
        assert_eq!(body["truncated"], false, "{body}");
    }
    for target in targets {
        let object = target.as_object().expect("target object");
        let mut target_keys: Vec<&str> = object.keys().map(String::as_str).collect();
        target_keys.sort_unstable();
        assert_eq!(target_keys, ["character", "line", "path"], "{target:?}");
        assert!(target["path"].is_string());
        assert_eq!(target["line"], 0);
        assert_eq!(target["character"], 0);
    }
}

fn known_file_target(target: &str) -> bool {
    let ext = target.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("");
    matches!(
        ext,
        "h" | "hpp"
            | "hh"
            | "hxx"
            | "c"
            | "cc"
            | "cpp"
            | "cxx"
            | "m"
            | "mm"
            | "py"
            | "java"
            | "kt"
            | "rs"
            | "js"
            | "ts"
            | "tsx"
            | "jsx"
            | "txt"
            | "md"
            | "json"
            | "xml"
    )
}

fn dotted_candidates(paths: &[String], target: &str) -> Vec<String> {
    let as_path = target.replace('.', "/");
    let leaf = target.rsplit('.').next().unwrap_or(target);
    let mut out = Vec::new();
    for ext in [".java", ".kt"] {
        let base = format!("{leaf}{ext}");
        let suffix = format!("{as_path}{ext}");
        let bounded_suffix = format!("/{suffix}");
        for path in paths {
            let basename = path.rsplit('/').next().unwrap_or(path.as_str());
            if basename == base && (path == &suffix || path.ends_with(&bounded_suffix)) {
                out.push(path.clone());
            }
        }
    }
    out
}

fn oracle_resolve(
    paths: &[String],
    from_path: &str,
    target_raw: &str,
    quoted: bool,
    lang: Option<&str>,
) -> (Vec<String>, bool) {
    let target = target_raw.replace('\\', "/");
    let from_dir = from_path.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("");
    let exact = |wanted: &str| paths.iter().any(|path| path == wanted);
    let basename = |base: &str| -> Vec<String> {
        paths
            .iter()
            .filter(|path| path.rsplit('/').next().unwrap_or(path.as_str()) == base)
            .cloned()
            .collect()
    };
    let truncate = |mut out: Vec<String>| -> (Vec<String>, bool) {
        out.sort();
        out.dedup();
        let truncated = out.len() > MAX_INCLUDE_CANDIDATES;
        out.truncate(MAX_INCLUDE_CANDIDATES);
        (out, truncated)
    };
    if matches!(lang, Some("java") | Some("kotlin"))
        && target.contains('.')
        && !target.contains('/')
    {
        return truncate(dotted_candidates(paths, &target));
    }
    let mut out: Vec<String> = Vec::new();
    if quoted || target.starts_with('.') {
        let mut rel_dir = from_dir.to_string();
        let mut rest = target.as_str();
        while let Some(after) = rest.strip_prefix("../") {
            rel_dir = rel_dir
                .rsplit_once('/')
                .map(|(dir, _)| dir.to_string())
                .unwrap_or_default();
            rest = after;
        }
        let rest = rest.trim_start_matches("./");
        let joined = if rel_dir.is_empty() {
            rest.to_string()
        } else {
            format!("{rel_dir}/{rest}")
        };
        if exact(&joined) {
            out.push(joined.clone());
        }
        let dotted = joined.replace('.', "/");
        for suffix in [".java", ".kt", ".py"] {
            let candidate = format!("{dotted}{suffix}");
            if exact(&candidate) {
                out.push(candidate);
            }
        }
    }
    if exact(&target) {
        out.push(target.clone());
    }
    let base = target.rsplit('/').next().unwrap_or(&target);
    let has_directory = target.contains('/');
    if has_directory {
        let suffix = format!("/{target}");
        for path in basename(base) {
            if path.ends_with(&suffix) {
                out.push(path);
            }
        }
        return truncate(out);
    }
    if target.ends_with('/') {
        for path in paths {
            if path.starts_with(&target) {
                out.push(path.clone());
            }
        }
    }
    out.extend(basename(base));
    if out.is_empty() && target.contains('.') && !has_directory && !known_file_target(&target) {
        out.extend(dotted_candidates(paths, &target));
    }
    truncate(out)
}

struct IncludeFixture {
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
    files_by_gen: HashMap<String, Vec<FileInfo>>,
    includes_by_gen: HashMap<String, Vec<IncludeRow>>,
}

fn oracle_file_rows(index: &Path, gen: &str) -> Vec<FileInfo> {
    let db = index.join("generations").join(gen).join("index.sqlite");
    let con = rusqlite::Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut stmt = con
        .prepare("SELECT path, lang FROM files ORDER BY path")
        .unwrap();
    stmt.query_map([], |row| {
        Ok(FileInfo {
            path: row.get(0)?,
            lang: row.get(1)?,
        })
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn oracle_include_rows(index: &Path, gen: &str) -> Vec<IncludeRow> {
    let db = index.join("generations").join(gen).join("index.sqlite");
    let con = rusqlite::Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut stmt = con
        .prepare(
            "SELECT f.path, i.target, i.quoted, i.kind, i.line
             FROM includes i JOIN files f ON f.id=i.file_id
             ORDER BY f.path, i.line, i.col",
        )
        .unwrap();
    stmt.query_map([], |row| {
        Ok(IncludeRow {
            file_path: row.get(0)?,
            target: row.get(1)?,
            quoted: row.get::<_, i32>(2)? != 0,
            kind: row.get(3)?,
            line: row.get::<_, i64>(4)? as u32,
        })
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

impl IncludeFixture {
    fn write_common(repo: &Path, gen_label: &str) {
        // Static C/header candidates present across all generations (some are
        // updated/deleted per generation below).
        write(repo, "src/local.h", &format!("/* local {gen_label} */\n"));
        write(repo, "common/up.h", "#pragma once\n");
        write(repo, "src/shared_inc.h", "#pragma once\n");
        write(repo, "src/Case.h", "#pragma once\n");
        write(repo, "src2/case.h", "#pragma once\n");
        write(repo, "src/dir/only.h", "#pragma once\n");
        write(repo, "other/only.h", "#pragma once\n");
        write(repo, "src/dir/win.h", "#pragma once\n");
        write(repo, "osfmk/mach/port.h", "#pragma once\n");
        write(repo, "osfmk/ipc/port.h", "#pragma once\n");
        write(repo, "other/port.h", "#pragma once\n");
        write(repo, "pkgA/dirq/q.h", "#pragma once\n");
        write(repo, "pkgB/dirq/q.h", "#pragma once\n");
        write(repo, "other/q.h", "#pragma once\n");
        write(repo, "lib/single.h", "#pragma once\n");
        for index in 0..65 {
            write(repo, &format!("d{index:03}/many.h"), "#pragma once\n");
        }
        for index in 0..64 {
            write(repo, &format!("e{index:03}/exact64.h"), "#pragma once\n");
        }
        for index in 0..70 {
            write(repo, &format!("g{index:03}/more.h"), "#pragma once\n");
        }
        write(
            repo,
            "com/example/Foo.java",
            "package com.example;\nclass Foo {}\n",
        );
        write(
            repo,
            "com/example/Bar.java",
            "package com.example;\nclass Bar {}\n",
        );
        write(
            repo,
            "com/example/Shared.java",
            "package com.example;\nclass Shared {}\n",
        );
        write(
            repo,
            "com/example/Shared.kt",
            "package com.example\nclass Shared\n",
        );
        write(
            repo,
            "com/example/Resource",
            "resource without java/kt extension\n",
        );
        write(
            repo,
            "other/Resource.java",
            "package other;\nclass Resource {}\n",
        );
        write(
            repo,
            "com/example/json.java",
            "package com.example;\nclass json {}\n",
        );
        write(repo, "assets/com.example.json", "{}\n");
        write(repo, "com.example.json", "{}\n");
        write(
            repo,
            "com/example/OnlyResource",
            "resource without java/kt extension\n",
        );
        write(
            repo,
            "other/OnlyResource.java",
            "package other;\nclass OnlyResource {}\n",
        );
        write(
            repo,
            "com/example/Deep.java",
            "package com.example;\nclass Deep {}\n",
        );
        write(
            repo,
            "alt/com/example/Deep.java",
            "package com.example;\nclass Deep {}\n",
        );
        write(
            repo,
            "com/example/KFoo.kt",
            "package com.example\nclass KFoo\n",
        );
        write(
            repo,
            "com/example/KShared.java",
            "package com.example;\nclass KShared {}\n",
        );
        write(
            repo,
            "com/example/KShared.kt",
            "package com.example\nclass KShared\n",
        );
        write(
            repo,
            "com/example/KRes",
            "resource without java/kt extension\n",
        );
        write(repo, "other/KRes.kt", "package other\nclass KRes\n");
        write(
            repo,
            MAIN_JAVA,
            "package app;\n\
             import com.example.Foo;\n\
             import com.example.Bar;\n\
             import com.example.Shared;\n\
             import com.example.Resource;\n\
             import com.example.json;\n\
             import com.example.Deep;\n\
             import com.example.OnlyResource;\n",
        );
        write(
            repo,
            MAIN_KT,
            "package app\n\
             import com.example.KFoo\n\
             import com.example.KShared\n\
             import com.example.KRes\n",
        );
        write(
            repo,
            WIN_C,
            "#include \"dir\\win.h\"\nint win(void) { return 0; }\n",
        );
    }

    fn write_use_a(repo: &Path) {
        write(
            repo,
            USE_C,
            "#include \"local.h\"\n\
             #include <mach/port.h>\n\
             #include \"../common/up.h\"\n\
             #include \"shared_inc.h\"\n\
             #include \"missing.h\"\n\
             #include \"Case.h\"\n\
             #include \"a_only_inc.h\"\n\
             #include <many.h>\n\
             #include <exact64.h>\n\
             #include <more.h>\n\
             #include <single.h>\n\
             #include \"dir/only.h\"\n\
             #include <dirq/q.h>\n",
        );
        write(repo, "src/a_only_inc.h", "#pragma once\n");
        write(repo, "src/local.h", "/* local A */\n");
    }

    fn write_use_b(repo: &Path) {
        fs::remove_file(repo.join("src/a_only_inc.h")).unwrap();
        write(repo, "src/b_only.h", "#pragma once\n");
        write(repo, "alt/shared_inc.h", "#pragma once\n");
        write(repo, "src/local.h", "/* local B changed */\n");
        write(
            repo,
            USE_C,
            "// B header\n\
             #include \"local.h\"\n\
             #include \"b_only.h\"\n\
             #include \"shared_inc.h\"\n\
             #include \"a_only_inc.h\"\n",
        );
    }

    fn write_use_c(repo: &Path) {
        fs::remove_file(repo.join("src/b_only.h")).unwrap();
        fs::remove_file(repo.join("src/shared_inc.h")).unwrap();
        write(repo, "alt/local.h", "#pragma once\n");
        write(repo, "src/c_only.h", "#pragma once\n");
        write(repo, "src/local.h", "/* local C changed */\n");
        write(
            repo,
            USE_C,
            "// C header\n\
             #include \"local.h\"\n\
             #include \"c_only.h\"\n\
             #include <mach/port.h>\n\
             #include \"shared_inc.h\"\n",
        );
    }

    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        init_repo(&repo);
        Self::write_common(&repo, "all");
        Self::write_use_a(&repo);
        let commit_a = commit_all(&repo, "include A");
        let (gen_a, manifest_a) = build_generation(&repo, &index);
        assert_eq!(manifest_a["source_revision"]["commit"], commit_a.as_str());
        std::thread::sleep(Duration::from_millis(15));

        Self::write_use_b(&repo);
        let commit_b = commit_all(&repo, "include B");
        let (gen_b, manifest_b) = build_generation(&repo, &index);
        assert_eq!(manifest_b["source_revision"]["commit"], commit_b.as_str());
        assert_ne!(gen_a, gen_b);
        std::thread::sleep(Duration::from_millis(15));

        Self::write_use_c(&repo);
        let commit_c = commit_all(&repo, "include C");
        let (gen_c, manifest_c) = build_generation(&repo, &index);
        assert_eq!(manifest_c["source_revision"]["commit"], commit_c.as_str());
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), commit_c);

        // Dirty/untracked post-build live changes must not leak into A/B/C.
        write(&repo, DIRTY_LOCAL, "/* live dirty local.h after C */\n");
        write(&repo, "src/dirty_untracked.h", "#pragma once\n");
        write(
            &repo,
            USE_C,
            "// live dirty use.c\n#include \"dirty_only.h\"\n",
        );
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&current_before).trim(),
            gen_c.as_str()
        );
        let index_baseline = fingerprint_tree(&index);
        let repo_baseline = tree_snapshot(&repo);
        let mut files_by_gen = HashMap::new();
        let mut includes_by_gen = HashMap::new();
        for gen in [&gen_a, &gen_b, &gen_c] {
            files_by_gen.insert(gen.clone(), oracle_file_rows(&index, gen));
            includes_by_gen.insert(gen.clone(), oracle_include_rows(&index, gen));
        }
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
            files_by_gen,
            includes_by_gen,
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

    fn oracle_include(
        &self,
        gen: &str,
        path: &str,
        line: Option<u32>,
        target: &str,
        quoted: Option<bool>,
    ) -> Value {
        let files = &self.files_by_gen[gen];
        let info = files
            .iter()
            .find(|file| file.path == path)
            .unwrap_or_else(|| panic!("{gen}: missing source file {path}"));
        let quoted_bool = quoted.unwrap_or(false);
        if let Some(line0) = line {
            let line1 = line0.saturating_add(1);
            let exists = self.includes_by_gen[gen].iter().any(|row| {
                row.file_path == path
                    && row.line == line1
                    && row.target == target
                    && row.quoted == quoted_bool
            });
            if !exists {
                return json!({
                    "snapshot_id": gen,
                    "path": path,
                    "line": line0,
                    "target": target,
                    "truncated": false,
                    "status": "unresolved",
                    "reason": "no indexed include occurrence at this line",
                    "targets": [],
                });
            }
        }
        let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
        let (resolved, truncated) =
            oracle_resolve(&paths, path, target, quoted_bool, Some(&info.lang));
        let targets: Vec<Value> = resolved
            .iter()
            .map(|target_path| {
                json!({
                    "path": target_path,
                    "line": 0,
                    "character": 0,
                })
            })
            .collect();
        let status = if targets.is_empty() {
            "unresolved"
        } else if targets.len() == 1 && !truncated {
            "resolved"
        } else {
            "ambiguous"
        };
        json!({
            "snapshot_id": gen,
            "path": path,
            "line": line,
            "target": target,
            "truncated": truncated,
            "status": status,
            "targets": targets,
        })
    }

    fn include_rows_for(&self, gen: &str, path: &str) -> Vec<IncludeRow> {
        self.includes_by_gen[gen]
            .iter()
            .filter(|row| row.file_path == path)
            .cloned()
            .collect()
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

#[allow(clippy::too_many_arguments)]
async fn parity_include(
    retained_port: u16,
    default_port: u16,
    fx: &IncludeFixture,
    gen: &str,
    path: &str,
    line: Option<u32>,
    target: &str,
    quoted: Option<bool>,
    extra: &str,
) -> Value {
    let url = include_url(Some(gen), Some(path), line, Some(target), quoted, extra);
    let (status, payload, _body) = parity_get(retained_port, default_port, &url).await;
    assert_eq!(status, 200, "{url}: {payload}");
    assert_include_shape(&payload);
    let expected = fx.oracle_include(gen, path, line, target, quoted);
    assert_eq!(payload, expected, "{url}");
    payload
}

async fn assert_targets(payload: &Value, expected: &[&str]) {
    let paths: Vec<&str> = payload["targets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|target| target["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, expected, "{payload}");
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

async fn gate_include_body_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == INCLUDE_ROUTE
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
async fn retained_http_include_fixed_generations_oracle_routes_parity_and_chain() {
    let fx = IncludeFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());

    // All twelve previous constructors keep their exact path sets: include 404.
    let include_probe = include_url(
        Some(&fx.gen_a),
        Some(USE_C),
        Some(0),
        Some("local.h"),
        Some(true),
        "",
    );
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
            "search_symbols_default",
            retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&service)),
        ),
        (
            "search_symbols_with_deadline",
            retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "search_symbols_files_default",
            retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(&service)),
        ),
        (
            "search_symbols_files_with_deadline",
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
    ] {
        assert_eq!(
            oneshot_status(app, "GET", &include_probe).await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
    }

    for (label, uri, expected) in [
        (
            "file mounted",
            format!(
                "{FILE_ROUTE}?path={}&snapshot_id={}",
                query_encode(USE_C),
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
            "/api/v1/file/blame?path=src/use.c".to_string(),
            StatusCode::BAD_REQUEST,
        ),
        (
            "history mounted",
            "/api/v1/file/history/pages".to_string(),
            StatusCode::BAD_REQUEST,
        ),
        (
            "search mounted",
            "/api/v1/search?q=local&snapshot_id=not-resident".to_string(),
            StatusCode::CONFLICT,
        ),
        (
            "symbols mounted",
            "/api/v1/symbols?name=local&snapshot_id=not-resident".to_string(),
            StatusCode::CONFLICT,
        ),
        (
            "files mounted",
            "/api/v1/files?path=local&snapshot_id=not-resident".to_string(),
            StatusCode::CONFLICT,
        ),
        (
            "tree mounted",
            "/api/v1/tree?path=src&snapshot_id=not-resident".to_string(),
            StatusCode::CONFLICT,
        ),
        (
            "include mounted",
            include_url(
                Some("not-resident"),
                Some(USE_C),
                None,
                Some("local.h"),
                Some(true),
                "",
            ),
            StatusCode::CONFLICT,
        ),
        (
            "include valid pin mounted",
            include_url(
                Some(&fx.gen_b),
                Some(USE_C),
                Some(1),
                Some("local.h"),
                Some(true),
                "",
            ),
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
                retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(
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
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(Arc::clone(
            &service,
        )),
    )
    .await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let (default_b_port, default_b) = start_default_http(&fx.index, &fx.gen_b).await;
    let (default_c_port, default_c) = start_default_http(&fx.index, &fx.gen_c).await;
    let c_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(c_service.pin_generation(&fx.gen_c).unwrap());
    let (c_port, c_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(Arc::clone(
            &c_service,
        )),
    )
    .await;
    let tombstone = b"gen-current-tombstone-must-never-be-read\n";
    fs::write(fx.index.join("CURRENT"), tombstone).unwrap();

    // Independent SQLite includes rows + raw Git blob source lines/oracle.
    for (gen, path, expected_rows) in [
        (
            &fx.gen_a,
            USE_C,
            vec![
                ("local.h", true, 0u32),
                ("mach/port.h", false, 1),
                ("../common/up.h", true, 2),
                ("shared_inc.h", true, 3),
                ("missing.h", true, 4),
                ("Case.h", true, 5),
                ("a_only_inc.h", true, 6),
                ("many.h", false, 7),
                ("exact64.h", false, 8),
                ("more.h", false, 9),
                ("single.h", false, 10),
                ("dir/only.h", true, 11),
                ("dirq/q.h", false, 12),
            ],
        ),
        (
            &fx.gen_b,
            USE_C,
            vec![
                ("local.h", true, 1u32),
                ("b_only.h", true, 2),
                ("shared_inc.h", true, 3),
                ("a_only_inc.h", true, 4),
            ],
        ),
        (
            &fx.gen_c,
            USE_C,
            vec![
                ("local.h", true, 1u32),
                ("c_only.h", true, 2),
                ("mach/port.h", false, 3),
                ("shared_inc.h", true, 4),
            ],
        ),
    ] {
        let rows = fx.include_rows_for(gen, path);
        assert_eq!(rows.len(), expected_rows.len(), "{gen}: {rows:?}");
        let raw = fx.raw_blob(gen, path);
        let source = String::from_utf8(raw.clone()).unwrap();
        let lines: Vec<&str> = source.split('\n').collect();
        for (index, row) in rows.iter().enumerate() {
            let (target, quoted, line0) = expected_rows[index];
            assert_eq!(row.target, target, "{gen} row {index}");
            assert_eq!(row.quoted, quoted, "{gen} row {index}");
            assert_eq!(row.line, line0 + 1, "{gen} row {index}");
            assert_eq!(row.kind, "include", "{gen} row {index}");
            assert!(
                lines[line0 as usize].contains(target),
                "{gen} line {line0}: {:?}",
                lines[line0 as usize]
            );
        }
    }
    let win_rows = fx.include_rows_for(&fx.gen_a, WIN_C);
    assert_eq!(win_rows.len(), 1, "{win_rows:?}");
    assert_eq!(win_rows[0].target, "dir\\win.h");
    assert!(win_rows[0].quoted);
    assert_eq!(win_rows[0].line, 1);
    let java_rows = fx.include_rows_for(&fx.gen_a, MAIN_JAVA);
    assert_eq!(java_rows.len(), 7, "{java_rows:?}");
    assert_eq!(
        java_rows
            .iter()
            .map(|row| (row.target.as_str(), row.quoted, row.line))
            .collect::<Vec<_>>(),
        vec![
            ("com.example.Foo", false, 2),
            ("com.example.Bar", false, 3),
            ("com.example.Shared", false, 4),
            ("com.example.Resource", false, 5),
            ("com.example.json", false, 6),
            ("com.example.Deep", false, 7),
            ("com.example.OnlyResource", false, 8),
        ]
    );
    assert!(fx.include_rows_for(&fx.gen_a, MAIN_KT).is_empty());
    let raw_java = String::from_utf8(fx.raw_blob(&fx.gen_a, MAIN_JAVA)).unwrap();
    for row in &java_rows {
        let source_line = raw_java.split('\n').nth((row.line - 1) as usize).unwrap();
        assert!(source_line.contains(&row.target), "{source_line:?}");
        assert!(source_line.starts_with("import ") && source_line.ends_with(';'));
    }

    // Generation A parity/oracle checks.
    for (path, line, target, quoted, extra) in [
        (USE_C, Some(0), "local.h", Some(true), ""),
        (USE_C, Some(1), "mach/port.h", Some(false), ""),
        (USE_C, Some(2), "../common/up.h", Some(true), ""),
        (USE_C, Some(3), "shared_inc.h", Some(true), ""),
        (USE_C, Some(4), "missing.h", Some(true), ""),
        (USE_C, Some(5), "Case.h", Some(true), ""),
        (USE_C, Some(6), "a_only_inc.h", Some(true), ""),
        (USE_C, Some(7), "many.h", Some(false), ""),
        (USE_C, Some(8), "exact64.h", Some(false), ""),
        (USE_C, Some(9), "more.h", Some(false), ""),
        (USE_C, Some(10), "single.h", Some(false), ""),
        (USE_C, Some(11), "dir/only.h", Some(true), ""),
        (USE_C, Some(12), "dirq/q.h", Some(false), ""),
        (WIN_C, Some(0), "dir\\win.h", Some(true), ""),
        (MAIN_JAVA, Some(1), "com.example.Foo", Some(false), ""),
        (MAIN_JAVA, Some(2), "com.example.Bar", Some(false), ""),
        (MAIN_JAVA, Some(3), "com.example.Shared", Some(false), ""),
        (MAIN_JAVA, Some(4), "com.example.Resource", Some(false), ""),
        (MAIN_JAVA, Some(5), "com.example.json", Some(false), ""),
        (MAIN_JAVA, Some(6), "com.example.Deep", Some(false), ""),
        (
            MAIN_JAVA,
            Some(7),
            "com.example.OnlyResource",
            Some(false),
            "",
        ),
    ] {
        parity_include(
            port,
            default_a_port,
            &fx,
            &fx.gen_a,
            path,
            line,
            target,
            quoted,
            extra,
        )
        .await;
    }
    // Explicit statuses/candidates.
    let resolved = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        USE_C,
        Some(0),
        "local.h",
        Some(true),
        "",
    )
    .await;
    assert_eq!(resolved["status"], "resolved");
    assert_targets(&resolved, &["src/local.h"]).await;
    let port_resolved = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        USE_C,
        Some(1),
        "mach/port.h",
        Some(false),
        "",
    )
    .await;
    assert_eq!(port_resolved["status"], "resolved");
    assert_targets(&port_resolved, &["osfmk/mach/port.h"]).await;
    let up_resolved = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        USE_C,
        Some(2),
        "../common/up.h",
        Some(true),
        "",
    )
    .await;
    assert_targets(&up_resolved, &["common/up.h"]).await;
    let missing = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        USE_C,
        Some(4),
        "missing.h",
        Some(true),
        "",
    )
    .await;
    assert_eq!(missing["status"], "unresolved");
    assert_targets(&missing, &[]).await;
    assert!(missing.get("reason").is_none());
    let case_resolved = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        USE_C,
        Some(5),
        "Case.h",
        Some(true),
        "",
    )
    .await;
    assert_targets(&case_resolved, &["src/Case.h"]).await;
    let many = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        USE_C,
        Some(7),
        "many.h",
        Some(false),
        "",
    )
    .await;
    assert_eq!(many["truncated"], true);
    assert_eq!(many["status"], "ambiguous");
    assert_eq!(many["targets"].as_array().unwrap().len(), 64);
    assert_eq!(many["targets"][0]["path"], "d000/many.h");
    assert_eq!(many["targets"][63]["path"], "d063/many.h");
    let exact64 = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        USE_C,
        Some(8),
        "exact64.h",
        Some(false),
        "",
    )
    .await;
    assert_eq!(exact64["truncated"], false);
    assert_eq!(exact64["status"], "ambiguous");
    assert_eq!(exact64["targets"].as_array().unwrap().len(), 64);
    let more = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        USE_C,
        Some(9),
        "more.h",
        Some(false),
        "",
    )
    .await;
    assert_eq!(more["truncated"], true);
    assert_eq!(more["targets"].as_array().unwrap().len(), 64);
    let single = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        USE_C,
        Some(10),
        "single.h",
        Some(false),
        "",
    )
    .await;
    assert_eq!(single["status"], "resolved");
    assert_targets(&single, &["lib/single.h"]).await;
    let only = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        USE_C,
        Some(11),
        "dir/only.h",
        Some(true),
        "",
    )
    .await;
    assert_eq!(only["status"], "resolved");
    assert_targets(&only, &["src/dir/only.h"]).await;
    let q = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        USE_C,
        Some(12),
        "dirq/q.h",
        Some(false),
        "",
    )
    .await;
    assert_eq!(q["status"], "ambiguous");
    assert_targets(&q, &["pkgA/dirq/q.h", "pkgB/dirq/q.h"]).await;
    let win = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        WIN_C,
        Some(0),
        "dir\\win.h",
        Some(true),
        "",
    )
    .await;
    assert_eq!(win["status"], "resolved");
    assert_targets(&win, &["src/dir/win.h"]).await;
    let shared = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        MAIN_JAVA,
        Some(3),
        "com.example.Shared",
        Some(false),
        "",
    )
    .await;
    assert_eq!(shared["status"], "ambiguous");
    assert_targets(
        &shared,
        &["com/example/Shared.java", "com/example/Shared.kt"],
    )
    .await;
    let resource = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        MAIN_JAVA,
        Some(4),
        "com.example.Resource",
        Some(false),
        "",
    )
    .await;
    assert_eq!(resource["status"], "unresolved");
    let json_res = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        MAIN_JAVA,
        Some(5),
        "com.example.json",
        Some(false),
        "",
    )
    .await;
    assert_eq!(json_res["status"], "resolved");
    assert_targets(&json_res, &["com/example/json.java"]).await;
    let deep = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        MAIN_JAVA,
        Some(6),
        "com.example.Deep",
        Some(false),
        "",
    )
    .await;
    assert_eq!(deep["status"], "ambiguous");
    assert_targets(
        &deep,
        &["alt/com/example/Deep.java", "com/example/Deep.java"],
    )
    .await;
    let only_res = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        MAIN_JAVA,
        Some(7),
        "com.example.OnlyResource",
        Some(false),
        "",
    )
    .await;
    assert_eq!(only_res["status"], "unresolved");

    // Invalid occurrences (wrong line/quoted/target) vs heuristic omitted line.
    let bad_line = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        USE_C,
        Some(99),
        "local.h",
        Some(true),
        "",
    )
    .await;
    assert_eq!(bad_line["status"], "unresolved");
    assert_eq!(
        bad_line["reason"],
        "no indexed include occurrence at this line"
    );
    assert_eq!(bad_line["line"], 99);
    assert_eq!(bad_line["targets"], json!([]));
    let bad_quoted = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        USE_C,
        Some(0),
        "local.h",
        Some(false),
        "",
    )
    .await;
    assert_eq!(
        bad_quoted["reason"],
        "no indexed include occurrence at this line"
    );
    let bad_target = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        USE_C,
        Some(0),
        "mach/port.h",
        Some(true),
        "",
    )
    .await;
    assert_eq!(
        bad_target["reason"],
        "no indexed include occurrence at this line"
    );
    let max_line = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        USE_C,
        Some(u32::MAX),
        "local.h",
        Some(true),
        "",
    )
    .await;
    assert_eq!(max_line["line"], u32::MAX);
    assert_eq!(
        max_line["reason"],
        "no indexed include occurrence at this line"
    );
    let heuristic = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        USE_C,
        None,
        "local.h",
        Some(true),
        "",
    )
    .await;
    assert_eq!(heuristic["status"], "resolved");
    assert!(heuristic["line"].is_null());
    let heuristic_java = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        USE_C,
        None,
        "com.example.Foo",
        Some(false),
        "",
    )
    .await;
    assert_eq!(heuristic_java["status"], "resolved");
    let heuristic_invalid_with_line = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        USE_C,
        Some(0),
        "com.example.Foo",
        Some(false),
        "",
    )
    .await;
    assert_eq!(
        heuristic_invalid_with_line["reason"],
        "no indexed include occurrence at this line"
    );
    let heuristic_dirty = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        USE_C,
        None,
        "dirty_untracked.h",
        Some(false),
        "",
    )
    .await;
    assert_eq!(heuristic_dirty["status"], "unresolved");
    let kotlin_f = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        MAIN_KT,
        None,
        "com.example.KFoo",
        Some(false),
        "",
    )
    .await;
    assert_eq!(kotlin_f["status"], "resolved");
    assert_targets(&kotlin_f, &["com/example/KFoo.kt"]).await;
    let kotlin_shared = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        MAIN_KT,
        None,
        "com.example.KShared",
        Some(false),
        "",
    )
    .await;
    assert_eq!(kotlin_shared["status"], "ambiguous");
    assert_targets(
        &kotlin_shared,
        &["com/example/KShared.java", "com/example/KShared.kt"],
    )
    .await;
    let kotlin_res = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        MAIN_KT,
        None,
        "com.example.KRes",
        Some(false),
        "",
    )
    .await;
    assert_eq!(kotlin_res["status"], "unresolved");
    let kotlin_line = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        MAIN_KT,
        Some(1),
        "com.example.KFoo",
        Some(false),
        "",
    )
    .await;
    assert_eq!(
        kotlin_line["reason"],
        "no indexed include occurrence at this line"
    );

    // Generation B: same source/headers changed generations/candidates.
    for (path, line, target, quoted) in [
        (USE_C, Some(1), "local.h", Some(true)),
        (USE_C, Some(2), "b_only.h", Some(true)),
        (USE_C, Some(3), "shared_inc.h", Some(true)),
        (USE_C, Some(4), "a_only_inc.h", Some(true)),
    ] {
        parity_include(
            port,
            default_b_port,
            &fx,
            &fx.gen_b,
            path,
            line,
            target,
            quoted,
            "",
        )
        .await;
    }
    let b_shared = parity_include(
        port,
        default_b_port,
        &fx,
        &fx.gen_b,
        USE_C,
        Some(3),
        "shared_inc.h",
        Some(true),
        "",
    )
    .await;
    assert_eq!(b_shared["status"], "ambiguous");
    assert_targets(&b_shared, &["alt/shared_inc.h", "src/shared_inc.h"]).await;
    let b_only = parity_include(
        port,
        default_b_port,
        &fx,
        &fx.gen_b,
        USE_C,
        Some(2),
        "b_only.h",
        Some(true),
        "",
    )
    .await;
    assert_targets(&b_only, &["src/b_only.h"]).await;
    let b_aonly = parity_include(
        port,
        default_b_port,
        &fx,
        &fx.gen_b,
        USE_C,
        Some(4),
        "a_only_inc.h",
        Some(true),
        "",
    )
    .await;
    assert_eq!(b_aonly["status"], "unresolved");
    let b_heuristic_local = parity_include(
        port,
        default_b_port,
        &fx,
        &fx.gen_b,
        USE_C,
        None,
        "local.h",
        Some(true),
        "",
    )
    .await;
    assert_targets(&b_heuristic_local, &["src/local.h"]).await;

    // Generation C: candidates changed; pinned A/B still use their own rows.
    let c_local = parity_include(
        c_port,
        default_c_port,
        &fx,
        &fx.gen_c,
        USE_C,
        Some(1),
        "local.h",
        Some(true),
        "",
    )
    .await;
    assert_eq!(c_local["status"], "ambiguous");
    assert_targets(&c_local, &["alt/local.h", "src/local.h"]).await;
    let c_only = parity_include(
        c_port,
        default_c_port,
        &fx,
        &fx.gen_c,
        USE_C,
        Some(2),
        "c_only.h",
        Some(true),
        "",
    )
    .await;
    assert_targets(&c_only, &["src/c_only.h"]).await;
    let c_mach = parity_include(
        c_port,
        default_c_port,
        &fx,
        &fx.gen_c,
        USE_C,
        Some(3),
        "mach/port.h",
        Some(false),
        "",
    )
    .await;
    assert_targets(&c_mach, &["osfmk/mach/port.h"]).await;
    let c_shared = parity_include(
        c_port,
        default_c_port,
        &fx,
        &fx.gen_c,
        USE_C,
        Some(4),
        "shared_inc.h",
        Some(true),
        "",
    )
    .await;
    assert_targets(&c_shared, &["alt/shared_inc.h"]).await;
    let c_wrong_line = parity_include(
        c_port,
        default_c_port,
        &fx,
        &fx.gen_c,
        USE_C,
        Some(0),
        "local.h",
        Some(true),
        "",
    )
    .await;
    assert_eq!(
        c_wrong_line["reason"],
        "no indexed include occurrence at this line"
    );
    for (path, line, target, quoted) in [
        (USE_C, Some(0), "local.h", Some(true)),
        (USE_C, Some(3), "shared_inc.h", Some(true)),
        (MAIN_JAVA, Some(1), "com.example.Foo", Some(false)),
    ] {
        parity_include(
            port,
            default_a_port,
            &fx,
            &fx.gen_a,
            path,
            line,
            target,
            quoted,
            "",
        )
        .await;
    }
    let a_local_again = parity_include(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        USE_C,
        Some(0),
        "local.h",
        Some(true),
        "",
    )
    .await;
    assert_targets(&a_local_again, &["src/local.h"]).await;
    let b_local_again = parity_include(
        port,
        default_b_port,
        &fx,
        &fx.gen_b,
        USE_C,
        Some(1),
        "local.h",
        Some(true),
        "",
    )
    .await;
    assert_targets(&b_local_again, &["src/local.h"]).await;

    // Fixed path/pin GET file chain: source + target blobs match captured Git bytes
    // and live dirty post-build modifications are not served.
    for (gen, commit) in [
        (&fx.gen_a, &fx.commit_a),
        (&fx.gen_b, &fx.commit_b),
        (&fx.gen_c, &fx.commit_c),
    ] {
        let read_port = if gen == &fx.gen_c { c_port } else { port };
        let source_file = read_snapshot_file(read_port, USE_C, gen).await;
        let raw_source = fx.raw_blob(gen, USE_C);
        let expected_lines: Vec<&str> = std::str::from_utf8(&raw_source)
            .unwrap()
            .split('\n')
            .collect();
        let actual_lines: Vec<&str> = source_file["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line.as_str().unwrap())
            .collect();
        assert_eq!(
            actual_lines, expected_lines,
            "{gen}: pinned source blob {} {commit}",
            USE_C
        );
        let target_path = if gen == &fx.gen_c {
            "alt/shared_inc.h"
        } else {
            "src/shared_inc.h"
        };
        let target_file = read_snapshot_file(read_port, target_path, gen).await;
        let raw_target = fx.raw_blob(gen, target_path);
        let expected_target_lines: Vec<&str> = std::str::from_utf8(&raw_target)
            .unwrap()
            .split('\n')
            .collect();
        let actual_target_lines: Vec<&str> = target_file["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line.as_str().unwrap())
            .collect();
        assert_eq!(
            actual_target_lines, expected_target_lines,
            "{gen}: target blob {target_path}"
        );
    }
    let live_use = fs::read_to_string(fx.repo.join(USE_C)).unwrap();
    assert!(live_use.contains("dirty_only.h"));
    let captured_c = read_snapshot_file(c_port, USE_C, &fx.gen_c).await;
    assert_ne!(
        captured_c["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line.as_str().unwrap())
            .collect::<Vec<_>>(),
        live_use.as_str().split('\n').collect::<Vec<_>>()
    );

    // Unknown extra query params are ignored with identical bytes.
    let base_url = include_url(
        Some(&fx.gen_a),
        Some(USE_C),
        Some(0),
        Some("local.h"),
        Some(true),
        "",
    );
    let (base_status, _h, base_body) = http_raw(port, "GET", &base_url).await;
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
        assert_eq!(body, base_body, "{extra}");
    }

    // Errors and pin precedence / typed error envelope.
    let errors = [
        (
            include_url(Some(&fx.gen_a), None, None, Some("local.h"), None, ""),
            400,
            "bad_request",
        ),
        (
            include_url(Some(&fx.gen_a), Some(USE_C), None, None, None, ""),
            400,
            "bad_request",
        ),
        (
            include_url(
                Some(&fx.gen_a),
                Some(USE_C),
                None,
                Some("local.h"),
                Some(false),
                "",
            ),
            200,
            "ok",
        ),
        (
            format!("{INCLUDE_ROUTE}?path=src/use.c&target=local.h&line=-1"),
            400,
            "bad_request",
        ),
        (
            format!("{INCLUDE_ROUTE}?path=src/use.c&target=local.h&line=abc"),
            400,
            "bad_request",
        ),
        (
            format!("{INCLUDE_ROUTE}?path=src/use.c&target=local.h&line=4294967296"),
            400,
            "bad_request",
        ),
        (
            format!("{INCLUDE_ROUTE}?path=src/use.c&target=local.h&quoted=maybe"),
            400,
            "bad_request",
        ),
        (
            format!("{INCLUDE_ROUTE}?path=src/use.c&path=src/win.c&target=local.h"),
            400,
            "bad_request",
        ),
        (
            format!("{INCLUDE_ROUTE}?path=src/use.c&target=local.h&target=other.h"),
            400,
            "bad_request",
        ),
        (
            format!("{INCLUDE_ROUTE}?path=src/use.c&target=local.h&line=0&line=1"),
            400,
            "bad_request",
        ),
        (
            include_url(Some("wrong"), Some(USE_C), None, Some("local.h"), None, ""),
            409,
            "snapshot_mismatch",
        ),
        (
            include_url(
                Some(&fx.gen_a),
                Some(USE_C),
                None,
                Some("local.h"),
                None,
                "&origin=",
            ),
            400,
            "bad_request",
        ),
        (
            include_url(
                Some(&fx.gen_a),
                Some(USE_C),
                None,
                Some("local.h"),
                None,
                "&origin=scip-a",
            ),
            400,
            "bad_request",
        ),
        (
            include_url(
                Some(&fx.gen_a),
                Some("src/missing.c"),
                None,
                Some("local.h"),
                None,
                "",
            ),
            404,
            "not_found",
        ),
    ];
    for (target, expected_status, expected_code) in errors {
        let (status, headers, body) = http_raw(port, "GET", &target).await;
        assert_eq!(
            status,
            expected_status,
            "{target}: {:?}",
            String::from_utf8_lossy(&body)
        );
        assert_eq!(
            header_value(&headers, "content-type"),
            Some("application/json")
        );
        let payload: Value = serde_json::from_slice(&body).unwrap();
        if expected_status == 200 {
            assert_include_shape(&payload);
        } else {
            let object = payload.as_object().unwrap();
            let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
            keys.sort_unstable();
            assert_eq!(keys, ["code", "error", "retryable"], "{target}: {payload}");
            assert_eq!(payload["code"], expected_code, "{target}: {payload}");
            assert_eq!(payload["retryable"], false, "{target}: {payload}");
        }
    }
    // Pin precedence: wrong pin wins over origin/path checks; extraction errors
    // and query type errors still occur before handler pin.
    let (status, _headers, body) = http_raw(
        port,
        "GET",
        &include_url(
            Some("wrong"),
            Some(USE_C),
            None,
            Some("local.h"),
            None,
            "&origin=",
        ),
    )
    .await;
    assert_eq!(status, 409, "{:?}", String::from_utf8_lossy(&body));
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["code"],
        "snapshot_mismatch"
    );
    let (status, _headers, body) = http_raw(
        port,
        "GET",
        &include_url(
            Some("wrong"),
            Some("src/missing.c"),
            None,
            Some("local.h"),
            None,
            "",
        ),
    )
    .await;
    assert_eq!(status, 409, "{:?}", String::from_utf8_lossy(&body));
    let (status, _headers, body) = http_raw(
        port,
        "GET",
        &format!("{INCLUDE_ROUTE}?snapshot_id=wrong&path=src/use.c&target=local.h&line=abc"),
    )
    .await;
    assert_eq!(status, 400, "{:?}", String::from_utf8_lossy(&body));
    let (status, _headers, body) = http_raw(
        port,
        "GET",
        &format!("{INCLUDE_ROUTE}?snapshot_id=wrong&target=local.h"),
    )
    .await;
    assert_eq!(status, 400, "{:?}", String::from_utf8_lossy(&body));
    // Bad pins: empty/padded/non-resident/unknown/traversal/CURRENT.
    let load_before = service.registry_status().load_attempts_total;
    let padded_pin = format!(" {} ", fx.gen_a);
    for bad_pin in [
        "",
        "   ",
        padded_pin.as_str(),
        fx.gen_c.as_str(),
        "CURRENT",
        "../gen",
        "/etc/passwd",
        "gen-unknown",
    ] {
        let stats_before = service.admission_stats();
        let url = include_url(Some(bad_pin), Some(USE_C), None, Some("local.h"), None, "");
        let (status, headers, body) = http_raw(port, "GET", &url).await;
        assert_eq!(
            status,
            409,
            "{bad_pin}: {:?}",
            String::from_utf8_lossy(&body)
        );
        assert_eq!(
            header_value(&headers, "content-type"),
            Some("application/json")
        );
        assert_eq!(header_value(&headers, "retry-after"), None);
        let payload: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["code"], "snapshot_mismatch", "{bad_pin}");
        assert_eq!(payload["retryable"], false);
        let stats_after = service.admission_stats();
        assert_eq!(
            stats_after.executions_started_total,
            stats_before.executions_started_total
        );
        assert_eq!(
            stats_after.queue_entries_total,
            stats_before.queue_entries_total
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

    // GET-only default HEAD fallback and 405 on include.
    for target in [
        include_url(
            Some(&fx.gen_a),
            Some(USE_C),
            Some(0),
            Some("local.h"),
            Some(true),
            "",
        ),
        include_url(Some(&fx.gen_a), None, None, Some("local.h"), None, ""),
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
        if header_value(&get_headers, "content-length").is_some() {
            assert_eq!(
                header_value(&head_headers, "content-length"),
                header_value(&get_headers, "content-length")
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
            &include_url(
                Some(&fx.gen_a),
                Some(USE_C),
                None,
                Some("local.h"),
                None,
                "",
            ),
        )
        .await;
        assert_eq!(status, 405, "{method}");
    }

    // Release A then load C and verify pinned C / default C parity already done
    // via default HTTP above, plus pin A now 409 non-resident.
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(service.release_resident(&fx.gen_a).unwrap());
    let (status, _headers, body) = http_raw(
        port,
        "GET",
        &include_url(
            Some(&fx.gen_a),
            Some(USE_C),
            None,
            Some("local.h"),
            None,
            "",
        ),
    )
    .await;
    assert_eq!(status, 409, "{:?}", String::from_utf8_lossy(&body));
    drop(service.pin_generation(&fx.gen_c).unwrap());
    parity_include(
        port,
        default_c_port,
        &fx,
        &fx.gen_c,
        USE_C,
        Some(2),
        "c_only.h",
        Some(true),
        "",
    )
    .await;
    fs::write(fx.index.join("CURRENT"), &fx.current_before).unwrap();
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(c_server).await;
    stop_router(default_a).await;
    stop_router(default_b).await;
    stop_router(default_c).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_include_deadline_constructor_compatibility_and_no_default() {
    let fx = IncludeFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());

    let (normal_port, normal_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(Arc::clone(
            &service,
        )),
    )
    .await;
    let (zero_port, zero_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline(
            Arc::clone(&service),
            Duration::ZERO,
        ),
    )
    .await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let include_url_a = include_url(
        Some(&fx.gen_a),
        Some(USE_C),
        Some(0),
        Some("local.h"),
        Some(true),
        "",
    );
    let (status, normal_payload, _) = parity_get(normal_port, default_a_port, &include_url_a).await;
    assert_eq!(status, 200, "{normal_payload}");
    assert_eq!(
        normal_payload,
        fx.oracle_include(&fx.gen_a, USE_C, Some(0), "local.h", Some(true))
    );
    let search_url = format!(
        "/api/v1/search?q={}&snapshot_id={}",
        query_encode("local"),
        query_encode(&fx.gen_a)
    );
    let (status, normal_search, _) = parity_get(normal_port, default_a_port, &search_url).await;
    assert_eq!(status, 200, "{normal_search}");

    // Explicit zero search deadline only affects search; include/files/symbols/tree normal.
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

    let (status, zero_include, _) = parity_get(zero_port, default_a_port, &include_url_a).await;
    assert_eq!(status, 200, "{zero_include}");
    assert_eq!(zero_include, normal_payload);
    let files_url_a = format!(
        "/api/v1/files?path=local&snapshot_id={}",
        query_encode(&fx.gen_a)
    );
    let (status, zero_files, _) = parity_get(zero_port, default_a_port, &files_url_a).await;
    assert_eq!(status, 200, "{zero_files}");
    let symbols_url_a = format!(
        "/api/v1/symbols?name=local&snapshot_id={}",
        query_encode(&fx.gen_a)
    );
    let (status, zero_symbols, _) = parity_get(zero_port, default_a_port, &symbols_url_a).await;
    assert_eq!(status, 200, "{zero_symbols}");
    let tree_url_a = format!(
        "/api/v1/tree?path=src&depth=1&snapshot_id={}",
        query_encode(&fx.gen_a)
    );
    let (status, zero_tree, _) = parity_get(zero_port, default_a_port, &tree_url_a).await;
    assert_eq!(status, 200, "{zero_tree}");
    let (status, recovered_search, _) = parity_get(normal_port, default_a_port, &search_url).await;
    assert_eq!(status, 200, "{recovered_search}");

    // Previous constructors keep include 404; files/tree zero-deadline variants stay compatible.
    for (label, app) in [
        (
            "old_search_default",
            retained_file_xref_history_refs_blame_search_router(Arc::clone(&service)),
        ),
        (
            "old_search_deadline",
            retained_file_xref_history_refs_blame_search_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
        ),
        (
            "old_symbols_default",
            retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&service)),
        ),
        (
            "old_symbols_deadline",
            retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
        ),
        (
            "old_files_default",
            retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(&service)),
        ),
        (
            "old_files_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
        ),
        (
            "old_tree_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(
                &service,
            )),
        ),
        (
            "old_tree_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
        ),
    ] {
        assert_eq!(
            oneshot_status(app, "GET", &include_url_a).await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
    }
    assert_eq!(
        oneshot_status(
            retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
            "GET",
            &tree_url_a,
        )
        .await,
        StatusCode::OK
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
            retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
            "GET",
            &files_url_a,
        )
        .await,
        StatusCode::OK
    );

    // Include error matrix parity and bad pin zero admission.
    for url in [
        format!("{INCLUDE_ROUTE}?path=src/use.c&target=local.h&line=-1"),
        format!("{INCLUDE_ROUTE}?path=src/use.c&target=local.h&line=abc"),
        format!("{INCLUDE_ROUTE}?path=src/use.c&target=local.h&quoted=maybe"),
        format!("{INCLUDE_ROUTE}?path=src/use.c&path=src/win.c&target=local.h"),
        format!("{INCLUDE_ROUTE}?path=src/use.c&target=local.h&target=other.h"),
        format!("{INCLUDE_ROUTE}?snapshot_id={}&path=src/use.c", fx.gen_a),
        format!(
            "{INCLUDE_ROUTE}?snapshot_id={}&path=src/use.c&target=local.h&origin=scip-a",
            fx.gen_a
        ),
    ] {
        let (status, error, _) = parity_get(zero_port, default_a_port, &url).await;
        assert_error_envelope(status, &error, 400, "bad_request");
    }
    let (status, error, _) = parity_get(
        zero_port,
        default_a_port,
        &include_url(
            Some(&fx.gen_a),
            Some("src/missing.c"),
            None,
            Some("local.h"),
            None,
            "",
        ),
    )
    .await;
    assert_error_envelope(status, &error, 404, "not_found");
    let before_bad_pin = service.admission_stats();
    let bad_pin_url = include_url(
        Some("wrong-pin"),
        Some(USE_C),
        None,
        Some("local.h"),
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

    // No initialized default: no-pin include 503 busy Retry-After 1, zero
    // admission/cold-load; explicit pin works.
    let no_default = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(no_default.pin_generation(&fx.gen_a).unwrap());
    let (no_default_port, no_default_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(Arc::clone(
            &no_default,
        )),
    )
    .await;
    let load_attempts_before = no_default.registry_status().load_attempts_total;
    let (status, headers, error, _) = http_json(
        no_default_port,
        "GET",
        &include_url(None, Some(USE_C), None, Some("local.h"), Some(true), ""),
    )
    .await;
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
    let (status, _headers, pinned_a, _) = http_json(
        no_default_port,
        "GET",
        &include_url(
            Some(&fx.gen_a),
            Some(USE_C),
            None,
            Some("local.h"),
            Some(true),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{pinned_a}");
    assert_include_shape(&pinned_a);
    assert_eq!(pinned_a["snapshot_id"], fx.gen_a);
    let (status, _headers, error, _) = http_json(
        no_default_port,
        "GET",
        &include_url(
            Some("gen_unknown"),
            Some(USE_C),
            None,
            Some("local.h"),
            None,
            "",
        ),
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
async fn retained_http_include_queue_saturation_timeout_queued_rst_and_recovery_over_real_tcp() {
    let fx = IncludeFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(Arc::clone(
            &service,
        )),
    )
    .await;

    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let holder_started = service.admission_stats().executions_started_total;
    let queued_url = include_url(
        None,
        Some(USE_C),
        None,
        Some("shared_inc.h"),
        Some(true),
        "",
    );
    let queued_task = {
        let queued_url = queued_url.clone();
        tokio::spawn(async move { http_json(port, "GET", &queued_url).await })
    };
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "HTTP include request queued",
    )
    .await;
    let (sat_status, sat_headers, sat_error, _) = http_json(
        port,
        "GET",
        &include_url(None, Some(USE_C), None, Some("local.h"), Some(true), ""),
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
    assert_include_shape(&queued_payload);
    assert_eq!(queued_payload["snapshot_id"], fx.gen_a);
    assert_eq!(
        queued_payload,
        fx.oracle_include(&fx.gen_a, USE_C, None, "shared_inc.h", Some(true))
    );
    assert_eq!(service.status().waiting_queued_requests, 0);
    assert_eq!(
        service.admission_stats().executions_started_total,
        holder_started + 1
    );

    let (status, _, unpinned_b, _) = http_json(
        port,
        "GET",
        &include_url(
            None,
            Some(USE_C),
            None,
            Some("shared_inc.h"),
            Some(true),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{unpinned_b}");
    assert_eq!(unpinned_b["snapshot_id"], fx.gen_b);
    assert_eq!(
        unpinned_b,
        fx.oracle_include(&fx.gen_b, USE_C, None, "shared_inc.h", Some(true))
    );
    assert_ne!(
        unpinned_b,
        fx.oracle_include(&fx.gen_a, USE_C, None, "shared_inc.h", Some(true))
    );
    let (status, _, explicit_a, _) = http_json(
        port,
        "GET",
        &include_url(
            Some(&fx.gen_a),
            Some(USE_C),
            None,
            Some("shared_inc.h"),
            Some(true),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{explicit_a}");
    assert_eq!(explicit_a["snapshot_id"], fx.gen_a);
    assert_eq!(explicit_a, queued_payload);

    let prepared_a = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let checkout = prepared_a.acquire_checkout().unwrap();
    let admission_before_no_idle = service.admission_stats();
    let (status, headers, error, _) = http_json(
        port,
        "GET",
        &include_url(
            Some(&fx.gen_a),
            Some(USE_C),
            None,
            Some("local.h"),
            Some(true),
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
    assert!(
        service.admission_stats().executions_never_started_total
            > admission_before_no_idle.executions_never_started_total
    );
    let (status, _, still_b, _) = http_json(
        port,
        "GET",
        &include_url(
            Some(&fx.gen_b),
            Some(USE_C),
            None,
            Some("local.h"),
            Some(true),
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
        &include_url(
            Some(&fx.gen_a),
            Some(USE_C),
            None,
            Some("local.h"),
            Some(true),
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
        include_url(Some(&fx.gen_a), Some(USE_C), None, Some("local.h"), Some(true), "")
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
        "queued RST must never execute blocking include work"
    );
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    wait_admission_idle(&service).await;
    let (status, _, after_rst_b, _) = http_json(
        port,
        "GET",
        &include_url(
            Some(&fx.gen_b),
            Some(USE_C),
            None,
            Some("local.h"),
            Some(true),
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
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline(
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
            &include_url(
                Some(&fx.gen_a),
                Some(USE_C),
                None,
                Some("local.h"),
                Some(true),
                "",
            ),
        ),
    )
    .await
    .expect("queue timeout response must arrive");
    assert_error_envelope(timeout_result.0, &timeout_result.2, 503, "busy");
    assert_eq!(header_value(&timeout_result.1, "retry-after"), Some("1"));
    assert!(
        timeout_result.2["error"]
            .as_str()
            .unwrap()
            .contains("queue exceeded"),
        "{}",
        timeout_result.2
    );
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
        &include_url(
            Some(&fx.gen_b),
            Some(USE_C),
            None,
            Some("local.h"),
            Some(true),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{timeout_b}");
    assert_eq!(timeout_b["snapshot_id"], fx.gen_b);

    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    assert_eq!(timeout_service.history_stats().active_sessions, 0);
    assert_eq!(timeout_service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(timeout_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_include_body_gate_head_direct_drop_and_rst_ownership_release() {
    let fx = IncludeFixture::new();
    let held_url = include_url(
        Some(&fx.gen_a),
        Some(USE_C),
        Some(0),
        Some("local.h"),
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
    let app = retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(
        Arc::clone(&service),
    )
    .layer(axum::middleware::from_fn_with_state(
        gate.clone(),
        gate_include_body_first_frame,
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
        fx.oracle_include(&fx.gen_a, USE_C, Some(0), "local.h", Some(true))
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
        .expect("gated include response must produce its first real body frame");
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.executing_now, 0);
    assert_eq!(stats.available_permits, 1);
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();

    let (status, _, b_payload, _) = http_json(
        port,
        "GET",
        &include_url(
            None,
            Some(USE_C),
            None,
            Some("shared_inc.h"),
            Some(true),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(b_payload["snapshot_id"], fx.gen_b);
    assert_eq!(
        b_payload,
        fx.oracle_include(&fx.gen_b, USE_C, None, "shared_inc.h", Some(true))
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
    .expect("draining gated include response must complete")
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
        "A release after gated include body drain",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, c_payload, _) = http_json(
        port,
        "GET",
        &include_url(
            Some(&fx.gen_c),
            Some(USE_C),
            Some(2),
            Some("c_only.h"),
            Some(true),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{c_payload}");
    assert_eq!(c_payload["snapshot_id"], fx.gen_c);
    assert_eq!(
        c_payload,
        fx.oracle_include(&fx.gen_c, USE_C, Some(2), "c_only.h", Some(true))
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
    let direct_app =
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline(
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
        &include_url(
            Some(&fx.gen_c),
            Some(USE_C),
            Some(2),
            Some("c_only.h"),
            Some(true),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{direct_c}");
    assert_eq!(direct_c["snapshot_id"], fx.gen_c);
    assert_eq!(
        direct_c,
        fx.oracle_include(&fx.gen_c, USE_C, Some(2), "c_only.h", Some(true))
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
    let rst_app = retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(
        Arc::clone(&rst_service),
    )
    .layer(axum::middleware::from_fn_with_state(
        rst_gate.clone(),
        gate_include_body_first_frame,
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
        .expect("round2 gated include response must produce first body frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger client RST at include body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, rst_c, _) = http_json(
        rst_port,
        "GET",
        &include_url(
            Some(&fx.gen_c),
            Some(USE_C),
            Some(2),
            Some("c_only.h"),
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
