//! #292 real multi-mount fixed-pair fixed-snapshot HTTP tests for the explicit
//! embedder opt-in `GET /api/v1/file/mount-diff` route.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{json, Value};
use xref_index::history::{
    pinned_mount_file_diff_for_snapshots, AuthorizedMountRoot, FileDiffLineKind, FileDiffOptions,
};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{Searcher, SearcherPool};

const MOUNT_ONE: &str = "mount-one";
const MOUNT_TWO: &str = "mount-two";
const SAME_PATH: &str = "src/same.c";
const SPECIAL_PATH: &str = "src/中文 空格+a+%2B.c";
const CRLF_PATH: &str = "src/crlf 行.c";
const NO_NEWLINE_PATH: &str = "src/no_newline.c";
const UNCHANGED_PATH: &str = "src/unchanged.txt";
const BINARY_PATH: &str = "src/bin.dat";
const DELETED_PATH: &str = "src/deleted.c";
const ADDED_PATH: &str = "src/added.c";
const RENAMED_OLD_PATH: &str = "src/old_name.c";
const RENAMED_NEW_PATH: &str = "src/new_name.c";
const MODE_ONLY_PATH: &str = "src/mode_only.c";

static GIT_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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

fn init_repo(root: &Path, name: &str, email: &str, branch: &str) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", email]);
    git(root, &["config", "user.name", name]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.safecrlf", "false"]);
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "core.ignorecase", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    git(
        root,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
    );
}

fn commit_all(root: &Path, message: &str, timestamp: u64) -> String {
    git(root, &["add", "-A"]);
    let date = format!("{timestamp} +0000");
    git_with_env(
        root,
        &["commit", "-q", "-m", message],
        &[("GIT_AUTHOR_DATE", &date), ("GIT_COMMITTER_DATE", &date)],
    );
    git(root, &["rev-parse", "HEAD"])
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

fn manifest_for(index: &Path) -> (String, Value) {
    let generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let manifest = manifest_for_generation(index, &generation);
    (generation, manifest)
}

fn oracle_diff(repo: &Path, old_commit: &str, new_commit: &str, path: &str) -> Vec<u8> {
    git_output(
        repo,
        &[
            "-c",
            "core.quotepath=false",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-U3",
            "--diff-algorithm=myers",
            old_commit,
            new_commit,
            "--",
            path,
        ],
    )
}

fn tree_snapshot(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let file_type = entry.file_type().unwrap();
            assert!(!file_type.is_symlink(), "unexpected symlink: {path:?}");
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if file_type.is_dir() {
                out.insert(format!("{rel}/"), "dir".to_string());
                walk(root, &path, out);
            } else {
                out.insert(
                    rel,
                    blake3::hash(&fs::read(&path).unwrap()).to_hex().to_string(),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

struct EnvGuard {
    key: &'static str,
    original: Option<OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let original = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, original }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.original {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

fn builtin_commands(trace: &str) -> Vec<String> {
    trace
        .lines()
        .filter_map(|line| line.split("trace: built-in: git ").nth(1))
        .filter_map(|rest| {
            let mut tokens = rest.split_whitespace();
            loop {
                match tokens.next()? {
                    "--no-optional-locks" | "--literal-pathspecs" => continue,
                    "-C" => {
                        tokens.next()?;
                    }
                    command => return Some(command.to_string()),
                }
            }
        })
        .collect()
}

fn trace_len(trace_path: &Path) -> u64 {
    fs::metadata(trace_path).map(|meta| meta.len()).unwrap_or(0)
}

fn assert_read_only_trace(trace: &str) {
    let commands = builtin_commands(trace);
    for forbidden in [
        "status",
        "checkout",
        "switch",
        "fetch",
        "pull",
        "push",
        "reset",
        "clean",
        "repack",
        "pack-objects",
        "worktree",
        "stash",
        "gc",
        "commit",
        "add",
        "merge",
        "branch",
        "tag",
    ] {
        let count = commands
            .iter()
            .filter(|command| command.as_str() == forbidden)
            .count();
        assert_eq!(
            count, 0,
            "mount file diff must not run `git {forbidden}`:\n{trace}"
        );
    }
    assert!(!trace.to_ascii_lowercase().contains("git-remote-"));
    assert!(!trace.contains("rev-parse HEAD"));
    assert!(!trace.contains("rev-parse --verify HEAD"));
    assert!(
        commands.iter().any(|command| command == "diff"),
        "positive trace must include read-only diff: {trace}"
    );
    assert!(commands.iter().any(|command| command == "cat-file"));
    assert!(commands.iter().any(|command| command == "ls-tree"));
}

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    index: PathBuf,
    mount_one: PathBuf,
    mount_two: PathBuf,
    alternate_same_oid: PathBuf,
    commit_one_a: String,
    commit_one_b: String,
    commit_two_a: String,
    commit_two_b: String,
    gen_a: String,
    gen_b: String,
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
        ]
    }

    fn searcher_a(&self) -> Searcher {
        Searcher::open_generation(&self.root, &self.index, &self.gen_a).unwrap()
    }

    fn searcher_b(&self) -> Searcher {
        Searcher::open_generation(&self.root, &self.index, &self.gen_b).unwrap()
    }

    fn advance_live_c_and_dirty(&mut self) {
        write(
            &self.mount_one,
            SAME_PATH,
            "int shared(void) { return 1; }\nint alpha(void) { return 1001; }\nint beta(void) { return 100; }\nint gamma(void) { return 1000; }\n",
        );
        commit_all(&self.mount_one, "mount-one C", 1_700_000_302);
        write(
            &self.mount_two,
            SAME_PATH,
            "int shared(void) { return 2; }\nint alpha(void) { return 2001; }\nint beta(void) { return 200; }\nint gamma(void) { return 2000; }\n",
        );
        commit_all(&self.mount_two, "mount-two C", 1_700_000_303);
        write(&self.mount_one, SAME_PATH, "dirty live mount-one C\n");
        write(&self.mount_two, SAME_PATH, "dirty live mount-two C\n");
        write(&self.mount_one, "untracked-live-one.c", "untracked\n");
        write(&self.mount_two, "untracked-live-two.c", "untracked\n");
    }
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
    let index = tmp.path().join("index");
    fs::create_dir_all(&root).unwrap();
    write(
        &root,
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="mount-one" revision="declared/one"/>
             <project name="shared/project" path="mount-two" revision="declared/two"/>
             <project name="vendor/project" path="vendor/non-git"/>
           </manifest>"#,
    );

    let mount_one = root.join(MOUNT_ONE);
    init_repo(&mount_one, "Mount One", "one@example.test", "actual-one");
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
        b"int crlf_one(void) { return 1; }\r\nint crlf_two(void) { return 2; }\r\nint crlf_three(void) { return 3; }\r\n",
    );
    write(&mount_one, NO_NEWLINE_PATH, "line one\nline two");
    write(&mount_one, UNCHANGED_PATH, "same\n");
    write_bytes(&mount_one, BINARY_PATH, b"abc\0def");
    write(
        &mount_one,
        DELETED_PATH,
        "int deleted(void) { return 0; }\n",
    );
    write(
        &mount_one,
        RENAMED_OLD_PATH,
        "int old_name(void) { return 0; }\n",
    );
    write(
        &mount_one,
        MODE_ONLY_PATH,
        "int mode_only(void) { return 1; }\n",
    );
    let commit_one_a = commit_all(&mount_one, "mount-one A", 1_700_000_300);

    let mount_two = root.join(MOUNT_TWO);
    init_repo(&mount_two, "Mount Two", "two@example.test", "actual-two");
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
        b"int crlf_one(void) { return 9; }\r\nint crlf_two(void) { return 8; }\r\nint crlf_three(void) { return 7; }\r\n",
    );
    write(&mount_two, NO_NEWLINE_PATH, "line one\nline two");
    write(&mount_two, UNCHANGED_PATH, "same\n");
    write_bytes(&mount_two, BINARY_PATH, b"abc\0def");
    let commit_two_a = commit_all(&mount_two, "mount-two A", 1_700_000_330);
    write(
        &root,
        "vendor/non-git/src/vendor.c",
        "int vendor(void) { return 0; }\n",
    );
    write(&root, "loose.c", "int loose(void) { return 0; }\n");

    build_index(&IndexOptions::new(&root, &index)).unwrap();
    let (gen_a, manifest_a) = manifest_for(&index);
    assert_eq!(
        manifest_a["workspace_repositories"]["repositories"][0]["source_revision"]["commit"],
        commit_one_a.as_str()
    );
    assert_eq!(
        manifest_a["workspace_repositories"]["repositories"][1]["source_revision"]["commit"],
        commit_two_a.as_str()
    );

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
        b"int crlf_one(void) { return 1; }\r\nint crlf_two(void) { return 22; }\r\nint crlf_three(void) { return 3; }\r\n",
    );
    write(&mount_one, NO_NEWLINE_PATH, "line one\nline two changed");
    write_bytes(&mount_one, BINARY_PATH, b"abc\0def");
    fs::remove_file(mount_one.join(DELETED_PATH)).unwrap();
    fs::remove_file(mount_one.join(RENAMED_OLD_PATH)).unwrap();
    write(&mount_one, ADDED_PATH, "int added(void) { return 1; }\n");
    write(
        &mount_one,
        RENAMED_NEW_PATH,
        "int old_name(void) { return 0; }\n",
    );
    // Keep the mode-only change clean on both platforms: Unix tracks the
    // executable worktree bit, while Windows needs update-index to record it.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode_path = mount_one.join(MODE_ONLY_PATH);
        let mut permissions = fs::metadata(&mode_path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&mode_path, permissions).unwrap();
    }
    git(&mount_one, &["add", "-A"]);
    git(&mount_one, &["update-index", "--chmod=+x", MODE_ONLY_PATH]);
    let date = "1700000301 +0000";
    git_with_env(
        &mount_one,
        &["commit", "-q", "-m", "mount-one B"],
        &[("GIT_AUTHOR_DATE", date), ("GIT_COMMITTER_DATE", date)],
    );
    let commit_one_b = git(&mount_one, &["rev-parse", "HEAD"]);
    assert_eq!(
        git(&mount_one, &["status", "--porcelain"]),
        "",
        "mount-one generation B worktree must stay clean on every platform"
    );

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
        b"int crlf_one(void) { return 9; }\r\nint crlf_two(void) { return 88; }\r\nint crlf_three(void) { return 7; }\r\n",
    );
    write(
        &mount_two,
        NO_NEWLINE_PATH,
        "line one\nline two changed two",
    );
    let commit_two_b = commit_all(&mount_two, "mount-two B", 1_700_000_331);

    build_index(&IndexOptions::new(&root, &index)).unwrap();
    let (gen_b, manifest_b) = manifest_for(&index);
    assert_ne!(gen_b, gen_a);
    assert_eq!(
        manifest_b["workspace_repositories"]["repositories"][0]["source_revision"]["commit"],
        commit_one_b.as_str()
    );
    assert_eq!(
        manifest_b["workspace_repositories"]["repositories"][1]["source_revision"]["commit"],
        commit_two_b.as_str()
    );

    let alternate_same_oid = tmp.path().join("alternate same oid 空格");
    let clone = |args: &[&str]| git(tmp.path(), args);
    let mount_one_arg = mount_one.to_string_lossy().into_owned();
    let alternate_arg = alternate_same_oid.to_string_lossy().into_owned();
    clone(&["clone", "-q", &mount_one_arg, &alternate_arg]);
    git(
        &alternate_same_oid,
        &["checkout", "-q", "--detach", &commit_one_a],
    );
    assert_eq!(
        git(&alternate_same_oid, &["rev-parse", "HEAD"]),
        commit_one_a
    );

    Fixture {
        _tmp: tmp,
        root,
        index,
        mount_one,
        mount_two,
        alternate_same_oid,
        commit_one_a,
        commit_one_b,
        commit_two_a,
        commit_two_b,
        gen_a,
        gen_b,
    }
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

fn mount_diff_uri(old_snapshot_id: &str, new_snapshot_id: &str, path: &str, extra: &str) -> String {
    format!(
        "/api/v1/file/mount-diff?old_snapshot_id={}&new_snapshot_id={}&path={}{extra}",
        query_encode(old_snapshot_id),
        query_encode(new_snapshot_id),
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

fn library_json(
    searcher_a: &Searcher,
    pin_a: &str,
    searcher_b: &Searcher,
    pin_b: &str,
    workspace_path: &str,
    auth: &[AuthorizedMountRoot],
    options: FileDiffOptions,
) -> Value {
    let result = pinned_mount_file_diff_for_snapshots(
        searcher_a,
        pin_a,
        searcher_b,
        pin_b,
        workspace_path,
        auth,
        options,
    )
    .unwrap();
    let diff = result.diff;
    json!({
        "old_snapshot_id": result.old_snapshot.snapshot_id,
        "new_snapshot_id": result.new_snapshot.snapshot_id,
        "mount": result.mount,
        "project_name": result.project_name,
        "old_recorded_commit": result.old_recorded_commit,
        "new_recorded_commit": result.new_recorded_commit,
        "workspace_path": result.workspace_path,
        "repo_relative_path": result.repo_relative_path,
        "path": diff.path,
        "old_commit": diff.old_commit,
        "new_commit": diff.new_commit,
        "old_blob": diff.old_blob,
        "new_blob": diff.new_blob,
        "same_blob": diff.same_blob,
        "context_lines": diff.context_lines,
        "max_output_bytes": diff.max_output_bytes,
        "max_lines": diff.max_lines,
        "timeout_ms": diff.timeout_ms,
        "hunks": diff.hunks.iter().map(|hunk| json!({
            "old_start": hunk.old_start,
            "old_lines": hunk.old_lines,
            "new_start": hunk.new_start,
            "new_lines": hunk.new_lines,
            "header": hunk.header,
            "lines": hunk.lines.iter().map(|line| json!({
                "kind": match line.kind {
                    FileDiffLineKind::Context => "context",
                    FileDiffLineKind::Deletion => "deletion",
                    FileDiffLineKind::Addition => "addition",
                    FileDiffLineKind::NoNewline => "no_newline",
                },
                "old_line": line.old_line,
                "new_line": line.new_line,
                "text": line.text,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "output_bytes": diff.output_bytes,
        "line_count": diff.line_count,
        "complete": diff.complete,
        "truncated": diff.truncated,
        "shallow": diff.shallow,
        "diff_note": diff.diff_note,
        "incomplete_reasons": diff.incomplete_reasons.iter().map(|r| r.as_str()).collect::<Vec<_>>(),
    })
}

fn assert_error(
    status: u16,
    body: &Value,
    expected_status: u16,
    expected_code: &str,
    forbidden: &[&str],
) {
    assert_eq!(status, expected_status, "{body}");
    assert_eq!(body["code"], expected_code, "{body}");
    assert_eq!(body["retryable"], false, "{body}");
    let text = body.to_string();
    for needle in forbidden {
        assert!(!text.contains(needle), "error leaked {needle:?}: {text}");
    }
}

fn open_required_pool(index: &Path, generation: &str) -> std::sync::Arc<SearcherPool> {
    SearcherPool::open_generation_with_required_lease(index, generation, 2).unwrap()
}

fn router(
    fx: &Fixture,
    old_generation: &str,
    new_generation: &str,
    auth: Vec<AuthorizedMountRoot>,
) -> (
    axum::Router,
    std::sync::Arc<SearcherPool>,
    std::sync::Arc<SearcherPool>,
) {
    let old_pool = open_required_pool(&fx.index, old_generation);
    let new_pool = open_required_pool(&fx.index, new_generation);
    assert!(old_pool.has_reader_lease());
    assert!(new_pool.has_reader_lease());
    let app = xref_server::router_with_workers_and_mount_file_diff(
        std::sync::Arc::clone(&old_pool),
        std::sync::Arc::clone(&new_pool),
        None,
        2,
        Vec::new(),
        auth,
    );
    (app, old_pool, new_pool)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mount_file_diff_http_matches_library_oracle_same_named_mounts_and_special_paths() {
    let _guard = GIT_TEST_LOCK.lock().await;
    let mut fx = fixture();
    let pin_a = fx.gen_a.clone();
    let pin_b = fx.gen_b.clone();
    let auth = fx.authorized();
    let searcher_a = fx.searcher_a();
    let searcher_b = fx.searcher_b();
    let (app, old_pool, new_pool) = router(&fx, &pin_a, &pin_b, auth.clone());
    let server = TestServer::start(app).await;

    let (status, _, caps) = get_json(server.port, "/api/v1/capabilities");
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["mount_file_diff"], true);
    assert_eq!(caps["features"]["file_diff"], false);
    assert!(caps.get("file_diff_pair").is_none());
    assert_eq!(
        caps["mount_file_diff_pair"],
        json!({"old_snapshot_id": pin_a, "new_snapshot_id": pin_b})
    );
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/file/mount-diff"));
    assert_eq!(caps["endpoints"].as_array().unwrap().len(), 36);
    assert_eq!(caps["features"].as_object().unwrap().len(), 34);
    let caps_text = caps.to_string();
    for forbidden in [
        fx.root.to_string_lossy().as_ref(),
        fx.index.to_string_lossy().as_ref(),
        fx.mount_one.to_string_lossy().as_ref(),
        fx.mount_two.to_string_lossy().as_ref(),
    ] {
        assert!(
            !caps_text.contains(forbidden),
            "capabilities leaked {forbidden}"
        );
    }

    let workspace_one = format!("{MOUNT_ONE}/{SAME_PATH}");
    let workspace_two = format!("{MOUNT_TWO}/{SAME_PATH}");
    let (status, _, one) = get_json(
        server.port,
        &mount_diff_uri(&pin_a, &pin_b, &workspace_one, ""),
    );
    assert_eq!(status, 200, "{one}");
    assert_eq!(
        one,
        library_json(
            &searcher_a,
            &pin_a,
            &searcher_b,
            &pin_b,
            &workspace_one,
            &auth,
            FileDiffOptions::default()
        )
    );
    assert_eq!(one["old_snapshot_id"], pin_a.as_str());
    assert_eq!(one["new_snapshot_id"], pin_b.as_str());
    assert_eq!(one["mount"], MOUNT_ONE);
    assert_eq!(one["project_name"], "shared/project");
    assert_eq!(one["old_recorded_commit"], fx.commit_one_a.as_str());
    assert_eq!(one["new_recorded_commit"], fx.commit_one_b.as_str());
    assert_eq!(one["workspace_path"], workspace_one.as_str());
    assert_eq!(one["repo_relative_path"], SAME_PATH);
    assert_eq!(one["path"], SAME_PATH);
    assert_eq!(one["context_lines"], 3);
    assert_eq!(one["max_output_bytes"], 262_144);
    assert_eq!(one["max_lines"], 2_000);
    assert_eq!(one["timeout_ms"], 5_000);
    let raw_one = oracle_diff(&fx.mount_one, &fx.commit_one_a, &fx.commit_one_b, SAME_PATH);
    assert_eq!(one["output_bytes"], raw_one.len() as u64);
    assert_eq!(one["same_blob"], false);
    assert_eq!(one["complete"], true);
    assert_eq!(one["truncated"], false);
    assert_eq!(one["shallow"], false);
    assert_eq!(one["incomplete_reasons"], json!([]));
    assert!(!one["hunks"].as_array().unwrap().is_empty());
    let one_text = one.to_string();
    for forbidden in [
        fx.root.to_string_lossy().as_ref(),
        fx.index.to_string_lossy().as_ref(),
        fx.mount_one.to_string_lossy().as_ref(),
        fx.mount_two.to_string_lossy().as_ref(),
        fx.alternate_same_oid.to_string_lossy().as_ref(),
    ] {
        assert!(
            !one_text.contains(forbidden),
            "response leaked {forbidden}: {one_text}"
        );
    }

    let (status, _, two) = get_json(
        server.port,
        &mount_diff_uri(&pin_a, &pin_b, &workspace_two, ""),
    );
    assert_eq!(status, 200, "{two}");
    assert_eq!(
        two,
        library_json(
            &searcher_a,
            &pin_a,
            &searcher_b,
            &pin_b,
            &workspace_two,
            &auth,
            FileDiffOptions::default()
        )
    );
    assert_eq!(two["mount"], MOUNT_TWO);
    assert_eq!(two["project_name"], "shared/project");
    assert_eq!(two["old_recorded_commit"], fx.commit_two_a.as_str());
    assert_eq!(two["new_recorded_commit"], fx.commit_two_b.as_str());
    assert_ne!(two["hunks"], one["hunks"]);
    assert_ne!(two["old_blob"], one["old_blob"]);
    assert_ne!(two["new_blob"], one["new_blob"]);

    // Literal Unicode/space/+/%2B, CRLF, and no-final-LF paths delegate raw Git semantics.
    for (rel, extra) in [
        (SPECIAL_PATH, ""),
        (CRLF_PATH, ""),
        (NO_NEWLINE_PATH, ""),
        (UNCHANGED_PATH, ""),
    ] {
        let workspace_path = format!("{MOUNT_ONE}/{rel}");
        let (status, _, body) = get_json(
            server.port,
            &mount_diff_uri(&pin_a, &pin_b, &workspace_path, extra),
        );
        assert_eq!(status, 200, "{rel}: {body}");
        assert_eq!(
            body,
            library_json(
                &searcher_a,
                &pin_a,
                &searcher_b,
                &pin_b,
                &workspace_path,
                &auth,
                FileDiffOptions::default()
            )
        );
        assert_eq!(body["workspace_path"], workspace_path.as_str());
        assert_eq!(body["path"], rel);
    }
    let (_, _, unchanged) = get_json(
        server.port,
        &mount_diff_uri(&pin_a, &pin_b, &format!("{MOUNT_ONE}/{UNCHANGED_PATH}"), ""),
    );
    assert_eq!(unchanged["same_blob"], true);
    assert_eq!(unchanged["hunks"], json!([]));
    assert_eq!(unchanged["line_count"], 0);
    assert_eq!(unchanged["output_bytes"], 0);
    assert_eq!(unchanged["complete"], true);
    let (_, _, no_newline) = get_json(
        server.port,
        &mount_diff_uri(
            &pin_a,
            &pin_b,
            &format!("{MOUNT_ONE}/{NO_NEWLINE_PATH}"),
            "",
        ),
    );
    assert!(no_newline["hunks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|hunk| hunk["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line["kind"] == "no_newline")));
    let (_, _, crlf) = get_json(
        server.port,
        &mount_diff_uri(&pin_a, &pin_b, &format!("{MOUNT_ONE}/{CRLF_PATH}"), ""),
    );
    assert!(crlf["hunks"].to_string().contains("crlf_two"));

    // Bounded #80 options are accepted/echoed and never clamped.
    for (extra, options) in [
        (
            "&max_lines=1",
            FileDiffOptions {
                max_lines: 1,
                ..Default::default()
            },
        ),
        (
            "&max_output_bytes=1",
            FileDiffOptions {
                max_output_bytes: 1,
                ..Default::default()
            },
        ),
        (
            "&timeout_ms=1000",
            FileDiffOptions {
                timeout_ms: 1000,
                ..Default::default()
            },
        ),
    ] {
        let (status, _, body) = get_json(
            server.port,
            &mount_diff_uri(&pin_a, &pin_b, &workspace_one, extra),
        );
        assert_eq!(status, 200, "{extra}: {body}");
        assert_eq!(
            body,
            library_json(
                &searcher_a,
                &pin_a,
                &searcher_b,
                &pin_b,
                &workspace_one,
                &auth,
                options
            )
        );
        assert_eq!(body["max_output_bytes"], options.max_output_bytes as u64);
        assert_eq!(body["max_lines"], options.max_lines as u64);
        assert_eq!(body["timeout_ms"], options.timeout_ms);
    }
    let (status, _, partial_line) = get_json(
        server.port,
        &mount_diff_uri(&pin_a, &pin_b, &workspace_one, "&max_lines=1"),
    );
    assert_eq!(status, 200, "{partial_line}");
    assert_eq!(partial_line["complete"], false);
    assert_eq!(partial_line["truncated"], true);
    assert!(partial_line["incomplete_reasons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|reason| reason == "line_limit_reached"));

    // Mode-only change fails closed typed unsupported change, not fake diff.
    let (status, _, mode_err) = get_json(
        server.port,
        &mount_diff_uri(&pin_a, &pin_b, &format!("{MOUNT_ONE}/{MODE_ONLY_PATH}"), ""),
    );
    assert_error(
        status,
        &mode_err,
        409,
        "file_diff_unsupported_change",
        &[
            fx.root.to_string_lossy().as_ref(),
            fx.mount_one.to_string_lossy().as_ref(),
        ],
    );
    // Binary/added/deleted/rename uncaptured paths fail closed typed, never deletion/empty fabrication.
    for path in [
        format!("{MOUNT_ONE}/{BINARY_PATH}"),
        format!("{MOUNT_ONE}/{ADDED_PATH}"),
        format!("{MOUNT_ONE}/{DELETED_PATH}"),
        format!("{MOUNT_ONE}/{RENAMED_OLD_PATH}"),
        format!("{MOUNT_ONE}/{RENAMED_NEW_PATH}"),
    ] {
        let (status, _, err) = get_json(server.port, &mount_diff_uri(&pin_a, &pin_b, &path, ""));
        assert_error(
            status,
            &err,
            404,
            "mount_file_uncaptured",
            &[
                fx.root.to_string_lossy().as_ref(),
                fx.mount_one.to_string_lossy().as_ref(),
            ],
        );
    }
    // Unknown mount-owned path is typed uncaptured (never deletion/empty);
    // non-mount path is typed not found; non-git mount is typed provenance.
    let (status, _, err) = get_json(
        server.port,
        &mount_diff_uri(&pin_a, &pin_b, "mount-one/src/missing.c", ""),
    );
    assert_error(
        status,
        &err,
        404,
        "mount_file_uncaptured",
        &[fx.root.to_string_lossy().as_ref()],
    );
    let (status, _, err) = get_json(server.port, &mount_diff_uri(&pin_a, &pin_b, "loose.c", ""));
    assert_error(
        status,
        &err,
        404,
        "not_found",
        &[fx.root.to_string_lossy().as_ref()],
    );
    let (status, _, err) = get_json(
        server.port,
        &mount_diff_uri(&pin_a, &pin_b, "vendor/non-git/src/vendor.c", ""),
    );
    assert_error(
        status,
        &err,
        409,
        "mount_file_provenance_unavailable",
        &[fx.root.to_string_lossy().as_ref()],
    );
    let (status, _, err) = get_json(
        server.port,
        &mount_diff_uri(&pin_a, &pin_b, "mount-one/../loose.c", ""),
    );
    assert_error(
        status,
        &err,
        400,
        "bad_request",
        &[fx.root.to_string_lossy().as_ref()],
    );

    // C commits and dirty live files never leak into fixed A/B pools/routes,
    // and serving never moves CURRENT or rewrites the index.
    let current_before = fs::read(fx.index.join("CURRENT")).unwrap();
    fx.advance_live_c_and_dirty();
    let source_after_c = tree_snapshot(&fx.root);
    let trace_path = fx._tmp.path().join("mount-diff-http.trace");
    let _trace_guard = EnvGuard::set("GIT_TRACE", &trace_path);
    let (status, _, after_c) = get_json(
        server.port,
        &mount_diff_uri(&pin_a, &pin_b, &workspace_one, ""),
    );
    assert_eq!(status, 200, "{after_c}");
    assert_eq!(after_c, one);
    assert_eq!(fs::read(fx.index.join("CURRENT")).unwrap(), current_before);
    assert!(
        trace_len(&trace_path) > 0,
        "positive request must actually run read-only Git"
    );

    // Wrong/swapped/padded pins: exact byte-literal pair check before Git.
    let trace_before = trace_len(&trace_path);
    for (old, new) in [
        (pin_b.as_str(), pin_a.as_str()),
        (pin_b.as_str(), pin_b.as_str()),
        ("wrong", pin_b.as_str()),
        (pin_a.as_str(), "wrong"),
        (format!(" {pin_a}").as_str(), pin_b.as_str()),
        (pin_a.as_str(), format!("{pin_b} ").as_str()),
    ] {
        let uri = format!(
            "/api/v1/file/mount-diff?old_snapshot_id={}&new_snapshot_id={}&path={}",
            query_encode(old),
            query_encode(new),
            query_encode(&workspace_one)
        );
        let (status, _, err) = get_json(server.port, &uri);
        assert_error(
            status,
            &err,
            409,
            "snapshot_mismatch",
            &[fx.root.to_string_lossy().as_ref()],
        );
    }
    assert_eq!(
        trace_len(&trace_path),
        trace_before,
        "wrong/swapped/padded pins must not run Git"
    );
    // Required/blank/unknown/duplicate/malformed query -> 400.
    for uri in [
        "/api/v1/file/mount-diff".to_string(),
        format!("/api/v1/file/mount-diff?old_snapshot_id={}&new_snapshot_id={}", pin_a, pin_b),
        format!("/api/v1/file/mount-diff?old_snapshot_id=&new_snapshot_id={}&path=src/a.c", pin_b),
        format!("/api/v1/file/mount-diff?old_snapshot_id={}&new_snapshot_id={}&path=", pin_a, pin_b),
        format!("/api/v1/file/mount-diff?old_snapshot_id={}&new_snapshot_id={}&path=src/a.c&root=/tmp", pin_a, pin_b),
        format!("/api/v1/file/mount-diff?old_snapshot_id={}&new_snapshot_id={}&path=src/a.c&commit=HEAD", pin_a, pin_b),
        format!("/api/v1/file/mount-diff?old_snapshot_id={}&new_snapshot_id={}&path=src/a.c&mount=mount-one", pin_a, pin_b),
        format!("/api/v1/file/mount-diff?old_snapshot_id={}&old_snapshot_id={}&new_snapshot_id={}&path=src/a.c", pin_a, pin_a, pin_b),
        format!("/api/v1/file/mount-diff?old_snapshot_id={}&new_snapshot_id={}&path=%ZZ", pin_a, pin_b),
        format!("/api/v1/file/mount-diff?old_snapshot_id={}&new_snapshot_id={}&path=src/a.c&max_lines=0", pin_a, pin_b),
        format!("/api/v1/file/mount-diff?old_snapshot_id={}&new_snapshot_id={}&path=src/a.c&max_lines=10001", pin_a, pin_b),
        format!("/api/v1/file/mount-diff?old_snapshot_id={}&new_snapshot_id={}&path=src/a.c&max_output_bytes=1048577", pin_a, pin_b),
        format!("/api/v1/file/mount-diff?old_snapshot_id={}&new_snapshot_id={}&path=src/a.c&timeout_ms=30001", pin_a, pin_b),
        format!("/api/v1/file/mount-diff?old_snapshot_id={}&new_snapshot_id={}&path=src/a.c&max_lines=1.5", pin_a, pin_b),
        format!("/api/v1/file/mount-diff?old_snapshot_id={}&new_snapshot_id={}&path=src/a.c&context_lines=1", pin_a, pin_b),
    ] {
        let (status, _, err) = get_json(server.port, &uri);
        assert_error(status, &err, 400, "bad_request", &[fx.root.to_string_lossy().as_ref()]);
    }
    assert_eq!(
        trace_len(&trace_path),
        trace_before,
        "query validation must not run Git"
    );
    // HEAD explicit 405 Allow: GET empty body; POST 405; no Git side effects.
    let (status, headers, body) = raw_http(
        server.port,
        "HEAD",
        &mount_diff_uri(&pin_a, &pin_b, &workspace_one, ""),
    );
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, _, body) = raw_http(
        server.port,
        "POST",
        &mount_diff_uri(&pin_a, &pin_b, &workspace_one, ""),
    );
    assert_eq!(status, 405);
    let _ = body;

    // Existing split: old single-repo route remains unchanged/disabled; no cross-wiring.
    let (status, _, err) = get_json(
        server.port,
        &format!(
            "/api/v1/file/diff?old_snapshot_id={pin_a}&new_snapshot_id={pin_b}&path={SAME_PATH}"
        ),
    );
    assert_error(status, &err, 409, "file_diff_unavailable", &[]);
    // Default router has no mount-diff route and no capability claim.
    let default_pool = SearcherPool::open_generation(&fx.index, &pin_b, 2).unwrap();
    let default_server = TestServer::start(xref_server::router_with_workers(
        default_pool,
        None,
        2,
        Vec::new(),
    ))
    .await;
    let (status, _, default_caps) = get_json(default_server.port, "/api/v1/capabilities");
    assert_eq!(status, 200);
    assert!(default_caps.get("mount_file_diff_pair").is_none());
    assert!(!default_caps["features"]
        .as_object()
        .unwrap()
        .contains_key("mount_file_diff"));
    assert!(!default_caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e == "/api/v1/file/mount-diff"));
    let (status, _, _) = raw_http(
        default_server.port,
        "GET",
        &mount_diff_uri(&pin_a, &pin_b, &workspace_one, ""),
    );
    assert_eq!(status, 404);

    // An existing explicit mount-history opt-in must not register or advertise mount-diff.
    let history_server =
        TestServer::start(xref_server::router_with_workers_and_mount_file_history(
            open_required_pool(&fx.index, &pin_b),
            None,
            2,
            Vec::new(),
            None,
            auth.clone(),
        ))
        .await;
    let (status, _, history_caps) = get_json(history_server.port, "/api/v1/capabilities");
    assert_eq!(status, 200);
    assert_eq!(history_caps["features"]["mount_file_history"], true);
    assert!(history_caps.get("mount_file_diff_pair").is_none());
    assert!(!history_caps["features"]
        .as_object()
        .unwrap()
        .contains_key("mount_file_diff"));
    assert!(!history_caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/file/mount-diff"));
    let (status, _, _) = raw_http(
        history_server.port,
        "GET",
        &mount_diff_uri(&pin_a, &pin_b, &workspace_one, ""),
    );
    assert_eq!(status, 404);

    // Same-pin A=A fixed pair is a normal 200 same-snapshot diff, not a second loader/implicit pair.
    assert_eq!(
        trace_len(&trace_path),
        trace_before,
        "HEAD/disabled routes must not run Git"
    );
    let aa_old = open_required_pool(&fx.index, &pin_a);
    let aa_new = open_required_pool(&fx.index, &pin_a);
    let aa_server = TestServer::start(xref_server::router_with_workers_and_mount_file_diff(
        aa_old,
        aa_new,
        None,
        2,
        Vec::new(),
        auth.clone(),
    ))
    .await;
    let (status, _, aa_caps) = get_json(aa_server.port, "/api/v1/capabilities");
    assert_eq!(status, 200);
    assert_eq!(
        aa_caps["mount_file_diff_pair"],
        json!({"old_snapshot_id": pin_a, "new_snapshot_id": pin_a})
    );
    let (status, _, aa) = get_json(
        aa_server.port,
        &mount_diff_uri(&pin_a, &pin_a, &workspace_one, ""),
    );
    assert_eq!(status, 200, "{aa}");
    assert_eq!(aa["old_snapshot_id"], pin_a.as_str());
    assert_eq!(aa["new_snapshot_id"], pin_a.as_str());
    assert_eq!(aa["old_commit"], aa["new_commit"]);
    assert_eq!(aa["same_blob"], true);
    assert_eq!(aa["hunks"], json!([]));
    assert_eq!(aa["complete"], true);
    let trace_before_aa_err = trace_len(&trace_path);
    let (status, _, err) = get_json(
        aa_server.port,
        &mount_diff_uri(&pin_a, &pin_b, &workspace_one, ""),
    );
    assert_error(status, &err, 409, "snapshot_mismatch", &[]);
    assert_eq!(
        trace_len(&trace_path),
        trace_before_aa_err,
        "A=A wrong pin must not run Git"
    );

    // Legal A=A sharing ONE loaded capacity-1 reader pool: Arc identity at
    // construction reuses the already-acquired serving Searcher for both ends
    // (no second checkout), so sequential real TCP requests both return 200 and
    // leave the single reader available.
    let shared_aa_pool =
        SearcherPool::open_generation_with_required_lease(&fx.index, &pin_a, 1).unwrap();
    assert!(shared_aa_pool.has_reader_lease());
    assert_eq!(shared_aa_pool.available_connections(), 1);
    let shared_aa_server = TestServer::start(xref_server::router_with_workers_and_mount_file_diff(
        std::sync::Arc::clone(&shared_aa_pool),
        std::sync::Arc::clone(&shared_aa_pool),
        None,
        1,
        Vec::new(),
        auth.clone(),
    ))
    .await;
    let (status, _, shared_caps) = get_json(shared_aa_server.port, "/api/v1/capabilities");
    assert_eq!(status, 200);
    assert_eq!(
        shared_caps["mount_file_diff_pair"],
        json!({"old_snapshot_id": pin_a, "new_snapshot_id": pin_a})
    );
    for attempt in 0..2 {
        let (status, _, shared) = get_json(
            shared_aa_server.port,
            &mount_diff_uri(&pin_a, &pin_a, &workspace_one, ""),
        );
        assert_eq!(status, 200, "shared-pool A=A attempt {attempt}: {shared}");
        assert_eq!(shared["old_snapshot_id"], pin_a.as_str());
        assert_eq!(shared["new_snapshot_id"], pin_a.as_str());
        assert_eq!(shared["old_commit"], shared["new_commit"]);
        assert_eq!(shared["same_blob"], true);
        assert_eq!(shared["hunks"], json!([]));
        assert_eq!(shared["complete"], true);
        assert_eq!(shared_aa_pool.available_connections(), 1);
    }

    // Distinct fixed old pool temporarily occupied: a legal request returns
    // typed retryable 503 busy (not an internal 500), returns the serving
    // connection, and succeeds as soon as the held old reader is released.
    let busy_old_pool =
        SearcherPool::open_generation_with_required_lease(&fx.index, &pin_a, 1).unwrap();
    let busy_new_pool =
        SearcherPool::open_generation_with_required_lease(&fx.index, &pin_a, 1).unwrap();
    let busy_server = TestServer::start(xref_server::router_with_workers_and_mount_file_diff(
        std::sync::Arc::clone(&busy_old_pool),
        std::sync::Arc::clone(&busy_new_pool),
        None,
        1,
        Vec::new(),
        auth.clone(),
    ))
    .await;
    let held_old_reader = busy_old_pool
        .acquire()
        .expect("hold the only old pool reader");
    assert_eq!(busy_old_pool.available_connections(), 0);
    let (status, headers, busy) = get_json(
        busy_server.port,
        &mount_diff_uri(&pin_a, &pin_a, &workspace_one, ""),
    );
    assert_eq!(status, 503, "{busy}");
    assert_eq!(busy["code"], "busy");
    assert_eq!(busy["retryable"], true);
    assert_eq!(header_value(&headers, "retry-after"), Some("1"));
    let busy_text = busy.to_string();
    for forbidden in [
        fx.root.to_string_lossy().as_ref(),
        fx.mount_one.to_string_lossy().as_ref(),
    ] {
        assert!(
            !busy_text.contains(forbidden),
            "busy leaked {forbidden}: {busy_text}"
        );
    }
    assert_eq!(busy_old_pool.available_connections(), 0);
    assert_eq!(
        busy_new_pool.available_connections(),
        1,
        "serving reader must return when the distinct old pool is busy"
    );
    drop(held_old_reader);
    assert_eq!(busy_old_pool.available_connections(), 1);
    let (status, _, after_busy) = get_json(
        busy_server.port,
        &mount_diff_uri(&pin_a, &pin_a, &workspace_one, ""),
    );
    assert_eq!(status, 200, "{after_busy}");
    assert_eq!(after_busy["same_blob"], true);
    assert_eq!(after_busy["hunks"], json!([]));
    assert_eq!(busy_old_pool.available_connections(), 1);
    assert_eq!(busy_new_pool.available_connections(), 1);

    // Explicit authorization root mismatch / missing/duplicate/alternate roots fail closed before Git.
    let trace_before_auth = trace_len(&trace_path);
    let wrong_root = vec![AuthorizedMountRoot {
        mount: MOUNT_ONE.to_string(),
        repo_root: fx.alternate_same_oid.clone(),
    }];
    let (wrong_app, _, _) = router(&fx, &pin_a, &pin_b, wrong_root);
    let wrong_server = TestServer::start(wrong_app).await;
    let (status, _, err) = get_json(
        wrong_server.port,
        &mount_diff_uri(&pin_a, &pin_b, &workspace_one, ""),
    );
    assert_error(
        status,
        &err,
        409,
        "mount_file_authorization_unavailable",
        &[
            fx.alternate_same_oid.to_string_lossy().as_ref(),
            fx.root.to_string_lossy().as_ref(),
        ],
    );
    let missing_auth = vec![AuthorizedMountRoot {
        mount: MOUNT_TWO.to_string(),
        repo_root: fx.mount_two.clone(),
    }];
    let (missing_app, _, _) = router(&fx, &pin_a, &pin_b, missing_auth);
    let missing_server = TestServer::start(missing_app).await;
    let (status, _, err) = get_json(
        missing_server.port,
        &mount_diff_uri(&pin_a, &pin_b, &workspace_one, ""),
    );
    assert_error(
        status,
        &err,
        409,
        "mount_file_authorization_unavailable",
        &[fx.root.to_string_lossy().as_ref()],
    );
    let invalid_auth = vec![AuthorizedMountRoot {
        mount: MOUNT_ONE.to_string(),
        repo_root: PathBuf::from("relative/root"),
    }];
    let (invalid_app, _, _) = router(&fx, &pin_a, &pin_b, invalid_auth);
    let invalid_server = TestServer::start(invalid_app).await;
    let (status, _, err) = get_json(
        invalid_server.port,
        &mount_diff_uri(&pin_a, &pin_b, &workspace_one, ""),
    );
    assert_error(
        status,
        &err,
        409,
        "mount_file_authorization_unavailable",
        &["relative/root"],
    );
    assert_eq!(
        trace_len(&trace_path),
        trace_before_auth,
        "authorization/provenance preflight must not run Git"
    );

    // Reader/pool lifecycle: successful, error and HEAD requests always return both pooled connections.
    assert_eq!(old_pool.available_connections(), 2);
    assert_eq!(new_pool.available_connections(), 2);
    let (status, _, _) = get_json(
        server.port,
        &mount_diff_uri(&pin_a, &pin_b, &workspace_one, ""),
    );
    assert_eq!(status, 200);
    assert_eq!(old_pool.available_connections(), 2);
    assert_eq!(new_pool.available_connections(), 2);
    let (status, _, _) = get_json(
        server.port,
        &mount_diff_uri(&pin_a, &pin_b, &format!("{MOUNT_ONE}/{BINARY_PATH}"), ""),
    );
    assert_eq!(status, 404);
    assert_eq!(old_pool.available_connections(), 2);
    assert_eq!(new_pool.available_connections(), 2);
    let trace = fs::read_to_string(&trace_path).unwrap_or_default();
    assert_read_only_trace(&trace);
    assert_eq!(
        tree_snapshot(&fx.root),
        source_after_c,
        "serving must not mutate fixed source/worktrees"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mount_file_diff_http_missing_blob_maps_object_missing_without_fake_diff() {
    let _guard = GIT_TEST_LOCK.lock().await;
    let fx = fixture();
    let pin_a = fx.gen_a.clone();
    let pin_b = fx.gen_b.clone();
    let auth = fx.authorized();
    // Remove the new-side blob object for SAME_PATH after generation B was built.
    let new_blob = git(
        &fx.mount_one,
        &["rev-parse", &format!("{}:{SAME_PATH}", fx.commit_one_b)],
    );
    let object_rel = format!("objects/{}/{}", &new_blob[..2], &new_blob[2..]);
    let object_path = fx.mount_one.join(".git").join(object_rel);
    assert!(
        object_path.exists(),
        "expected loose blob object at {object_path:?}"
    );
    fs::remove_file(&object_path).unwrap();
    let (old_pool, new_pool) = (
        open_required_pool(&fx.index, &pin_a),
        open_required_pool(&fx.index, &pin_b),
    );
    let app = xref_server::router_with_workers_and_mount_file_diff(
        std::sync::Arc::clone(&old_pool),
        std::sync::Arc::clone(&new_pool),
        None,
        2,
        Vec::new(),
        auth,
    );
    let server = TestServer::start(app).await;
    let (status, _, err) = get_json(
        server.port,
        &mount_diff_uri(&pin_a, &pin_b, &format!("{MOUNT_ONE}/{SAME_PATH}"), ""),
    );
    assert_error(
        status,
        &err,
        409,
        "history_object_missing",
        &[
            fx.root.to_string_lossy().as_ref(),
            fx.mount_one.to_string_lossy().as_ref(),
        ],
    );
    assert_eq!(old_pool.available_connections(), 2);
    assert_eq!(new_pool.available_connections(), 2);
}
