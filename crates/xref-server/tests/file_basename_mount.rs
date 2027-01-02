//! HTTP mount selector tests for `GET /api/v1/files/basename` (#300).
//!
//! Real `.repo` multi-mount Git fixtures (same project name, parent/nested and
//! near-neighbor mounts, NFC/NFD/space/`+`/`%` mounts, fixed A/B generations,
//! subset/unsupported/plain catalogs), actual TCP default and opt-in retained
//! routers, independent raw `git ls-tree` path/size oracle plus #278 library
//! work oracle, global unscoped Top-K negative control, strict query/error/
//! pin-priority matrices, and synthetic 10k/100k high-duplicate bounded work.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use rusqlite::Connection;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    BasenameMountTopKWork, Searcher, SearcherPool, DEFAULT_BASENAME_LIMIT, MAX_BASENAME_LIMIT,
};
use xref_index::RetainedPoolRegistryOptions;
use xref_server::{
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router,
    FileHistoryPagesOptions, RetainedService, RetainedServiceOptions,
};

const MOUNT_PARENT: &str = "a";
const MOUNT_NESTED: &str = "a/tools";
const MOUNT_SIBLING: &str = "a2";
const MOUNT_NFC: &str = "z café+100% 空格";
const MOUNT_NFD: &str = "z cafe\u{0301}+50% 空格";
const ALL_MOUNTS: [&str; 5] = [
    MOUNT_PARENT,
    MOUNT_NESTED,
    MOUNT_SIBLING,
    MOUNT_NFD,
    MOUNT_NFC,
];

// Fixed deterministic fixture SHAs (same fixture as #278): fixed identities,
// timestamps, branches, LF contents and core.autocrlf=false.
const PARENT_INITIAL_SHA: &str = "9d5970fd79219ff6514125beec72cabbaccdeec9";
const PARENT_A_SHA: &str = "704cd066fd10b569b16e93b3a75667843437289a";
const NESTED_A_SHA: &str = "edcb23064cb4bdce003813ee2744cc181f6a28fe";
const SIBLING_A_SHA: &str = "1afc5894f9c229dbf259ba3504eb7c054869484a";
const NFC_A_SHA: &str = "e4e3b01e047a02dec1a8c8c3d37ae34276134133";
const NFD_A_SHA: &str = "0c3605a0c56a84febf57ff2d3d8a16882b41b36a";
const NFC_B_SHA: &str = "2195519ccab24c70a403ab2294f439db464fc64e";

const CONTENT: &str = "int fixture(void) { return 1; }\n";

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn git_output(root: &Path, args: &[&str]) -> Vec<u8> {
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
    output.stdout
}

fn git(root: &Path, args: &[&str]) -> String {
    String::from_utf8_lossy(&git_output(root, args))
        .trim()
        .to_string()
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

fn git_config_args() -> [&'static str; 10] {
    [
        "-c",
        "user.name=Mount Basename Test",
        "-c",
        "user.email=mount-basename@example.test",
        "-c",
        "core.autocrlf=false",
        "-c",
        "core.precomposeunicode=false",
        "-c",
        "commit.gpgsign=false",
    ]
}

fn git_add_all(root: &Path) {
    let mut args = git_config_args().to_vec();
    args.extend(["-c", "core.ignorecase=false", "add", "-A"]);
    git(root, &args);
}

fn commit_all(root: &Path, message: &str, timestamp: u64) -> String {
    git_add_all(root);
    let mut args = git_config_args().to_vec();
    args.extend(["commit", "-q", "-m", message]);
    let date = format!("{timestamp} +0000");
    git_with_env(
        root,
        &args,
        &[("GIT_AUTHOR_DATE", &date), ("GIT_COMMITTER_DATE", &date)],
    );
    git(root, &["rev-parse", "HEAD"]).to_lowercase()
}

fn init_git_mount(
    root: &Path,
    mount: &str,
    branch: &str,
    timestamp: u64,
    files: &[(String, String)],
    message: &str,
) -> String {
    let mount_dir = root.join(mount);
    fs::create_dir_all(&mount_dir).unwrap();
    for (rel, content) in files {
        write(&mount_dir, rel, content);
    }
    git(&mount_dir, &["init", "-q"]);
    git(&mount_dir, &["config", "core.autocrlf", "false"]);
    git(&mount_dir, &["config", "core.precomposeunicode", "false"]);
    git(&mount_dir, &["config", "core.ignorecase", "false"]);
    git(&mount_dir, &["config", "core.quotepath", "false"]);
    git(&mount_dir, &["config", "commit.gpgsign", "false"]);
    git(
        &mount_dir,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
    );
    commit_all(&mount_dir, message, timestamp)
}

fn shared_files(dir_prefix: &str, count: usize) -> Vec<(String, String)> {
    (0..count)
        .map(|index| {
            (
                format!("{dir_prefix}/{index:03}/shared.c"),
                CONTENT.to_string(),
            )
        })
        .collect()
}

fn target_nfc_files() -> Vec<(String, String)> {
    let mut files = Vec::new();
    files.extend(shared_files("shared", 25));
    for index in 0..101 {
        files.push((format!("many/{index:03}/k.c"), CONTENT.to_string()));
    }
    for index in 0..100 {
        files.push((
            format!("exact100/{index:03}/exact100.c"),
            CONTENT.to_string(),
        ));
    }
    for index in 0..101 {
        files.push((format!("over100/{index:03}/over100.c"), CONTENT.to_string()));
    }
    for index in 0..20 {
        files.push((format!("exact20/{index:02}/exact20.c"), CONTENT.to_string()));
    }
    for index in 0..21 {
        files.push((format!("over20/{index:02}/over20.c"), CONTENT.to_string()));
    }
    files.push(("one/only.c".to_string(), CONTENT.to_string()));
    for index in 0..2 {
        files.push((format!("two/{index:02}/two.c"), CONTENT.to_string()));
    }
    for path in [
        "case_upper/Case.c",
        "case_lower/case.c",
        "nfc/café.c",
        "nfd/cafe\u{0301}.c",
        "special/a+b%20 空格.c",
        "special/100%_literal.c",
        "src/same_rel.c",
        "src/target_only.c",
    ] {
        files.push((path.to_string(), CONTENT.to_string()));
    }
    files
}

fn manifest_xml() -> String {
    let mut xml = String::from("<manifest>\n");
    for mount in ALL_MOUNTS {
        xml.push_str(&format!(
            "  <project name=\"shared/project\" path=\"{mount}\" revision=\"declared/{mount}\"/>\n"
        ));
    }
    xml.push_str("</manifest>\n");
    xml
}

struct Fixture {
    base: tempfile::TempDir,
    root: PathBuf,
    idx: PathBuf,
    generation_a: String,
    generation_b: Option<String>,
    commits_a: BTreeMap<&'static str, String>,
    commits_b: BTreeMap<&'static str, String>,
}

impl Fixture {
    fn mount_dir(&self, mount: &str) -> PathBuf {
        self.root.join(mount)
    }

    fn searcher_a(&self) -> Searcher {
        Searcher::open_generation(&self.root, &self.idx, &self.generation_a).unwrap()
    }

    fn searcher_b(&self) -> Searcher {
        let generation_b = self.generation_b.as_deref().expect("build B first");
        Searcher::open_generation(&self.root, &self.idx, generation_b).unwrap()
    }

    fn advance_target_to_b(&mut self) -> String {
        let target = self.mount_dir(MOUNT_NFC);
        fs::remove_file(target.join("one/only.c")).unwrap();
        write(&target, "shared/025/shared.c", CONTENT);
        write(&target, "b_only/b_only.c", CONTENT);
        let commit_b = commit_all(&target, "target B", 1700000400);
        self.commits_b.insert(MOUNT_NFC, commit_b.clone());
        let report = build_index(&IndexOptions::new(&self.root, &self.idx)).unwrap();
        assert!(!report.noop, "target change must publish generation B");
        assert_ne!(report.generation, self.generation_a);
        self.generation_b = Some(report.generation.clone());
        commit_b
    }

    fn make_dirty(&self) {
        let target = self.mount_dir(MOUNT_NFC);
        write(&target, "dirty/untracked.c", CONTENT);
        write(&target, "src/same_rel.c", "int dirty(void) { return 9; }\n");
    }
}

fn fixture() -> Fixture {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("workspace");
    let idx = base.path().join("index");
    fs::create_dir_all(&root).unwrap();
    write(&root, ".repo/manifest.xml", &manifest_xml());

    let parent_dir = root.join(MOUNT_PARENT);
    let mut parent_files = shared_files("shared", 30);
    for path in [
        "src/same_rel.c",
        "parent_special/a+b%20 空格.c",
        "parent_special/other_only.c",
    ] {
        parent_files.push((path.to_string(), CONTENT.to_string()));
    }
    let parent_initial = init_git_mount(
        &root,
        MOUNT_PARENT,
        "actual-a",
        1700000100,
        &parent_files,
        "initial",
    );
    assert_eq!(parent_initial, PARENT_INITIAL_SHA);
    let nested_a = init_git_mount(
        &root,
        MOUNT_NESTED,
        "actual-tools",
        1700000101,
        &[
            ("src/same_rel.c".to_string(), CONTENT.to_string()),
            ("src/shared.c".to_string(), CONTENT.to_string()),
            ("src/nested_only.c".to_string(), CONTENT.to_string()),
        ],
        "initial",
    );
    assert_eq!(nested_a, NESTED_A_SHA);
    git(&parent_dir, &["add", "tools"]);
    let parent_a = commit_all(&parent_dir, "record nested gitlink", 1700000102);
    assert_eq!(parent_a, PARENT_A_SHA);

    let sibling_a = init_git_mount(
        &root,
        MOUNT_SIBLING,
        "actual-a2",
        1700000103,
        &[
            ("src/same_rel.c".to_string(), CONTENT.to_string()),
            ("src/shared.c".to_string(), CONTENT.to_string()),
        ],
        "initial",
    );
    assert_eq!(sibling_a, SIBLING_A_SHA);
    let nfc_a = init_git_mount(
        &root,
        MOUNT_NFC,
        "actual-nfc",
        1700000104,
        &target_nfc_files(),
        "initial",
    );
    assert_eq!(nfc_a, NFC_A_SHA);
    let nfd_a = init_git_mount(
        &root,
        MOUNT_NFD,
        "actual-nfd",
        1700000105,
        &[
            ("src/same_rel.c".to_string(), CONTENT.to_string()),
            ("src/mount_nfd.c".to_string(), CONTENT.to_string()),
        ],
        "initial",
    );
    assert_eq!(nfd_a, NFD_A_SHA);

    let report = build_index(&IndexOptions::new(&root, &idx)).unwrap();
    assert!(!report.noop);
    let mut commits_a = BTreeMap::new();
    commits_a.insert(MOUNT_PARENT, parent_a);
    commits_a.insert(MOUNT_NESTED, nested_a);
    commits_a.insert(MOUNT_SIBLING, sibling_a);
    commits_a.insert(MOUNT_NFC, nfc_a.clone());
    commits_a.insert(MOUNT_NFD, nfd_a);
    let mut commits_b = commits_a.clone();
    commits_b.insert(MOUNT_NFC, nfc_a);
    Fixture {
        base,
        root,
        idx,
        generation_a: report.generation,
        generation_b: None,
        commits_a,
        commits_b,
    }
}

fn raw_git_files(mount_dir: &Path, mount: &str, commit: &str) -> Vec<(String, u64)> {
    let output = git_output(
        mount_dir,
        &["ls-tree", "-r", "-z", "--long", "--full-tree", commit],
    );
    let mut files = Vec::new();
    for record in output.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let tab = record
            .iter()
            .position(|byte| *byte == b'\t')
            .expect("ls-tree record has tab");
        let header = String::from_utf8(record[..tab].to_vec()).unwrap();
        let fields: Vec<&str> = header.split_whitespace().collect();
        assert!(fields.len() >= 4, "unexpected ls-tree header: {header:?}");
        if fields[1] != "blob" {
            continue; // nested gitlink entry
        }
        let size: u64 = fields[3].parse().unwrap();
        let repo_rel = String::from_utf8(record[tab + 1..].to_vec()).unwrap();
        files.push((format!("{mount}/{repo_rel}"), size));
    }
    files
}

fn oracle_files(
    fx: &Fixture,
    commits: &BTreeMap<&'static str, String>,
    mounts: &[&'static str],
) -> Vec<(String, u64)> {
    let mut files = Vec::new();
    for mount in mounts {
        let commit = commits
            .get(mount)
            .unwrap_or_else(|| panic!("missing commit for {mount}"));
        files.extend(raw_git_files(&fx.mount_dir(mount), mount, commit));
    }
    files
}

fn longest_owner<'a>(path: &str, mounts: &[&'a str]) -> Option<&'a str> {
    let mut best: Option<&'a str> = None;
    for mount in mounts {
        if (path == *mount
            || path
                .strip_prefix(mount)
                .is_some_and(|rest| rest.starts_with('/')))
            && best
                .map(|current| mount.len() > current.len())
                .unwrap_or(true)
        {
            best = Some(mount);
        }
    }
    best
}

fn expected_raw_files(
    files: &[(String, u64)],
    mounts: &[&str],
    mount: &str,
    basename: &str,
    limit: usize,
) -> (Vec<String>, bool, usize) {
    let mut matches: Vec<(String, u64)> = files
        .iter()
        .filter(|(path, _)| {
            longest_owner(path, mounts) == Some(mount)
                && path.rsplit('/').next().unwrap_or(path.as_str()) == basename
        })
        .cloned()
        .collect();
    matches.sort_by(|a, b| a.0.cmp(&b.0));
    let total = matches.len();
    let truncated = total > limit;
    matches.truncate(limit);
    (
        matches.into_iter().map(|(path, _)| path).collect(),
        truncated,
        total,
    )
}

fn binary_search_probes(sorted: &[&str], target: &str) -> (bool, usize) {
    let mut lo = 0usize;
    let mut hi = sorted.len();
    let mut probes = 0usize;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        probes += 1;
        match sorted[mid].cmp(target) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => return (true, probes),
        }
    }
    (false, probes)
}

fn expected_selector_probes(
    catalog_mounts: &[&str],
    selected_mounts: Option<&[&str]>,
    mount: &str,
) -> usize {
    let mut probes = 0usize;
    if let Some(selected) = selected_mounts {
        let mut sorted = selected.to_vec();
        sorted.sort();
        let (found, count) = binary_search_probes(&sorted, mount);
        assert!(found, "selected oracle must contain {mount:?}");
        probes += count;
    }
    let mut sorted = catalog_mounts.to_vec();
    sorted.sort();
    let (found, count) = binary_search_probes(&sorted, mount);
    assert!(found, "catalog oracle must contain {mount:?}");
    probes + count
}

fn work_json(work: &BasenameMountTopKWork) -> Value {
    json!({
        "algorithm": work.algorithm,
        "selector_validation_probes": work.selector_validation_probes,
        "mount_scope_lookups": work.mount_scope_lookups,
        "bucket_lookups": work.bucket_lookups,
        "ownership_checks": work.ownership_checks,
        "candidate_entries_accessed": work.candidate_entries_accessed,
        "path_comparisons": work.path_comparisons,
        "entries_returned": work.entries_returned,
    })
}

fn files_json(entries: &[xref_index::search::BasenameEntry]) -> Vec<Value> {
    entries
        .iter()
        .map(|entry| {
            json!({
                "path": &entry.path,
                "lang": &entry.lang,
                "size": entry.size,
                "mtime": entry.mtime,
            })
        })
        .collect()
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

fn basename_mount_url(
    snapshot: Option<&str>,
    basename: Option<&str>,
    limit: Option<&str>,
    mount: Option<&str>,
) -> String {
    let mut parts = Vec::new();
    if let Some(snapshot) = snapshot {
        parts.push(format!("snapshot_id={}", query_encode(snapshot)));
    }
    if let Some(basename) = basename {
        parts.push(format!("basename={}", query_encode(basename)));
    }
    if let Some(limit) = limit {
        parts.push(format!("limit={limit}"));
    }
    if let Some(mount) = mount {
        parts.push(format!("mount={}", query_encode(mount)));
    }
    format!("/api/v1/files/basename?{}", parts.join("&"))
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
    for forbidden in ["files", "work", "mount"] {
        assert!(object.get(forbidden).is_none(), "{body}");
    }
}

fn assert_safe_error(body: &Value, forbidden: &[&str]) {
    let text = body.to_string();
    for needle in forbidden {
        assert!(
            !text.contains(needle),
            "error leaked forbidden {needle:?}: {body}"
        );
    }
}

async fn assert_http_error(
    port: u16,
    target: &str,
    expected_status: u16,
    expected_code: &str,
    forbidden: &[&str],
) -> Value {
    let (status, _headers, body, _raw) = http_json(port, "GET", target).await;
    assert_error_envelope(status, &body, expected_status, expected_code);
    assert_safe_error(&body, forbidden);
    body
}

async fn start_router(app: Router) -> (u16, tokio::task::JoinHandle<()>) {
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

async fn start_default_router(
    index: &Path,
    generation: &str,
) -> (u16, tokio::task::JoinHandle<()>) {
    let pool = SearcherPool::open_generation(index, generation, 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    start_router(app).await
}

fn copy_dir_all(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_all(&path, &target);
        } else {
            fs::copy(&path, &target).unwrap();
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn assert_scoped_http_url(
    port: u16,
    url: &str,
    searcher: &Searcher,
    raw_files: &[(String, u64)],
    catalog_mounts: &[&str],
    selected_mounts: Option<&[&str]>,
    requested_snapshot_id: &str,
    pin: &str,
    mount: &str,
    requested_mount: &str,
    basename: &str,
    requested_basename: &str,
    raw_limit: Option<&str>,
    label: &str,
) -> Value {
    let effective_limit = match raw_limit {
        None => DEFAULT_BASENAME_LIMIT,
        Some(raw) => raw
            .parse::<usize>()
            .unwrap_or_else(|_| panic!("{label}: invalid oracle raw limit {raw:?}")),
    };
    let library_limit = if raw_limit.is_none() {
        None
    } else {
        Some(effective_limit)
    };
    let oracle = searcher
        .file_basename_top_k_in_mount(pin, mount, basename, library_limit)
        .unwrap_or_else(|error| panic!("{label}: library oracle failed: {error}"));
    let probes = expected_selector_probes(catalog_mounts, selected_mounts, mount);
    assert_eq!(
        oracle.work.selector_validation_probes, probes,
        "{label}: library selector probes must match independent binary-search oracle"
    );
    assert_eq!(
        oracle.work.algorithm, "sorted_basename_mount_bucket_lookup",
        "{label}"
    );
    assert_eq!(oracle.work.mount_scope_lookups, 1, "{label}");
    assert_eq!(oracle.work.bucket_lookups, 1, "{label}");
    assert_eq!(oracle.work.ownership_checks, 0, "{label}");
    assert_eq!(oracle.work.path_comparisons, 0, "{label}");
    assert_eq!(
        oracle.work.entries_returned,
        oracle.entries.len(),
        "{label}"
    );
    let expected_accessed = if oracle.truncated {
        effective_limit + 1
    } else {
        oracle.entries.len()
    };
    assert_eq!(
        oracle.work.candidate_entries_accessed, expected_accessed,
        "{label}"
    );
    assert!(
        oracle.work.candidate_entries_accessed <= effective_limit + 1,
        "{label}"
    );
    let expected = json!({
        "snapshot_id": &oracle.snapshot_id,
        "mount": &oracle.mount,
        "basename": &oracle.basename,
        "limit": oracle.limit,
        "files": files_json(&oracle.entries),
        "truncated": oracle.truncated,
        "work": work_json(&oracle.work),
    });
    let (status, headers, payload, raw) = http_json(port, "GET", url).await;
    assert_eq!(status, 200, "{label} {url}: {payload}");
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json"),
        "{label}"
    );
    assert_eq!(
        header_value(&headers, "content-length"),
        Some(raw.len().to_string().as_str()),
        "{label}"
    );
    let object = payload
        .as_object()
        .unwrap_or_else(|| panic!("{label}: not object: {payload}"));
    let keys: BTreeSet<&str> = object.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "snapshot_id",
            "mount",
            "basename",
            "limit",
            "files",
            "truncated",
            "work"
        ]
        .into_iter()
        .collect::<BTreeSet<_>>(),
        "{label}: closed seven-field explicit-mount response"
    );
    assert_eq!(
        payload, expected,
        "{label}: HTTP must equal #278 library oracle"
    );
    assert_eq!(payload["snapshot_id"], requested_snapshot_id, "{label}");
    assert_eq!(payload["mount"], requested_mount, "{label}");
    assert_eq!(payload["basename"], requested_basename, "{label}");
    assert_eq!(payload["limit"], effective_limit, "{label}");
    let work = &payload["work"];
    assert_eq!(work["selector_validation_probes"], probes, "{label}");
    assert!(work["selector_validation_probes"].as_u64().unwrap() > 0);
    assert_eq!(work["mount_scope_lookups"], 1, "{label}");
    assert_eq!(work["bucket_lookups"], 1, "{label}");
    assert_eq!(work["ownership_checks"], 0, "{label}");
    assert_eq!(work["path_comparisons"], 0, "{label}");
    assert_eq!(work["entries_returned"], oracle.entries.len(), "{label}");
    assert_eq!(
        work["candidate_entries_accessed"], expected_accessed,
        "{label}"
    );
    // Independent raw Git ls-tree path/size oracle.
    let (expected_paths, expected_truncated, _total) =
        expected_raw_files(raw_files, catalog_mounts, mount, basename, effective_limit);
    let actual_paths: Vec<String> = payload["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(actual_paths, expected_paths, "{label}: raw Git path oracle");
    assert_eq!(payload["truncated"], expected_truncated, "{label}");
    for entry in payload["files"].as_array().unwrap() {
        let path = entry["path"].as_str().unwrap();
        let expected_size = raw_files
            .iter()
            .find(|(raw_path, _)| raw_path == path)
            .unwrap_or_else(|| panic!("{label}: missing raw Git path {path}"))
            .1;
        assert_eq!(entry["size"], expected_size, "{label}: raw Git size {path}");
    }
    payload
}

#[allow(clippy::too_many_arguments)]
async fn assert_scoped_http(
    port: u16,
    searcher: &Searcher,
    raw_files: &[(String, u64)],
    catalog_mounts: &[&str],
    selected_mounts: Option<&[&str]>,
    pin: &str,
    mount: &str,
    basename: &str,
    raw_limit: Option<&str>,
    label: &str,
) -> Value {
    let url = basename_mount_url(Some(pin), Some(basename), raw_limit, Some(mount));
    assert_scoped_http_url(
        port,
        &url,
        searcher,
        raw_files,
        catalog_mounts,
        selected_mounts,
        pin,
        pin,
        mount,
        mount,
        basename,
        basename,
        raw_limit,
        label,
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn default_http_mount_basename_real_git_ab_oracle_work_and_errors() {
    let mut fx = fixture();
    let commit_b = fx.advance_target_to_b();
    assert_eq!(commit_b, NFC_B_SHA);
    let gen_a = fx.generation_a.clone();
    let gen_b = fx.generation_b.clone().unwrap();
    assert_eq!(fx.commits_a[MOUNT_NFC], NFC_A_SHA);
    assert_eq!(fx.commits_b[MOUNT_NFC], NFC_B_SHA);
    let files_a = oracle_files(&fx, &fx.commits_a, &ALL_MOUNTS);
    let files_b = oracle_files(&fx, &fx.commits_b, &ALL_MOUNTS);
    let searcher_a = fx.searcher_a();
    let searcher_b = fx.searcher_b();
    assert_eq!(
        searcher_b.directory_index_stats().mount_basename_file_links,
        searcher_b.file_count()
    );

    // Explicit capture subset index and unsupported/plain catalogs.
    let subset_idx = fx.base.path().join("index-subset");
    let mut opts = IndexOptions::new(&fx.root, &subset_idx);
    opts.selected_mounts = Some(vec![MOUNT_NFC.to_string(), MOUNT_NESTED.to_string()]);
    let subset_report = build_index(&opts).unwrap();
    let subset_gen = subset_report.generation.clone();
    let subset_manifest: Value = serde_json::from_slice(
        &fs::read(
            subset_idx
                .join("generations")
                .join(&subset_gen)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        subset_manifest["workspace_repositories"]["selection"]["selected_mounts"],
        json!([MOUNT_NESTED, MOUNT_NFC])
    );
    let subset_mounts = [MOUNT_NESTED, MOUNT_NFC];
    let files_subset = oracle_files(&fx, &fx.commits_b, &subset_mounts);
    let subset_searcher = Searcher::open_generation(&fx.root, &subset_idx, &subset_gen).unwrap();

    let unsupported_idx = fx.base.path().join("index-unsupported");
    copy_dir_all(&fx.idx, &unsupported_idx);
    let unsupported_manifest_path = unsupported_idx
        .join("generations")
        .join(&gen_b)
        .join("manifest.json");
    let mut unsupported_manifest: Value =
        serde_json::from_slice(&fs::read(&unsupported_manifest_path).unwrap()).unwrap();
    unsupported_manifest["workspace_repositories"]["unexpected_internal_field"] = Value::from(true);
    fs::write(
        &unsupported_manifest_path,
        serde_json::to_vec_pretty(&unsupported_manifest).unwrap(),
    )
    .unwrap();

    let plain_root = fx.base.path().join("plain-root");
    let plain_idx = fx.base.path().join("plain-index");
    write(&plain_root, "src/main.c", CONTENT);
    let plain_report = build_index(&IndexOptions::new(&plain_root, &plain_idx)).unwrap();
    let plain_gen = plain_report.generation.clone();

    let (port_a, server_a) = start_default_router(&fx.idx, &gen_a).await;
    let (port_b, server_b) = start_default_router(&fx.idx, &gen_b).await;
    let (subset_port, subset_server) = start_default_router(&subset_idx, &subset_gen).await;
    let (unsupported_port, unsupported_server) =
        start_default_router(&unsupported_idx, &gen_b).await;
    let (plain_port, plain_server) = start_default_router(&plain_idx, &plain_gen).await;

    // Global unscoped K negative control: all 20 rows are in other mount `a`
    // while scoped target still returns its own true first K.
    let unscoped_url = basename_mount_url(Some(&gen_b), Some("shared.c"), Some("20"), None);
    let (status, _headers, global, _raw) = http_json(port_b, "GET", &unscoped_url).await;
    assert_eq!(status, 200, "{global}");
    let global_keys: BTreeSet<&str> = global
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        global_keys,
        ["snapshot_id", "basename", "limit", "files", "truncated"]
            .into_iter()
            .collect::<BTreeSet<_>>()
    );
    let global_library = searcher_b
        .file_basename_top_k("shared.c", Some(20))
        .unwrap();
    assert_eq!(
        global_library.work.algorithm,
        "sorted_basename_bucket_lookup"
    );
    assert_eq!(global_library.work.bucket_lookups, 1);
    assert_eq!(global_library.work.path_comparisons, 0);
    assert_eq!(global_library.work.candidate_entries_accessed, 21);
    let expected_global = json!({
        "snapshot_id": &gen_b,
        "basename": "shared.c",
        "limit": 20,
        "files": files_json(&global_library.entries),
        "truncated": global_library.truncated,
    });
    assert_eq!(global, expected_global);
    assert_eq!(global["files"].as_array().unwrap().len(), 20);
    assert_eq!(global["truncated"], true);
    assert!(global["files"]
        .as_array()
        .unwrap()
        .iter()
        .all(|entry| entry["path"].as_str().unwrap().starts_with("a/shared/")));
    let default_unscoped = searcher_b.file_basename_top_k("shared.c", None).unwrap();
    assert_eq!(default_unscoped.limit, DEFAULT_BASENAME_LIMIT);
    assert_eq!(default_unscoped.work.candidate_entries_accessed, 21);

    // Default/min/max K, exact K/K+1/no-hit, leading zeros and per-mount
    // isolation on fixed generation A against raw Git and #278 library oracle.
    for (basename, raw_limit, entries, truncated, accessed) in [
        ("shared.c", None, 20usize, true, 21usize),
        ("shared.c", Some("1"), 1, true, 2),
        ("shared.c", Some("100"), 25, false, 25),
        ("exact20.c", None, 20, false, 20),
        ("over20.c", Some("20"), 20, true, 21),
        ("k.c", Some("1"), 1, true, 2),
        ("k.c", Some("20"), 20, true, 21),
        ("k.c", Some("100"), 100, true, 101),
        ("exact100.c", Some("100"), 100, false, 100),
        ("over100.c", Some("100"), 100, true, 101),
        ("only.c", None, 1, false, 1),
        ("two.c", Some("1"), 1, true, 2),
        ("missing.c", None, 0, false, 0),
        ("other_only.c", None, 0, false, 0),
    ] {
        let label = format!("A target {basename:?} limit={raw_limit:?}");
        let payload = assert_scoped_http(
            port_a,
            &searcher_a,
            &files_a,
            &ALL_MOUNTS,
            None,
            &gen_a,
            MOUNT_NFC,
            basename,
            raw_limit,
            &label,
        )
        .await;
        assert_eq!(
            payload["files"].as_array().unwrap().len(),
            entries,
            "{label}"
        );
        assert_eq!(payload["truncated"], truncated, "{label}");
        assert_eq!(
            payload["work"]["candidate_entries_accessed"], accessed,
            "{label}"
        );
        assert!(
            payload["work"]["candidate_entries_accessed"]
                .as_u64()
                .unwrap()
                <= payload["limit"].as_u64().unwrap() + 1,
            "{label}"
        );
    }
    let leading = assert_scoped_http(
        port_a,
        &searcher_a,
        &files_a,
        &ALL_MOUNTS,
        None,
        &gen_a,
        MOUNT_NFC,
        "exact100.c",
        Some("000100"),
        "leading zero max K",
    )
    .await;
    assert_eq!(leading["limit"], MAX_BASENAME_LIMIT);
    assert_eq!(leading["files"].as_array().unwrap().len(), 100);
    // Generation B target has 26 shared.c rows and added/removed files.
    let shared_b = assert_scoped_http(
        port_b,
        &searcher_b,
        &files_b,
        &ALL_MOUNTS,
        None,
        &gen_b,
        MOUNT_NFC,
        "shared.c",
        Some("100"),
        "B target shared.c K=100",
    )
    .await;
    assert_eq!(shared_b["files"].as_array().unwrap().len(), 26);
    assert_eq!(shared_b["truncated"], false);
    let b_only = assert_scoped_http(
        port_b,
        &searcher_b,
        &files_b,
        &ALL_MOUNTS,
        None,
        &gen_b,
        MOUNT_NFC,
        "b_only.c",
        None,
        "B target b_only.c",
    )
    .await;
    assert_eq!(b_only["files"].as_array().unwrap().len(), 1);
    let only_b = assert_scoped_http(
        port_b,
        &searcher_b,
        &files_b,
        &ALL_MOUNTS,
        None,
        &gen_b,
        MOUNT_NFC,
        "only.c",
        None,
        "B target removed only.c",
    )
    .await;
    assert_eq!(only_b["files"].as_array().unwrap().len(), 0);

    // Every mount isolates exact longest-boundary ownership (parent/nested/
    // sibling/NFC/NFD/space/+/%%) with real A/B snapshots.
    for mount in ALL_MOUNTS {
        for (pin, searcher, files, port) in [
            (&gen_a, &searcher_a, &files_a, port_a),
            (&gen_b, &searcher_b, &files_b, port_b),
        ] {
            let payload = assert_scoped_http(
                port,
                searcher,
                files,
                &ALL_MOUNTS,
                None,
                pin,
                mount,
                "shared.c",
                Some("100"),
                &format!("mount {mount:?} gen {pin}"),
            )
            .await;
            if mount == MOUNT_NFD {
                assert!(
                    payload["files"].as_array().unwrap().is_empty(),
                    "NFD mount has no shared.c"
                );
            } else if mount != MOUNT_NFC {
                assert!(
                    !payload["files"].as_array().unwrap().is_empty(),
                    "mount {mount:?} has shared.c"
                );
            }
            for entry in payload["files"].as_array().unwrap() {
                let path = entry["path"].as_str().unwrap();
                assert_eq!(longest_owner(path, &ALL_MOUNTS), Some(mount), "{path}");
            }
        }
    }
    // Literal basenames: case, NFC/NFD, spaces, +, %% and underscore/star.
    for (basename, expected_paths) in [
        ("Case.c", vec![format!("{MOUNT_NFC}/case_upper/Case.c")]),
        ("case.c", vec![format!("{MOUNT_NFC}/case_lower/case.c")]),
        ("café.c", vec![format!("{MOUNT_NFC}/nfc/café.c")]),
        (
            "cafe\u{0301}.c",
            vec![format!("{MOUNT_NFC}/nfd/cafe\u{0301}.c")],
        ),
        (
            "a+b%20 空格.c",
            vec![format!("{MOUNT_NFC}/special/a+b%20 空格.c")],
        ),
        (
            "100%_literal.c",
            vec![format!("{MOUNT_NFC}/special/100%_literal.c")],
        ),
        ("same_rel.c", vec![format!("{MOUNT_NFC}/src/same_rel.c")]),
    ] {
        let payload = assert_scoped_http(
            port_a,
            &searcher_a,
            &files_a,
            &ALL_MOUNTS,
            None,
            &gen_a,
            MOUNT_NFC,
            basename,
            Some("20"),
            &format!("literal {basename:?}"),
        )
        .await;
        let paths: Vec<String> = payload["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["path"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(paths, expected_paths, "{basename:?}");
    }
    // Once-decoded raw form/percent values (+ space, %2B literal +, %25 literal %,
    // Unicode) and encoded key variants; double encoding never matches.
    let raw_form_mount_url = format!(
        "/api/v1/files/basename?snapshot_id={}&basename=shared.c&limit=20&mount=z+caf%C3%A9%2B100%25+%E7%A9%BA%E6%A0%BC",
        query_encode(&gen_b)
    );
    let raw_form = assert_scoped_http_url(
        port_b,
        &raw_form_mount_url,
        &searcher_b,
        &files_b,
        &ALL_MOUNTS,
        None,
        &gen_b,
        &gen_b,
        MOUNT_NFC,
        MOUNT_NFC,
        "shared.c",
        "shared.c",
        Some("20"),
        "raw form mount decode",
    )
    .await;
    assert_eq!(raw_form["mount"], MOUNT_NFC);
    let encoded_key_url = format!(
        "/api/v1/files/basename?snapshot_id={}&%62asename=shared.c&limit=20&m%6Funt=z+caf%C3%A9%2B100%25+%E7%A9%BA%E6%A0%BC",
        query_encode(&gen_b)
    );
    assert_scoped_http_url(
        port_b,
        &encoded_key_url,
        &searcher_b,
        &files_b,
        &ALL_MOUNTS,
        None,
        &gen_b,
        &gen_b,
        MOUNT_NFC,
        MOUNT_NFC,
        "shared.c",
        "shared.c",
        Some("20"),
        "encoded keys once decode",
    )
    .await;
    let encoded_literal_basename_url = format!(
        "/api/v1/files/basename?snapshot_id={}&basename=a%2Bb%2520+%E7%A9%BA%E6%A0%BC.c&mount={}",
        query_encode(&gen_b),
        query_encode(MOUNT_NFC)
    );
    assert_scoped_http_url(
        port_b,
        &encoded_literal_basename_url,
        &searcher_b,
        &files_b,
        &ALL_MOUNTS,
        None,
        &gen_b,
        &gen_b,
        MOUNT_NFC,
        MOUNT_NFC,
        "a+b%20 空格.c",
        "a+b%20 空格.c",
        None,
        "encoded literal basename once decode",
    )
    .await;
    let doubled = format!(
        "/api/v1/files/basename?snapshot_id={}&basename=shared.c&mount=z%20caf%C3%A9%252B100%25%20%E7%A9%BA%E6%A0%BC",
        query_encode(&gen_b)
    );
    assert_http_error(port_b, &doubled, 404, "not_found", &[MOUNT_NFC]).await;
    // NFC/NFD mount spelling is exact, never normalized/case-folded.
    assert_scoped_http(
        port_b,
        &searcher_b,
        &files_b,
        &ALL_MOUNTS,
        None,
        &gen_b,
        MOUNT_NFD,
        "shared.c",
        None,
        "NFD mount exact",
    )
    .await;
    assert_http_error(
        port_b,
        &basename_mount_url(
            Some(&gen_b),
            Some("shared.c"),
            Some("20"),
            Some("z café+50% 空格"),
        ),
        404,
        "not_found",
        &["z café+50% 空格"],
    )
    .await;

    // Pin priority and no cross-generation fallback.
    let padded_gen_b = format!("  {gen_b}  ");
    for (port, wrong_pin) in [
        (port_b, gen_a.as_str()),
        (port_a, gen_b.as_str()),
        (port_b, "CURRENT"),
        (port_b, "   "),
        (port_b, "gen_unknown"),
        (port_b, padded_gen_b.as_str()),
    ] {
        let error = assert_http_error(
            port,
            &basename_mount_url(
                Some(wrong_pin),
                Some("shared.c"),
                Some("20"),
                Some(MOUNT_NFC),
            ),
            409,
            "snapshot_mismatch",
            &[],
        )
        .await;
        assert!(error.get("mount").is_none(), "{error}");
    }
    let pinned_padded_url = format!(
        "/api/v1/files/basename?snapshot_id=%20{}%20&basename=..&limit=0&mount={}",
        query_encode(&gen_b),
        query_encode(MOUNT_NFC)
    );
    assert_http_error(port_b, &pinned_padded_url, 409, "snapshot_mismatch", &[]).await;
    // Wrong pin keeps 409 priority over empty/invalid/unknown selector and
    // bad limit/basename.
    for mount_raw in ["", "missing", "a%2F", "a%3Ab"] {
        let url = format!(
            "/api/v1/files/basename?snapshot_id=wrong&basename=bad%2Fname&limit=0&mount={mount_raw}"
        );
        assert_http_error(port_b, &url, 409, "snapshot_mismatch", &[]).await;
    }

    // Strict query validation and selector errors (fixed safe #273 messages).
    let base = query_encode(&gen_b);
    let valid = query_encode(MOUNT_NFC);
    let bad_urls = [
        format!("/api/v1/files/basename?snapshot_id={base}&basename=shared.c&mount="),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=shared.c&mount={valid}&mount={valid}"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=shared.c&mount={valid}&m%6Funt={valid}"),
        format!("/api/v1/files/basename?snapshot_id={base}&snapshot_id={base}&basename=shared.c&mount={valid}"),
        format!("/api/v1/files/basename?snapshot_id={base}&snapshot%5Fid={base}&basename=shared.c&mount={valid}"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=shared.c&basename=x&mount={valid}"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=shared.c&limit=1&limit=2&mount={valid}"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=shared.c&limit=1&%6Cimit=2&mount={valid}"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=shared.c&mount={valid}&offset=1"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=shared.c&mount={valid}&cursor=x"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=shared.c&mount={valid}&prefix=shared"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=shared.c&mount={valid}&path=x"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=shared.c&mount={valid}&max%5Flimit=1"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=shared.c&mount=%ZZ"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=shared.c&mount=%FF"),
        format!("/api/v1/files/basename?snapshot_id=%FF&basename=shared.c&mount={valid}"),
        format!("/api/v1/files/basename?snapshot_id=%ZZ&basename=shared.c&mount={valid}"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=%FF&mount={valid}"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=shared.c&limit=%ZZ&mount={valid}"),
        format!("/api/v1/files/basename?basename=shared.c&mount={valid}"),
        format!("/api/v1/files/basename?snapshot_id=&basename=shared.c&mount={valid}"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=shared.c&limit=0&mount={valid}"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=shared.c&limit=101&mount={valid}"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=shared.c&limit=abc&mount={valid}"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=shared.c&limit=%2B1&mount={valid}"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=&mount={valid}"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=a%2Fshared.c&mount={valid}"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=a%5Cshared.c&mount={valid}"),
        format!("/api/v1/files/basename?snapshot_id={base}&basename=shared%00.c&mount={valid}"),
        format!("/api/v1/files/basename?snapshot_id={base}&limit=20&mount={valid}"),
    ];
    for url in &bad_urls {
        assert_http_error(port_b, url, 400, "bad_request", &[MOUNT_NFC]).await;
    }
    let fixed_bad_mount =
        "mount selector must be a non-empty normalized workspace-relative mount identity";
    for mount in [
        "a/", "./a", "a//tools", "a/../b", "/a", "a\\tools", "a:b", "a\nb",
    ] {
        let url = basename_mount_url(Some(&gen_b), Some("shared.c"), Some("0"), Some(mount));
        let error = assert_http_error(port_b, &url, 400, "bad_request", &[]).await;
        assert_eq!(error["error"], fixed_bad_mount, "{mount:?}");
        assert!(!error.to_string().contains(mount.trim()), "{error}");
    }
    for mount in [
        "shared/project",
        "A",
        "a ",
        "a/src/same_rel.c",
        "a2/extra",
        "missing",
        "z café+50% 空格",
    ] {
        let url = basename_mount_url(Some(&gen_b), Some("shared.c"), Some("20"), Some(mount));
        let error = assert_http_error(port_b, &url, 404, "not_found", &[]).await;
        assert_eq!(
            error["error"],
            "mount selector is not present in this snapshot's workspace mount catalog"
        );
    }
    // #278 selector-before-limit/basename priority on the explicit-mount path.
    let unknown_with_bad_limit =
        basename_mount_url(Some(&gen_b), Some("shared.c"), Some("0"), Some("missing"));
    assert_http_error(port_b, &unknown_with_bad_limit, 404, "not_found", &[]).await;
    let unknown_with_bad_basename =
        basename_mount_url(Some(&gen_b), Some("bad/name"), Some("20"), Some("missing"));
    assert_http_error(port_b, &unknown_with_bad_basename, 404, "not_found", &[]).await;
    let invalid_with_bad_limit =
        basename_mount_url(Some(&gen_b), Some("shared.c"), Some("0"), Some("a/"));
    let invalid_error =
        assert_http_error(port_b, &invalid_with_bad_limit, 400, "bad_request", &[]).await;
    assert_eq!(invalid_error["error"], fixed_bad_mount);

    // Dirty live worktree and CURRENT tombstone never drift fixed snapshots.
    fx.make_dirty();
    fs::write(fx.idx.join("CURRENT"), b"gen-current-tombstone\n").unwrap();
    let dirty = assert_scoped_http(
        port_b,
        &searcher_b,
        &files_b,
        &ALL_MOUNTS,
        None,
        &gen_b,
        MOUNT_NFC,
        "shared.c",
        Some("100"),
        "dirty/current isolation B",
    )
    .await;
    assert_eq!(dirty["files"].as_array().unwrap().len(), 26);
    assert!(!dirty["files"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["path"].as_str().unwrap().contains("/dirty/")));
    assert_eq!(
        fs::read_to_string(fx.idx.join("CURRENT")).unwrap(),
        "gen-current-tombstone\n"
    );
    let a_after = assert_scoped_http(
        port_a,
        &searcher_a,
        &files_a,
        &ALL_MOUNTS,
        None,
        &gen_a,
        MOUNT_NFC,
        "shared.c",
        Some("20"),
        "dirty isolation A",
    )
    .await;
    assert_eq!(a_after["files"].as_array().unwrap().len(), 20);

    // Explicit subset selection: selected mounts work, unselected/unknown are
    // typed 404 fixed not_found; unscoped remains available.
    let subset_probes_expected =
        expected_selector_probes(&subset_mounts, Some(&subset_mounts), MOUNT_NFC);
    assert_eq!(subset_probes_expected, 2);
    for mount in subset_mounts {
        let payload = assert_scoped_http(
            subset_port,
            &subset_searcher,
            &files_subset,
            &subset_mounts,
            Some(&subset_mounts),
            &subset_gen,
            mount,
            "shared.c",
            Some("20"),
            &format!("subset {mount:?}"),
        )
        .await;
        assert_eq!(
            payload["work"]["selector_validation_probes"],
            expected_selector_probes(&subset_mounts, Some(&subset_mounts), mount),
            "subset {mount:?}"
        );
    }
    for mount in [MOUNT_PARENT, MOUNT_SIBLING, MOUNT_NFD, "missing"] {
        let url = basename_mount_url(Some(&subset_gen), Some("shared.c"), Some("20"), Some(mount));
        let error = assert_http_error(subset_port, &url, 404, "not_found", &[]).await;
        assert_eq!(
            error["error"],
            "mount selector is not in this snapshot's captured mount selection"
        );
    }
    let (status, _headers, subset_unscoped, _raw) = http_json(
        subset_port,
        "GET",
        &basename_mount_url(Some(&subset_gen), Some("shared.c"), Some("20"), None),
    )
    .await;
    assert_eq!(status, 200, "{subset_unscoped}");
    assert_eq!(
        subset_unscoped.as_object().unwrap().len(),
        5,
        "{subset_unscoped}"
    );

    // Malformed/unsupported catalog is fixed safe 409, no metadata/path leak;
    // unscoped remains available.
    let error = assert_http_error(
        unsupported_port,
        &basename_mount_url(Some(&gen_b), Some("shared.c"), Some("20"), Some(MOUNT_NFC)),
        409,
        "mount_search_catalog_unsupported",
        &[
            "unexpected_internal_field",
            &unsupported_idx.to_string_lossy(),
            "workspace_repositories",
        ],
    )
    .await;
    assert_eq!(
        error["error"],
        "this snapshot's workspace mount catalog is unsupported; mount-scoped search is unavailable"
    );
    let (status, _headers, unsupported_unscoped, _raw) = http_json(
        unsupported_port,
        "GET",
        &basename_mount_url(Some(&gen_b), Some("shared.c"), Some("20"), None),
    )
    .await;
    assert_eq!(status, 200, "{unsupported_unscoped}");
    assert_eq!(unsupported_unscoped.as_object().unwrap().len(), 5);

    // Legacy/single-repository snapshot: typed 409 catalog_unavailable; wrong
    // pin keeps snapshot_mismatch priority; unscoped basename works unchanged.
    let plain_error = assert_http_error(
        plain_port,
        &basename_mount_url(Some(&plain_gen), Some("main.c"), Some("20"), Some("src")),
        409,
        "mount_search_catalog_unavailable",
        &[
            &plain_root.to_string_lossy(),
            &plain_idx.to_string_lossy(),
            "workspace_repositories",
            "legacy",
        ],
    )
    .await;
    assert_eq!(
        plain_error["error"],
        "this snapshot has no explicit workspace mount catalog; mount-scoped search is unavailable"
    );
    assert_http_error(
        plain_port,
        &basename_mount_url(
            Some("wrong-pin"),
            Some("bad/name"),
            Some("0"),
            Some("missing"),
        ),
        409,
        "snapshot_mismatch",
        &[],
    )
    .await;
    let (status, _headers, plain_unscoped, _raw) = http_json(
        plain_port,
        "GET",
        &basename_mount_url(Some(&plain_gen), Some("main.c"), Some("20"), None),
    )
    .await;
    assert_eq!(status, 200, "{plain_unscoped}");
    assert_eq!(plain_unscoped.as_object().unwrap().len(), 5);
    assert_eq!(plain_unscoped["files"].as_array().unwrap().len(), 1);

    // HEAD explicit 405 + Allow GET empty body; other methods 405; following
    // scoped GET unchanged.
    let scoped_head_target =
        basename_mount_url(Some(&gen_b), Some("shared.c"), Some("1"), Some(MOUNT_NFC));
    let (head_status, head_headers, head_body) =
        http_raw(port_b, "HEAD", &scoped_head_target).await;
    assert_eq!(head_status, 405);
    assert_eq!(header_value(&head_headers, "allow"), Some("GET"));
    assert!(head_body.is_empty());
    for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        let (status, _headers, _body) = http_raw(port_b, method, &scoped_head_target).await;
        assert_eq!(status, 405, "{method}");
    }
    let after_head = assert_scoped_http(
        port_b,
        &searcher_b,
        &files_b,
        &ALL_MOUNTS,
        None,
        &gen_b,
        MOUNT_NFC,
        "shared.c",
        Some("1"),
        "after HEAD",
    )
    .await;
    assert_eq!(after_head["files"].as_array().unwrap().len(), 1);

    // Legacy path/substring/prefix/basename-prefix and capabilities regression.
    let plain_base = format!("snapshot_id={}", query_encode(&gen_b));
    let (status, _headers, legacy_files, _raw) = http_json(
        port_b,
        "GET",
        &format!("/api/v1/files?path=shared.c&{plain_base}"),
    )
    .await;
    assert_eq!(status, 200, "{legacy_files}");
    assert!(legacy_files["files"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["path"].as_str().unwrap().starts_with("a/shared/")));
    assert!(legacy_files.get("work").is_none());
    let (status, _headers, prefix, _raw) = http_json(
        port_b,
        "GET",
        &format!(
            "/api/v1/files/prefix?prefix={}&{plain_base}&limit=10",
            query_encode("a/")
        ),
    )
    .await;
    assert_eq!(status, 200, "{prefix}");
    assert_eq!(prefix["prefix"], "a/");
    let (status, _headers, basename_prefix, _raw) = http_json(
        port_b,
        "GET",
        &format!("/api/v1/files/basename-prefix?{plain_base}&prefix=shared&limit=10"),
    )
    .await;
    assert_eq!(status, 200, "{basename_prefix}");
    assert_eq!(basename_prefix["prefix"], "shared");
    let (status, _headers, caps, _raw) = http_json(port_b, "GET", "/api/v1/capabilities").await;
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["endpoints"].as_array().unwrap().len(), 37);
    assert_eq!(caps["features"].as_object().unwrap().len(), 35);
    assert_eq!(caps["limits"].as_object().unwrap().len(), 76);
    assert_eq!(caps["features"]["file_basename_top_k"], true);
    assert!(caps["features"].get("file_basename_mount_top_k").is_none());

    stop_router(server_a).await;
    stop_router(server_b).await;
    stop_router(subset_server).await;
    stop_router(unsupported_server).await;
    stop_router(plain_server).await;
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_mount_basename_parity_positive_and_negative_controls() {
    let mut fx = fixture();
    let commit_b = fx.advance_target_to_b();
    assert_eq!(commit_b, NFC_B_SHA);
    let gen_a = fx.generation_a.clone();
    let gen_b = fx.generation_b.clone().unwrap();
    let files_a = oracle_files(&fx, &fx.commits_a, &ALL_MOUNTS);
    let files_b = oracle_files(&fx, &fx.commits_b, &ALL_MOUNTS);
    let searcher_a = fx.searcher_a();
    let searcher_b = fx.searcher_b();

    let service = RetainedService::new(
        &fx.idx,
        &fx.root,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&gen_a).unwrap());
    drop(service.pin_generation(&gen_b).unwrap());
    let (retained_port, retained_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router(
            Arc::clone(&service),
        ),
    )
    .await;
    let (default_a_port, default_a_server) = start_default_router(&fx.idx, &gen_a).await;
    let (default_b_port, default_b_server) = start_default_router(&fx.idx, &gen_b).await;

    // Positive retained/default parity across A/B generations, mounts and K.
    for (gen, searcher, files, default_port, mount, basename, limit) in [
        (
            &gen_a,
            &searcher_a,
            &files_a,
            default_a_port,
            MOUNT_NFC,
            "shared.c",
            Some("20"),
        ),
        (
            &gen_a,
            &searcher_a,
            &files_a,
            default_a_port,
            MOUNT_NFC,
            "shared.c",
            Some("1"),
        ),
        (
            &gen_a,
            &searcher_a,
            &files_a,
            default_a_port,
            MOUNT_NFC,
            "shared.c",
            Some("100"),
        ),
        (
            &gen_a,
            &searcher_a,
            &files_a,
            default_a_port,
            MOUNT_NFC,
            "k.c",
            Some("100"),
        ),
        (
            &gen_a,
            &searcher_a,
            &files_a,
            default_a_port,
            MOUNT_NESTED,
            "same_rel.c",
            None,
        ),
        (
            &gen_a,
            &searcher_a,
            &files_a,
            default_a_port,
            MOUNT_NFD,
            "shared.c",
            Some("20"),
        ),
        (
            &gen_a,
            &searcher_a,
            &files_a,
            default_a_port,
            MOUNT_NFC,
            "100%_literal.c",
            Some("20"),
        ),
        (
            &gen_b,
            &searcher_b,
            &files_b,
            default_b_port,
            MOUNT_NFC,
            "shared.c",
            Some("100"),
        ),
        (
            &gen_b,
            &searcher_b,
            &files_b,
            default_b_port,
            MOUNT_NFC,
            "b_only.c",
            None,
        ),
    ] {
        let url = basename_mount_url(Some(gen), Some(basename), limit, Some(mount));
        let payload = assert_scoped_http(
            retained_port,
            searcher,
            files,
            &ALL_MOUNTS,
            None,
            gen,
            mount,
            basename,
            limit,
            &format!("retained {mount:?} {basename:?} {gen}"),
        )
        .await;
        let (status, headers, body) = http_raw(retained_port, "GET", &url).await;
        let (default_status, default_headers, default_body) =
            http_raw(default_port, "GET", &url).await;
        assert_eq!(status, 200, "{payload}");
        assert_eq!(status, default_status);
        assert_eq!(
            header_value(&headers, "content-type"),
            header_value(&default_headers, "content-type")
        );
        assert_eq!(
            header_value(&headers, "content-length"),
            header_value(&default_headers, "content-length")
        );
        assert_eq!(body, default_body, "retained/default byte parity for {url}");
    }

    // Query/extraction errors before retained admission (zero execution/queue).
    let before = service.admission_stats();
    for url in [
        format!(
            "/api/v1/files/basename?basename=shared.c&mount={}",
            query_encode(MOUNT_NFC)
        ),
        format!(
            "/api/v1/files/basename?snapshot_id=&basename=shared.c&mount={}",
            query_encode(MOUNT_NFC)
        ),
        format!(
            "/api/v1/files/basename?snapshot_id={}&basename=shared.c&mount={}&unknown=1",
            query_encode(&gen_a),
            query_encode(MOUNT_NFC)
        ),
        format!(
            "/api/v1/files/basename?snapshot_id={}&basename=shared.c&mount={}&mount={}",
            query_encode(&gen_a),
            query_encode(MOUNT_NFC),
            query_encode(MOUNT_NFC)
        ),
        format!(
            "/api/v1/files/basename?snapshot_id={}&basename=%ZZ&mount={}",
            query_encode(&gen_a),
            query_encode(MOUNT_NFC)
        ),
    ] {
        let error = assert_http_error(retained_port, &url, 400, "bad_request", &[]).await;
        assert!(error.get("mount").is_none(), "{error}");
    }
    for wrong_pin in [
        "   ".to_string(),
        format!("  {gen_a}  "),
        "CURRENT".to_string(),
        "gen_unknown".to_string(),
        "gen_nonresident".to_string(),
    ] {
        let url = basename_mount_url(
            Some(&wrong_pin),
            Some("shared.c"),
            Some("0"),
            Some("missing"),
        );
        let error = assert_http_error(retained_port, &url, 409, "snapshot_mismatch", &[]).await;
        assert!(error.get("mount").is_none(), "{error}");
    }
    let after = service.admission_stats();
    assert_eq!(
        after.executions_started_total, before.executions_started_total,
        "pre-admission retained errors must not execute"
    );
    assert_eq!(
        after.queue_entries_total, before.queue_entries_total,
        "pre-admission retained errors must not queue"
    );

    // Resident selector/limit/basename errors use shared handler and byte
    // parity with same-generation default; no unscoped fallback.
    let a_pin = query_encode(&gen_a);
    let valid = query_encode(MOUNT_NFC);
    let fixed_bad_mount =
        "mount selector must be a non-empty normalized workspace-relative mount identity";
    for (url, status_code, code) in [
        (
            format!("/api/v1/files/basename?snapshot_id={a_pin}&basename=shared.c&mount="),
            400u16,
            "bad_request",
        ),
        (
            format!("/api/v1/files/basename?snapshot_id={a_pin}&basename=shared.c&mount=a%2F"),
            400,
            "bad_request",
        ),
        (
            format!("/api/v1/files/basename?snapshot_id={a_pin}&basename=shared.c&limit=0&mount={valid}"),
            400,
            "bad_request",
        ),
        (
            format!("/api/v1/files/basename?snapshot_id={a_pin}&basename=bad%2Fname&mount={valid}"),
            400,
            "bad_request",
        ),
        (
            format!("/api/v1/files/basename?snapshot_id={a_pin}&basename=shared.c&mount=missing"),
            404,
            "not_found",
        ),
    ] {
        let retained_error = assert_http_error(retained_port, &url, status_code, code, &[MOUNT_NFC]).await;
        if (status_code, code) == (400, "bad_request") && url.contains("mount=a%2F") {
            assert_eq!(retained_error["error"], fixed_bad_mount);
        }
        let (r_status, _rh, r_body, _rr) = http_json(retained_port, "GET", &url).await;
        let (d_status, _dh, d_body, _dr) = http_json(default_a_port, "GET", &url).await;
        assert_eq!(r_status, d_status, "{url}");
        assert_eq!(r_body, d_body, "retained/default error parity for {url}");
    }

    // Plain retained service: explicit mount fails typed catalog_unavailable.
    let plain_root = fx.base.path().join("retained-plain-root");
    let plain_idx = fx.base.path().join("retained-plain-index");
    write(&plain_root, "src/main.c", CONTENT);
    let plain_report = build_index(&IndexOptions::new(&plain_root, &plain_idx)).unwrap();
    let plain_gen = plain_report.generation.clone();
    let plain_service = RetainedService::new(
        &plain_idx,
        &plain_root,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(plain_service.initialize_default(&plain_gen).unwrap());
    let (plain_port, plain_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router(
            Arc::clone(&plain_service),
        ),
    )
    .await;
    let plain_error = assert_http_error(
        plain_port,
        &basename_mount_url(Some(&plain_gen), Some("main.c"), Some("20"), Some("src")),
        409,
        "mount_search_catalog_unavailable",
        &[
            &plain_root.to_string_lossy(),
            "workspace_repositories",
            "legacy",
        ],
    )
    .await;
    assert_eq!(
        plain_error["error"],
        "this snapshot has no explicit workspace mount catalog; mount-scoped search is unavailable"
    );
    let (status, _headers, plain_unscoped, _raw) = http_json(
        plain_port,
        "GET",
        &basename_mount_url(Some(&plain_gen), Some("main.c"), Some("20"), None),
    )
    .await;
    assert_eq!(status, 200, "{plain_unscoped}");
    assert_eq!(plain_unscoped.as_object().unwrap().len(), 5);

    // Explicit HEAD 405 + Allow GET empty body with zero admission.
    let head_before = service.admission_stats();
    let scoped_url =
        basename_mount_url(Some(&gen_a), Some("shared.c"), Some("20"), Some(MOUNT_NFC));
    let (head_status, head_headers, head_body) = http_raw(retained_port, "HEAD", &scoped_url).await;
    assert_eq!(head_status, 405);
    assert_eq!(header_value(&head_headers, "allow"), Some("GET"));
    assert!(head_body.is_empty());
    let head_after = service.admission_stats();
    assert_eq!(
        head_after.executions_started_total,
        head_before.executions_started_total
    );
    assert_eq!(
        head_after.queue_entries_total,
        head_before.queue_entries_total
    );
    assert_eq!(service.history_stats().active_sessions, 0);

    stop_router(retained_server).await;
    stop_router(default_a_server).await;
    stop_router(default_b_server).await;
    stop_router(plain_server).await;
}

struct SyntheticScaleFixture {
    _tmp: tempfile::TempDir,
    index: PathBuf,
    generation: String,
    total: usize,
}

fn synthetic_mounted_fixture(total: usize, other_shared: usize) -> SyntheticScaleFixture {
    const TARGET_SHARED: usize = 150;
    assert!(total > 2 + TARGET_SHARED + other_shared);
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
    let index = tmp.path().join("index");
    fs::create_dir_all(&root).unwrap();
    write(
        &root,
        ".repo/manifest.xml",
        "<manifest>\n  <project name=\"shared/project\" path=\"a\" revision=\"declared/a\"/>\n  <project name=\"shared/project\" path=\"b\" revision=\"declared/b\"/>\n</manifest>\n",
    );
    init_git_mount(
        &root,
        "a",
        "syn-a",
        1700000200,
        &[("seed.txt".to_string(), CONTENT.to_string())],
        "synthetic seed a",
    );
    init_git_mount(
        &root,
        "b",
        "syn-b",
        1700000201,
        &[("seed.txt".to_string(), CONTENT.to_string())],
        "synthetic seed b",
    );
    let report = build_index(&IndexOptions::new(&root, &index)).unwrap();
    let generation = report.generation.clone();
    let db = index
        .join("generations")
        .join(&generation)
        .join("index.sqlite");
    let mut conn = Connection::open(&db).unwrap();
    let tx = conn.transaction().unwrap();
    {
        let mut stmt = tx
            .prepare(
                "INSERT INTO files(doc_id,path,path_key,repo,lang,size,mtime,hash,is_ascii,\
                 content_pack,content_offset,content_length,indexed_at)\
                 VALUES(?1,?2,?3,NULL,'c',?4,?5,?6,1,'',0,0,0)",
            )
            .unwrap();
        let mut doc_id: i64 = tx
            .query_row("SELECT COALESCE(MAX(doc_id), 0) FROM files", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
            + 1;
        let mut insert = |path: &str, size: i64, mtime: i64| {
            let hash = format!("{:064x}", doc_id as u128);
            stmt.execute(rusqlite::params![doc_id, path, path, size, mtime, hash])
                .unwrap();
            doc_id += 1;
        };
        for index in 0..TARGET_SHARED {
            insert(
                &format!("b/shared/{index:04}/shared.c"),
                1_000 + index as i64,
                1_700_300_000 + index as i64,
            );
        }
        for index in 0..other_shared {
            insert(
                &format!("a/shared/{index:05}/shared.c"),
                2_000 + (index % 100) as i64,
                1_700_400_000 + index as i64,
            );
        }
        let filler = total - 2 - TARGET_SHARED - other_shared;
        for index in 0..filler {
            insert(
                &format!("a/filler/{:06}.c", index),
                3_000 + (index % 500) as i64,
                1_700_500_000 + index as i64,
            );
        }
    }
    tx.commit().unwrap();
    drop(conn);
    let manifest_path = index
        .join("generations")
        .join(&generation)
        .join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let target_count = (1 + TARGET_SHARED) as u64;
    let other_count = (1 + other_shared + (total - 2 - TARGET_SHARED - other_shared)) as u64;
    assert_eq!(target_count + other_count, total as u64);
    for entry in manifest["workspace_repositories"]["repositories"]
        .as_array_mut()
        .unwrap()
    {
        let mount = entry["mount"].as_str().unwrap();
        let count = if mount == "b" {
            target_count
        } else {
            other_count
        };
        entry["files"] = json!(count);
        entry["source_revision"]["capture"]["captured_files"] = json!(count);
        entry["source_revision"]["capture"]["matched_head_blobs"] = json!(count);
    }
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    SyntheticScaleFixture {
        _tmp: tmp,
        index,
        generation,
        total,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn synthetic_10k_100k_high_duplicate_http_work_reuses_bounded_evaluator() {
    let mut works_by_scale: Vec<BTreeMap<usize, Value>> = Vec::new();
    for (total, other_shared, label) in [
        (10_000usize, 1_000usize, "10k"),
        (100_000usize, 50_000usize, "100k"),
    ] {
        let fx = synthetic_mounted_fixture(total, other_shared);
        assert_eq!(fx.total, total);
        let (port, server) = start_default_router(&fx.index, &fx.generation).await;
        let pin = fx.generation.clone();
        let mut scale_works = BTreeMap::new();
        for limit in [1usize, 20, 100] {
            let url = basename_mount_url(
                Some(&pin),
                Some("shared.c"),
                Some(&limit.to_string()),
                Some("b"),
            );
            let (status, headers, payload, raw) = http_json(port, "GET", &url).await;
            assert_eq!(status, 200, "{label} limit={limit}: {payload}");
            assert_eq!(
                header_value(&headers, "content-type"),
                Some("application/json")
            );
            assert_eq!(
                header_value(&headers, "content-length"),
                Some(raw.len().to_string().as_str())
            );
            assert_eq!(payload["snapshot_id"], pin);
            assert_eq!(payload["mount"], "b");
            assert_eq!(payload["basename"], "shared.c");
            assert_eq!(payload["limit"], limit);
            let files = payload["files"].as_array().unwrap();
            assert_eq!(files.len(), limit, "{label} limit={limit}");
            assert_eq!(payload["truncated"], true, "{label} limit={limit}");
            assert!(files
                .iter()
                .all(|entry| entry["path"].as_str().unwrap().starts_with("b/shared/")));
            let work = &payload["work"];
            let keys: BTreeSet<&str> = work
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(
                keys,
                [
                    "algorithm",
                    "selector_validation_probes",
                    "mount_scope_lookups",
                    "bucket_lookups",
                    "ownership_checks",
                    "candidate_entries_accessed",
                    "path_comparisons",
                    "entries_returned"
                ]
                .into_iter()
                .collect::<BTreeSet<_>>()
            );
            assert_eq!(work["algorithm"], "sorted_basename_mount_bucket_lookup");
            assert_eq!(
                work["selector_validation_probes"],
                expected_selector_probes(&["a", "b"], None, "b"),
                "{label} limit={limit}"
            );
            assert!(work["selector_validation_probes"].as_u64().unwrap() > 0);
            assert_eq!(work["mount_scope_lookups"], 1);
            assert_eq!(work["bucket_lookups"], 1);
            assert_eq!(work["ownership_checks"], 0);
            assert_eq!(work["path_comparisons"], 0);
            assert_eq!(
                work["candidate_entries_accessed"],
                limit + 1,
                "{label} limit={limit}"
            );
            assert!(
                work["candidate_entries_accessed"].as_u64().unwrap() <= limit as u64 + 1,
                "{label} limit={limit}"
            );
            assert_eq!(work["entries_returned"], limit);
            println!("mount basename synthetic {label}: total={total} limit={limit} work={work}");
            scale_works.insert(limit, work.clone());
        }
        // Global unscoped Top-K is completely filled by other mount `a`.
        let unscoped_url = basename_mount_url(Some(&pin), Some("shared.c"), Some("20"), None);
        let (status, _headers, unscoped, _raw) = http_json(port, "GET", &unscoped_url).await;
        assert_eq!(status, 200, "{label}: {unscoped}");
        assert_eq!(
            unscoped
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<BTreeSet<_>>(),
            ["snapshot_id", "basename", "limit", "files", "truncated"]
                .into_iter()
                .collect::<BTreeSet<_>>()
        );
        let global_files = unscoped["files"].as_array().unwrap();
        assert_eq!(global_files.len(), 20);
        assert_eq!(unscoped["truncated"], true);
        assert!(
            global_files
                .iter()
                .all(|entry| entry["path"].as_str().unwrap().starts_with("a/shared/")),
            "{label}: global K must be filled by other mount"
        );
        works_by_scale.push(scale_works);
        stop_router(server).await;
    }
    // The scoped query work counters are identical at 10k and 100k: bounded
    // evaluator work is independent of the number of other-mount rows.
    assert_eq!(works_by_scale[0], works_by_scale[1]);
}
