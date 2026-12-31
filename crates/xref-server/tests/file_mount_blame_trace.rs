//! Single-process GIT_TRACE proof for #283 HTTP mount-blame negative controls:
//! rejected requests (disabled/static fallback/HEAD/POST/strict query/old or
//! padded pin/range/path/unauthorized/wrong root/duplicate/relative mapping/
//! dirty/legacy/unknown/overlap/absolute project) spawn zero Git child
//! processes; the valid opt-in positive control uses only the shared read-only
//! #281/#78 blame core.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{json, Value};
use xref_index::history::AuthorizedMountRoot;
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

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

fn current_generation(index: &Path) -> String {
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn build_generation(root: &Path, index: &Path) -> String {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    current_generation(index)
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

fn blame_uri(snapshot: &str, path: &str, start: usize, end: usize) -> String {
    format!(
        "/api/v1/file/mount-blame?snapshot_id={}&path={}&start_line={start}&end_line={end}",
        query_encode(snapshot),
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
        "rev-list",
        "diff-tree",
        "show",
        "log",
    ] {
        let count = commands
            .iter()
            .filter(|command| command.as_str() == forbidden)
            .count();
        assert_eq!(
            count, 0,
            "mount blame must not run `git {forbidden}`:\n{trace}"
        );
    }
    assert!(!trace.to_ascii_lowercase().contains("git-remote-"));
    assert!(!trace.contains("cat-file -p"));
    assert!(!trace.contains("rev-parse HEAD"));
    assert!(!trace.contains("rev-parse --verify HEAD"));
    assert!(
        commands.iter().any(|command| command == "blame"),
        "positive trace must include read-only blame: {trace}"
    );
}

fn mutated_router(index: &Path, generation: &str, auth: Vec<AuthorizedMountRoot>) -> axum::Router {
    let pool = SearcherPool::open_generation(index, generation, 2).unwrap();
    xref_server::router_with_workers_and_mount_file_blame(pool, None, 2, Vec::new(), None, auth)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejected_mount_blame_http_requests_spawn_zero_git_and_positive_is_read_only() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("workspace");
    let index = tmp.path().join("index");
    fs::create_dir_all(&workspace).unwrap();
    write(
        &workspace,
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="mount-one" revision="declared/one"/>
             <project name="shared/project" path="mount-two" revision="declared/two"/>
             <project name="shared/project" path="a" revision="declared/a"/>
             <project name="shared/project" path="a2" revision="declared/a2"/>
             <project name="vendor/project" path="vendor/non-git" revision="declared/vendor"/>
           </manifest>"#,
    );
    let mount_one = workspace.join("mount-one");
    init_repo(&mount_one, "Mount One", "one@example.test");
    write(
        &mount_one,
        "src/same.c",
        "int one(void) { return 1; }\nint one_two(void) { return 2; }\n",
    );
    let one_commit = commit_all(&mount_one, "one head");
    let mount_two = workspace.join("mount-two");
    init_repo(&mount_two, "Mount Two", "two@example.test");
    write(
        &mount_two,
        "src/same.c",
        "int two(void) { return 10; }\nint two_two(void) { return 20; }\n",
    );
    let _two_commit = commit_all(&mount_two, "two head");
    let mount_a = workspace.join("a");
    init_repo(&mount_a, "Mount A", "a@example.test");
    write(&mount_a, "src/same.c", "int a(void) { return 1; }\n");
    let _ = commit_all(&mount_a, "a head");
    let mount_a2 = workspace.join("a2");
    init_repo(&mount_a2, "Mount A2", "a2@example.test");
    write(&mount_a2, "src/same.c", "int a2(void) { return 20; }\n");
    let _ = commit_all(&mount_a2, "a2 head");
    write(
        &workspace,
        "vendor/non-git/src/vendor.c",
        "int vendor(void) { return 0; }\n",
    );
    write(&workspace, "loose.c", "int loose(void) { return 0; }\n");
    let gen_a = build_generation(&workspace, &index);

    let legacy_index = tempfile::tempdir().unwrap();
    copy_dir_all(&index, legacy_index.path());
    edit_manifest(legacy_index.path(), &gen_a, |manifest| {
        manifest
            .as_object_mut()
            .unwrap()
            .remove("workspace_repositories");
    });
    let unknown_index = tempfile::tempdir().unwrap();
    copy_dir_all(&index, unknown_index.path());
    edit_manifest(unknown_index.path(), &gen_a, |manifest| {
        let entry = manifest["workspace_repositories"]["repositories"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|entry| entry["mount"] == "mount-one")
            .unwrap();
        let files = entry["files"].as_u64().unwrap();
        let fingerprint = entry["source_revision"]["capture"]["source_fingerprint"]
            .as_str()
            .unwrap()
            .to_string();
        entry["source_revision"] = json!({
            "schema_version": 1,
            "kind": "unknown",
            "status": "unknown",
            "commit": null,
            "observed_head": null,
            "dirty": null,
            "reason": "synthetic unknown provenance",
            "capture": {
                "captured_files": files,
                "source_fingerprint": fingerprint,
            },
        });
    });
    let overlap_index = tempfile::tempdir().unwrap();
    copy_dir_all(&index, overlap_index.path());
    edit_manifest(overlap_index.path(), &gen_a, |manifest| {
        let repos = manifest["workspace_repositories"]["repositories"]
            .as_array_mut()
            .unwrap();
        let mut nested = repos
            .iter()
            .find(|entry| entry["mount"] == "mount-one")
            .unwrap()
            .clone();
        nested["mount"] = json!("mount-one/nested");
        repos.push(nested);
    });
    let absolute_index = tempfile::tempdir().unwrap();
    copy_dir_all(&index, absolute_index.path());
    let absolute_name = mount_one.to_string_lossy().into_owned();
    edit_manifest(absolute_index.path(), &gen_a, |manifest| {
        manifest["workspace_repositories"]["repositories"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|entry| entry["mount"] == "mount-one")
            .unwrap()["name"] = json!(absolute_name.clone());
    });

    let dirty_tmp = tempfile::tempdir().unwrap();
    let dirty_workspace = dirty_tmp.path().join("workspace");
    let dirty_index = dirty_tmp.path().join("index");
    fs::create_dir_all(&dirty_workspace).unwrap();
    write(
        &dirty_workspace,
        ".repo/manifest.xml",
        r#"<manifest><project name="dirty/project" path="mount-dirty"/></manifest>"#,
    );
    let dirty_mount = dirty_workspace.join("mount-dirty");
    init_repo(&dirty_mount, "Dirty", "dirty@example.test");
    write(
        &dirty_mount,
        "src/same.c",
        "int dirty(void) { return 1; }\n",
    );
    let _dirty_base = commit_all(&dirty_mount, "dirty base");
    write(
        &dirty_mount,
        "src/same.c",
        "int dirty(void) { return 2; }\n",
    );
    let dirty_gen = build_generation(&dirty_workspace, &dirty_index);

    let full_auth = vec![
        AuthorizedMountRoot {
            mount: "mount-one".to_string(),
            repo_root: mount_one.clone(),
        },
        AuthorizedMountRoot {
            mount: "mount-two".to_string(),
            repo_root: mount_two.clone(),
        },
        AuthorizedMountRoot {
            mount: "a".to_string(),
            repo_root: mount_a.clone(),
        },
        AuthorizedMountRoot {
            mount: "a2".to_string(),
            repo_root: mount_a2.clone(),
        },
    ];
    let valid_server = TestServer::start(mutated_router(&index, &gen_a, full_auth.clone())).await;
    let default_server = TestServer::start(xref_server::router_with_workers(
        SearcherPool::open_generation(&index, &gen_a, 2).unwrap(),
        None,
        2,
        Vec::new(),
    ))
    .await;
    let static_dir = tmp.path().join("static-spa");
    fs::create_dir_all(&static_dir).unwrap();
    write(&static_dir, "index.html", "<!doctype html><html>spa</html>");
    let static_server = TestServer::start(xref_server::router_with_workers(
        SearcherPool::open_generation(&index, &gen_a, 2).unwrap(),
        Some(static_dir),
        2,
        Vec::new(),
    ))
    .await;
    let history_only_server =
        TestServer::start(xref_server::router_with_workers_and_mount_file_history(
            SearcherPool::open_generation(&index, &gen_a, 2).unwrap(),
            None,
            2,
            Vec::new(),
            None,
            full_auth.clone(),
        ))
        .await;
    let empty_auth_server = TestServer::start(mutated_router(&index, &gen_a, Vec::new())).await;
    let wrong_root_server = TestServer::start(mutated_router(
        &index,
        &gen_a,
        vec![AuthorizedMountRoot {
            mount: "mount-one".to_string(),
            repo_root: mount_two.clone(),
        }],
    ))
    .await;
    let relative_root_server = TestServer::start(mutated_router(
        &index,
        &gen_a,
        vec![AuthorizedMountRoot {
            mount: "mount-one".to_string(),
            repo_root: PathBuf::from("mount-one"),
        }],
    ))
    .await;
    let duplicate_mapping_server = TestServer::start(mutated_router(
        &index,
        &gen_a,
        vec![
            AuthorizedMountRoot {
                mount: "mount-one".to_string(),
                repo_root: mount_one.clone(),
            },
            AuthorizedMountRoot {
                mount: "mount-one".to_string(),
                repo_root: mount_one.clone(),
            },
        ],
    ))
    .await;
    let only_a_auth_server = TestServer::start(mutated_router(
        &index,
        &gen_a,
        vec![AuthorizedMountRoot {
            mount: "a".to_string(),
            repo_root: mount_a.clone(),
        }],
    ))
    .await;
    let legacy_server = TestServer::start(mutated_router(
        legacy_index.path(),
        &gen_a,
        full_auth.clone(),
    ))
    .await;
    let unknown_server = TestServer::start(mutated_router(
        unknown_index.path(),
        &gen_a,
        full_auth.clone(),
    ))
    .await;
    let overlap_server = TestServer::start(mutated_router(
        overlap_index.path(),
        &gen_a,
        full_auth.clone(),
    ))
    .await;
    let absolute_server = TestServer::start(mutated_router(
        absolute_index.path(),
        &gen_a,
        full_auth.clone(),
    ))
    .await;
    let dirty_server = TestServer::start(mutated_router(
        &dirty_index,
        &dirty_gen,
        vec![AuthorizedMountRoot {
            mount: "mount-dirty".to_string(),
            repo_root: dirty_mount.clone(),
        }],
    ))
    .await;

    let trace_path = tmp.path().join("git-trace.log");
    let _trace_guard = EnvGuard::set("GIT_TRACE", &trace_path);

    let base = blame_uri(&gen_a, "mount-one/src/same.c", 1, 2);
    // Unregistered default routes: 404 and static HTML fallback, zero Git.
    let (status, _, _) = get_json(default_server.port, &base);
    assert_eq!(status, 404);
    let (status, headers, body) = raw_http(static_server.port, "GET", &base);
    assert_eq!(status, 200);
    assert!(header_value(&headers, "content-type")
        .unwrap_or("")
        .contains("text/html"));
    assert!(String::from_utf8_lossy(&body).contains("<!doctype html>"));
    // History-only opt-in is not blame opt-in.
    let (status, _, _) = get_json(history_only_server.port, &base);
    assert_eq!(status, 404);

    // HEAD/POST never reach Git; HEAD is 405 Allow GET empty body.
    let (status, headers, body) = raw_http(valid_server.port, "HEAD", &base);
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, _, body) = raw_http(valid_server.port, "POST", &base);
    assert_eq!(status, 405);
    assert!(body.is_empty());

    // Strict query/pin/range/path/privacy negatives on valid auth server.
    for (uri, expected_status) in [
        ("/api/v1/file/mount-blame".to_string(), 400),
        (
            "/api/v1/file/mount-blame?path=mount-one%2Fsrc%2Fsame.c&start_line=1&end_line=1"
                .to_string(),
            400,
        ),
        (format!("/api/v1/file/mount-blame?snapshot_id={gen_a}&path=mount-one%2Fsrc%2Fsame.c&start_line=1"), 400),
        (format!("{base}&invalid=1"), 400),
        (format!("{base}&max_lines=1"), 400),
        (format!("{base}&max_output_bytes=1"), 400),
        (format!("{base}&timeout_ms=1"), 400),
        (format!("{base}&mount=mount-one"), 400),
        (format!("{base}&project=shared%2Fproject"), 400),
        (format!("{base}&repo=%2Felsewhere"), 400),
        (format!("{base}&root=%2Felsewhere"), 400),
        (format!("{base}&commit={one_commit}"), 400),
        (format!("{base}&path=mount-one%2Fsrc%2Fsame.c"), 400),
        (format!("{base}&start_line=1"), 400),
        (format!("{base}&end_line=2"), 400),
        (
            format!(
                "/api/v1/file/mount-blame?snapshot_id={gen_a}&path=mount-one%2Fsrc%2Fsame.c&start_line=1&end_line=1&path=mount-one%2Fsrc%2Fsame.c"
            ),
            400,
        ),
        (
            format!(
                "/api/v1/file/mount-blame?snapshot_id=%20{gen_a}%20&path=mount-one%2Fsrc%2Fsame.c&start_line=1&end_line=1"
            ),
            409,
        ),
        (
            "/api/v1/file/mount-blame?snapshot_id=wrong&path=mount-one%2Fsrc%2Fsame.c&start_line=1&end_line=1"
                .to_string(),
            409,
        ),
        (
            "/api/v1/file/mount-blame?snapshot_id=%20%20&path=mount-one%2Fsrc%2Fsame.c&start_line=1&end_line=1"
                .to_string(),
            400,
        ),
        (
            format!(
                "/api/v1/file/mount-blame?snapshot_id={gen_a}&path=mount-one%2Fsrc%2Fsame.c&start_line=0&end_line=1"
            ),
            400,
        ),
        (
            format!(
                "/api/v1/file/mount-blame?snapshot_id={gen_a}&path=mount-one%2Fsrc%2Fsame.c&start_line=2&end_line=1"
            ),
            400,
        ),
        (
            format!(
                "/api/v1/file/mount-blame?snapshot_id={gen_a}&path=mount-one%2Fsrc%2Fsame.c&start_line=1&end_line=201"
            ),
            400,
        ),
        (
            format!(
                "/api/v1/file/mount-blame?snapshot_id={gen_a}&path=mount-one%2F..%2Fescape.c&start_line=1&end_line=1"
            ),
            400,
        ),
        (
            format!(
                "/api/v1/file/mount-blame?snapshot_id={gen_a}&path=loose.c&start_line=1&end_line=1"
            ),
            404,
        ),
        (
            format!(
                "/api/v1/file/mount-blame?snapshot_id={gen_a}&path=mount-one%2Fsrc%2Fmissing.c&start_line=1&end_line=1"
            ),
            404,
        ),
        (
            format!(
                "/api/v1/file/mount-blame?snapshot_id={gen_a}&path=vendor%2Fnon-git%2Fsrc%2Fvendor.c&start_line=1&end_line=1"
            ),
            409,
        ),
    ] {
        let (status, _, error) = get_json(valid_server.port, &uri);
        assert_eq!(status, expected_status, "{uri}: {error}");
    }

    // Authorization/root/neighbor/provenance negative servers.
    for (server, path, label) in [
        (&empty_auth_server, "mount-one/src/same.c", "empty auth"),
        (&wrong_root_server, "mount-one/src/same.c", "wrong root"),
        (
            &relative_root_server,
            "mount-one/src/same.c",
            "relative root",
        ),
        (
            &duplicate_mapping_server,
            "mount-one/src/same.c",
            "duplicate mapping",
        ),
        (
            &only_a_auth_server,
            "mount-two/src/same.c",
            "other mount auth only",
        ),
        (&legacy_server, "mount-one/src/same.c", "legacy provenance"),
        (
            &unknown_server,
            "mount-one/src/same.c",
            "unknown provenance",
        ),
        (&overlap_server, "mount-one/src/same.c", "nested overlap"),
        (&absolute_server, "mount-one/src/same.c", "absolute project"),
        (&dirty_server, "mount-dirty/src/same.c", "dirty generation"),
    ] {
        let pin = if label == "dirty generation" {
            &dirty_gen
        } else {
            &gen_a
        };
        let (status, _, error) = get_json(server.port, &blame_uri(pin, path, 1, 1));
        assert_eq!(status, 409, "{label}: {error}");
        assert_eq!(error["retryable"], false, "{label}: {error}");
        assert!(error.get("lines").is_none(), "{label}: {error}");
    }

    let trace_after_rejections = fs::read_to_string(&trace_path).unwrap_or_default();
    assert!(
        trace_after_rejections.trim().is_empty(),
        "rejected mount blame requests must spawn zero Git:\n{trace_after_rejections}"
    );

    // Positive control under the same trace: read-only blame and exact shape.
    let before_workspace = tree_snapshot(&workspace);
    let before_one_git = tree_snapshot(&mount_one.join(".git"));
    let before_index = tree_snapshot(&index);
    let (status, _, body) = get_json(valid_server.port, &base);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["recorded_commit"], one_commit);
    assert_eq!(body["lines"].as_array().unwrap().len(), 2);
    let trace = fs::read_to_string(&trace_path).unwrap();
    assert!(
        trace.contains("trace: built-in: git "),
        "positive control must be traced: {trace}"
    );
    assert_read_only_trace(&trace);
    assert_eq!(tree_snapshot(&workspace), before_workspace);
    assert_eq!(tree_snapshot(&mount_one.join(".git")), before_one_git);
    assert_eq!(tree_snapshot(&index), before_index);
    assert!(!mount_one.join(".git").join("index.lock").exists());
    let _ = (&mount_two, &mount_a, &mount_a2, &dirty_workspace);
}
