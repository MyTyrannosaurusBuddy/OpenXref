//! #262 real temporary multi-repository Git + real TCP contract tests for the
//! explicit embedder opt-in `GET /api/v1/file/mount-history` route.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{json, Value};

use xref_index::history::{
    recent_file_history, recent_mount_file_history_for_snapshot, AuthorizedMountRoot,
    FileHistoryEntry, FileHistoryOptions, MountFileHistory, MountFileHistoryError,
};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{Searcher, SearcherPool};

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

fn oracle_entries(repo: &Path, fixed_commit: &str, path: &str) -> Vec<FileHistoryEntry> {
    let rev_list = git(repo, &["rev-list", fixed_commit]);
    let mut entries = Vec::new();
    for commit in rev_list
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let changed = git_output(
            repo,
            &[
                "diff-tree",
                "--no-commit-id",
                "--name-only",
                "-r",
                "-m",
                "--root",
                "-z",
                commit,
                "--",
                path,
            ],
        );
        if changed.is_empty() {
            continue;
        }
        let raw = git_output(
            repo,
            &[
                "show",
                "-s",
                "--format=%H%x00%P%x00%an%x00%ae%x00%at%x00%ct%x00%s",
                commit,
            ],
        );
        let text = String::from_utf8_lossy(&raw)
            .trim_end_matches(['\r', '\n'])
            .to_string();
        let fields: Vec<&str> = text.split('\0').collect();
        assert_eq!(fields.len(), 7, "unexpected oracle fields: {fields:?}");
        entries.push(FileHistoryEntry {
            commit: fields[0].to_string(),
            parents: fields[1].split_whitespace().map(str::to_string).collect(),
            author_name: fields[2].to_string(),
            author_email: fields[3].to_string(),
            author_time: fields[4].parse().unwrap(),
            committer_time: fields[5].parse().unwrap(),
            subject: fields[6].to_string(),
        });
    }
    entries
}

fn library_response_json(result: &MountFileHistory) -> Value {
    let history = &result.history;
    json!({
        "snapshot_id": result.snapshot.snapshot_id,
        "mount": result.mount,
        "project_name": result.project_name,
        "recorded_commit": result.recorded_commit,
        "workspace_path": result.workspace_path,
        "repo_relative_path": result.repo_relative_path,
        "limit": history.limit,
        "max_commits_scanned": history.max_commits_scanned,
        "max_output_bytes": history.max_output_bytes,
        "entries": history.entries.iter().map(|entry| json!({
            "commit": entry.commit,
            "parents": entry.parents,
            "author_name": entry.author_name,
            "author_email": entry.author_email,
            "author_time": entry.author_time,
            "committer_time": entry.committer_time,
            "subject": entry.subject,
        })).collect::<Vec<_>>(),
        "commits_scanned": history.commits_scanned,
        "output_bytes": history.output_bytes,
        "complete": history.complete,
        "truncated": history.truncated,
        "shallow": history.shallow,
        "renames_followed": history.renames_followed,
        "rename_boundary_note": history.rename_boundary_note,
        "incomplete_reasons": history.incomplete_reasons.iter().map(|reason| reason.as_str()).collect::<Vec<_>>(),
    })
}

const MOUNT_RESPONSE_KEYS: [&str; 18] = [
    "snapshot_id",
    "mount",
    "project_name",
    "recorded_commit",
    "workspace_path",
    "repo_relative_path",
    "limit",
    "max_commits_scanned",
    "max_output_bytes",
    "entries",
    "commits_scanned",
    "output_bytes",
    "complete",
    "truncated",
    "shallow",
    "renames_followed",
    "rename_boundary_note",
    "incomplete_reasons",
];

fn assert_closed_mount_response(body: &Value) {
    let object = body.as_object().expect("response must be an object");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let mut expected = MOUNT_RESPONSE_KEYS.to_vec();
    expected.sort_unstable();
    assert_eq!(
        keys, expected,
        "unexpected mount-history response fields: {body}"
    );
    assert!(body.get("snapshot").is_none());
    assert!(body.get("root").is_none());
    assert!(body.get("source_root").is_none());
    assert!(body.get("workspace_repositories").is_none());
    assert!(body.get("source_revision").is_none());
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

fn assert_no_path_leak(value: &Value, forbidden: &[PathBuf]) {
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
    vendor: PathBuf,
    commit_one: String,
    commit_two: String,
    commit_a: String,
    commit_a2: String,
    same_oid_commit: String,
    gen_a: String,
}

fn base_fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("workspace");
    let index = tmp.path().join("index");
    fs::create_dir_all(&workspace).unwrap();
    write(
        &workspace,
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="mount-one" revision="declared/main-one"/>
             <project name="shared/project" path="mount-two" revision="declared/main-two"/>
             <project name="shared/project" path="a" revision="declared/a"/>
             <project name="shared/project" path="a2" revision="declared/a2"/>
             <project name="same/oid" path="mount-same-a" revision="declared/same-a"/>
             <project name="same/oid" path="mount-same-b" revision="declared/same-b"/>
             <project name="vendor/project" path="vendor/non-git" revision="declared/vendor"/>
           </manifest>"#,
    );

    let literal_path = "src/中文 空格+a+%2B.c";
    let mount_one = workspace.join("mount-one");
    init_repo(&mount_one, "Mount One", "one@example.test");
    write(
        &mount_one,
        "src/same.c",
        "int shared_fn(void) { return 1; }\n",
    );
    write(
        &mount_one,
        literal_path,
        "int mount_one_literal(void) { return 1; }\n",
    );
    let _one_initial = commit_all(&mount_one, "mount-one add same and literal");
    write(
        &mount_one,
        "src/same.c",
        "int shared_fn(void) { return 11; }\n",
    );
    let _one_edit = commit_all(&mount_one, "mount-one edit same to 11");
    write(&mount_one, "README.md", "mount one readme\n");
    let _one_unrelated = commit_all(&mount_one, "mount-one unrelated readme");
    write(
        &mount_one,
        "src/same.c",
        "int shared_fn(void) { return 111; }\n",
    );
    write(
        &mount_one,
        literal_path,
        "int mount_one_literal(void) { return 2; }\n",
    );
    let _one_final = commit_all(&mount_one, "mount-one edit same and literal to 2");
    write(&mount_one, "src/bin.dat", "abc\0def");
    let commit_one = commit_all(&mount_one, "mount-one add skipped binary");

    let mount_two = workspace.join("mount-two");
    init_repo(&mount_two, "Mount Two", "two@example.test");
    write(
        &mount_two,
        "src/same.c",
        "int shared_fn(void) { return 2; }\n",
    );
    write(
        &mount_two,
        literal_path,
        "int mount_two_literal(void) { return 10; }\n",
    );
    let _two_initial = commit_all(&mount_two, "mount-two add same and literal differently");
    write(&mount_two, "docs/guide.txt", "mount two guide\n");
    let _two_docs = commit_all(&mount_two, "mount-two add docs");
    write(
        &mount_two,
        "src/same.c",
        "int shared_fn(void) { return 22; }\n",
    );
    let _two_edit = commit_all(&mount_two, "mount-two edit same to 22");
    write(
        &mount_two,
        literal_path,
        "int mount_two_literal(void) { return 20; }\n",
    );
    let commit_two = commit_all(&mount_two, "mount-two edit literal to 20");

    let mount_a = workspace.join("a");
    init_repo(&mount_a, "Mount A", "a@example.test");
    write(&mount_a, "src/same.c", "int a_fn(void) { return 1; }\n");
    let _a_initial = commit_all(&mount_a, "a initial");
    write(&mount_a, "src/same.c", "int a_fn(void) { return 2; }\n");
    let commit_a = commit_all(&mount_a, "a edit to 2");

    let mount_a2 = workspace.join("a2");
    init_repo(&mount_a2, "Mount A2", "a2@example.test");
    write(&mount_a2, "src/same.c", "int a2_fn(void) { return 10; }\n");
    let _a2_initial = commit_all(&mount_a2, "a2 initial");
    write(&mount_a2, "src/same.c", "int a2_fn(void) { return 20; }\n");
    let commit_a2 = commit_all(&mount_a2, "a2 edit to 20");

    let source_same_oid = tmp.path().join("same-oid-source");
    init_repo(&source_same_oid, "Same OID Source", "same@example.test");
    write(
        &source_same_oid,
        "src/same.c",
        "int same_oid_fn(void) { return 7; }\n",
    );
    write(
        &source_same_oid,
        literal_path,
        "int same_oid_literal(void) { return 7; }\n",
    );
    let _same_oid_initial = commit_all(&source_same_oid, "same oid initial");
    write(
        &source_same_oid,
        "src/same.c",
        "int same_oid_fn(void) { return 8; }\n",
    );
    let same_oid_commit = commit_all(&source_same_oid, "same oid second");
    let source_arg = source_same_oid.to_string_lossy().into_owned();
    let mount_same_a = workspace.join("mount-same-a");
    let mount_same_b = workspace.join("mount-same-b");
    for clone_root in [&mount_same_a, &mount_same_b] {
        git(
            &workspace,
            &["clone", "-q", &source_arg, &clone_root.to_string_lossy()],
        );
        git(clone_root, &["config", "core.autocrlf", "false"]);
        git(clone_root, &["config", "commit.gpgsign", "false"]);
        git(clone_root, &["reset", "--hard", "-q", "HEAD"]);
        assert_eq!(git(clone_root, &["rev-parse", "HEAD"]), same_oid_commit);
        assert_eq!(git(clone_root, &["status", "--porcelain"]), "");
    }

    let vendor = workspace.join("vendor/non-git");
    write(
        &vendor,
        "src/vendor.c",
        "int vendor_fn(void) { return 3; }\n",
    );
    write(&workspace, "loose.c", "int loose_fn(void) { return 4; }\n");

    let (gen_a, manifest_a) = build_generation(&workspace, &index);
    let repos = manifest_a["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap();
    let find_commit = |mount: &str| {
        repos.iter().find(|entry| entry["mount"] == mount).unwrap()["source_revision"]["commit"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(find_commit("mount-one"), commit_one);
    assert_eq!(find_commit("mount-two"), commit_two);
    assert_eq!(find_commit("a"), commit_a);
    assert_eq!(find_commit("a2"), commit_a2);
    assert_eq!(find_commit("mount-same-a"), same_oid_commit);
    assert_eq!(find_commit("mount-same-b"), same_oid_commit);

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
        vendor,
        commit_one,
        commit_two,
        commit_a,
        commit_a2,
        same_oid_commit,
        gen_a,
    }
}

impl Fixture {
    fn authorized(&self) -> Vec<AuthorizedMountRoot> {
        vec![
            AuthorizedMountRoot {
                mount: "mount-one".to_string(),
                repo_root: self.mount_one.clone(),
            },
            AuthorizedMountRoot {
                mount: "mount-two".to_string(),
                repo_root: self.mount_two.clone(),
            },
            AuthorizedMountRoot {
                mount: "a".to_string(),
                repo_root: self.mount_a.clone(),
            },
            AuthorizedMountRoot {
                mount: "a2".to_string(),
                repo_root: self.mount_a2.clone(),
            },
            AuthorizedMountRoot {
                mount: "mount-same-a".to_string(),
                repo_root: self.mount_same_a.clone(),
            },
            AuthorizedMountRoot {
                mount: "mount-same-b".to_string(),
                repo_root: self.mount_same_b.clone(),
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
            self.vendor.clone(),
        ]
    }

    fn mount_history_router(
        &self,
        generation: Option<&str>,
        auth: Vec<AuthorizedMountRoot>,
    ) -> axum::Router {
        let pool = match generation {
            Some(generation) => SearcherPool::open_generation(&self.index, generation, 2).unwrap(),
            None => SearcherPool::open(&self.index, 2).unwrap(),
        };
        xref_server::router_with_workers_and_mount_file_history(
            pool,
            None,
            2,
            Vec::new(),
            None,
            auth,
        )
    }

    fn uri(&self, snapshot: &str, workspace_path: &str, extra: &str) -> String {
        format!(
            "/api/v1/file/mount-history?snapshot_id={}&path={}{extra}",
            query_encode(snapshot),
            query_encode(workspace_path)
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn assert_success_matches_library_and_oracle(
    server: &TestServer,
    fixture: &Fixture,
    searcher: &Searcher,
    auth: &[AuthorizedMountRoot],
    generation: &str,
    workspace_path: &str,
    expected_mount: &str,
    expected_project: &str,
    expected_commit: &str,
    repo_relative_path: &str,
    repo_root: &Path,
    options: FileHistoryOptions,
    extra: &str,
) -> Value {
    let (status, _headers, body) =
        get_json(server.port, &fixture.uri(generation, workspace_path, extra));
    assert_eq!(status, 200, "{workspace_path}: {body}");
    assert_closed_mount_response(&body);
    assert_eq!(body["snapshot_id"], generation);
    assert_eq!(body["mount"], expected_mount);
    assert_eq!(body["project_name"], expected_project);
    assert_eq!(body["recorded_commit"], expected_commit);
    assert_eq!(body["workspace_path"], workspace_path);
    assert_eq!(body["repo_relative_path"], repo_relative_path);
    assert_eq!(body["limit"], options.limit);
    assert_eq!(body["max_commits_scanned"], options.max_commits_scanned);
    assert_eq!(body["max_output_bytes"], options.max_output_bytes);

    let library =
        recent_mount_file_history_for_snapshot(searcher, generation, workspace_path, auth, options)
            .unwrap();
    assert_eq!(body, library_response_json(&library));
    assert_eq!(
        body["entries"],
        serde_json::to_value(oracle_entries(
            repo_root,
            expected_commit,
            repo_relative_path
        ))
        .unwrap()
    );
    let history_core =
        recent_file_history(repo_root, expected_commit, repo_relative_path, options).unwrap();
    assert_eq!(library.history, history_core);
    assert_no_path_leak(&body, &fixture.forbidden_paths());
    body
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mount_history_http_matches_library_and_native_git_oracle_for_two_mounts_and_literal_paths()
{
    let fx = base_fixture();
    let auth = fx.authorized();
    let router = fx.mount_history_router(Some(&fx.gen_a), auth.clone());
    let server = TestServer::start(router).await;
    let searcher = Searcher::open_generation(&fx.workspace, &fx.index, &fx.gen_a).unwrap();

    let before_git_one = tree_snapshot(&fx.mount_one.join(".git"));
    let before_git_two = tree_snapshot(&fx.mount_two.join(".git"));
    let before_workspace = tree_snapshot(&fx.workspace);
    let before_index = tree_snapshot(&fx.index);

    let options = FileHistoryOptions::default();
    let one = assert_success_matches_library_and_oracle(
        &server,
        &fx,
        &searcher,
        &auth,
        &fx.gen_a,
        "mount-one/src/same.c",
        "mount-one",
        "shared/project",
        &fx.commit_one,
        "src/same.c",
        &fx.mount_one,
        options,
        "",
    );
    let two = assert_success_matches_library_and_oracle(
        &server,
        &fx,
        &searcher,
        &auth,
        &fx.gen_a,
        "mount-two/src/same.c",
        "mount-two",
        "shared/project",
        &fx.commit_two,
        "src/same.c",
        &fx.mount_two,
        options,
        "",
    );
    assert_ne!(one["recorded_commit"], two["recorded_commit"]);
    assert_ne!(one["entries"], two["entries"]);
    for entry in one["entries"].as_array().unwrap() {
        assert!(!two["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|other| other["commit"] == entry["commit"]));
    }

    // Same repo-relative literal path containing Unicode, space, '+', and a
    // literal '%2B'; the URI is form/percent encoded once and never normalized.
    let literal_workspace_path = "mount-one/src/中文 空格+a+%2B.c";
    let literal_one = assert_success_matches_library_and_oracle(
        &server,
        &fx,
        &searcher,
        &auth,
        &fx.gen_a,
        literal_workspace_path,
        "mount-one",
        "shared/project",
        &fx.commit_one,
        "src/中文 空格+a+%2B.c",
        &fx.mount_one,
        options,
        "",
    );
    assert_eq!(literal_one["workspace_path"], literal_workspace_path);
    assert_eq!(literal_one["repo_relative_path"], "src/中文 空格+a+%2B.c");
    let literal_two = assert_success_matches_library_and_oracle(
        &server,
        &fx,
        &searcher,
        &auth,
        &fx.gen_a,
        "mount-two/src/中文 空格+a+%2B.c",
        "mount-two",
        "shared/project",
        &fx.commit_two,
        "src/中文 空格+a+%2B.c",
        &fx.mount_two,
        options,
        "",
    );
    assert_eq!(literal_two["repo_relative_path"], "src/中文 空格+a+%2B.c");
    assert_ne!(literal_one["entries"], literal_two["entries"]);

    // Prefix-adjacent mounts 'a'/'a2' resolve by exact segment boundary, never
    // by a loose string prefix.
    let a = assert_success_matches_library_and_oracle(
        &server,
        &fx,
        &searcher,
        &auth,
        &fx.gen_a,
        "a/src/same.c",
        "a",
        "shared/project",
        &fx.commit_a,
        "src/same.c",
        &fx.mount_a,
        options,
        "",
    );
    let a2 = assert_success_matches_library_and_oracle(
        &server,
        &fx,
        &searcher,
        &auth,
        &fx.gen_a,
        "a2/src/same.c",
        "a2",
        "shared/project",
        &fx.commit_a2,
        "src/same.c",
        &fx.mount_a2,
        options,
        "",
    );
    assert_ne!(a["recorded_commit"], a2["recorded_commit"]);
    assert_eq!(a["mount"], "a");
    assert_eq!(a2["mount"], "a2");

    // Two distinct checkout directories at the exact same commit OID keep
    // independent fixed mount identity/root authorization and identical OID
    // history; neither checkout's local path leaks.
    let same_a = assert_success_matches_library_and_oracle(
        &server,
        &fx,
        &searcher,
        &auth,
        &fx.gen_a,
        "mount-same-a/src/same.c",
        "mount-same-a",
        "same/oid",
        &fx.same_oid_commit,
        "src/same.c",
        &fx.mount_same_a,
        options,
        "",
    );
    let same_b = assert_success_matches_library_and_oracle(
        &server,
        &fx,
        &searcher,
        &auth,
        &fx.gen_a,
        "mount-same-b/src/same.c",
        "mount-same-b",
        "same/oid",
        &fx.same_oid_commit,
        "src/same.c",
        &fx.mount_same_b,
        options,
        "",
    );
    assert_eq!(same_a["recorded_commit"], same_b["recorded_commit"]);
    assert_eq!(same_a["entries"], same_b["entries"]);
    assert_ne!(same_a["mount"], same_b["mount"]);
    assert_ne!(same_a["workspace_path"], same_b["workspace_path"]);
    assert_no_path_leak(&same_a, &fx.forbidden_paths());
    assert_no_path_leak(&same_b, &fx.forbidden_paths());

    assert_eq!(tree_snapshot(&fx.mount_one.join(".git")), before_git_one);
    assert_eq!(tree_snapshot(&fx.mount_two.join(".git")), before_git_two);
    assert_eq!(tree_snapshot(&fx.workspace), before_workspace);
    assert_eq!(tree_snapshot(&fx.index), before_index);
    assert!(!fx.mount_one.join(".git").join("index.lock").exists());
    assert!(!fx.mount_two.join(".git").join("index.lock").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mount_history_http_ab_snapshots_ignore_later_c_dirty_live_head_and_current() {
    let fx = base_fixture();
    let auth = fx.authorized();
    let options = FileHistoryOptions::default();
    let commit_one_a = fx.commit_one.clone();
    let commit_two_a = fx.commit_two.clone();

    // B advances only mount-two.
    write(
        &fx.mount_two,
        "src/same.c",
        "int shared_fn(void) { return 2222; }\n",
    );
    let commit_two_b = commit_all(&fx.mount_two, "mount-two edit same to 2222 for B");
    let (gen_b, manifest_b) = build_generation(&fx.workspace, &fx.index);
    assert_ne!(fx.gen_a, gen_b);
    assert_eq!(
        manifest_b["workspace_repositories"]["repositories"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["mount"] == "mount-one")
            .unwrap()["source_revision"]["commit"],
        commit_one_a
    );
    assert_eq!(
        manifest_b["workspace_repositories"]["repositories"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["mount"] == "mount-two")
            .unwrap()["source_revision"]["commit"],
        commit_two_b
    );

    // C advances both mounts and becomes CURRENT.
    write(
        &fx.mount_one,
        "src/same.c",
        "int shared_fn(void) { return 1111; }\n",
    );
    let commit_one_c = commit_all(&fx.mount_one, "mount-one edit same to 1111 for C");
    write(
        &fx.mount_two,
        "src/same.c",
        "int shared_fn(void) { return 22222; }\n",
    );
    let commit_two_c = commit_all(&fx.mount_two, "mount-two edit same to 22222 for C");
    let (gen_c, _) = build_generation(&fx.workspace, &fx.index);
    assert_eq!(current_generation(&fx.index), gen_c);

    // Live HEAD advances beyond C, then both worktrees become dirty with
    // untracked files. None of this may leak into fixed A/B/C snapshots.
    write(
        &fx.mount_one,
        "src/same.c",
        "int shared_fn(void) { return 111111; }\n",
    );
    let live_head_one = commit_all(&fx.mount_one, "mount-one live HEAD after C");
    write(
        &fx.mount_two,
        "src/same.c",
        "int shared_fn(void) { return 222222; }\n",
    );
    let live_head_two = commit_all(&fx.mount_two, "mount-two live HEAD after C");
    assert_ne!(live_head_one, commit_one_c);
    assert_ne!(live_head_two, commit_two_c);
    write(&fx.mount_one, "src/same.c", "dirty live worktree one\n");
    write(&fx.mount_two, "src/same.c", "dirty live worktree two\n");
    write(&fx.mount_one, "untracked-live.c", "untracked\n");
    write(&fx.mount_two, "untracked-live.c", "untracked\n");

    let server_a = TestServer::start(fx.mount_history_router(Some(&fx.gen_a), auth.clone())).await;
    let server_b = TestServer::start(fx.mount_history_router(Some(&gen_b), auth.clone())).await;
    let server_c = TestServer::start(fx.mount_history_router(None, auth.clone())).await;

    let before_git_one = tree_snapshot(&fx.mount_one.join(".git"));
    let before_git_two = tree_snapshot(&fx.mount_two.join(".git"));
    let before_workspace = tree_snapshot(&fx.workspace);
    let before_index = tree_snapshot(&fx.index);

    let searcher_a = Searcher::open_generation(&fx.workspace, &fx.index, &fx.gen_a).unwrap();
    let searcher_b = Searcher::open_generation(&fx.workspace, &fx.index, &gen_b).unwrap();
    let searcher_c = Searcher::open_generation(&fx.workspace, &fx.index, &gen_c).unwrap();

    let a_one = assert_success_matches_library_and_oracle(
        &server_a,
        &fx,
        &searcher_a,
        &auth,
        &fx.gen_a,
        "mount-one/src/same.c",
        "mount-one",
        "shared/project",
        &commit_one_a,
        "src/same.c",
        &fx.mount_one,
        options,
        "",
    );
    let a_two = assert_success_matches_library_and_oracle(
        &server_a,
        &fx,
        &searcher_a,
        &auth,
        &fx.gen_a,
        "mount-two/src/same.c",
        "mount-two",
        "shared/project",
        &commit_two_a,
        "src/same.c",
        &fx.mount_two,
        options,
        "",
    );
    assert!(!a_one["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["commit"] == commit_one_c
            || entry["commit"] == live_head_one
            || entry["commit"] == commit_two_c
            || entry["commit"] == live_head_two));

    let b_one = assert_success_matches_library_and_oracle(
        &server_b,
        &fx,
        &searcher_b,
        &auth,
        &gen_b,
        "mount-one/src/same.c",
        "mount-one",
        "shared/project",
        &commit_one_a,
        "src/same.c",
        &fx.mount_one,
        options,
        "",
    );
    let b_two = assert_success_matches_library_and_oracle(
        &server_b,
        &fx,
        &searcher_b,
        &auth,
        &gen_b,
        "mount-two/src/same.c",
        "mount-two",
        "shared/project",
        &commit_two_b,
        "src/same.c",
        &fx.mount_two,
        options,
        "",
    );
    assert_ne!(b_two["recorded_commit"], a_two["recorded_commit"]);
    assert_ne!(b_one["recorded_commit"], b_two["recorded_commit"]);

    let c_one = assert_success_matches_library_and_oracle(
        &server_c,
        &fx,
        &searcher_c,
        &auth,
        &gen_c,
        "mount-one/src/same.c",
        "mount-one",
        "shared/project",
        &commit_one_c,
        "src/same.c",
        &fx.mount_one,
        options,
        "",
    );
    let c_two = assert_success_matches_library_and_oracle(
        &server_c,
        &fx,
        &searcher_c,
        &auth,
        &gen_c,
        "mount-two/src/same.c",
        "mount-two",
        "shared/project",
        &commit_two_c,
        "src/same.c",
        &fx.mount_two,
        options,
        "",
    );
    for body in [&c_one, &c_two] {
        assert!(!body["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["commit"] == live_head_one || entry["commit"] == live_head_two));
    }

    // Old/wrong/raw padded pin handling on the A snapshot.
    for (pin, expected_status, expected_code) in [
        (gen_b.clone(), 409u16, "snapshot_mismatch"),
        ("wrong-pin".to_string(), 409, "snapshot_mismatch"),
        (format!(" {}", fx.gen_a), 409, "snapshot_mismatch"),
        (format!("{} ", fx.gen_a), 409, "snapshot_mismatch"),
        (format!("\t{}\t", fx.gen_a), 409, "snapshot_mismatch"),
        (" ".to_string(), 400, "bad_request"),
        ("\t".to_string(), 400, "bad_request"),
    ] {
        let (status, _headers, error) =
            get_json(server_a.port, &fx.uri(&pin, "mount-one/src/same.c", ""));
        assert_eq!(status, expected_status, "{pin:?}: {error}");
        assert_eq!(error["code"], expected_code, "{pin:?}: {error}");
        assert_eq!(error["retryable"], false);
        assert!(error.get("entries").is_none());
        assert_no_path_leak(&error, &fx.forbidden_paths());
    }
    assert_eq!(current_generation(&fx.index), gen_c);
    assert_eq!(
        fs::read_to_string(fx.mount_one.join("src/same.c")).unwrap(),
        "dirty live worktree one\n"
    );
    assert_eq!(
        fs::read_to_string(fx.mount_two.join("src/same.c")).unwrap(),
        "dirty live worktree two\n"
    );
    assert_eq!(tree_snapshot(&fx.mount_one.join(".git")), before_git_one);
    assert_eq!(tree_snapshot(&fx.mount_two.join(".git")), before_git_two);
    assert_eq!(tree_snapshot(&fx.workspace), before_workspace);
    assert_eq!(tree_snapshot(&fx.index), before_index);
    assert!(!fx.mount_one.join(".git").join("index.lock").exists());
    assert!(!fx.mount_two.join(".git").join("index.lock").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mount_history_http_rejects_absolute_project_name_from_real_producer_and_keeps_neighbor() {
    // A normal manifest producer may accept an absolute local repository path
    // as <project name="...">; the selected mount must fail closed typed
    // without echoing that path, while a neighboring mount with an ordinary
    // relative project name in the same fixed snapshot stays queryable.
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("workspace");
    let index = tmp.path().join("index");
    fs::create_dir_all(&workspace).unwrap();
    let abs_mount = workspace.join("abs-mount");
    init_repo(&abs_mount, "Abs Mount", "abs@example.test");
    write(
        &abs_mount,
        "src/a.c",
        "int abs_project_name_fn(void) { return 1; }\n",
    );
    let abs_commit = commit_all(&abs_mount, "abs mount initial");
    let ok_mount = workspace.join("ok-mount");
    init_repo(&ok_mount, "Ok Mount", "ok@example.test");
    write(
        &ok_mount,
        "src/b.c",
        "int ordinary_project_name_fn(void) { return 2; }\n",
    );
    let ok_commit = commit_all(&ok_mount, "ok mount initial");
    let abs_project_name = abs_mount.to_string_lossy().into_owned();
    write(
        &workspace,
        ".repo/manifest.xml",
        &format!(
            r#"<manifest>
                 <project name="{}" path="abs-mount" revision="declared/abs"/>
                 <project name="ordinary/project" path="ok-mount" revision="declared/ok"/>
               </manifest>"#,
            xml_attr_escape(&abs_project_name)
        ),
    );
    let (generation, manifest) = build_generation(&workspace, &index);
    let repos = manifest["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap();
    let find_repo = |mount: &str| repos.iter().find(|entry| entry["mount"] == mount).unwrap();
    assert_eq!(find_repo("abs-mount")["name"], abs_project_name);
    assert_eq!(find_repo("ok-mount")["name"], "ordinary/project");
    assert_eq!(
        find_repo("abs-mount")["source_revision"]["commit"],
        abs_commit
    );
    assert_eq!(
        find_repo("ok-mount")["source_revision"]["commit"],
        ok_commit
    );

    let auth = vec![
        AuthorizedMountRoot {
            mount: "abs-mount".to_string(),
            repo_root: abs_mount.clone(),
        },
        AuthorizedMountRoot {
            mount: "ok-mount".to_string(),
            repo_root: ok_mount.clone(),
        },
    ];
    let searcher = Searcher::open_generation(&workspace, &index, &generation).unwrap();
    match recent_mount_file_history_for_snapshot(
        &searcher,
        &generation,
        "abs-mount/src/a.c",
        &auth,
        FileHistoryOptions::default(),
    ) {
        Err(MountFileHistoryError::MountProvenanceUnavailable { mount, reason, .. }) => {
            assert_eq!(mount, "abs-mount");
            assert!(reason.contains("absolute-path shape"), "{reason}");
            assert!(!reason.contains(&abs_project_name), "{reason}");
        }
        other => panic!("expected typed provenance rejection, got {other:?}"),
    }
    let ok_library = recent_mount_file_history_for_snapshot(
        &searcher,
        &generation,
        "ok-mount/src/b.c",
        &auth,
        FileHistoryOptions::default(),
    )
    .expect("neighbor relative project name must remain queryable");
    assert_eq!(ok_library.project_name, "ordinary/project");
    assert_eq!(ok_library.mount, "ok-mount");

    let pool = SearcherPool::open_generation(&index, &generation, 2).unwrap();
    let router = xref_server::router_with_workers_and_mount_file_history(
        pool,
        None,
        2,
        Vec::new(),
        None,
        auth,
    );
    let server = TestServer::start(router).await;
    let uri = |path: &str| {
        format!(
            "/api/v1/file/mount-history?snapshot_id={}&path={}",
            query_encode(&generation),
            query_encode(path)
        )
    };
    let forbidden = vec![
        tmp.path().to_path_buf(),
        workspace.clone(),
        index.clone(),
        abs_mount.clone(),
        ok_mount.clone(),
        PathBuf::from(&abs_project_name),
    ];
    let (status, _headers, error) = get_json(server.port, &uri("abs-mount/src/a.c"));
    assert_eq!(status, 409, "{error}");
    assert_typed_error(&error, "mount_file_provenance_unavailable", &forbidden);

    let (status, _headers, body) = get_json(server.port, &uri("ok-mount/src/b.c"));
    assert_eq!(status, 200, "{body}");
    assert_closed_mount_response(&body);
    assert_eq!(body["snapshot_id"], generation);
    assert_eq!(body["mount"], "ok-mount");
    assert_eq!(body["project_name"], "ordinary/project");
    assert_eq!(body["recorded_commit"], ok_commit);
    assert_eq!(body["workspace_path"], "ok-mount/src/b.c");
    assert_eq!(body["repo_relative_path"], "src/b.c");
    assert_eq!(body, library_response_json(&ok_library));
    assert!(!body["entries"].as_array().unwrap().is_empty());
    assert_no_path_leak(&body, &forbidden);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mount_history_default_router_static_fallback_and_plain_404_are_documented() {
    let fx = base_fixture();
    let uri = fx.uri(&fx.gen_a, "mount-one/src/same.c", "");

    // Default router without a static dir: the route is unregistered and the
    // axum default response is 404.
    let pool = SearcherPool::open_generation(&fx.index, &fx.gen_a, 2).unwrap();
    let plain =
        TestServer::start(xref_server::router_with_workers(pool, None, 2, Vec::new())).await;
    let (status, _headers, body) = raw_http(plain.port, "GET", &uri);
    assert_eq!(status, 404, "{}", String::from_utf8_lossy(&body));

    // Default router with a configured web/index.html keeps the existing SPA
    // static fallback for unregistered paths: the response is the static HTML
    // marker, not mount-history JSON and not a registered route.
    let static_dir = tempfile::tempdir().unwrap();
    fs::write(
        static_dir.path().join("index.html"),
        "<!doctype html><title>review-static-marker</title>",
    )
    .unwrap();
    let pool = SearcherPool::open_generation(&fx.index, &fx.gen_a, 2).unwrap();
    let with_static = TestServer::start(xref_server::router_with_workers(
        pool,
        Some(static_dir.path().to_path_buf()),
        2,
        Vec::new(),
    ))
    .await;
    let (status, headers, body) = raw_http(with_static.port, "GET", &uri);
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let content_type = header_value(&headers, "content-type").unwrap_or("");
    assert!(
        content_type.starts_with("text/html"),
        "unexpected content-type {content_type:?}"
    );
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains("review-static-marker"), "{text}");
    assert!(!text.contains("\"recorded_commit\""));
    assert!(!text.contains("\"workspace_path\""));
}

fn assert_typed_error(value: &Value, expected_code: &str, forbidden: &[PathBuf]) {
    let object = value.as_object().expect("error must be an object");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, vec!["code", "error", "retryable"], "{value}");
    assert_eq!(value["code"], expected_code, "{value}");
    assert_eq!(value["retryable"], false, "{value}");
    assert!(value["error"].as_str().is_some_and(|m| !m.is_empty()));
    assert!(value.get("entries").is_none());
    assert_no_path_leak(value, forbidden);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mount_history_http_authorization_provenance_strict_query_and_head_fail_closed() {
    let fx = base_fixture();
    let auth = fx.authorized();
    let forbidden = fx.forbidden_paths();

    // Prepare immutable index copies before any SQLite pool/connection is
    // opened so Windows does not refuse copying an open database file.
    let legacy_index = tempfile::tempdir().unwrap();
    let legacy_index_path = legacy_index.path().to_path_buf();
    copy_dir_all(&fx.index, &legacy_index_path);
    edit_manifest(&legacy_index_path, &fx.gen_a, |manifest| {
        manifest
            .as_object_mut()
            .unwrap()
            .remove("workspace_repositories");
    });
    let unknown_index = tempfile::tempdir().unwrap();
    let unknown_index_path = unknown_index.path().to_path_buf();
    copy_dir_all(&fx.index, &unknown_index_path);
    edit_manifest(&unknown_index_path, &fx.gen_a, |manifest| {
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
            "declared_revision": fx.commit_one,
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

    let router = fx.mount_history_router(Some(&fx.gen_a), auth.clone());
    let server = TestServer::start(router).await;

    // Authorization mapping negative controls: empty, missing, wrong root,
    // relative root, duplicate and project-name key all fail closed typed.
    let empty_server =
        TestServer::start(fx.mount_history_router(Some(&fx.gen_a), Vec::new())).await;
    let (status, _headers, error) = get_json(
        empty_server.port,
        &fx.uri(&fx.gen_a, "mount-one/src/same.c", ""),
    );
    assert_eq!(status, 409, "{error}");
    assert_typed_error(&error, "mount_file_authorization_unavailable", &forbidden);

    let missing_only_two = vec![AuthorizedMountRoot {
        mount: "mount-two".to_string(),
        repo_root: fx.mount_two.clone(),
    }];
    let missing_server =
        TestServer::start(fx.mount_history_router(Some(&fx.gen_a), missing_only_two)).await;
    let (status, _headers, error) = get_json(
        missing_server.port,
        &fx.uri(&fx.gen_a, "mount-one/src/same.c", ""),
    );
    assert_eq!(status, 409, "{error}");
    assert_typed_error(&error, "mount_file_authorization_unavailable", &forbidden);
    let (status, _headers, ok) = get_json(
        missing_server.port,
        &fx.uri(&fx.gen_a, "mount-two/src/same.c", ""),
    );
    assert_eq!(status, 200, "{ok}");
    assert_eq!(ok["mount"], "mount-two");

    let wrong_root = vec![AuthorizedMountRoot {
        mount: "mount-one".to_string(),
        repo_root: fx.mount_two.clone(),
    }];
    let wrong_root_server =
        TestServer::start(fx.mount_history_router(Some(&fx.gen_a), wrong_root)).await;
    let (status, _headers, error) = get_json(
        wrong_root_server.port,
        &fx.uri(&fx.gen_a, "mount-one/src/same.c", ""),
    );
    assert_eq!(status, 409, "{error}");
    assert_typed_error(&error, "mount_file_authorization_unavailable", &forbidden);

    let relative_root = vec![AuthorizedMountRoot {
        mount: "mount-one".to_string(),
        repo_root: PathBuf::from("mount-one"),
    }];
    let relative_root_server =
        TestServer::start(fx.mount_history_router(Some(&fx.gen_a), relative_root)).await;
    let (status, _headers, error) = get_json(
        relative_root_server.port,
        &fx.uri(&fx.gen_a, "mount-one/src/same.c", ""),
    );
    assert_eq!(status, 409, "{error}");
    assert_typed_error(&error, "mount_file_authorization_unavailable", &forbidden);

    let duplicate_mapping = vec![
        AuthorizedMountRoot {
            mount: "mount-one".to_string(),
            repo_root: fx.mount_one.clone(),
        },
        AuthorizedMountRoot {
            mount: "mount-one".to_string(),
            repo_root: fx.mount_one.clone(),
        },
    ];
    let duplicate_server =
        TestServer::start(fx.mount_history_router(Some(&fx.gen_a), duplicate_mapping)).await;
    let (status, _headers, error) = get_json(
        duplicate_server.port,
        &fx.uri(&fx.gen_a, "mount-one/src/same.c", ""),
    );
    assert_eq!(status, 409, "{error}");
    assert_typed_error(&error, "mount_file_authorization_unavailable", &forbidden);

    let project_key = vec![AuthorizedMountRoot {
        mount: "shared/project".to_string(),
        repo_root: fx.mount_one.clone(),
    }];
    let project_key_server =
        TestServer::start(fx.mount_history_router(Some(&fx.gen_a), project_key)).await;
    let (status, _headers, error) = get_json(
        project_key_server.port,
        &fx.uri(&fx.gen_a, "mount-one/src/same.c", ""),
    );
    assert_eq!(status, 409, "{error}");
    assert_typed_error(&error, "mount_file_authorization_unavailable", &forbidden);

    // Path ownership and capture negative controls: neighbor/prefix mount,
    // uncaptured/skipped file, escaped traversal, literal double-decode miss
    // and non-Git unknown provenance.
    for (path, expected_status, expected_code) in [
        ("mount-one2/src/same.c", 404u16, "not_found"),
        ("loose.c", 404, "not_found"),
        ("mount-one/src/same.c/extra", 404, "mount_file_uncaptured"),
        ("mount-one/src/missing.c", 404, "mount_file_uncaptured"),
        ("mount-one/src/bin.dat", 404, "mount_file_uncaptured"),
        (
            "mount-one/src/中文 空格+a++.c",
            404,
            "mount_file_uncaptured",
        ),
        (
            "vendor/non-git/src/vendor.c",
            409,
            "mount_file_provenance_unavailable",
        ),
        ("mount-one/../mount-two/src/same.c", 400, "bad_request"),
        ("/abs/mount-one/src/same.c", 400, "bad_request"),
        ("mount-one//src/same.c", 400, "bad_request"),
        ("mount-one/src/same.c/", 400, "bad_request"),
        ("mount-one\\src\\same.c", 400, "bad_request"),
        ("mount-one/src/same.c\0", 400, "bad_request"),
        ("mount-one/src/same.c\n", 400, "bad_request"),
        (" mount-one/src/same.c", 404, "not_found"),
        ("mount-one/src/same.c ", 404, "mount_file_uncaptured"),
    ] {
        let (status, _headers, error) = get_json(server.port, &fx.uri(&fx.gen_a, path, ""));
        assert_eq!(status, expected_status, "path {path:?}: {error}");
        assert_typed_error(&error, expected_code, &forbidden);
    }

    // Strict query validation: missing required fields, unknown selectors,
    // duplicate keys, malformed percent/UTF-8 and strict budget bounds are
    // typed 400; only #70 defaults/limits are accepted and never clamped.
    let base = fx.uri(&fx.gen_a, "mount-one/src/same.c", "");
    for uri in [
        "/api/v1/file/mount-history".to_string(),
        "/api/v1/file/mount-history?path=mount-one/src/same.c".to_string(),
        format!("/api/v1/file/mount-history?snapshot_id={}", fx.gen_a),
        format!("/api/v1/file/mount-history?snapshot_id={}&path=", fx.gen_a),
        "/api/v1/file/mount-history?snapshot_id=%20%20%09&path=mount-one/src/same.c".to_string(),
        format!("{base}&limit=0"),
        format!("{base}&limit=101"),
        format!("{base}&limit=-1"),
        format!("{base}&limit=+1"),
        format!("{base}&limit=1.0"),
        format!("{base}&limit=abc"),
        format!("{base}&limit="),
        format!("{base}&limit=999999999999999999999999999999999999"),
        format!("{base}&max_commits_scanned=0"),
        format!("{base}&max_commits_scanned=4097"),
        format!("{base}&max_commits_scanned=abc"),
        format!("{base}&max_output_bytes=0"),
        format!("{base}&max_output_bytes=1048577"),
        format!("{base}&max_output_bytes=abc"),
        format!("{base}&repo=other"),
        format!("{base}&root=other"),
        format!("{base}&project=other"),
        format!("{base}&mount=other"),
        format!("{base}&commit=other"),
        format!("{base}&revision=HEAD"),
        format!("{base}&future=1"),
        format!("{base}&limit=1&limit=2"),
        format!("{base}&path=mount-two/src/same.c"),
        format!(
            "/api/v1/file/mount-history?snapshot_id={}&snapshot_id={}&path=mount-one/src/same.c",
            fx.gen_a, fx.gen_a
        ),
        format!("{base}&limit=%ZZ"),
        format!("{base}&limit=%2"),
        format!("{base}&limit=%FF"),
        format!("{base}&path=%FF"),
        format!("/api/v1/file/mount-history?%ZZ={}", fx.gen_a),
    ] {
        let (status, _headers, error) = get_json(server.port, &uri);
        assert_eq!(status, 400, "{uri}: {error}");
        assert_typed_error(&error, "bad_request", &forbidden);
    }

    // Exact pin errors precede path checks even for absent/uncaptured paths.
    for path in ["mount-one/src/same.c", "mount-one/src/missing.c"] {
        let (status, _headers, error) = get_json(server.port, &fx.uri("wrong-pin", path, ""));
        assert_eq!(status, 409, "{error}");
        assert_typed_error(&error, "snapshot_mismatch", &forbidden);
        let padded = format!(" {} ", fx.gen_a);
        let (status, _headers, error) = get_json(server.port, &fx.uri(&padded, path, ""));
        assert_eq!(status, 409, "{error}");
        assert_typed_error(&error, "snapshot_mismatch", &forbidden);
    }

    // Strict maximum boundaries are accepted, and the response echoes them.
    let (status, _headers, max_body) = get_json(
        server.port,
        &fx.uri(
            &fx.gen_a,
            "mount-one/src/same.c",
            "&limit=100&max_commits_scanned=4096&max_output_bytes=1048576",
        ),
    );
    assert_eq!(status, 200, "{max_body}");
    assert_eq!(max_body["limit"], 100);
    assert_eq!(max_body["max_commits_scanned"], 4096);
    assert_eq!(max_body["max_output_bytes"], 1048576);

    // Explicit HEAD 405 + Allow: GET and no session/token side effects.
    let (status, headers, body) = raw_http(
        server.port,
        "HEAD",
        &fx.uri(&fx.gen_a, "mount-one/src/same.c", ""),
    );
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, _headers, body) = raw_http(
        server.port,
        "POST",
        &fx.uri(&fx.gen_a, "mount-one/src/same.c", ""),
    );
    assert_eq!(status, 405);
    assert!(body.is_empty());

    // Actual dirty, legacy and declared-only unknown provenance fail closed
    // typed, never as empty complete history and never leaking local roots.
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
        "int dirty_fn(void) { return 1; }\n",
    );
    let _dirty_head = commit_all(&dirty_mount, "dirty base");
    write(
        &dirty_mount,
        "src/same.c",
        "int dirty_fn(void) { return 2; }\n",
    );
    let (dirty_gen, dirty_manifest) = build_generation(&dirty_workspace, &dirty_index);
    assert_eq!(
        dirty_manifest["workspace_repositories"]["repositories"][0]["source_revision"]["status"],
        "dirty"
    );
    let dirty_pool = SearcherPool::open_generation(&dirty_index, &dirty_gen, 2).unwrap();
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
    let dirty_uri = format!(
        "/api/v1/file/mount-history?snapshot_id={}&path={}",
        query_encode(&dirty_gen),
        query_encode("mount-dirty/src/same.c")
    );
    let (status, _headers, error) = get_json(dirty_server.port, &dirty_uri);
    assert_eq!(status, 409, "{error}");
    assert_typed_error(
        &error,
        "mount_file_provenance_unavailable",
        std::slice::from_ref(&dirty_mount),
    );
    assert!(error["error"].as_str().unwrap().contains("dirty"));

    let legacy_gen = fx.gen_a.clone();
    let legacy_pool = SearcherPool::open_generation(&legacy_index_path, &legacy_gen, 2).unwrap();
    let legacy_server = TestServer::start(xref_server::router_with_workers_and_mount_file_history(
        legacy_pool,
        None,
        2,
        Vec::new(),
        None,
        auth.clone(),
    ))
    .await;
    let (status, _headers, error) = get_json(
        legacy_server.port,
        &format!(
            "/api/v1/file/mount-history?snapshot_id={}&path={}",
            query_encode(&legacy_gen),
            query_encode("mount-one/src/same.c")
        ),
    );
    assert_eq!(status, 409, "{error}");
    assert_typed_error(
        &error,
        "mount_file_provenance_unavailable",
        std::slice::from_ref(&legacy_index_path),
    );

    let unknown_gen = fx.gen_a.clone();
    let unknown_pool = SearcherPool::open_generation(&unknown_index_path, &unknown_gen, 2).unwrap();
    let unknown_server =
        TestServer::start(xref_server::router_with_workers_and_mount_file_history(
            unknown_pool,
            None,
            2,
            Vec::new(),
            None,
            auth.clone(),
        ))
        .await;
    let (status, _headers, error) = get_json(
        unknown_server.port,
        &format!(
            "/api/v1/file/mount-history?snapshot_id={}&path={}",
            query_encode(&unknown_gen),
            query_encode("mount-one/src/same.c")
        ),
    );
    assert_eq!(status, 409, "{error}");
    assert_typed_error(
        &error,
        "mount_file_provenance_unavailable",
        std::slice::from_ref(&unknown_index_path),
    );
    assert!(error["error"].as_str().unwrap().contains("unknown"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mount_history_shallow_caps_and_git_errors_match_70_core_and_http_route() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("workspace");
    let workspace_index = tmp.path().join("workspace-index");
    let single_index = tmp.path().join("single-index");
    fs::create_dir_all(&workspace).unwrap();
    write(
        &workspace,
        ".repo/manifest.xml",
        r#"<manifest><project name="history/project" path="mount-one"/></manifest>"#,
    );
    let mount = workspace.join("mount-one");
    init_repo(&mount, "History Project", "history@example.test");
    write(&mount, "src/p.c", "int p(void) { return 1; }\n");
    let commit_a = commit_all(&mount, "A add p");
    write(&mount, "src/p.c", "int p(void) { return 2; }\n");
    let commit_b = commit_all(&mount, "B edit p to 2");
    write(&mount, "src/p.c", "int p(void) { return 3; }\n");
    let commit_c = commit_all(&mount, "C edit p to 3");
    write(&mount, "src/p.c", "int p(void) { return 4; }\n");
    let commit_d = commit_all(&mount, "D edit p to 4");
    assert_ne!(commit_a, commit_b);
    assert_ne!(commit_b, commit_c);
    assert_ne!(commit_c, commit_d);

    let (mount_gen, _) = build_generation(&workspace, &workspace_index);
    let (single_gen, single_manifest) = build_generation(&mount, &single_index);
    assert_eq!(
        single_manifest["source_revision"]["commit"],
        commit_d.as_str()
    );
    assert_eq!(single_manifest["source_revision"]["status"], "clean");

    let mount_pool = SearcherPool::open_generation(&workspace_index, &mount_gen, 2).unwrap();
    let mount_server = TestServer::start(xref_server::router_with_workers_and_mount_file_history(
        mount_pool,
        None,
        2,
        Vec::new(),
        None,
        vec![AuthorizedMountRoot {
            mount: "mount-one".to_string(),
            repo_root: mount.clone(),
        }],
    ))
    .await;
    let single_pool = SearcherPool::open(&single_index, 2).unwrap();
    let single_server = TestServer::start(xref_server::router_with_workers_and_history_root(
        single_pool,
        None,
        2,
        Vec::new(),
        Some(mount.clone()),
    ))
    .await;

    let query_pair = |extra: &str| {
        let mount_uri = format!(
            "/api/v1/file/mount-history?snapshot_id={}&path={}{extra}",
            query_encode(&mount_gen),
            query_encode("mount-one/src/p.c")
        );
        let single_uri = format!(
            "/api/v1/file/history?snapshot_id={}&path={}{extra}",
            query_encode(&single_gen),
            query_encode("src/p.c")
        );
        let (mount_status, _headers, mount_body) = get_json(mount_server.port, &mount_uri);
        let (single_status, _headers, single_body) = get_json(single_server.port, &single_uri);
        (mount_status, mount_body, single_status, single_body)
    };

    // Default complete history matches #70 HTTP field-for-field on shared fields.
    let (ms, mount_body, ss, single_body) = query_pair("");
    assert_eq!(ms, 200, "{mount_body}");
    assert_eq!(ss, 200, "{single_body}");
    assert_eq!(single_body.as_object().unwrap().len(), 15);
    assert_eq!(mount_body["recorded_commit"], commit_d.as_str());
    assert_eq!(single_body["recorded_commit"], commit_d.as_str());
    assert_eq!(mount_body["entries"], single_body["entries"]);
    let oracle = oracle_entries(&mount, &commit_d, "src/p.c");
    assert_eq!(
        mount_body["entries"],
        serde_json::to_value(&oracle).unwrap()
    );
    for field in [
        "recorded_commit",
        "limit",
        "max_commits_scanned",
        "max_output_bytes",
        "entries",
        "commits_scanned",
        "output_bytes",
        "complete",
        "truncated",
        "shallow",
        "renames_followed",
        "rename_boundary_note",
        "incomplete_reasons",
    ] {
        assert_eq!(mount_body[field], single_body[field], "field {field}");
    }
    assert_eq!(mount_body["limit"], 20);
    assert_eq!(mount_body["max_commits_scanned"], 256);
    assert_eq!(mount_body["max_output_bytes"], 262144);

    // Limit/scan/output cap partials match #70 exactly.
    for extra in [
        "&limit=1",
        "&max_commits_scanned=1",
        "&max_commits_scanned=2&limit=10",
        "&max_output_bytes=1",
        "&limit=2&max_commits_scanned=2",
    ] {
        let (ms, mount_body, ss, single_body) = query_pair(extra);
        assert_eq!(ms, 200, "{extra}: {mount_body}");
        assert_eq!(ss, 200, "{extra}: {single_body}");
        for field in [
            "recorded_commit",
            "limit",
            "max_commits_scanned",
            "max_output_bytes",
            "entries",
            "commits_scanned",
            "output_bytes",
            "complete",
            "truncated",
            "shallow",
            "renames_followed",
            "rename_boundary_note",
            "incomplete_reasons",
        ] {
            assert_eq!(mount_body[field], single_body[field], "{extra} {field}");
        }
    }
    // Spot-check the real output cap is an explicit 200 partial, never empty complete.
    let (ms, mount_body, ss, single_body) = query_pair("&max_output_bytes=1");
    assert_eq!(ms, 200, "{mount_body}");
    assert_eq!(ss, 200, "{single_body}");
    assert_eq!(mount_body["entries"], json!([]));
    assert_eq!(mount_body["output_bytes"], 0);
    assert_eq!(mount_body["truncated"], true);
    assert_eq!(mount_body["complete"], false);
    assert_eq!(
        mount_body["incomplete_reasons"],
        json!(["output_byte_limit_reached"])
    );

    // Invalid budgets are the same typed 400 on both routes.
    for extra in [
        "&limit=0",
        "&limit=101",
        "&max_output_bytes=0",
        "&max_commits_scanned=0",
    ] {
        let (ms, mount_body, ss, single_body) = query_pair(extra);
        assert_eq!(ms, 400, "{extra}: {mount_body}");
        assert_eq!(ss, 400, "{extra}: {single_body}");
        assert_eq!(mount_body["code"], "bad_request");
        assert_eq!(single_body["code"], "bad_request");
    }

    // Real shallow repository: both routes report the same explicit partial.
    fs::write(mount.join(".git").join("shallow"), format!("{commit_d}\n")).unwrap();
    assert_eq!(
        git(&mount, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );
    let (ms, mount_body, ss, single_body) = query_pair("");
    assert_eq!(ms, 200, "{mount_body}");
    assert_eq!(ss, 200, "{single_body}");
    assert_eq!(mount_body["shallow"], true);
    assert_eq!(single_body["shallow"], true);
    assert_eq!(mount_body["complete"], false);
    assert_eq!(single_body["complete"], false);
    assert_eq!(mount_body["truncated"], false);
    assert_eq!(single_body["truncated"], false);
    assert_eq!(
        mount_body["incomplete_reasons"],
        json!(["shallow_repository"])
    );
    assert_eq!(
        mount_body["incomplete_reasons"],
        single_body["incomplete_reasons"]
    );
    assert_eq!(mount_body["entries"], single_body["entries"]);
    fs::remove_file(mount.join(".git").join("shallow")).unwrap();

    // Partial/promisor clone marker: both routes return typed unsupported.
    git(&mount, &["config", "extensions.partialClone", "origin"]);
    let (ms, mount_body, ss, single_body) = query_pair("");
    assert_eq!(ms, 409, "{mount_body}");
    assert_eq!(ss, 409, "{single_body}");
    assert_eq!(mount_body["code"], "history_repository_unsupported");
    assert_eq!(single_body["code"], "history_repository_unsupported");
    assert_no_path_leak(&mount_body, &[tmp.path().to_path_buf(), mount.clone()]);
    git(&mount, &["config", "--unset", "extensions.partialClone"]);

    // Missing ancestor commit object: both routes map typed object-missing with
    // no local path leakage and never an empty complete success.
    let parent = git(&mount, &["rev-list", &commit_d])
        .lines()
        .nth(1)
        .unwrap()
        .trim()
        .to_string();
    let object_path = mount
        .join(".git")
        .join("objects")
        .join(&parent[..2])
        .join(&parent[2..]);
    assert!(object_path.is_file(), "expected loose parent object");
    fs::remove_file(&object_path).unwrap();
    let (ms, mount_body, ss, single_body) = query_pair("");
    assert_eq!(ms, 409, "{mount_body}");
    assert_eq!(ss, 409, "{single_body}");
    assert_eq!(mount_body["code"], "history_object_missing");
    assert_eq!(single_body["code"], "history_object_missing");
    assert!(mount_body.get("entries").is_none());
    assert!(single_body.get("entries").is_none());
    assert_no_path_leak(&mount_body, &[tmp.path().to_path_buf(), mount.clone()]);
    assert_no_path_leak(&single_body, &[tmp.path().to_path_buf(), mount.clone()]);

    // Explicit opt-in route registration advertises mount_file_history=true
    // plus its endpoint only when registered, while limits/other features and
    // local roots/authorization mappings stay private.
    let (status, _headers, mount_caps) = get_json(mount_server.port, "/api/v1/capabilities");
    assert_eq!(status, 200, "{mount_caps}");
    assert_eq!(mount_caps["features"]["mount_file_history"], true);
    assert_eq!(mount_caps["features"].as_object().unwrap().len(), 35);
    assert_eq!(mount_caps["endpoints"].as_array().unwrap().len(), 37);
    assert!(mount_caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value == "/api/v1/file/mount-history"));
    assert_eq!(mount_caps["limits"].as_object().unwrap().len(), 76);
    assert_no_path_leak(&mount_caps, &[tmp.path().to_path_buf(), mount.clone()]);
    for forbidden_key in [
        "authorization",
        "authorized_mount_roots",
        "mount_history_roots",
        "repositories",
        "workspace_repositories",
    ] {
        assert!(mount_caps.get(forbidden_key).is_none(), "{forbidden_key}");
    }

    // Existing default single-root route and capabilities remain unchanged;
    // opt-in mount history does not replace or alter #70.
    let (status, _headers, caps) = get_json(single_server.port, "/api/v1/capabilities");
    assert_eq!(status, 200, "{caps}");
    let endpoints = caps["endpoints"].as_array().unwrap();
    assert_eq!(endpoints.len(), 36);
    assert!(endpoints
        .iter()
        .any(|value| value == "/api/v1/file/history"));
    assert!(!endpoints
        .iter()
        .any(|value| value == "/api/v1/file/mount-history"));
    assert_eq!(caps["features"]["file_history"], true);
    assert_eq!(caps["features"].as_object().unwrap().len(), 34);
    assert!(caps["features"].get("mount_file_history").is_none());
    assert!(caps.get("mount_file_history").is_none());
    assert_eq!(mount_caps["limits"], caps["limits"]);
    let (status, _headers, history) = get_json(
        single_server.port,
        &format!(
            "/api/v1/file/mount-history?snapshot_id={}&path={}",
            query_encode(&single_gen),
            query_encode("src/p.c")
        ),
    );
    assert_eq!(status, 404, "{history}");
}
