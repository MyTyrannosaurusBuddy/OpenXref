//! #283 real temporary multi-repository Git + real TCP contract tests for the
//! explicit embedder opt-in `GET /api/v1/file/mount-blame` route.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{json, Value};

use xref_index::history::{
    pinned_mount_file_blame_for_snapshot, AuthorizedMountRoot, BlameIncompleteReason,
    FileBlameLine, FileBlameOptions, MountFileBlame, BLAME_SEMANTICS_NOTE,
};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{Searcher, SearcherPool};

const MOUNT_ONE: &str = "mount-one";
const MOUNT_TWO: &str = "mount-two";
const MOUNT_A: &str = "a";
const MOUNT_A2: &str = "a2";
const MOUNT_SAME_A: &str = "mount-same-a";
const MOUNT_SAME_B: &str = "mount-same-b";
const MOUNT_SPECIAL: &str = "mount 中文 空格+%2B";
const MOUNT_LINKED: &str = "linked worktree 空格";
const SAME_PATH: &str = "src/same.c";
const SPECIAL_PATH: &str = "src/中文 空格+a+%2B.c";
const CRLF_PATH: &str = "src/crlf 行.c";
const RENAME_OLD: &str = "src/old name.c";
const RENAME_NEW: &str = "src/new name.c";

fn write_bytes(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn write(root: &Path, rel: &str, content: &str) {
    write_bytes(root, rel, content.as_bytes());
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

fn init_repo(root: &Path, name: &str, email: &str) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", email]);
    git(root, &["config", "user.name", name]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "core.ignorecase", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn xml_attr_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn copy_dir_all(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let file_type = entry.file_type().unwrap();
        let target = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_all(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn manifest_for_generation(index: &Path, generation: &str) -> Value {
    serde_json::from_slice(
        &fs::read(
            index
                .join("generations")
                .join(generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap()
}

fn current_generation(index: &Path) -> String {
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn build_generation(root: &Path, index: &Path) -> (String, Value) {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    let generation = current_generation(index);
    let manifest = manifest_for_generation(index, &generation);
    (generation, manifest)
}

fn edit_manifest(index: &Path, generation: &str, mutate: impl FnOnce(&mut Value)) {
    let path = index
        .join("generations")
        .join(generation)
        .join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    mutate(&mut manifest);
    fs::write(&path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
}

fn tree_snapshot(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => panic!("read_dir {}: {error}", dir.display()),
        };
        for entry in entries {
            let entry = entry.unwrap();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name == ".reader-leases" || name.ends_with("-wal") || name.ends_with("-shm") {
                continue;
            }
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

fn raw_http(port: u16, method: &str, path: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).unwrap();
    stream.flush().unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let header_end = find_subsequence(&raw, b"\r\n\r\n").expect("HTTP headers");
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

fn get_json(port: u16, path: &str) -> (u16, Vec<(String, String)>, Value) {
    let (status, headers, body) = raw_http(port, "GET", path);
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body)
            .unwrap_or_else(|e| panic!("invalid JSON ({e}): {}", String::from_utf8_lossy(&body)))
    };
    (status, headers, value)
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

fn blame_uri(snapshot_id: &str, path: &str, start_line: usize, end_line: usize) -> String {
    format!(
        "/api/v1/file/mount-blame?snapshot_id={}&path={}&start_line={start_line}&end_line={end_line}",
        query_encode(snapshot_id),
        query_encode(path)
    )
}

struct TestServer {
    port: u16,
    task: tokio::task::JoinHandle<()>,
}

impl TestServer {
    async fn start(app: axum::Router) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { port, task }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OracleBlame {
    lines: Vec<FileBlameLine>,
    stdout_bytes: usize,
}

fn oracle_blame(repo: &Path, commit: &str, path: &str, start: usize, end: usize) -> OracleBlame {
    let range = format!("{start},{end}");
    let output = git_output(
        repo,
        &[
            "-c",
            "core.quotePath=false",
            "blame",
            "--line-porcelain",
            "-L",
            &range,
            commit,
            "--",
            path,
        ],
    );
    let stdout_bytes = output.len();
    let mut lines = Vec::new();
    let mut pending: Option<(String, usize, usize, Option<String>)> = None;
    for raw_line in output.split_inclusive(|byte| *byte == b'\n') {
        let without_newline = raw_line.strip_suffix(b"\n").unwrap_or(raw_line);
        let text = String::from_utf8_lossy(without_newline);
        if text.starts_with('\t') {
            let (commit_id, original_line, line_number, filename) =
                pending.take().expect("content line must follow header");
            let source_path = filename.expect("filename metadata before content");
            lines.push(FileBlameLine {
                line_number,
                commit: commit_id,
                source_path,
                original_line,
            });
        } else if let Some(record) = pending.as_mut() {
            if let Some(filename) = text.strip_prefix("filename ") {
                record.3 = Some(filename.to_string());
            }
        } else if let Some(first) = text.split(' ').next() {
            if (first.len() == 40 || first.len() == 64)
                && first.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                let fields: Vec<&str> = text.split_whitespace().collect();
                assert!(fields.len() == 3 || fields.len() == 4, "{text:?}");
                pending = Some((
                    fields[0].to_ascii_lowercase(),
                    fields[1].parse().unwrap(),
                    fields[2].parse().unwrap(),
                    None,
                ));
            }
        }
    }
    assert!(pending.is_none());
    OracleBlame {
        lines,
        stdout_bytes,
    }
}

fn raw_blob(repo: &Path, commit: &str, path: &str) -> Vec<u8> {
    git_output(repo, &["show", &format!("{commit}:{path}")])
}

fn raw_line_count(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        0
    } else {
        bytes.split_inclusive(|byte| *byte == b'\n').count()
    }
}

fn library_response_json(result: &MountFileBlame) -> Value {
    let blame = &result.blame;
    json!({
        "snapshot_id": result.snapshot.snapshot_id,
        "mount": result.mount,
        "project_name": result.project_name,
        "recorded_commit": result.recorded_commit,
        "workspace_path": result.workspace_path,
        "repo_relative_path": result.repo_relative_path,
        "start_line": blame.start_line,
        "end_line": blame.end_line,
        "max_lines": blame.max_lines,
        "max_output_bytes": blame.max_output_bytes,
        "timeout_ms": blame.timeout_ms,
        "lines": blame.lines.iter().map(|line| json!({
            "line_number": line.line_number,
            "commit": line.commit,
            "source_path": line.source_path,
            "original_line": line.original_line,
        })).collect::<Vec<_>>(),
        "output_bytes": blame.output_bytes,
        "complete": blame.complete,
        "truncated": blame.truncated,
        "shallow": blame.shallow,
        "moves_copies_followed": blame.moves_copies_followed,
        "attribution_note": blame.attribution_note,
        "incomplete_reasons": blame.incomplete_reasons.iter().map(BlameIncompleteReason::as_str).collect::<Vec<_>>(),
    })
}

const MOUNT_BLAME_RESPONSE_KEYS: [&str; 19] = [
    "snapshot_id",
    "mount",
    "project_name",
    "recorded_commit",
    "workspace_path",
    "repo_relative_path",
    "start_line",
    "end_line",
    "max_lines",
    "max_output_bytes",
    "timeout_ms",
    "lines",
    "output_bytes",
    "complete",
    "truncated",
    "shallow",
    "moves_copies_followed",
    "attribution_note",
    "incomplete_reasons",
];

fn assert_closed_mount_blame_response(body: &Value) {
    let object = body.as_object().expect("response must be an object");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let mut expected = MOUNT_BLAME_RESPONSE_KEYS.to_vec();
    expected.sort_unstable();
    assert_eq!(
        keys, expected,
        "unexpected mount-blame response fields: {body}"
    );
    for forbidden in [
        "path",
        "root",
        "source_root",
        "source_revision",
        "workspace_repositories",
        "snapshot",
        "authorization",
        "repository",
    ] {
        assert!(
            body.get(forbidden).is_none(),
            "mount-blame response must not expose {forbidden}: {body}"
        );
    }
    assert_eq!(body["max_lines"], 200);
    assert_eq!(body["max_output_bytes"], 262_144);
    assert_eq!(body["timeout_ms"], 5_000);
    assert_eq!(body["moves_copies_followed"], false);
    assert_eq!(body["attribution_note"], BLAME_SEMANTICS_NOTE);
    let lines = body["lines"].as_array().expect("lines array");
    for line in lines {
        let keys: Vec<&str> = line
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys.len(),
            4,
            "blame line must be closed four-field object: {line}"
        );
        for key in ["line_number", "commit", "source_path", "original_line"] {
            assert!(line.get(key).is_some(), "missing {key} in {line}");
        }
        for forbidden in [
            "source",
            "source_content",
            "content",
            "text",
            "author_name",
            "author_email",
            "subject",
            "commit_message",
            "next_cursor",
            "next_offset",
            "cursor",
            "permalink",
        ] {
            assert!(
                line.get(forbidden).is_none(),
                "blame line must not expose {forbidden}: {line}"
            );
        }
    }
}

fn collect_strings<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::String(text) => out.push(text),
        Value::Array(items) => {
            for item in items {
                collect_strings(item, out);
            }
        }
        Value::Object(map) => {
            for item in map.values() {
                collect_strings(item, out);
            }
        }
        _ => {}
    }
}

fn assert_no_path_or_stderr_leak(value: &Value, forbidden: &[PathBuf]) {
    let mut strings = Vec::new();
    collect_strings(value, &mut strings);
    for path in forbidden {
        let mut variants = Vec::new();
        let display = path.to_string_lossy().to_string();
        variants.push(display.clone());
        variants.push(display.replace('\\', "/"));
        variants.push(display.replace('/', "\\"));
        if let Ok(canon) = fs::canonicalize(path) {
            let canon_display = canon.to_string_lossy().to_string();
            variants.push(canon_display.clone());
            variants.push(canon_display.replace('\\', "/"));
            variants.push(canon_display.replace('/', "\\"));
        }
        for variant in variants {
            if variant.is_empty() {
                continue;
            }
            for text in &strings {
                assert!(
                    !text.contains(&variant),
                    "response leaked local path {variant:?} in {text:?}"
                );
            }
        }
    }
    for text in &strings {
        let lower = text.to_ascii_lowercase();
        for forbidden_fragment in [
            "fatal:",
            "not a git repository",
            "usage: git",
            "no such file or directory",
        ] {
            assert!(
                !lower.contains(forbidden_fragment),
                "response leaked git stderr fragment {forbidden_fragment:?} in {text:?}"
            );
        }
    }
}

fn assert_error(
    status: u16,
    body: &Value,
    expected_status: u16,
    expected_code: &str,
    forbidden: &[PathBuf],
    label: &str,
) {
    assert_eq!(status, expected_status, "{label}: {body}");
    assert_eq!(body["code"], expected_code, "{label}: {body}");
    assert_eq!(body["retryable"], false, "{label}: {body}");
    assert!(
        body.get("lines").is_none(),
        "{label}: error must not return lines: {body}"
    );
    assert_no_path_or_stderr_leak(body, forbidden);
}

struct Fixture {
    _tmp: tempfile::TempDir,
    workspace: PathBuf,
    index: PathBuf,
    mount_one: PathBuf,
    mount_two: PathBuf,
    mount_a: PathBuf,
    mount_a2: PathBuf,
    mount_same_a: PathBuf,
    mount_same_b: PathBuf,
    mount_special: PathBuf,
    mount_linked: PathBuf,
    linked_primary: PathBuf,
    same_source: PathBuf,
    vendor: PathBuf,
    commit_one_a: String,
    commit_one_b: String,
    commit_two_a: String,
    commit_two_b: String,
    commit_a: String,
    commit_a2: String,
    same_oid_commit: String,
    special_commit: String,
    linked_commit: String,
    gen_a: String,
    gen_b: String,
    gen_dirty: String,
}

impl Fixture {
    fn authorized(&self) -> Vec<AuthorizedMountRoot> {
        vec![
            AuthorizedMountRoot {
                mount: MOUNT_ONE.to_string(),
                repo_root: self.mount_one.clone(),
            },
            AuthorizedMountRoot {
                mount: MOUNT_TWO.to_string(),
                repo_root: self.mount_two.clone(),
            },
            AuthorizedMountRoot {
                mount: MOUNT_A.to_string(),
                repo_root: self.mount_a.clone(),
            },
            AuthorizedMountRoot {
                mount: MOUNT_A2.to_string(),
                repo_root: self.mount_a2.clone(),
            },
            AuthorizedMountRoot {
                mount: MOUNT_SAME_A.to_string(),
                repo_root: self.mount_same_a.clone(),
            },
            AuthorizedMountRoot {
                mount: MOUNT_SAME_B.to_string(),
                repo_root: self.mount_same_b.clone(),
            },
            AuthorizedMountRoot {
                mount: MOUNT_SPECIAL.to_string(),
                repo_root: self.mount_special.clone(),
            },
            AuthorizedMountRoot {
                mount: MOUNT_LINKED.to_string(),
                repo_root: self.mount_linked.clone(),
            },
        ]
    }

    fn forbidden_paths(&self) -> Vec<PathBuf> {
        vec![
            self._tmp.path().to_path_buf(),
            self.workspace.clone(),
            self.index.clone(),
            self.mount_one.clone(),
            self.mount_two.clone(),
            self.mount_a.clone(),
            self.mount_a2.clone(),
            self.mount_same_a.clone(),
            self.mount_same_b.clone(),
            self.mount_special.clone(),
            self.mount_linked.clone(),
            self.linked_primary.clone(),
            self.same_source.clone(),
            self.vendor.clone(),
        ]
    }

    fn searcher(&self, generation: Option<&str>) -> Searcher {
        match generation {
            Some(generation) => {
                Searcher::open_generation(&self.workspace, &self.index, generation).unwrap()
            }
            None => Searcher::open(&self.workspace, &self.index).unwrap(),
        }
    }

    fn pool(&self, generation: Option<&str>) -> std::sync::Arc<SearcherPool> {
        match generation {
            Some(generation) => SearcherPool::open_generation(&self.index, generation, 2).unwrap(),
            None => SearcherPool::open(&self.index, 2).unwrap(),
        }
    }

    fn blame_router(
        &self,
        generation: Option<&str>,
        auth: Vec<AuthorizedMountRoot>,
        static_dir: Option<PathBuf>,
    ) -> axum::Router {
        xref_server::router_with_workers_and_mount_file_blame(
            self.pool(generation),
            static_dir,
            2,
            Vec::new(),
            None,
            auth,
        )
    }

    fn history_router(
        &self,
        generation: Option<&str>,
        auth: Vec<AuthorizedMountRoot>,
    ) -> axum::Router {
        xref_server::router_with_workers_and_mount_file_history(
            self.pool(generation),
            None,
            2,
            Vec::new(),
            None,
            auth,
        )
    }

    fn combined_router(
        &self,
        generation: Option<&str>,
        history_auth: Vec<AuthorizedMountRoot>,
        blame_auth: Vec<AuthorizedMountRoot>,
    ) -> axum::Router {
        xref_server::router_with_workers_and_mount_file_history_and_blame(
            self.pool(generation),
            None,
            2,
            Vec::new(),
            None,
            history_auth,
            blame_auth,
        )
    }

    fn uri(&self, snapshot: &str, workspace_path: &str, start: usize, end: usize) -> String {
        blame_uri(snapshot, workspace_path, start, end)
    }
}

fn base_fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("workspace");
    let index = tmp.path().join("index");
    fs::create_dir_all(&workspace).unwrap();
    let manifest = format!(
        "<manifest>\n  <project name=\"shared/project\" path=\"{}\" revision=\"declared/one\"/>\n  \
         <project name=\"shared/project\" path=\"{}\" revision=\"declared/two\"/>\n  \
         <project name=\"shared/project\" path=\"{}\" revision=\"declared/a\"/>\n  \
         <project name=\"shared/project\" path=\"{}\" revision=\"declared/a2\"/>\n  \
         <project name=\"same/oid\" path=\"{}\" revision=\"declared/same-a\"/>\n  \
         <project name=\"same/oid\" path=\"{}\" revision=\"declared/same-b\"/>\n  \
         <project name=\"special/project\" path=\"{}\" revision=\"declared/special\"/>\n  \
         <project name=\"linked/project\" path=\"{}\" revision=\"declared/linked\"/>\n  \
         <project name=\"vendor/project\" path=\"vendor/non-git\" revision=\"declared/vendor\"/>\n</manifest>\n",
        xml_attr_escape(MOUNT_ONE),
        xml_attr_escape(MOUNT_TWO),
        xml_attr_escape(MOUNT_A),
        xml_attr_escape(MOUNT_A2),
        xml_attr_escape(MOUNT_SAME_A),
        xml_attr_escape(MOUNT_SAME_B),
        xml_attr_escape(MOUNT_SPECIAL),
        xml_attr_escape(MOUNT_LINKED),
    );
    write(&workspace, ".repo/manifest.xml", &manifest);

    // mount-one initial A: same, literal special path, CRLF without final LF,
    // and a whole-file rename source path.
    let mount_one = workspace.join(MOUNT_ONE);
    init_repo(&mount_one, "Mount One", "one@example.test");
    write(
        &mount_one,
        SAME_PATH,
        "int shared(void) { return 1; }\nint alpha(void) { return 10; }\nint beta(void) { return 100; }\n",
    );
    write(
        &mount_one,
        SPECIAL_PATH,
        "int unicode(void) { return 1; }\nint 中文函数(void) { return 2; }\n",
    );
    write_bytes(
        &mount_one,
        CRLF_PATH,
        b"line one\r\nline two\r\nlast line without lf",
    );
    write(
        &mount_one,
        RENAME_OLD,
        "int renamed_kept(void) { return 1; }\nint renamed_edit(void) { return 2; }\n",
    );
    write_bytes(&mount_one, "src/bin.dat", b"abc\0def");
    let commit_one_a = commit_all(&mount_one, "mount-one A");

    // mount-two initial A: same project/name/path but distinct commits/content.
    let mount_two = workspace.join(MOUNT_TWO);
    init_repo(&mount_two, "Mount Two", "two@example.test");
    write(
        &mount_two,
        SAME_PATH,
        "int shared(void) { return 2; }\nint alpha(void) { return 20; }\nint beta(void) { return 200; }\n",
    );
    write(
        &mount_two,
        SPECIAL_PATH,
        "int unicode(void) { return 9; }\nint 中文函数(void) { return 8; }\n",
    );
    write_bytes(
        &mount_two,
        CRLF_PATH,
        b"two one\r\ntwo two\r\ntwo last without lf",
    );
    let commit_two_a = commit_all(&mount_two, "mount-two A");

    // Near-prefix mounts a and a2, same project and file name.
    let mount_a = workspace.join(MOUNT_A);
    init_repo(&mount_a, "Mount A", "a@example.test");
    write(
        &mount_a,
        SAME_PATH,
        "int a_fn(void) { return 1; }\nint a_fn_two(void) { return 2; }\n",
    );
    let commit_a = commit_all(&mount_a, "a A");
    let mount_a2 = workspace.join(MOUNT_A2);
    init_repo(&mount_a2, "Mount A2", "a2@example.test");
    write(
        &mount_a2,
        SAME_PATH,
        "int a2_fn(void) { return 10; }\nint a2_fn_two(void) { return 20; }\n",
    );
    let commit_a2 = commit_all(&mount_a2, "a2 A");

    // Same project/file/commit OID in two distinct authorized checkout roots.
    let same_source = tmp.path().join("same-oid-source");
    init_repo(&same_source, "Same OID Source", "same@example.test");
    write(
        &same_source,
        SAME_PATH,
        "int same_oid_one(void) { return 7; }\nint same_oid_two(void) { return 8; }\n",
    );
    let _ = commit_all(&same_source, "same oid initial");
    write(
        &same_source,
        SAME_PATH,
        "int same_oid_one(void) { return 7; }\nint same_oid_two(void) { return 9; }\n",
    );
    let same_oid_commit = commit_all(&same_source, "same oid second");
    let source_arg = same_source.to_string_lossy().into_owned();
    let mount_same_a = workspace.join(MOUNT_SAME_A);
    let mount_same_b = workspace.join(MOUNT_SAME_B);
    for clone_root in [&mount_same_a, &mount_same_b] {
        git(
            &workspace,
            &["clone", "-q", &source_arg, &clone_root.to_string_lossy()],
        );
        git(clone_root, &["config", "core.autocrlf", "false"]);
        git(clone_root, &["config", "core.precomposeunicode", "false"]);
        git(clone_root, &["config", "core.ignorecase", "false"]);
        git(clone_root, &["config", "core.quotepath", "false"]);
        git(clone_root, &["config", "commit.gpgsign", "false"]);
        git(clone_root, &["reset", "--hard", "-q", "HEAD"]);
        assert_eq!(git(clone_root, &["rev-parse", "HEAD"]), same_oid_commit);
        assert_eq!(git(clone_root, &["status", "--porcelain"]), "");
    }

    // Mount key with Unicode/space/+/literal %2B.
    let mount_special = workspace.join(MOUNT_SPECIAL);
    init_repo(&mount_special, "Mount Special", "special@example.test");
    write(
        &mount_special,
        SAME_PATH,
        "int special(void) { return 31; }\nint special_two(void) { return 32; }\n",
    );
    let special_commit = commit_all(&mount_special, "special A");

    // Linked worktree mount (not a standalone repo; .git is a pointer file).
    let linked_primary = tmp.path().join("linked-primary");
    init_repo(&linked_primary, "Linked Primary", "linked@example.test");
    write(
        &linked_primary,
        SAME_PATH,
        "int linked_base(void) { return 1; }\n",
    );
    let linked_base = commit_all(&linked_primary, "linked base");
    let mount_linked = workspace.join(MOUNT_LINKED);
    let linked_arg = mount_linked.to_string_lossy().into_owned();
    git(
        &linked_primary,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "linked-branch",
            &linked_arg,
            &linked_base,
        ],
    );
    git(&mount_linked, &["config", "core.autocrlf", "false"]);
    git(
        &mount_linked,
        &["config", "core.precomposeunicode", "false"],
    );
    git(&mount_linked, &["config", "core.ignorecase", "false"]);
    git(&mount_linked, &["config", "core.quotepath", "false"]);
    git(&mount_linked, &["config", "commit.gpgsign", "false"]);
    git(&mount_linked, &["reset", "--hard", "-q", "HEAD"]);
    write(
        &mount_linked,
        SAME_PATH,
        "int linked_one(void) { return 11; }\nint linked_two(void) { return 12; }\n",
    );
    let linked_commit = commit_all(&mount_linked, "linked A");

    let vendor = workspace.join("vendor/non-git");
    write(&vendor, "src/vendor.c", "int vendor(void) { return 0; }\n");
    write(&workspace, "loose.c", "int loose(void) { return 0; }\n");

    let (gen_a, manifest_a) = build_generation(&workspace, &index);
    let repos_a = manifest_a["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap();
    let find_commit = |mount: &str| {
        repos_a
            .iter()
            .find(|entry| entry["mount"] == mount)
            .unwrap()["source_revision"]["commit"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(find_commit(MOUNT_ONE), commit_one_a);
    assert_eq!(find_commit(MOUNT_TWO), commit_two_a);
    assert_eq!(find_commit(MOUNT_A), commit_a);
    assert_eq!(find_commit(MOUNT_A2), commit_a2);
    assert_eq!(find_commit(MOUNT_SAME_A), same_oid_commit);
    assert_eq!(find_commit(MOUNT_SAME_B), same_oid_commit);
    assert_eq!(find_commit(MOUNT_SPECIAL), special_commit);
    assert_eq!(find_commit(MOUNT_LINKED), linked_commit);

    // Generation B modifies mount-one and mount-two (including whole-file
    // rename, CRLF source, special path) while other mounts stay at A.
    write(
        &mount_one,
        SAME_PATH,
        "int shared(void) { return 1; }\nint alpha(void) { return 11; }\nint beta(void) { return 100; }\nint gamma(void) { return 1000; }\n",
    );
    write(
        &mount_one,
        SPECIAL_PATH,
        "int unicode(void) { return 1; }\nint 中文函数(void) { return 22; }\nint third(void) { return 3; }\n",
    );
    write_bytes(
        &mount_one,
        CRLF_PATH,
        b"line one\r\nline two edited\r\nlast line without lf",
    );
    git(&mount_one, &["mv", RENAME_OLD, RENAME_NEW]);
    write(
        &mount_one,
        RENAME_NEW,
        "int renamed_kept(void) { return 1; }\nint renamed_edit(void) { return 3; }\n",
    );
    let commit_one_b = commit_all(&mount_one, "mount-one B");
    write(
        &mount_two,
        SAME_PATH,
        "int shared(void) { return 2; }\nint alpha(void) { return 21; }\nint beta(void) { return 200; }\nint gamma(void) { return 2000; }\n",
    );
    write(
        &mount_two,
        SPECIAL_PATH,
        "int unicode(void) { return 9; }\nint 中文函数(void) { return 88; }\nint third(void) { return 7; }\n",
    );
    write_bytes(
        &mount_two,
        CRLF_PATH,
        b"two one\r\ntwo two edited\r\ntwo last without lf",
    );
    let commit_two_b = commit_all(&mount_two, "mount-two B");
    let (gen_b, manifest_b) = build_generation(&workspace, &index);
    assert_ne!(gen_b, gen_a);
    let repos_b = manifest_b["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap();
    let find_commit_b = |mount: &str| {
        repos_b
            .iter()
            .find(|entry| entry["mount"] == mount)
            .unwrap()["source_revision"]["commit"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(find_commit_b(MOUNT_ONE), commit_one_b);
    assert_eq!(find_commit_b(MOUNT_TWO), commit_two_b);

    // Live HEAD advances to C and both worktrees become dirty; publish a
    // dirty generation for provenance failure tests while fixed A/B handles
    // stay pinned.
    write(
        &mount_one,
        SAME_PATH,
        "int shared(void) { return 1; }\nint alpha(void) { return 12; }\nint beta(void) { return 100; }\nint gamma(void) { return 3000; }\n",
    );
    let commit_one_c = commit_all(&mount_one, "mount-one C live");
    write(
        &mount_one,
        SAME_PATH,
        "DIRTY LIVE WORKTREE MUST NOT APPEAR\n",
    );
    write(&mount_one, "untracked-live.c", "untracked\n");
    write(&mount_two, SAME_PATH, "DIRTY LIVE TWO MUST NOT APPEAR\n");
    let (gen_dirty, _) = build_generation(&workspace, &index);
    assert_ne!(gen_dirty, gen_b);
    assert_eq!(git(&mount_one, &["rev-parse", "HEAD"]), commit_one_c);

    Fixture {
        _tmp: tmp,
        workspace,
        index,
        mount_one,
        mount_two,
        mount_a,
        mount_a2,
        mount_same_a,
        mount_same_b,
        mount_special,
        mount_linked,
        linked_primary,
        same_source,
        vendor,
        commit_one_a,
        commit_one_b,
        commit_two_a,
        commit_two_b,
        commit_a,
        commit_a2,
        same_oid_commit,
        special_commit,
        linked_commit,
        gen_a,
        gen_b,
        gen_dirty,
    }
}

#[allow(clippy::too_many_arguments)]
fn assert_http_matches_library_and_oracle(
    server: &TestServer,
    fx: &Fixture,
    searcher: &Searcher,
    auth: &[AuthorizedMountRoot],
    pin: &str,
    workspace_path: &str,
    expected_mount: &str,
    expected_project: &str,
    expected_commit: &str,
    repo_relative_path: &str,
    oracle_repo: &Path,
    start: usize,
    end: usize,
    label: &str,
) -> Value {
    let (status, _headers, body) =
        get_json(server.port, &blame_uri(pin, workspace_path, start, end));
    assert_eq!(status, 200, "{label}: {body}");
    assert_closed_mount_blame_response(&body);
    assert_eq!(body["snapshot_id"], pin, "{label}");
    assert_eq!(body["mount"], expected_mount, "{label}");
    assert_eq!(body["project_name"], expected_project, "{label}");
    assert_eq!(body["recorded_commit"], expected_commit, "{label}");
    assert_eq!(body["workspace_path"], workspace_path, "{label}");
    assert_eq!(body["repo_relative_path"], repo_relative_path, "{label}");
    assert_eq!(body["start_line"], start as u64, "{label}");
    assert_eq!(body["end_line"], end as u64, "{label}");
    assert_no_path_or_stderr_leak(&body, &fx.forbidden_paths());

    let library = pinned_mount_file_blame_for_snapshot(
        searcher,
        pin,
        workspace_path,
        start,
        end,
        auth,
        FileBlameOptions::default(),
    )
    .unwrap_or_else(|error| panic!("{label}: library failed: {error:?}"));
    assert_eq!(
        body,
        library_response_json(&library),
        "{label}: HTTP response must match #281 library projection"
    );
    let oracle = oracle_blame(
        oracle_repo,
        &library.recorded_commit,
        &library.repo_relative_path,
        start,
        end,
    );
    let http_lines = body["lines"].as_array().unwrap();
    assert_eq!(http_lines.len(), oracle.lines.len(), "{label}");
    for (index, (http_line, oracle_line)) in http_lines.iter().zip(&oracle.lines).enumerate() {
        assert_eq!(
            http_line["line_number"], oracle_line.line_number as u64,
            "{label}[{index}]"
        );
        assert_eq!(http_line["commit"], oracle_line.commit, "{label}[{index}]");
        assert_eq!(
            http_line["source_path"], oracle_line.source_path,
            "{label}[{index}]"
        );
        assert_eq!(
            http_line["original_line"], oracle_line.original_line as u64,
            "{label}[{index}]"
        );
        assert_eq!(
            http_line["line_number"],
            (start + index) as u64,
            "{label}[{index}]"
        );
        let source_path = http_line["source_path"].as_str().unwrap();
        assert!(
            !source_path.starts_with(&format!("{expected_mount}/")),
            "{label}: source_path must stay repo-relative, not workspace-prefixed: {source_path}"
        );
        assert!(
            !Path::new(source_path).is_absolute(),
            "{label}: source_path must not be a host path: {source_path}"
        );
    }
    if body["truncated"] == false && body["complete"] == true {
        assert_eq!(
            body["output_bytes"], oracle.stdout_bytes as u64,
            "{label}: complete output_bytes must equal raw git blame stdout bytes"
        );
    }
    body
}

fn assert_capabilities(
    port: u16,
    expected_endpoints: usize,
    expected_features: usize,
    expect_history: bool,
    expect_blame: bool,
    default_limits: &Value,
    forbidden: &[PathBuf],
) {
    let (status, _headers, caps) = get_json(port, "/api/v1/capabilities");
    assert_eq!(status, 200, "{caps}");
    assert_eq!(
        caps["endpoints"].as_array().unwrap().len(),
        expected_endpoints
    );
    assert_eq!(
        caps["features"].as_object().unwrap().len(),
        expected_features
    );
    assert_eq!(caps["limits"].as_object().unwrap().len(), 76);
    assert_eq!(&caps["limits"], default_limits);
    assert_eq!(
        caps["features"]["mount_file_history"] == json!(true),
        expect_history,
        "{caps}"
    );
    assert_eq!(
        caps["features"]["mount_file_blame"] == json!(true),
        expect_blame,
        "{caps}"
    );
    assert_eq!(
        caps["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|endpoint| endpoint == "/api/v1/file/mount-history"),
        expect_history,
        "{caps}"
    );
    assert_eq!(
        caps["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|endpoint| endpoint == "/api/v1/file/mount-blame"),
        expect_blame,
        "{caps}"
    );
    assert_no_path_or_stderr_leak(&caps, forbidden);
    for forbidden_key in [
        "authorization",
        "authorized_mount_roots",
        "mount_history_roots",
        "mount_blame_roots",
        "repositories",
        "workspace_repositories",
    ] {
        assert!(caps.get(forbidden_key).is_none(), "{forbidden_key}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mount_blame_http_matches_library_git_oracle_capabilities_and_readonly() {
    let fx = base_fixture();
    let auth = fx.authorized();
    let forbidden = fx.forbidden_paths();
    let default_server = TestServer::start(xref_server::router_with_workers(
        fx.pool(Some(&fx.gen_a)),
        None,
        2,
        Vec::new(),
    ))
    .await;
    let (status, _, default_caps) = get_json(default_server.port, "/api/v1/capabilities");
    assert_eq!(status, 200);
    assert_eq!(default_caps["endpoints"].as_array().unwrap().len(), 36);
    assert_eq!(default_caps["features"].as_object().unwrap().len(), 34);
    assert_eq!(default_caps["limits"].as_object().unwrap().len(), 76);
    let default_limits = default_caps["limits"].clone();
    assert_capabilities(
        default_server.port,
        36,
        34,
        false,
        false,
        &default_limits,
        &forbidden,
    );

    // Static fallback on unregistered default router is real HTML, never JSON.
    let static_dir = fx._tmp.path().join("static-spa");
    fs::create_dir_all(&static_dir).unwrap();
    write(
        &static_dir,
        "index.html",
        "<!doctype html><html><title>spa</title></html>",
    );
    let static_default = TestServer::start(xref_server::router_with_workers(
        fx.pool(Some(&fx.gen_a)),
        Some(static_dir),
        2,
        Vec::new(),
    ))
    .await;
    let (status, headers, body) = raw_http(
        static_default.port,
        "GET",
        &blame_uri(&fx.gen_a, &format!("{MOUNT_ONE}/{SAME_PATH}"), 1, 3),
    );
    assert_eq!(status, 200);
    assert!(
        header_value(&headers, "content-type")
            .unwrap_or("")
            .contains("text/html"),
        "{headers:?}"
    );
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("<!doctype html>"), "{html}");
    assert!(!html.contains("recorded_commit"), "{html}");

    let blame_server =
        TestServer::start(fx.blame_router(Some(&fx.gen_a), auth.clone(), None)).await;
    assert_capabilities(
        blame_server.port,
        37,
        35,
        false,
        true,
        &default_limits,
        &forbidden,
    );
    // Explicit default route is unregistered: 404 without static_dir.
    let (status, _headers, missing) = get_json(
        default_server.port,
        &fx.uri(&fx.gen_a, &format!("{MOUNT_ONE}/{SAME_PATH}"), 1, 1),
    );
    assert_eq!(status, 404, "{missing}");

    // History-only opt-in does not enable or advertise mount-blame.
    let history_only = TestServer::start(fx.history_router(Some(&fx.gen_a), auth.clone())).await;
    assert_capabilities(
        history_only.port,
        37,
        35,
        true,
        false,
        &default_limits,
        &forbidden,
    );
    let (status, _headers, error) = get_json(
        history_only.port,
        &fx.uri(&fx.gen_a, &format!("{MOUNT_ONE}/{SAME_PATH}"), 1, 1),
    );
    assert_eq!(status, 404, "{error}");
    // Existing mount-history route still works on history-only router.
    let history_uri = format!(
        "/api/v1/file/mount-history?snapshot_id={}&path={}",
        query_encode(&fx.gen_a),
        query_encode(&format!("{MOUNT_ONE}/{SAME_PATH}")),
    );
    let (status, _headers, history_body) = get_json(history_only.port, &history_uri);
    assert_eq!(status, 200, "{history_body}");
    assert_eq!(history_body["recorded_commit"], fx.commit_one_a);

    // Blame-only opt-in does not enable mount-history.
    let (status, _headers, error) = get_json(blame_server.port, &history_uri);
    assert_eq!(status, 404, "{error}");

    // HEAD is explicit 405 Allow GET with empty body (no handler/Git side
    // effects); POST is 405 empty.
    let (status, headers, body) = raw_http(
        blame_server.port,
        "HEAD",
        &fx.uri(&fx.gen_a, &format!("{MOUNT_ONE}/{SAME_PATH}"), 1, 3),
    );
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, _headers, body) = raw_http(
        blame_server.port,
        "POST",
        &fx.uri(&fx.gen_a, &format!("{MOUNT_ONE}/{SAME_PATH}"), 1, 3),
    );
    assert_eq!(status, 405);
    assert!(body.is_empty());

    // Positive real TCP/library/oracle cases across A/B fixed generations,
    // same project/file/OID alternate roots, near-prefix mounts, special
    // literal path/mount, CRLF without final LF, whole-file rename, and
    // linked worktree.
    let before_workspace = tree_snapshot(&fx.workspace);
    let before_one_git = tree_snapshot(&fx.mount_one.join(".git"));
    let before_two_git = tree_snapshot(&fx.mount_two.join(".git"));
    let before_linked_primary = tree_snapshot(&fx.linked_primary);
    let before_index = tree_snapshot(&fx.index);
    let searcher_a = fx.searcher(Some(&fx.gen_a));
    let searcher_b = fx.searcher(Some(&fx.gen_b));

    assert_http_matches_library_and_oracle(
        &blame_server,
        &fx,
        &searcher_a,
        &auth,
        &fx.gen_a,
        &format!("{MOUNT_ONE}/{SAME_PATH}"),
        MOUNT_ONE,
        "shared/project",
        &fx.commit_one_a,
        SAME_PATH,
        &fx.mount_one,
        1,
        3,
        "mount-one A same",
    );
    assert_http_matches_library_and_oracle(
        &blame_server,
        &fx,
        &searcher_a,
        &auth,
        &fx.gen_a,
        &format!("{MOUNT_TWO}/{SAME_PATH}"),
        MOUNT_TWO,
        "shared/project",
        &fx.commit_two_a,
        SAME_PATH,
        &fx.mount_two,
        1,
        3,
        "mount-two A same",
    );
    assert_http_matches_library_and_oracle(
        &blame_server,
        &fx,
        &searcher_a,
        &auth,
        &fx.gen_a,
        &format!("{MOUNT_A}/{SAME_PATH}"),
        MOUNT_A,
        "shared/project",
        &fx.commit_a,
        SAME_PATH,
        &fx.mount_a,
        1,
        2,
        "mount a A",
    );
    assert_http_matches_library_and_oracle(
        &blame_server,
        &fx,
        &searcher_a,
        &auth,
        &fx.gen_a,
        &format!("{MOUNT_A2}/{SAME_PATH}"),
        MOUNT_A2,
        "shared/project",
        &fx.commit_a2,
        SAME_PATH,
        &fx.mount_a2,
        1,
        2,
        "mount a2 A",
    );
    assert_http_matches_library_and_oracle(
        &blame_server,
        &fx,
        &searcher_a,
        &auth,
        &fx.gen_a,
        &format!("{MOUNT_SAME_A}/{SAME_PATH}"),
        MOUNT_SAME_A,
        "same/oid",
        &fx.same_oid_commit,
        SAME_PATH,
        &fx.mount_same_a,
        1,
        2,
        "same oid mount-a",
    );
    assert_http_matches_library_and_oracle(
        &blame_server,
        &fx,
        &searcher_a,
        &auth,
        &fx.gen_a,
        &format!("{MOUNT_SAME_B}/{SAME_PATH}"),
        MOUNT_SAME_B,
        "same/oid",
        &fx.same_oid_commit,
        SAME_PATH,
        &fx.mount_same_b,
        1,
        2,
        "same oid mount-b",
    );
    assert_http_matches_library_and_oracle(
        &blame_server,
        &fx,
        &searcher_a,
        &auth,
        &fx.gen_a,
        &format!("{MOUNT_SPECIAL}/{SAME_PATH}"),
        MOUNT_SPECIAL,
        "special/project",
        &fx.special_commit,
        SAME_PATH,
        &fx.mount_special,
        1,
        2,
        "special literal mount",
    );
    assert_http_matches_library_and_oracle(
        &blame_server,
        &fx,
        &searcher_a,
        &auth,
        &fx.gen_a,
        &format!("{MOUNT_LINKED}/{SAME_PATH}"),
        MOUNT_LINKED,
        "linked/project",
        &fx.linked_commit,
        SAME_PATH,
        &fx.mount_linked,
        1,
        2,
        "linked worktree mount",
    );
    assert_http_matches_library_and_oracle(
        &blame_server,
        &fx,
        &searcher_a,
        &auth,
        &fx.gen_a,
        &format!("{MOUNT_ONE}/{SPECIAL_PATH}"),
        MOUNT_ONE,
        "shared/project",
        &fx.commit_one_a,
        SPECIAL_PATH,
        &fx.mount_one,
        1,
        2,
        "unicode space + literal %2B path",
    );
    let crlf_blob = raw_blob(&fx.mount_one, &fx.commit_one_a, CRLF_PATH);
    assert_eq!(raw_line_count(&crlf_blob), 3);
    let crlf_a = assert_http_matches_library_and_oracle(
        &blame_server,
        &fx,
        &searcher_a,
        &auth,
        &fx.gen_a,
        &format!("{MOUNT_ONE}/{CRLF_PATH}"),
        MOUNT_ONE,
        "shared/project",
        &fx.commit_one_a,
        CRLF_PATH,
        &fx.mount_one,
        1,
        3,
        "crlf/no-final-lf A",
    );
    assert_eq!(crlf_a["lines"].as_array().unwrap().len(), 3);
    assert_eq!(crlf_a["complete"], true);

    // Generation B fixed server: changed commits and whole-file rename with
    // repo-relative porcelain source paths.
    let blame_server_b =
        TestServer::start(fx.blame_router(Some(&fx.gen_b), auth.clone(), None)).await;
    let one_b = assert_http_matches_library_and_oracle(
        &blame_server_b,
        &fx,
        &searcher_b,
        &auth,
        &fx.gen_b,
        &format!("{MOUNT_ONE}/{SAME_PATH}"),
        MOUNT_ONE,
        "shared/project",
        &fx.commit_one_b,
        SAME_PATH,
        &fx.mount_one,
        1,
        4,
        "mount-one B same",
    );
    assert_eq!(one_b["lines"][1]["commit"], fx.commit_one_b);
    assert_eq!(one_b["lines"][0]["commit"], fx.commit_one_a);
    let renamed = assert_http_matches_library_and_oracle(
        &blame_server_b,
        &fx,
        &searcher_b,
        &auth,
        &fx.gen_b,
        &format!("{MOUNT_ONE}/{RENAME_NEW}"),
        MOUNT_ONE,
        "shared/project",
        &fx.commit_one_b,
        RENAME_NEW,
        &fx.mount_one,
        1,
        2,
        "whole-file rename B",
    );
    let renamed_sources: Vec<&str> = renamed["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["source_path"].as_str().unwrap())
        .collect();
    assert!(
        renamed_sources.contains(&RENAME_OLD),
        "whole-file rename should preserve earlier porcelain source_path: {renamed_sources:?}"
    );
    assert!(
        renamed_sources
            .iter()
            .all(|path| *path != format!("{MOUNT_ONE}/{RENAME_OLD}")),
        "source_path must not be workspace-prefixed: {renamed_sources:?}"
    );
    let crlf_b = assert_http_matches_library_and_oracle(
        &blame_server_b,
        &fx,
        &searcher_b,
        &auth,
        &fx.gen_b,
        &format!("{MOUNT_TWO}/{CRLF_PATH}"),
        MOUNT_TWO,
        "shared/project",
        &fx.commit_two_b,
        CRLF_PATH,
        &fx.mount_two,
        1,
        3,
        "crlf/no-final-lf B",
    );
    assert_eq!(crlf_b["lines"].as_array().unwrap().len(), 3);

    // Fixed A/B handles never drift after live HEAD C + dirty worktrees; B pin
    // on A server and A pin on B server are typed 409 snapshot_mismatch.
    for (server, pin, wrong_pin) in [
        (&blame_server, &fx.gen_a, &fx.gen_b),
        (&blame_server_b, &fx.gen_b, &fx.gen_a),
    ] {
        let (_, _, body) = get_json(
            server.port,
            &fx.uri(pin, &format!("{MOUNT_ONE}/{SAME_PATH}"), 1, 2),
        );
        assert_eq!(
            body["recorded_commit"].as_str(),
            Some(if pin == &fx.gen_a {
                fx.commit_one_a.as_str()
            } else {
                fx.commit_one_b.as_str()
            })
        );
        for bad_pin in [wrong_pin.clone(), "CURRENT".to_string(), format!(" {pin} ")] {
            let (status, _headers, error) = get_json(
                server.port,
                &fx.uri(&bad_pin, &format!("{MOUNT_ONE}/{SAME_PATH}"), 1, 1),
            );
            assert_error(
                status,
                &error,
                409,
                "snapshot_mismatch",
                &forbidden,
                &format!("wrong pin {bad_pin:?}"),
            );
        }
    }
    for bad_pin in ["", "   ", "\t\n"] {
        let (status, _headers, error) = get_json(
            blame_server.port,
            &fx.uri(bad_pin, &format!("{MOUNT_ONE}/{SAME_PATH}"), 1, 1),
        );
        assert_error(status, &error, 400, "bad_request", &forbidden, "blank pin");
    }

    // Read-only: source workspace, mount Git dirs, linked primary and immutable
    // index are byte-identical after every query above.
    assert_eq!(tree_snapshot(&fx.workspace), before_workspace);
    assert_eq!(tree_snapshot(&fx.mount_one.join(".git")), before_one_git);
    assert_eq!(tree_snapshot(&fx.mount_two.join(".git")), before_two_git);
    assert_eq!(tree_snapshot(&fx.linked_primary), before_linked_primary);
    assert_eq!(tree_snapshot(&fx.index), before_index);
    assert!(!fx.mount_one.join(".git").join("index.lock").exists());
    assert!(!fx.mount_two.join(".git").join("index.lock").exists());
    assert_ne!(git(&fx.mount_one, &["rev-parse", "HEAD"]), fx.commit_one_a);
    assert_eq!(
        fs::read_to_string(fx.mount_one.join(SAME_PATH)).unwrap(),
        "DIRTY LIVE WORKTREE MUST NOT APPEAR\n"
    );
    let _ = &fx.commit_one_b;
    let _ = &fx.commit_two_b;
    let _ = fx.vendor.clone();
    let _ = fx.gen_dirty.clone();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mount_blame_http_strict_query_errors_capabilities_and_independent_optins() {
    let fx = base_fixture();
    let auth = fx.authorized();
    let forbidden = fx.forbidden_paths();

    // Create mutated index copies before any SearcherPool opens the main index
    // (Windows SQLite byte-range locks can reject copying an open DB file).
    let legacy_index = fx._tmp.path().join("legacy-index");
    copy_dir_all(&fx.index, &legacy_index);
    edit_manifest(&legacy_index, &fx.gen_a, |manifest| {
        manifest
            .as_object_mut()
            .unwrap()
            .remove("workspace_repositories");
    });
    let overlap_index = fx._tmp.path().join("overlap-index");
    copy_dir_all(&fx.index, &overlap_index);
    edit_manifest(&overlap_index, &fx.gen_a, |manifest| {
        let repos = manifest["workspace_repositories"]["repositories"]
            .as_array_mut()
            .unwrap();
        let mut nested = repos
            .iter()
            .find(|entry| entry["mount"] == MOUNT_ONE)
            .unwrap()
            .clone();
        nested["mount"] = json!(format!("{MOUNT_ONE}/nested"));
        repos.push(nested);
    });
    let absolute_project_name = fx.mount_one.to_string_lossy().into_owned();
    let absolute_index = fx._tmp.path().join("absolute-project-index");
    copy_dir_all(&fx.index, &absolute_index);
    edit_manifest(&absolute_index, &fx.gen_a, |manifest| {
        manifest["workspace_repositories"]["repositories"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|entry| entry["mount"] == MOUNT_ONE)
            .unwrap()["name"] = json!(absolute_project_name.clone());
    });

    let server = TestServer::start(fx.blame_router(Some(&fx.gen_a), auth.clone(), None)).await;
    let path = format!("{MOUNT_ONE}/{SAME_PATH}");

    // Strict query whitelist: missing required, duplicate known, unknown,
    // percent/UTF-8 malformed, and all budget/selection/revision keys are 400.
    let base = fx.uri(&fx.gen_a, &path, 1, 2);
    for (uri, label) in [
        ("/api/v1/file/mount-blame".to_string(), "empty query"),
        (format!("/api/v1/file/mount-blame?path={}&start_line=1&end_line=1", query_encode(&path)), "missing pin"),
        (format!("/api/v1/file/mount-blame?snapshot_id={}&start_line=1&end_line=1", query_encode(&fx.gen_a)), "missing path"),
        (format!("/api/v1/file/mount-blame?snapshot_id={}&path={}&end_line=1", query_encode(&fx.gen_a), query_encode(&path)), "missing start"),
        (format!("/api/v1/file/mount-blame?snapshot_id={}&path={}&start_line=1", query_encode(&fx.gen_a), query_encode(&path)), "missing end"),
        (format!("{base}&path={}", query_encode(&path)), "duplicate path"),
        (format!("{base}&snapshot_id={}", query_encode(&fx.gen_a)), "duplicate pin"),
        (format!("{base}&start_line=1"), "duplicate start"),
        (format!("{base}&end_line=2"), "duplicate end"),
        (format!("{base}&unknown=1"), "unknown key"),
        (format!("{base}&repo=/elsewhere"), "repo key"),
        (format!("{base}&root=/elsewhere"), "root key"),
        (format!("{base}&commit={}", fx.commit_one_a), "commit key"),
        (format!("{base}&mount={MOUNT_ONE}"), "mount key"),
        (format!("{base}&project=shared/project"), "project key"),
        (format!("{base}&limit=1"), "limit key"),
        (format!("{base}&max_lines=1"), "max_lines key"),
        (format!("{base}&max_output_bytes=1"), "max_output_bytes key"),
        (format!("{base}&timeout_ms=1"), "timeout_ms key"),
        (format!("{base}&timeout=1"), "timeout key"),
        (format!("{base}&max%5Flines=1"), "encoded max_lines key"),
        (format!("/api/v1/file/mount-blame?snapshot_id={}&path={}&start_line=abc&end_line=2", query_encode(&fx.gen_a), query_encode(&path)), "malformed start"),
        (format!("/api/v1/file/mount-blame?snapshot_id={}&path={}&start_line=1&end_line=18446744073709551616", query_encode(&fx.gen_a), query_encode(&path)), "overflow end"),
        (format!("/api/v1/file/mount-blame?snapshot_id={}&path=src/liter%ZZ.c&start_line=1&end_line=1", query_encode(&fx.gen_a)), "malformed percent value"),
        (format!("/api/v1/file/mount-blame?snapshot_id={}&path=src/t%FF.c&start_line=1&end_line=1", query_encode(&fx.gen_a)), "invalid UTF-8 value"),
        ("/api/v1/file/mount-blame?snapshot_id=%FF&path=x&start_line=1&end_line=1".to_string(), "invalid UTF-8 pin"),
        (format!("/api/v1/file/mount-blame?snapshot_id={}&path=src/liter%2&start_line=1&end_line=1", query_encode(&fx.gen_a)), "truncated percent"),
    ] {
        let (status, _headers, error) = get_json(server.port, &uri);
        assert_error(status, &error, 400, "bad_request", &forbidden, label);
        assert!(
            error.get("recorded_commit").is_none(),
            "{label}: error must not return success fields: {error}"
        );
    }

    // Invalid path and range/EOF errors are typed 400; valid unowned/uncaptured
    // paths are 404; uncaptured/missing file never becomes empty success.
    for (bad_path, expected_status, expected_code, label) in [
        (
            "/abs/src/same.c".to_string(),
            400,
            "bad_request",
            "absolute path",
        ),
        (
            "mount-one/../escape.c".to_string(),
            400,
            "bad_request",
            "dotdot path",
        ),
        (
            "mount-one//src/same.c".to_string(),
            400,
            "bad_request",
            "empty segment path",
        ),
        (
            "mount-one\\src\\same.c".to_string(),
            400,
            "bad_request",
            "backslash path",
        ),
        (
            "loose.c".to_string(),
            404,
            "not_found",
            "loose path not owned by mount",
        ),
        (
            format!("{MOUNT_ONE}/src/missing.c"),
            404,
            "mount_file_uncaptured",
            "uncaptured missing file",
        ),
        (
            format!("{MOUNT_ONE}/src/bin.dat"),
            404,
            "mount_file_uncaptured",
            "uncaptured binary",
        ),
        (
            // Literal colon is not a path validation error (only mount keys
            // reject it); existing index builder colon path limitation means
            // this valid mount-owned path is uncaptured -> 404.
            format!("{MOUNT_ONE}/src/colon:name.c"),
            404,
            "mount_file_uncaptured",
            "literal colon path is uncaptured 404 not invalid 400",
        ),
        (
            "vendor/non-git/src/vendor.c".to_string(),
            409,
            "mount_file_provenance_unavailable",
            "non-git vendor mount",
        ),
    ] {
        let (status, _headers, error) = get_json(server.port, &fx.uri(&fx.gen_a, &bad_path, 1, 1));
        assert_error(
            status,
            &error,
            expected_status,
            expected_code,
            &forbidden,
            label,
        );
    }
    for (start, end, label) in [
        (0usize, 1usize, "zero start"),
        (1, 0, "zero end"),
        (3, 2, "start > end"),
        (1, 201, "span > max_lines 200"),
        (99, 100, "past EOF"),
        (3, 9, "range overlaps past EOF"),
    ] {
        let (status, _headers, error) =
            get_json(server.port, &fx.uri(&fx.gen_a, &path, start, end));
        assert_error(status, &error, 400, "bad_request", &forbidden, label);
    }

    // Authorization/provenance/root errors fail closed with typed codes and
    // zero host path/Git stderr; no fallback to single-repo blame.
    let empty_auth = TestServer::start(fx.blame_router(Some(&fx.gen_a), Vec::new(), None)).await;
    let (status, _headers, error) = get_json(empty_auth.port, &fx.uri(&fx.gen_a, &path, 1, 1));
    assert_error(
        status,
        &error,
        409,
        "mount_file_authorization_unavailable",
        &forbidden,
        "empty authorization",
    );
    for (wrong_auth, label) in [
        (
            vec![AuthorizedMountRoot {
                mount: MOUNT_ONE.to_string(),
                repo_root: fx.mount_two.clone(),
            }],
            "wrong root",
        ),
        (
            vec![AuthorizedMountRoot {
                mount: MOUNT_A.to_string(),
                repo_root: fx.mount_a2.clone(),
            }],
            "near-prefix wrong root",
        ),
        (
            vec![AuthorizedMountRoot {
                mount: MOUNT_SAME_A.to_string(),
                repo_root: fx.mount_same_b.clone(),
            }],
            "same OID alternate checkout",
        ),
        (
            vec![AuthorizedMountRoot {
                mount: MOUNT_LINKED.to_string(),
                repo_root: fx.linked_primary.clone(),
            }],
            "linked primary instead of worktree",
        ),
        (
            vec![AuthorizedMountRoot {
                mount: MOUNT_ONE.to_string(),
                repo_root: PathBuf::from("relative-root"),
            }],
            "relative root",
        ),
        (
            vec![
                AuthorizedMountRoot {
                    mount: MOUNT_ONE.to_string(),
                    repo_root: fx.mount_one.clone(),
                },
                AuthorizedMountRoot {
                    mount: MOUNT_ONE.to_string(),
                    repo_root: fx.mount_one.clone(),
                },
            ],
            "duplicate mapping",
        ),
    ] {
        let query_path = if label.contains("near-prefix") {
            format!("{MOUNT_A2}/{SAME_PATH}")
        } else if label.contains("same OID") {
            format!("{MOUNT_SAME_A}/{SAME_PATH}")
        } else if label.contains("linked") {
            format!("{MOUNT_LINKED}/{SAME_PATH}")
        } else {
            path.clone()
        };
        let auth_server =
            TestServer::start(fx.blame_router(Some(&fx.gen_a), wrong_auth, None)).await;
        let (status, _headers, error) =
            get_json(auth_server.port, &fx.uri(&fx.gen_a, &query_path, 1, 1));
        assert_error(
            status,
            &error,
            409,
            "mount_file_authorization_unavailable",
            &forbidden,
            label,
        );
    }

    // Dirty captured generation: typed provenance failure before any success.
    let dirty_server =
        TestServer::start(fx.blame_router(Some(&fx.gen_dirty), auth.clone(), None)).await;
    let (status, _headers, error) =
        get_json(dirty_server.port, &fx.uri(&fx.gen_dirty, &path, 1, 1));
    assert_error(
        status,
        &error,
        409,
        "mount_file_provenance_unavailable",
        &forbidden,
        "dirty captured generation",
    );

    // Legacy/malformed/overlap/absolute-project manifest mutations use real
    // fixed snapshot indexes and fail typed provenance before Git.
    let legacy_pool = SearcherPool::open_generation(&legacy_index, &fx.gen_a, 2).unwrap();
    let legacy_server = TestServer::start(xref_server::router_with_workers_and_mount_file_blame(
        legacy_pool,
        None,
        2,
        Vec::new(),
        None,
        auth.clone(),
    ))
    .await;
    let (status, _headers, error) = get_json(legacy_server.port, &fx.uri(&fx.gen_a, &path, 1, 1));
    assert_error(
        status,
        &error,
        409,
        "mount_file_provenance_unavailable",
        &forbidden,
        "legacy missing workspace_repositories",
    );

    let overlap_pool = SearcherPool::open_generation(&overlap_index, &fx.gen_a, 2).unwrap();
    let overlap_server = TestServer::start(xref_server::router_with_workers_and_mount_file_blame(
        overlap_pool,
        None,
        2,
        Vec::new(),
        None,
        auth.clone(),
    ))
    .await;
    let (status, _headers, error) = get_json(overlap_server.port, &fx.uri(&fx.gen_a, &path, 1, 1));
    assert_error(
        status,
        &error,
        409,
        "mount_file_provenance_unavailable",
        &forbidden,
        "overlapping/nested mount catalog",
    );

    let absolute_pool = SearcherPool::open_generation(&absolute_index, &fx.gen_a, 2).unwrap();
    let absolute_server = TestServer::start(xref_server::router_with_workers_and_mount_file_blame(
        absolute_pool,
        None,
        2,
        Vec::new(),
        None,
        auth.clone(),
    ))
    .await;
    let (status, _headers, error) = get_json(absolute_server.port, &fx.uri(&fx.gen_a, &path, 1, 1));
    assert_error(
        status,
        &error,
        409,
        "mount_file_provenance_unavailable",
        &forbidden,
        "absolute project name",
    );
    assert!(
        !serde_json::to_string(&error)
            .unwrap()
            .contains(&absolute_project_name),
        "absolute project name must not be echoed: {error}"
    );

    // Simultaneously enable both routes with independent authorization roots:
    // history may only use mount-one; blame may only use mount-two.
    let combined = TestServer::start(fx.combined_router(
        Some(&fx.gen_a),
        vec![AuthorizedMountRoot {
            mount: MOUNT_ONE.to_string(),
            repo_root: fx.mount_one.clone(),
        }],
        vec![AuthorizedMountRoot {
            mount: MOUNT_TWO.to_string(),
            repo_root: fx.mount_two.clone(),
        }],
    ))
    .await;
    let (status, _, combined_caps) = get_json(combined.port, "/api/v1/capabilities");
    assert_eq!(status, 200);
    assert_eq!(combined_caps["endpoints"].as_array().unwrap().len(), 38);
    assert_eq!(combined_caps["features"].as_object().unwrap().len(), 36);
    assert_eq!(combined_caps["features"]["mount_file_history"], true);
    assert_eq!(combined_caps["features"]["mount_file_blame"], true);
    assert_eq!(combined_caps["limits"].as_object().unwrap().len(), 76);
    assert_no_path_or_stderr_leak(&combined_caps, &forbidden);
    let (status, _, history_ok) = get_json(
        combined.port,
        &format!(
            "/api/v1/file/mount-history?snapshot_id={}&path={}",
            query_encode(&fx.gen_a),
            query_encode(&format!("{MOUNT_ONE}/{SAME_PATH}")),
        ),
    );
    assert_eq!(status, 200, "{history_ok}");
    let (status, _, history_denied) = get_json(
        combined.port,
        &format!(
            "/api/v1/file/mount-history?snapshot_id={}&path={}",
            query_encode(&fx.gen_a),
            query_encode(&format!("{MOUNT_TWO}/{SAME_PATH}")),
        ),
    );
    assert_error(
        status,
        &history_denied,
        409,
        "mount_file_authorization_unavailable",
        &forbidden,
        "history must not borrow blame roots",
    );
    let (status, _, blame_ok) = get_json(
        combined.port,
        &fx.uri(&fx.gen_a, &format!("{MOUNT_TWO}/{SAME_PATH}"), 1, 2),
    );
    assert_eq!(status, 200, "{blame_ok}");
    let (status, _, blame_denied) = get_json(combined.port, &fx.uri(&fx.gen_a, &path, 1, 2));
    assert_error(
        status,
        &blame_denied,
        409,
        "mount_file_authorization_unavailable",
        &forbidden,
        "blame must not borrow history roots",
    );
}

struct CapFixture {
    _tmp: tempfile::TempDir,
    workspace: PathBuf,
    index: PathBuf,
    cap: PathBuf,
    shallow: PathBuf,
    partial: PathBuf,
    missing: PathBuf,
    commit_cap: String,
    commit_shallow: String,
    commit_partial: String,
    commit_missing: String,
    gen: String,
}

fn cap_fixture() -> CapFixture {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("workspace");
    let index = tmp.path().join("index");
    fs::create_dir_all(&workspace).unwrap();
    write(
        &workspace,
        ".repo/manifest.xml",
        "<manifest>\n  <project name=\"cap/project\" path=\"cap\"/>\n  <project name=\"shallow/project\" path=\"shallow\"/>\n  <project name=\"partial/project\" path=\"partial\"/>\n  <project name=\"missing/project\" path=\"missing\"/>\n</manifest>\n",
    );
    let cap = workspace.join("cap");
    init_repo(&cap, "Cap", "cap@example.test");
    let mut large = String::new();
    for line in 1..=100 {
        large.push_str(&format!(
            "int cap_line_{line}(void) {{ /* {} */ return {line}; }}\n",
            "x".repeat(3_500)
        ));
    }
    write(&cap, "src/big.c", &large);
    write(&cap, "src/tiny.c", "one\ntwo\n");
    let commit_cap = commit_all(&cap, "cap A");

    let shallow = workspace.join("shallow");
    init_repo(&shallow, "Shallow", "shallow@example.test");
    write(
        &shallow,
        "src/same.c",
        "int shallow_one(void) { return 1; }\nint shallow_two(void) { return 2; }\n",
    );
    let commit_shallow = commit_all(&shallow, "shallow A");
    fs::write(
        shallow.join(".git").join("shallow"),
        format!("{commit_shallow}\n"),
    )
    .unwrap();

    let partial = workspace.join("partial");
    init_repo(&partial, "Partial", "partial@example.test");
    write(
        &partial,
        "src/same.c",
        "int partial_one(void) { return 1; }\n",
    );
    let commit_partial = commit_all(&partial, "partial A");
    git(&partial, &["config", "remote.origin.promisor", "true"]);

    let missing = workspace.join("missing");
    init_repo(&missing, "Missing", "missing@example.test");
    write(
        &missing,
        "src/same.c",
        "int missing_one(void) { return 1; }\n",
    );
    let commit_missing = commit_all(&missing, "missing A");

    let (gen, manifest) = build_generation(&workspace, &index);
    assert_eq!(
        manifest["workspace_repositories"]["repositories"][0]["source_revision"]["commit"],
        commit_cap
    );
    CapFixture {
        _tmp: tmp,
        workspace,
        index,
        cap,
        shallow,
        partial,
        missing,
        commit_cap,
        commit_shallow,
        commit_partial,
        commit_missing,
        gen,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mount_blame_http_preserves_output_cap_shallow_partial_and_missing_object_semantics() {
    let fx = cap_fixture();
    let forbidden = vec![
        fx._tmp.path().to_path_buf(),
        fx.workspace.clone(),
        fx.index.clone(),
        fx.cap.clone(),
        fx.shallow.clone(),
        fx.partial.clone(),
        fx.missing.clone(),
    ];
    let auth = vec![
        AuthorizedMountRoot {
            mount: "cap".to_string(),
            repo_root: fx.cap.clone(),
        },
        AuthorizedMountRoot {
            mount: "shallow".to_string(),
            repo_root: fx.shallow.clone(),
        },
        AuthorizedMountRoot {
            mount: "partial".to_string(),
            repo_root: fx.partial.clone(),
        },
        AuthorizedMountRoot {
            mount: "missing".to_string(),
            repo_root: fx.missing.clone(),
        },
    ];
    let pool = SearcherPool::open_generation(&fx.index, &fx.gen, 2).unwrap();
    let server = TestServer::start(xref_server::router_with_workers_and_mount_file_blame(
        pool,
        None,
        2,
        Vec::new(),
        None,
        auth.clone(),
    ))
    .await;

    // Output byte cap returns explicit partial prefix with fixed 262144 bytes,
    // never complete/empty success.
    let (status, _headers, capped) =
        get_json(server.port, &blame_uri(&fx.gen, "cap/src/big.c", 1, 100));
    assert_eq!(status, 200, "{capped}");
    assert_closed_mount_blame_response(&capped);
    assert_eq!(capped["recorded_commit"], fx.commit_cap);
    assert_eq!(capped["complete"], false);
    assert_eq!(capped["truncated"], true);
    assert_eq!(capped["shallow"], false);
    assert_eq!(capped["output_bytes"], 262_144);
    assert_eq!(
        capped["incomplete_reasons"],
        json!(["output_byte_limit_reached"])
    );
    let capped_lines = capped["lines"].as_array().unwrap();
    assert!(!capped_lines.is_empty() && capped_lines.len() < 100);
    for (index, line) in capped_lines.iter().enumerate() {
        assert_eq!(line["line_number"], (index + 1) as u64);
    }
    assert_no_path_or_stderr_leak(&capped, &forbidden);

    // Shallow repository yields explicit shallow partial with full requested
    // range, complete=false/truncated=false, never false complete.
    let (status, _headers, shallow) =
        get_json(server.port, &blame_uri(&fx.gen, "shallow/src/same.c", 1, 2));
    assert_eq!(status, 200, "{shallow}");
    assert_closed_mount_blame_response(&shallow);
    assert_eq!(shallow["shallow"], true);
    assert_eq!(shallow["complete"], false);
    assert_eq!(shallow["truncated"], false);
    assert_eq!(shallow["incomplete_reasons"], json!(["shallow_repository"]));
    assert_eq!(shallow["lines"].as_array().unwrap().len(), 2);

    // Partial/promisor repository maps typed unsupported (no writes/fetch).
    let before_partial = tree_snapshot(&fx.partial.join(".git"));
    let (status, _headers, error) =
        get_json(server.port, &blame_uri(&fx.gen, "partial/src/same.c", 1, 1));
    assert_error(
        status,
        &error,
        409,
        "history_repository_unsupported",
        &forbidden,
        "partial/promisor repo",
    );
    assert_eq!(tree_snapshot(&fx.partial.join(".git")), before_partial);

    // Missing tree object maps typed object missing (no fallback/empty 200).
    let tree_oid = git(
        &fx.missing,
        &["rev-parse", &format!("{}^{{tree}}", fx.commit_missing)],
    );
    let object_path = fx
        .missing
        .join(".git")
        .join("objects")
        .join(&tree_oid[..2])
        .join(&tree_oid[2..]);
    assert!(
        object_path.is_file(),
        "expected loose tree object {object_path:?}"
    );
    let object_bytes = fs::read(&object_path).unwrap();
    fs::remove_file(&object_path).unwrap();
    let before_missing_git = tree_snapshot(&fx.missing.join(".git"));
    let (status, _headers, error) =
        get_json(server.port, &blame_uri(&fx.gen, "missing/src/same.c", 1, 1));
    assert_error(
        status,
        &error,
        409,
        "history_object_missing",
        &forbidden,
        "missing tree object",
    );
    assert_eq!(tree_snapshot(&fx.missing.join(".git")), before_missing_git);
    fs::write(&object_path, object_bytes).unwrap();
    let _ = (&fx.commit_shallow, &fx.commit_partial);
}
