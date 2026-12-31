//! Single-process GIT_TRACE proof for #262 HTTP mount-history negative
//! controls: rejected HTTP requests (disabled/HEAD/strict query/old or padded
//! pin/unauthorized/wrong root/neighbor/prefix/uncaptured/dirty/legacy/unknown)
//! must spawn zero Git child processes; the valid opt-in positive control uses
//! only the shared read-only #70 core.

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

fn command_count(trace_path: &Path, command: &str) -> usize {
    let marker = format!(" {command} ");
    fs::read_to_string(trace_path)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("trace: built-in: git ") && line.contains(&marker))
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejected_mount_history_http_requests_spawn_zero_git_and_valid_queries_use_read_only_core()
{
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
    write(&mount_one, "src/same.c", "int one(void) { return 1; }\n");
    write(&mount_one, "src/bin.dat", "abc\0def");
    let _one_old = commit_all(&mount_one, "one old");
    write(&mount_one, "src/same.c", "int one(void) { return 2; }\n");
    let one_head = commit_all(&mount_one, "one head");

    let mount_two = workspace.join("mount-two");
    init_repo(&mount_two, "Mount Two", "two@example.test");
    write(&mount_two, "src/same.c", "int two(void) { return 10; }\n");
    let _two_old = commit_all(&mount_two, "two old");
    write(&mount_two, "src/same.c", "int two(void) { return 20; }\n");
    let two_head_a = commit_all(&mount_two, "two head A");

    let mount_a = workspace.join("a");
    init_repo(&mount_a, "Mount A", "a@example.test");
    write(&mount_a, "src/same.c", "int a_fn(void) { return 1; }\n");
    let _commit_a = commit_all(&mount_a, "a head");

    let mount_a2 = workspace.join("a2");
    init_repo(&mount_a2, "Mount A2", "a2@example.test");
    write(&mount_a2, "src/same.c", "int a2_fn(void) { return 20; }\n");
    let _commit_a2 = commit_all(&mount_a2, "a2 head");

    write(
        &workspace,
        "vendor/non-git/src/vendor.c",
        "int vendor(void) { return 0; }\n",
    );
    write(&workspace, "loose.c", "int loose(void) { return 0; }\n");

    let gen_a = build_generation(&workspace, &index);

    // A later B snapshot advances only mount-two; CURRENT becomes gen_b.
    write(&mount_two, "src/same.c", "int two(void) { return 200; }\n");
    let two_head_b = commit_all(&mount_two, "two head B");
    let gen_b = build_generation(&workspace, &index);
    assert_ne!(gen_a, gen_b);
    let _ = two_head_a;

    // Dirty real snapshot fixture built before tracing.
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

    // Legacy and declared-only unknown provenance copies of the clean index.
    let legacy_index = tempfile::tempdir().unwrap();
    copy_dir_all(&index, legacy_index.path());
    edit_manifest(legacy_index.path(), &gen_b, |manifest| {
        manifest
            .as_object_mut()
            .unwrap()
            .remove("workspace_repositories");
    });
    let unknown_index = tempfile::tempdir().unwrap();
    copy_dir_all(&index, unknown_index.path());
    edit_manifest(unknown_index.path(), &gen_b, |manifest| {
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
        entry["revision_override"] = json!({
            "source": "local_manifest",
            "form": "extend_project",
            "declared_revision": one_head,
        });
        entry["source_revision"] = json!({
            "schema_version": 1,
            "kind": "unknown",
            "status": "unknown",
            "commit": null,
            "observed_head": null,
            "dirty": null,
            "reason": "revision was only declared, not verified",
            "capture": {
                "captured_files": files,
                "source_fingerprint": fingerprint,
            },
        });
    });

    let main_pool = SearcherPool::open_generation(&index, &gen_b, 2).unwrap();
    let legacy_pool = SearcherPool::open_generation(legacy_index.path(), &gen_b, 2).unwrap();
    let unknown_pool = SearcherPool::open_generation(unknown_index.path(), &gen_b, 2).unwrap();
    let dirty_pool = SearcherPool::open_generation(&dirty_index, &dirty_gen, 2).unwrap();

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
    let valid_server = TestServer::start(xref_server::router_with_workers_and_mount_file_history(
        main_pool.clone(),
        None,
        2,
        Vec::new(),
        None,
        full_auth.clone(),
    ))
    .await;
    let default_server = TestServer::start(xref_server::router_with_workers(
        main_pool.clone(),
        None,
        2,
        Vec::new(),
    ))
    .await;
    let empty_auth_server =
        TestServer::start(xref_server::router_with_workers_and_mount_file_history(
            main_pool.clone(),
            None,
            2,
            Vec::new(),
            None,
            Vec::new(),
        ))
        .await;
    let wrong_root_server =
        TestServer::start(xref_server::router_with_workers_and_mount_file_history(
            main_pool.clone(),
            None,
            2,
            Vec::new(),
            None,
            vec![AuthorizedMountRoot {
                mount: "mount-one".to_string(),
                repo_root: mount_two.clone(),
            }],
        ))
        .await;
    let relative_root_server =
        TestServer::start(xref_server::router_with_workers_and_mount_file_history(
            main_pool.clone(),
            None,
            2,
            Vec::new(),
            None,
            vec![AuthorizedMountRoot {
                mount: "mount-one".to_string(),
                repo_root: PathBuf::from("mount-one"),
            }],
        ))
        .await;
    let duplicate_mapping_server =
        TestServer::start(xref_server::router_with_workers_and_mount_file_history(
            main_pool.clone(),
            None,
            2,
            Vec::new(),
            None,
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
    let only_a_auth_server =
        TestServer::start(xref_server::router_with_workers_and_mount_file_history(
            main_pool.clone(),
            None,
            2,
            Vec::new(),
            None,
            vec![AuthorizedMountRoot {
                mount: "a".to_string(),
                repo_root: mount_a.clone(),
            }],
        ))
        .await;
    let legacy_server = TestServer::start(xref_server::router_with_workers_and_mount_file_history(
        legacy_pool,
        None,
        2,
        Vec::new(),
        None,
        full_auth.clone(),
    ))
    .await;
    let unknown_server =
        TestServer::start(xref_server::router_with_workers_and_mount_file_history(
            unknown_pool,
            None,
            2,
            Vec::new(),
            None,
            full_auth.clone(),
        ))
        .await;
    let dirty_server = TestServer::start(xref_server::router_with_workers_and_mount_file_history(
        dirty_pool,
        None,
        2,
        Vec::new(),
        None,
        vec![AuthorizedMountRoot {
            mount: "mount-dirty".to_string(),
            repo_root: dirty_mount.clone(),
        }],
    ))
    .await;

    let trace_path = tmp.path().join("git-trace.log");
    let _trace_guard = EnvGuard::set("GIT_TRACE", &trace_path);

    let uri_b = |path: &str| {
        format!(
            "/api/v1/file/mount-history?snapshot_id={}&path={}",
            query_encode(&gen_b),
            query_encode(path)
        )
    };

    // Disabled default router has no such route.
    let (status, _headers, _body) = get_json(default_server.port, &uri_b("mount-one/src/same.c"));
    assert_eq!(status, 404);

    // Explicit HEAD 405/Allow GET and non-GET method rejection.
    let (status, headers, body) =
        raw_http(valid_server.port, "HEAD", &uri_b("mount-one/src/same.c"));
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, _headers, body) =
        raw_http(valid_server.port, "POST", &uri_b("mount-one/src/same.c"));
    assert_eq!(status, 405);
    assert!(body.is_empty());

    // Strict query negatives.
    let base_b = uri_b("mount-one/src/same.c");
    for uri in [
        "/api/v1/file/mount-history".to_string(),
        "/api/v1/file/mount-history?path=mount-one/src/same.c".to_string(),
        format!("/api/v1/file/mount-history?snapshot_id={}", gen_b),
        format!("{base_b}&limit=0"),
        format!("{base_b}&limit=101"),
        format!("{base_b}&max_commits_scanned=0"),
        format!("{base_b}&max_commits_scanned=4097"),
        format!("{base_b}&max_output_bytes=0"),
        format!("{base_b}&max_output_bytes=1048577"),
        format!("{base_b}&limit=not-a-number"),
        format!("{base_b}&repo=other"),
        format!("{base_b}&mount=other"),
        format!("{base_b}&project=other"),
        format!("{base_b}&commit=other"),
        format!("{base_b}&revision=HEAD"),
        format!("{base_b}&path=mount-two/src/same.c"),
        format!("{base_b}&limit=%ZZ"),
        format!("{base_b}&path=%FF"),
    ] {
        let (status, _headers, error) = get_json(valid_server.port, &uri);
        assert_eq!(status, 400, "{uri}: {error}");
        assert_eq!(error["code"], "bad_request");
    }

    // Old/wrong/raw padded/blank pins.
    for (uri, expected_status, expected_code) in [
        (
            format!(
                "/api/v1/file/mount-history?snapshot_id={}&path={}",
                query_encode(&gen_a),
                query_encode("mount-one/src/same.c")
            ),
            409u16,
            "snapshot_mismatch",
        ),
        (
            format!(
                "/api/v1/file/mount-history?snapshot_id={}&path={}",
                query_encode(&format!(" {gen_b} ")),
                query_encode("mount-one/src/same.c")
            ),
            409,
            "snapshot_mismatch",
        ),
        (
            format!(
                "/api/v1/file/mount-history?snapshot_id=%20&path={}",
                query_encode("mount-one/src/same.c")
            ),
            400,
            "bad_request",
        ),
    ] {
        let (status, _headers, error) = get_json(valid_server.port, &uri);
        assert_eq!(status, expected_status, "{uri}: {error}");
        assert_eq!(error["code"], expected_code);
    }

    // Ownership/neighbor/prefix/uncaptured/unknown-provenance negatives.
    let prefix_a2_uri = format!(
        "/api/v1/file/mount-history?snapshot_id={}&path={}",
        query_encode(&gen_b),
        query_encode("a2/src/same.c")
    );
    let (status, _headers, error) = get_json(only_a_auth_server.port, &prefix_a2_uri);
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "mount_file_authorization_unavailable");

    for (uri, expected_status, expected_code) in [
        (uri_b("mount-one/../escape.c"), 400u16, "bad_request"),
        (uri_b("loose.c"), 404, "not_found"),
        (uri_b("mount-one/src/bin.dat"), 404, "mount_file_uncaptured"),
        (
            uri_b("mount-one/src/missing.c"),
            404,
            "mount_file_uncaptured",
        ),
        (
            uri_b("mount-one/src/same.c/extra"),
            404,
            "mount_file_uncaptured",
        ),
        (uri_b("mount-one2/src/same.c"), 404, "not_found"),
        (
            uri_b("vendor/non-git/src/vendor.c"),
            409,
            "mount_file_provenance_unavailable",
        ),
    ] {
        let (status, _headers, error) = get_json(valid_server.port, &uri);
        assert_eq!(status, expected_status, "{uri}: {error}");
        assert_eq!(error["code"], expected_code);
    }

    // Authorization/root and provenance negative controls.
    for (label, port, path, snapshot, expected_code) in [
        (
            "empty-auth",
            empty_auth_server.port,
            "mount-one/src/same.c",
            gen_b.as_str(),
            "mount_file_authorization_unavailable",
        ),
        (
            "wrong-root",
            wrong_root_server.port,
            "mount-one/src/same.c",
            gen_b.as_str(),
            "mount_file_authorization_unavailable",
        ),
        (
            "relative-root",
            relative_root_server.port,
            "mount-one/src/same.c",
            gen_b.as_str(),
            "mount_file_authorization_unavailable",
        ),
        (
            "duplicate-mapping",
            duplicate_mapping_server.port,
            "mount-one/src/same.c",
            gen_b.as_str(),
            "mount_file_authorization_unavailable",
        ),
        (
            "legacy",
            legacy_server.port,
            "mount-one/src/same.c",
            gen_b.as_str(),
            "mount_file_provenance_unavailable",
        ),
        (
            "unknown",
            unknown_server.port,
            "mount-one/src/same.c",
            gen_b.as_str(),
            "mount_file_provenance_unavailable",
        ),
        (
            "dirty",
            dirty_server.port,
            "mount-dirty/src/same.c",
            dirty_gen.as_str(),
            "mount_file_provenance_unavailable",
        ),
    ] {
        let uri = format!(
            "/api/v1/file/mount-history?snapshot_id={}&path={}",
            query_encode(snapshot),
            query_encode(path)
        );
        let (status, _headers, error) = get_json(port, &uri);
        assert_eq!(status, 409, "{label} {uri}: {error}");
        assert_eq!(error["code"], expected_code, "{label} {uri}: {error}");
    }

    // Every rejected HTTP request above must have spawned zero Git children.
    let trace_after_rejections = fs::read_to_string(&trace_path).unwrap_or_default();
    assert!(
        trace_after_rejections.trim().is_empty(),
        "rejected mount-history HTTP requests must perform zero Git queries, got trace:\n{trace_after_rejections}"
    );

    // Positive control: two same-name mounts succeed via the shared read-only
    // #70 core and produce two rev-list calls total.
    for (path, expected_commit, expected_mount) in [
        ("mount-one/src/same.c", one_head.as_str(), "mount-one"),
        ("mount-two/src/same.c", two_head_b.as_str(), "mount-two"),
    ] {
        let (status, _headers, body) = get_json(valid_server.port, &uri_b(path));
        assert_eq!(status, 200, "{path}: {body}");
        assert_eq!(body["mount"], expected_mount);
        assert_eq!(body["recorded_commit"], expected_commit);
        assert!(body["entries"].as_array().unwrap().len() >= 2);
    }
    let trace = fs::read_to_string(&trace_path).unwrap();
    assert!(
        trace.contains("trace: built-in: git "),
        "positive controls must be traced: {trace}"
    );
    assert_eq!(command_count(&trace_path, "rev-list"), 2, "{trace}");
    assert_eq!(command_count(&trace_path, "status"), 0, "{trace}");
    assert_eq!(command_count(&trace_path, "checkout"), 0, "{trace}");
    assert_eq!(command_count(&trace_path, "fetch"), 0, "{trace}");
    assert!(!trace.to_ascii_lowercase().contains("git-remote-"));
    assert!(!trace.contains("rev-parse HEAD"));
    assert!(!trace.contains("rev-parse --verify HEAD"));
    assert!(!mount_one.join(".git").join("index.lock").exists());
    assert!(!mount_two.join(".git").join("index.lock").exists());
}
