//! Real CLI/HTTP/library tests for controlled retained-generation activation
//! and manual rollback (#34 / #184).

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::Searcher;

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

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "activate-cli@example.test"]);
    git(root, &["config", "user.name", "Activate CLI Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn checkout(root: &Path, revision: &str) {
    git(root, &["checkout", "-q", "--detach", revision]);
}

fn build_generation(root: &Path, index: &Path) -> String {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn read_manifest(index: &Path, generation: &str) -> Value {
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

fn write_manifest(index: &Path, generation: &str, manifest: &Value) {
    fs::write(
        index
            .join("generations")
            .join(generation)
            .join("manifest.json"),
        serde_json::to_vec_pretty(manifest).unwrap(),
    )
    .unwrap();
}

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &dst.join(entry.file_name()));
        } else {
            fs::copy(entry.path(), dst.join(entry.file_name())).unwrap();
        }
    }
}

fn copy_generation(index: &Path, src: &str, dst: &str, update_manifest: bool) -> Value {
    let src_dir = index.join("generations").join(src);
    let dst_dir = index.join("generations").join(dst);
    copy_dir(&src_dir, &dst_dir);
    let mut manifest = read_manifest(index, dst);
    if update_manifest {
        manifest["generation"] = Value::String(dst.to_string());
        write_manifest(index, dst, &manifest);
    }
    manifest
}

fn tree_snapshot_excluding(root: &Path, exclude: &[&str]) -> BTreeMap<String, Vec<u8>> {
    fn excluded(rel: &str, exclude: &[&str]) -> bool {
        exclude
            .iter()
            .any(|entry| rel == *entry || rel.starts_with(&format!("{entry}/")))
    }
    fn walk(root: &Path, rel: &Path, exclude: &[&str], out: &mut BTreeMap<String, Vec<u8>>) {
        let mut entries: Vec<_> = fs::read_dir(root.join(rel))
            .unwrap()
            .map(|entry| entry.unwrap())
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let rel_path = rel.join(entry.file_name());
            let normalized = rel_path.to_string_lossy().replace('\\', "/");
            if excluded(&normalized, exclude) {
                continue;
            }
            let file_type = entry.file_type().unwrap();
            if file_type.is_symlink() {
                let target = fs::read_link(entry.path())
                    .unwrap()
                    .to_string_lossy()
                    .to_string();
                out.insert(normalized, format!("symlink:{target}").into_bytes());
            } else if file_type.is_dir() {
                walk(root, &rel_path, exclude, out);
            } else {
                match fs::read(entry.path()) {
                    Ok(bytes) => {
                        out.insert(normalized, bytes);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                        // Permission-negative fixtures deliberately make an
                        // existing sidecar unreadable; record its metadata
                        // without hiding any readable bytes or file length.
                        let meta = entry.metadata().unwrap();
                        out.insert(
                            normalized,
                            format!("unreadable:len={}", meta.len()).into_bytes(),
                        );
                    }
                    Err(error) => panic!("read {}: {error}", entry.path().display()),
                }
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, Path::new(""), exclude, &mut out);
    out
}

fn run_cli(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_xref"))
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("xref {args:?} failed to start: {error}"))
}

fn temp_staging_files(index: &Path) -> Vec<String> {
    fs::read_dir(index)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with(".CURRENT.activate-"))
        .collect()
}

fn wal_len(index: &Path, generation: &str) -> Option<u64> {
    fs::metadata(
        index
            .join("generations")
            .join(generation)
            .join("index.sqlite-wal"),
    )
    .ok()
    .map(|meta| meta.len())
}

fn assert_wal_absent_or_zero(index: &Path, generation: &str) {
    assert!(
        matches!(wal_len(index, generation), None | Some(0)),
        "generation {generation} WAL must be absent or zero-length, got {:?}",
        wal_len(index, generation)
    );
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn decode_chunked(mut data: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = find_subsequence(data, b"\r\n")
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing chunk line"))?;
        let line = std::str::from_utf8(&data[..line_end])
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad chunk line"))?;
        let size = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad chunk size"))?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        let total = size
            .checked_add(2)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "chunk overflow"))?;
        if data.len() < total || &data[size..total] != b"\r\n" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated chunk body",
            ));
        }
        out.extend_from_slice(&data[..size]);
        data = &data[total..];
    }
}

fn http_get(port: u16, path: &str) -> io::Result<(u16, Value)> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes())?;
    stream.flush()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let header_end = find_subsequence(&raw, b"\r\n\r\n").ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "missing HTTP response headers")
    })?;
    let headers = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid headers"))?;
    let status = headers
        .split("\r\n")
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid status line"))?;
    let mut chunked = false;
    let mut content_length = None;
    for line in headers.split("\r\n").skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            } else if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse::<usize>().ok();
            }
        }
    }
    let mut body = raw[header_end + 4..].to_vec();
    if chunked {
        body = decode_chunked(&body)?;
    } else if let Some(length) = content_length {
        if body.len() < length {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated HTTP body",
            ));
        }
        body.truncate(length);
    }
    let value: Value = serde_json::from_slice(&body)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    Ok((status, value))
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

struct Server(Option<Child>);
impl Drop for Server {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn start_server(index: &Path, repo: &Path, port: u16, extra: &[&str]) -> Server {
    let mut command = Command::new(env!("CARGO_BIN_EXE_xref"));
    command
        .args(["serve", "-i"])
        .arg(index)
        .arg("-r")
        .arg(repo)
        .args(extra)
        .args(["-p", &port.to_string(), "--bind", "127.0.0.1"]);
    let child = command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn xref serve");
    let mut server = Server(Some(child));
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(Some(status)) = server.0.as_mut().unwrap().try_wait() {
            panic!("xref serve exited early: {status}");
        }
        if let Ok((200, body)) = http_get(port, "/api/v1/health") {
            if body["ready"] == true {
                return server;
            }
        }
        assert!(
            Instant::now() < deadline,
            "xref serve did not become healthy"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn raw_blob_lines(repo: &Path, revision: &str, path: &str) -> Vec<Value> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(["show", &format!("{revision}:{path}")])
        .output()
        .expect("git show failed to start");
    assert!(
        output.status.success(),
        "git show failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let blob = String::from_utf8_lossy(&output.stdout);
    blob.split('\n').map(|line| json!(line)).collect()
}

fn file_lines(port: u16, snapshot: &str, path: &str) -> Value {
    let encoded_path = query_encode(path);
    let (status, file) = http_get(
        port,
        &format!("/api/v1/file?path={encoded_path}&snapshot_id={snapshot}"),
    )
    .unwrap();
    assert_eq!(status, 200, "file {path}: {file}");
    assert_eq!(file["snapshot_id"], snapshot);
    file["lines"].clone()
}

fn search_hits(port: u16, snapshot: &str, query: &str) -> Vec<Value> {
    let (status, body) = http_get(
        port,
        &format!("/api/v1/search?q={query}&snapshot_id={snapshot}"),
    )
    .unwrap();
    assert_eq!(status, 200, "search {query}: {body}");
    body["hits"].as_array().cloned().unwrap_or_default()
}

fn initial_history_page(port: u16, snapshot: &str, path: &str) -> String {
    let encoded_path = query_encode(path);
    let (status, page) = http_get(
        port,
        &format!(
            "/api/v1/file/history/pages?snapshot_id={snapshot}&path={encoded_path}&page_size=1"
        ),
    )
    .unwrap();
    assert_eq!(status, 200, "initial history page: {page}");
    assert_eq!(page["snapshot_id"], snapshot);
    assert_eq!(page["path"], path);
    assert_eq!(page["has_next"], true, "fixture must have a continuation");
    page["next_page_token"].as_str().unwrap().to_string()
}

fn continuation_history_page(port: u16, token: &str, snapshot: &str, path: &str) -> Value {
    let (status, page) = http_get(
        port,
        &format!(
            "/api/v1/file/history/pages?page_token={}",
            query_encode(token)
        ),
    )
    .unwrap();
    assert_eq!(status, 200, "continuation history page: {page}");
    assert_eq!(page["snapshot_id"], snapshot);
    assert_eq!(page["path"], path);
    page
}

#[test]
fn activate_cli_validation_preflight_negatives_and_recovery() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "src/a.c", "int alpha(void) { return 1; }\n");
    let gen_a = build_generation(root.path(), idx.path());
    write(root.path(), "src/a.c", "int alpha(void) { return 2; }\n");
    let gen_b = build_generation(root.path(), idx.path());
    let idx_s = idx.path().to_str().unwrap();
    let current_b = fs::read(idx.path().join("CURRENT")).unwrap();

    let help = run_cli(&["activate", "--help"]);
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    for needle in [
        "--expected-current",
        "--generation",
        "--apply",
        "--json",
        "compare-and-swap",
        "hot-reload",
    ] {
        assert!(
            help_text.contains(needle),
            "missing {needle:?} in: {help_text}"
        );
    }

    // Missing apply gate: rejects before touching CURRENT or the lock.
    let snapshot_before = tree_snapshot_excluding(idx.path(), &[".lock.sqlite"]);
    let out = run_cli(&[
        "activate",
        "-i",
        idx_s,
        "--expected-current",
        &gen_b,
        "--generation",
        &gen_a,
    ]);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--apply is required"));
    assert_eq!(fs::read(idx.path().join("CURRENT")).unwrap(), current_b);
    assert_eq!(
        tree_snapshot_excluding(idx.path(), &[".lock.sqlite"]),
        snapshot_before
    );

    // Invalid target / expected components and unknown index path: no
    // directory creation, no pointer change, no staging files.
    let missing_index = root.path().join("unknown-index");
    let root_before = tree_snapshot_excluding(root.path(), &[]);
    let out = run_cli(&[
        "activate",
        "-i",
        missing_index.to_str().unwrap(),
        "--expected-current",
        &gen_b,
        "--generation",
        &gen_a,
        "--apply",
    ]);
    assert!(!out.status.success());
    assert!(!missing_index.exists());
    assert!(String::from_utf8_lossy(&out.stderr).contains("index directory is missing"));
    assert_eq!(tree_snapshot_excluding(root.path(), &[]), root_before);

    for bad_generation in [
        "../escape",
        "..\\escape",
        "/abs",
        "C:drive",
        "a/b",
        "CURRENT",
        " gen",
        "gen ",
        "",
    ] {
        let out = run_cli(&[
            "activate",
            "-i",
            idx_s,
            "--expected-current",
            &gen_b,
            "--generation",
            bad_generation,
            "--apply",
        ]);
        assert!(!out.status.success(), "bad generation {bad_generation:?}");
        assert!(out.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("invalid target generation")
                || String::from_utf8_lossy(&out.stderr).contains("non-empty")
                || String::from_utf8_lossy(&out.stderr).contains("reserved name CURRENT")
                || String::from_utf8_lossy(&out.stderr).contains("whitespace"),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    for bad_expected in [
        "../escape",
        "..\\escape",
        "/abs",
        "C:drive",
        "a/b",
        "CURRENT",
        "gen ",
        "",
    ] {
        let out = run_cli(&[
            "activate",
            "-i",
            idx_s,
            "--expected-current",
            bad_expected,
            "--generation",
            &gen_a,
            "--apply",
        ]);
        assert!(!out.status.success(), "bad expected {bad_expected:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("invalid expected-current")
                || String::from_utf8_lossy(&out.stderr).contains("non-empty")
                || String::from_utf8_lossy(&out.stderr).contains("reserved name CURRENT")
                || String::from_utf8_lossy(&out.stderr).contains("whitespace"),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert_eq!(fs::read(idx.path().join("CURRENT")).unwrap(), current_b);
    assert_eq!(
        tree_snapshot_excluding(idx.path(), &[".lock.sqlite"]),
        snapshot_before
    );

    // Stale expected current (real B exists, caller expects A).
    let before_call = tree_snapshot_excluding(idx.path(), &[".lock.sqlite"]);
    let out = run_cli(&[
        "activate",
        "-i",
        idx_s,
        "--expected-current",
        &gen_a,
        "--generation",
        &gen_a,
        "--apply",
    ]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("expected-current mismatch"));
    assert_eq!(fs::read(idx.path().join("CURRENT")).unwrap(), current_b);
    assert_eq!(
        tree_snapshot_excluding(idx.path(), &[".lock.sqlite"]),
        before_call
    );
    assert!(temp_staging_files(idx.path()).is_empty());

    // Preflight negatives: each target copy is a distinct real index tree.
    let run_failing_activation = |generation: &str| -> String {
        let before = tree_snapshot_excluding(idx.path(), &[".lock.sqlite"]);
        let out = run_cli(&[
            "activate",
            "-i",
            idx_s,
            "--expected-current",
            &gen_b,
            "--generation",
            generation,
            "--apply",
        ]);
        assert!(!out.status.success(), "target {generation} must fail");
        assert!(out.stdout.is_empty());
        assert_eq!(fs::read(idx.path().join("CURRENT")).unwrap(), current_b);
        assert_eq!(
            tree_snapshot_excluding(idx.path(), &[".lock.sqlite"]),
            before,
            "failed activation for {generation} modified tree"
        );
        assert!(temp_staging_files(idx.path()).is_empty());
        String::from_utf8_lossy(&out.stderr).to_string()
    };

    // Missing target generation.
    let stderr = run_failing_activation("gen-missing");
    assert!(
        stderr.contains("gen-missing") && stderr.contains("missing"),
        "{stderr}"
    );

    // Corrupt manifest JSON.
    copy_generation(idx.path(), &gen_a, "gen-corrupt-manifest", true);
    fs::write(
        idx.path()
            .join("generations")
            .join("gen-corrupt-manifest")
            .join("manifest.json"),
        b"{ not json",
    )
    .unwrap();
    let stderr = run_failing_activation("gen-corrupt-manifest");
    assert!(
        stderr.contains("manifest") || stderr.contains("preflight"),
        "{stderr}"
    );

    // Manifest generation mismatch.
    copy_generation(idx.path(), &gen_a, "gen-manifest-mismatch", false);
    let stderr = run_failing_activation("gen-manifest-mismatch");
    assert!(stderr.contains("manifest mismatch"), "{stderr}");

    // Unsupported index format.
    copy_generation(idx.path(), &gen_a, "gen-bad-format", true);
    let mut manifest = read_manifest(idx.path(), "gen-bad-format");
    manifest["format"] = json!(21);
    write_manifest(idx.path(), "gen-bad-format", &manifest);
    let stderr = run_failing_activation("gen-bad-format");
    assert!(
        stderr.contains("unsupported index format") || stderr.contains("preflight"),
        "{stderr}"
    );

    // Wrong SQLite binding (manifest generation changed; SQLite meta still A).
    copy_generation(idx.path(), &gen_a, "gen-wrong-binding", true);
    let stderr = run_failing_activation("gen-wrong-binding");
    assert!(
        stderr.contains("preflight") || stderr.contains("store generation"),
        "{stderr}"
    );

    // Missing referenced content pack.
    let manifest_a = copy_generation(idx.path(), &gen_a, "gen-missing-pack", true);
    let pack_file = manifest_a["content"]["packs"][0]["file"]
        .as_str()
        .unwrap()
        .to_string();
    fs::remove_file(
        idx.path()
            .join("generations")
            .join("gen-missing-pack")
            .join(&pack_file),
    )
    .unwrap();
    let stderr = run_failing_activation("gen-missing-pack");
    assert!(
        stderr.contains("content pack")
            || stderr.contains("missing")
            || stderr.contains("preflight"),
        "{stderr}"
    );

    // Target generation symlink pointing outside the index tree (Unix real symlink).
    #[cfg(unix)]
    {
        let external = root.path().join("external-generation");
        copy_dir(&idx.path().join("generations").join(&gen_a), &external);
        std::os::unix::fs::symlink(
            &external,
            idx.path().join("generations").join("gen-symlink-external"),
        )
        .unwrap();
        let stderr = run_failing_activation("gen-symlink-external");
        assert!(stderr.contains("symlink"), "{stderr}");
        assert!(external.is_dir(), "external target must not be modified");

        // Dangling target symlink and a symlinked manifest inside a copied
        // generation are also rejected as symlinks.
        std::os::unix::fs::symlink(
            root.path().join("missing-external-generation"),
            idx.path().join("generations").join("gen-symlink-dangling"),
        )
        .unwrap();
        let stderr = run_failing_activation("gen-symlink-dangling");
        assert!(stderr.contains("symlink"), "{stderr}");

        copy_generation(idx.path(), &gen_a, "gen-symlink-manifest", true);
        let copied_manifest = idx
            .path()
            .join("generations")
            .join("gen-symlink-manifest")
            .join("manifest.json");
        let external_manifest = root.path().join("external-manifest.json");
        fs::copy(&copied_manifest, &external_manifest).unwrap();
        fs::remove_file(&copied_manifest).unwrap();
        std::os::unix::fs::symlink(&external_manifest, &copied_manifest).unwrap();
        let stderr = run_failing_activation("gen-symlink-manifest");
        assert!(stderr.contains("symlink"), "{stderr}");
    }

    // Permission / rename failure negative using public temp index state.
    // Unix: read-only index directory prevents staging/lock publication.
    // Windows: read-only CURRENT makes the atomic rename fail.
    let before_perm = tree_snapshot_excluding(idx.path(), &[".lock.sqlite"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = idx.path();
        let original = fs::metadata(dir).unwrap().permissions();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
        let out = run_cli(&[
            "activate",
            "-i",
            idx_s,
            "--expected-current",
            &gen_b,
            "--generation",
            &gen_a,
            "--apply",
        ]);
        fs::set_permissions(dir, original).unwrap();
        assert!(!out.status.success(), "read-only index dir must fail");
        assert!(out.stdout.is_empty());
    }
    #[cfg(windows)]
    {
        let current_path = idx.path().join("CURRENT");
        let original_perms = fs::metadata(&current_path).unwrap().permissions();
        let mut perms = original_perms.clone();
        perms.set_readonly(true);
        fs::set_permissions(&current_path, perms).unwrap();
        let out = run_cli(&[
            "activate",
            "-i",
            idx_s,
            "--expected-current",
            &gen_b,
            "--generation",
            &gen_a,
            "--apply",
        ]);
        fs::set_permissions(&current_path, original_perms).unwrap();
        assert!(!out.status.success(), "read-only CURRENT rename must fail");
        assert!(out.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("replace CURRENT")
                || String::from_utf8_lossy(&out.stderr).contains("Access is denied")
                || String::from_utf8_lossy(&out.stderr).contains("拒绝访问"),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert_eq!(fs::read(idx.path().join("CURRENT")).unwrap(), current_b);
    assert_eq!(
        tree_snapshot_excluding(idx.path(), &[".lock.sqlite"]),
        before_perm
    );
    assert!(temp_staging_files(idx.path()).is_empty());

    // Stale CURRENT.tmp (symlink on Unix, sentinel file on Windows) must not
    // be overwritten or followed; healthy activation succeeds and reader works.
    let sentinel = root.path().join("outside-sentinel.txt");
    fs::write(&sentinel, b"sentinel-do-not-touch").unwrap();
    let stale_tmp = idx.path().join("CURRENT.tmp");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&sentinel, &stale_tmp).unwrap();
    #[cfg(not(unix))]
    fs::write(&stale_tmp, b"stale-current-tmp-sentinel").unwrap();
    let stale_bytes_before = {
        #[cfg(unix)]
        {
            fs::read_link(&stale_tmp)
                .unwrap()
                .to_string_lossy()
                .to_string()
        }
        #[cfg(not(unix))]
        {
            String::from_utf8(fs::read(&stale_tmp).unwrap()).unwrap()
        }
    };
    let generations_before = tree_snapshot_excluding(&idx.path().join("generations"), &[]);
    let tree_before_success = tree_snapshot_excluding(idx.path(), &[".lock.sqlite"]);
    let out = run_cli(&[
        "activate",
        "-i",
        idx_s,
        "--expected-current",
        &gen_b,
        "--generation",
        &gen_a,
        "--apply",
        "--json",
    ]);
    assert!(
        out.status.success(),
        "healthy activation failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["kind"], "openxref-activate-generation");
    assert_eq!(report["previous_generation"], gen_b.as_str());
    assert_eq!(report["new_generation"], gen_a.as_str());
    assert_eq!(report["noop"], false);
    assert_eq!(report["pointer_updated"], true);
    assert_eq!(report["atomic_visibility_only"], true);
    assert_eq!(report["durable_across_power_loss"], false);
    assert_eq!(report["running_readers_hot_reloaded"], false);
    assert_eq!(report["newly_started_readers_only"], true);
    assert!(report["note"]
        .as_str()
        .unwrap()
        .contains("only newly started readers"));
    assert_eq!(
        fs::read(idx.path().join("CURRENT")).unwrap(),
        gen_a.as_bytes()
    );
    assert_eq!(fs::read(&sentinel).unwrap(), b"sentinel-do-not-touch");
    #[cfg(unix)]
    assert_eq!(
        fs::read_link(&stale_tmp)
            .unwrap()
            .to_string_lossy()
            .to_string(),
        stale_bytes_before
    );
    #[cfg(not(unix))]
    assert_eq!(
        String::from_utf8(fs::read(&stale_tmp).unwrap()).unwrap(),
        stale_bytes_before
    );
    assert_eq!(
        tree_snapshot_excluding(&idx.path().join("generations"), &[]),
        generations_before
    );
    let mut expected_tree_after_success = tree_before_success;
    expected_tree_after_success.insert("CURRENT".to_string(), gen_a.as_bytes().to_vec());
    assert_eq!(
        tree_snapshot_excluding(idx.path(), &[".lock.sqlite"]),
        expected_tree_after_success,
        "successful activation may change CURRENT and lock file only"
    );
    assert!(temp_staging_files(idx.path()).is_empty());

    let reader = Searcher::open(Path::new(""), idx.path()).unwrap();
    assert_eq!(reader.snapshot_id(), gen_a);
    drop(reader);

    // A->A no-op preserves CURRENT bytes exactly and reports noop.
    let current_a = fs::read(idx.path().join("CURRENT")).unwrap();
    let out = run_cli(&[
        "activate",
        "-i",
        idx_s,
        "--expected-current",
        &gen_a,
        "--generation",
        &gen_a,
        "--apply",
    ]);
    assert!(
        out.status.success(),
        "noop failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("noop: true"), "{text}");
    assert!(text.contains("pointer_updated: false"), "{text}");
    assert!(
        text.contains("running_readers_hot_reloaded: false"),
        "{text}"
    );
    assert!(text.contains("newly_started_readers_only: true"), "{text}");
    assert_eq!(fs::read(idx.path().join("CURRENT")).unwrap(), current_a);
    assert_eq!(
        tree_snapshot_excluding(&idx.path().join("generations"), &[]),
        generations_before
    );
    let mut expected_tree_after_noop = expected_tree_after_success;
    expected_tree_after_noop.insert("CURRENT".to_string(), current_a.clone());
    assert_eq!(
        tree_snapshot_excluding(idx.path(), &[".lock.sqlite"]),
        expected_tree_after_noop,
        "no-op activation must not change CURRENT bytes or any other non-lock file"
    );
    assert!(temp_staging_files(idx.path()).is_empty());

    // A->B restore succeeds; reader sees B again.
    let out = run_cli(&[
        "activate",
        "-i",
        idx_s,
        "--expected-current",
        &gen_a,
        "--generation",
        &gen_b,
        "--apply",
    ]);
    assert!(
        out.status.success(),
        "restore failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read(idx.path().join("CURRENT")).unwrap(), current_b);
    let reader = Searcher::open(Path::new(""), idx.path()).unwrap();
    assert_eq!(reader.snapshot_id(), gen_b);
}

#[test]
fn activate_cli_real_git_abc_pinned_readers_pagination_gc_plan_and_rollback() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    // A0: pre-A commit so A's file history itself has a continuation page.
    write(
        repo.path(),
        "src/a.c",
        "int alpha_versions(void) {\n    return 0;\n}\n",
    );
    write(
        repo.path(),
        "src/keep.c",
        "int keep_marker(void) {\n    return 100;\n}\n",
    );
    let commit_a0 = commit_all(repo.path(), "A0");
    // A: generation A fixed snapshot.
    write(
        repo.path(),
        "src/a.c",
        "int alpha_versions(void) {\n    int a_marker = 2;\n    return 2;\n}\n",
    );
    let commit_a = commit_all(repo.path(), "A");
    // B: generation B reuses A's content pack for unchanged keep.c.
    write(
        repo.path(),
        "src/a.c",
        "int alpha_versions(void) {\n    int b_marker = 3;\n    return 3;\n}\n",
    );
    write(
        repo.path(),
        "src/only_b.c",
        "int only_b_marker(void) { return 31; }\n",
    );
    let commit_b = commit_all(repo.path(), "B");
    // C: future commit content (generation C built too).
    write(
        repo.path(),
        "src/a.c",
        "int alpha_versions(void) {\n    int c_marker = 4;\n    return 4;\n}\n",
    );
    write(
        repo.path(),
        "src/only_c.c",
        "int only_c_marker(void) { return 41; }\n",
    );
    let commit_c = commit_all(repo.path(), "C");

    let idx = tempfile::tempdir().unwrap();
    checkout(repo.path(), &commit_a);
    let gen_a = build_generation(repo.path(), idx.path());
    checkout(repo.path(), &commit_b);
    let gen_b = build_generation(repo.path(), idx.path());
    checkout(repo.path(), &commit_c);
    let gen_c = build_generation(repo.path(), idx.path());
    assert_ne!(gen_a, gen_b);
    assert_ne!(gen_b, gen_c);

    // Assert B actually references A's pack (incremental parent pack reuse).
    let manifest_b = read_manifest(idx.path(), &gen_b);
    let pack_generations_b: Vec<&str> = manifest_b["content"]["packs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|pack| pack["generation"].as_str())
        .collect();
    assert!(
        pack_generations_b.contains(&gen_a.as_str()),
        "B must reference A pack: {pack_generations_b:?}"
    );
    assert!(
        pack_generations_b.contains(&gen_b.as_str()),
        "B must own its changed-file pack: {pack_generations_b:?}"
    );
    let manifest_c = read_manifest(idx.path(), &gen_c);
    let pack_generations_c: Vec<&str> = manifest_c["content"]["packs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|pack| pack["generation"].as_str())
        .collect();
    assert!(pack_generations_c.contains(&gen_b.as_str()));

    // Dirty worktree + future C content must stay out of fixed A/B snapshots.
    write(
        repo.path(),
        "src/a.c",
        "int alpha_versions(void) {\n    int dirty_marker = 99;\n    return 99;\n}\n",
    );
    write(
        repo.path(),
        "src/dirty_only.c",
        "int dirty_only_marker(void) { return 98; }\n",
    );

    let generations_before = tree_snapshot_excluding(&idx.path().join("generations"), &[]);
    let idx_s = idx.path().to_str().unwrap();
    let repo_s = repo.path().to_str().unwrap();

    // Validate all three fixed generations via existing immutable loader.
    for generation in [&gen_a, &gen_b, &gen_c] {
        let reader = Searcher::open_generation_immutable(idx.path(), generation).unwrap();
        assert_eq!(reader.snapshot_id(), generation);
    }

    // Establish CURRENT=B through the new operation (C->B).
    let out = run_cli(&[
        "activate",
        "-i",
        idx_s,
        "--expected-current",
        &gen_c,
        "--generation",
        &gen_b,
        "--apply",
        "--json",
    ]);
    assert!(
        out.status.success(),
        "C->B failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read(idx.path().join("CURRENT")).unwrap(),
        gen_b.as_bytes()
    );

    // Start existing pinned A and pinned B servers (holding #57 leases).
    let port_a = free_port();
    let _pinned_a = start_server(
        idx.path(),
        repo.path(),
        port_a,
        &["--snapshot", &gen_a, "--file-history-pages"],
    );
    let port_b = free_port();
    let _pinned_b = start_server(
        idx.path(),
        repo.path(),
        port_b,
        &["--snapshot", &gen_b, "--file-history-pages"],
    );

    // Start A/B paginations before the B->A rollback.
    let token_a = initial_history_page(port_a, &gen_a, "src/a.c");
    let token_b = initial_history_page(port_b, &gen_b, "src/a.c");

    // Pin-aware content isolation + raw Git blob oracle before rollback.
    let expected_a_lines = raw_blob_lines(repo.path(), &commit_a, "src/a.c");
    let expected_b_lines = raw_blob_lines(repo.path(), &commit_b, "src/a.c");
    assert_ne!(expected_a_lines, expected_b_lines);
    assert_eq!(
        file_lines(port_a, &gen_a, "src/a.c"),
        json!(expected_a_lines)
    );
    assert_eq!(
        file_lines(port_b, &gen_b, "src/a.c"),
        json!(expected_b_lines)
    );
    assert!(search_hits(port_a, &gen_a, "a_marker")
        .iter()
        .any(|hit| hit["path"] == "src/a.c"));
    assert!(search_hits(port_a, &gen_a, "b_marker").is_empty());
    assert!(search_hits(port_b, &gen_b, "b_marker")
        .iter()
        .any(|hit| hit["path"] == "src/a.c"));
    assert!(search_hits(port_b, &gen_b, "c_marker").is_empty());
    assert!(search_hits(port_a, &gen_a, "dirty_marker").is_empty());
    assert!(search_hits(port_b, &gen_b, "dirty_marker").is_empty());
    assert!(search_hits(port_a, &gen_a, "dirty_only_marker").is_empty());

    // B->A atomic rollback while pinned A/B readers and paginations are live.
    // Normal absent/zero-length WAL (including active read-only readers) is
    // accepted; a non-empty uncheckpointed WAL is rejected separately.
    assert_wal_absent_or_zero(idx.path(), &gen_a);
    assert_wal_absent_or_zero(idx.path(), &gen_b);
    let out = run_cli(&[
        "activate",
        "-i",
        idx_s,
        "--expected-current",
        &gen_b,
        "--generation",
        &gen_a,
        "--apply",
        "--json",
    ]);
    assert!(
        out.status.success(),
        "B->A rollback failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["previous_generation"], gen_b.as_str());
    assert_eq!(report["new_generation"], gen_a.as_str());
    assert_eq!(report["pointer_updated"], true);
    assert_eq!(
        fs::read(idx.path().join("CURRENT")).unwrap(),
        gen_a.as_bytes()
    );

    // Existing pinned A/B readers keep their pinned generations (no re-pin).
    let (status, health_a) = http_get(port_a, "/api/v1/health").unwrap();
    assert_eq!(status, 200);
    assert_eq!(health_a["snapshot_id"], gen_a.as_str());
    let (status, health_b) = http_get(port_b, "/api/v1/health").unwrap();
    assert_eq!(status, 200);
    assert_eq!(health_b["snapshot_id"], gen_b.as_str());
    assert_eq!(
        file_lines(port_a, &gen_a, "src/a.c"),
        json!(expected_a_lines)
    );
    assert_eq!(
        file_lines(port_b, &gen_b, "src/a.c"),
        json!(expected_b_lines)
    );

    // Both in-progress fixed-pin paginations continue under their old snapshots.
    let cont_a = continuation_history_page(port_a, &token_a, &gen_a, "src/a.c");
    assert_eq!(cont_a["snapshot_id"], gen_a.as_str());
    let cont_b = continuation_history_page(port_b, &token_b, &gen_b, "src/a.c");
    assert_eq!(cont_b["snapshot_id"], gen_b.as_str());

    // New default CURRENT reader sees A (raw blob oracle, no dirty/future leak).
    let port_current = free_port();
    let _default_a = start_server(
        idx.path(),
        repo.path(),
        port_current,
        &["--file-history-pages"],
    );
    let (status, health) = http_get(port_current, "/api/v1/health").unwrap();
    assert_eq!(status, 200);
    assert_eq!(health["snapshot_id"], gen_a.as_str());
    assert_eq!(
        file_lines(port_current, &gen_a, "src/a.c"),
        json!(expected_a_lines)
    );
    assert!(search_hits(port_current, &gen_a, "a_marker")
        .iter()
        .any(|hit| hit["path"] == "src/a.c"));
    assert!(search_hits(port_current, &gen_a, "b_marker").is_empty());
    assert!(search_hits(port_current, &gen_a, "c_marker").is_empty());
    assert!(search_hits(port_current, &gen_a, "dirty_marker").is_empty());
    assert!(search_hits(port_current, &gen_a, "dirty_only_marker").is_empty());
    // Wrong pin is a typed 409 mismatch, never a silent switch.
    let (status, wrong) = http_get(
        port_current,
        &format!("/api/v1/file?path=src/a.c&snapshot_id={gen_b}"),
    )
    .unwrap();
    assert_eq!(status, 409, "{wrong}");
    assert_eq!(wrong["code"], "snapshot_mismatch");

    // #34 gc-plan regression: active leases on A/B are protected, C is not
    // deleted, and activation changed no generation/pack bytes.
    let out = run_cli(&["gc-plan", "-i", idx_s, "--json"]);
    assert!(
        out.status.success(),
        "gc-plan failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let plan: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(plan["current_generation"], gen_a.as_str());
    assert_eq!(plan["active_reader_information"]["available"], true);
    let readers = plan["active_reader_information"]["readers"]
        .as_array()
        .unwrap();
    assert!(readers
        .iter()
        .any(|reader| reader["generation"] == gen_a.as_str()));
    assert!(readers
        .iter()
        .any(|reader| reader["generation"] == gen_b.as_str()));
    let protected = plan["protected_generations"].as_array().unwrap();
    let protected_b = protected
        .iter()
        .find(|entry| entry["generation"] == gen_b.as_str())
        .expect("pinned B lease must protect B");
    assert!(protected_b["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|reason| reason == "active_reader_lease"));
    assert_eq!(
        tree_snapshot_excluding(&idx.path().join("generations"), &[]),
        generations_before
    );
    assert_eq!(
        fs::read(idx.path().join("CURRENT")).unwrap(),
        gen_a.as_bytes()
    );

    // A->B restore: old pinned readers still old; a newly started default
    // reader sees B and matches raw Git/original blob oracle.
    assert_wal_absent_or_zero(idx.path(), &gen_a);
    assert_wal_absent_or_zero(idx.path(), &gen_b);
    let out = run_cli(&[
        "activate",
        "-i",
        idx_s,
        "--expected-current",
        &gen_a,
        "--generation",
        &gen_b,
        "--apply",
    ]);
    assert!(
        out.status.success(),
        "A->B restore failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read(idx.path().join("CURRENT")).unwrap(),
        gen_b.as_bytes()
    );
    let port_current_b = free_port();
    let _default_b = start_server(
        idx.path(),
        repo.path(),
        port_current_b,
        &["--file-history-pages"],
    );
    let (status, health) = http_get(port_current_b, "/api/v1/health").unwrap();
    assert_eq!(status, 200);
    assert_eq!(health["snapshot_id"], gen_b.as_str());
    assert_eq!(
        file_lines(port_current_b, &gen_b, "src/a.c"),
        json!(expected_b_lines)
    );
    assert!(search_hits(port_current_b, &gen_b, "b_marker")
        .iter()
        .any(|hit| hit["path"] == "src/a.c"));
    assert!(search_hits(port_current_b, &gen_b, "c_marker").is_empty());
    assert!(search_hits(port_current_b, &gen_b, "dirty_marker").is_empty());
    let (status, wrong) = http_get(
        port_current_b,
        &format!("/api/v1/file?path=src/a.c&snapshot_id={gen_a}"),
    )
    .unwrap();
    assert_eq!(status, 409, "{wrong}");
    assert_eq!(wrong["code"], "snapshot_mismatch");
    assert_eq!(
        file_lines(port_a, &gen_a, "src/a.c"),
        json!(expected_a_lines)
    );
    assert_eq!(
        file_lines(port_b, &gen_b, "src/a.c"),
        json!(expected_b_lines)
    );
    assert_eq!(
        tree_snapshot_excluding(&idx.path().join("generations"), &[]),
        generations_before
    );
    let _ = commit_a0;
    let _ = repo_s;
}

#[test]
fn activate_cli_rejects_uncheckpointed_wal_and_recovers_after_checkpoint() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    write(
        repo.path(),
        "src/a.c",
        "int alpha_wal(void) {\n    return 41;\n}\n",
    );
    let commit_a = commit_all(repo.path(), "wal-A");
    write(
        repo.path(),
        "src/a.c",
        "int alpha_wal(void) {\n    return 42;\n}\n",
    );
    let commit_b = commit_all(repo.path(), "wal-B");
    let idx = tempfile::tempdir().unwrap();
    checkout(repo.path(), &commit_a);
    let gen_a = build_generation(repo.path(), idx.path());
    checkout(repo.path(), &commit_b);
    let gen_b = build_generation(repo.path(), idx.path());
    let idx_s = idx.path().to_str().unwrap();
    let current_b = fs::read(idx.path().join("CURRENT")).unwrap();

    // Normal checkpointed A (absent/zero-length WAL) is readable by the
    // production loader and is accepted by activation later after recovery.
    assert_wal_absent_or_zero(idx.path(), &gen_a);
    let _ = Searcher::open_generation(Path::new(""), idx.path(), &gen_a).unwrap();

    // Simulate a non-empty uncheckpointed WAL whose metadata/generation view
    // differs from the main SQLite file: immutable preflight ignores WAL,
    // normal production READ_ONLY readers see the WAL.
    let a_sqlite = idx
        .path()
        .join("generations")
        .join(&gen_a)
        .join("index.sqlite");
    let a_wal = idx
        .path()
        .join("generations")
        .join(&gen_a)
        .join("index.sqlite-wal");
    let conn = rusqlite::Connection::open(&a_sqlite).unwrap();
    conn.busy_timeout(Duration::ZERO).unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
        .unwrap();
    conn.execute(
        "UPDATE meta SET value=?1 WHERE key='generation'",
        rusqlite::params!["gen-wal-wrong-binding"],
    )
    .unwrap();
    let nonempty_wal = fs::metadata(&a_wal).unwrap().len();
    assert!(
        nonempty_wal > 0,
        "fixture must leave a non-empty uncheckpointed WAL"
    );

    // Proof the two loaders disagree while WAL is non-empty: immutable sees
    // the old main-file binding and succeeds; normal reader sees wrong binding.
    let immutable = Searcher::open_generation_immutable(idx.path(), &gen_a).unwrap();
    assert_eq!(immutable.snapshot_id(), gen_a);
    drop(immutable);
    let normal_error = Searcher::open_generation(Path::new(""), idx.path(), &gen_a)
        .err()
        .expect("normal READ_ONLY reader must observe the wrong WAL binding");
    assert!(
        format!("{normal_error:#}").contains("generation")
            || format!("{normal_error:#}").contains("match"),
        "{normal_error:#}"
    );

    // Activation must fail closed, keep CURRENT bytes unchanged, and leave
    // WAL/SHM/generation files byte-identical (no checkpoint/WAL/SHM writes).
    let tree_before = tree_snapshot_excluding(idx.path(), &[".lock.sqlite"]);
    let out = run_cli(&[
        "activate",
        "-i",
        idx_s,
        "--expected-current",
        &gen_b,
        "--generation",
        &gen_a,
        "--apply",
    ]);
    assert!(
        !out.status.success(),
        "activation must reject non-empty uncheckpointed WAL"
    );
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("uncheckpointed index.sqlite-wal")
            && stderr.contains("refusing to activate"),
        "stderr: {stderr}"
    );
    assert_eq!(fs::read(idx.path().join("CURRENT")).unwrap(), current_b);
    assert_eq!(
        tree_snapshot_excluding(idx.path(), &[".lock.sqlite"]),
        tree_before,
        "failed WAL preflight must not modify CURRENT/WAL/SHM/generation files"
    );
    assert!(temp_staging_files(idx.path()).is_empty());
    assert!(
        Searcher::open_generation(Path::new(""), idx.path(), &gen_a).is_err(),
        "normal reader still observes the uncheckpointed WAL binding"
    );

    // Abnormal WAL entry type (directory) is also rejected fail-closed.
    copy_generation(idx.path(), &gen_a, "gen-wal-directory", true);
    let dir_wal = idx
        .path()
        .join("generations")
        .join("gen-wal-directory")
        .join("index.sqlite-wal");
    if fs::symlink_metadata(&dir_wal).is_ok() {
        fs::remove_file(&dir_wal).unwrap();
    }
    fs::create_dir(&dir_wal).unwrap();
    let tree_before_dir = tree_snapshot_excluding(idx.path(), &[".lock.sqlite"]);
    let out = run_cli(&[
        "activate",
        "-i",
        idx_s,
        "--expected-current",
        &gen_b,
        "--generation",
        "gen-wal-directory",
        "--apply",
    ]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("unsafe index.sqlite-wal"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read(idx.path().join("CURRENT")).unwrap(), current_b);
    assert_eq!(
        tree_snapshot_excluding(idx.path(), &[".lock.sqlite"]),
        tree_before_dir
    );

    // Recovery: restore the valid binding and checkpoint/truncate the WAL via
    // the writer fixture (not by activation); then rollback and normal reader
    // succeed with A content matching raw Git/blob output.
    conn.execute(
        "UPDATE meta SET value=?1 WHERE key='generation'",
        rusqlite::params![gen_a],
    )
    .unwrap();
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    drop(conn);
    assert_wal_absent_or_zero(idx.path(), &gen_a);
    let normal = Searcher::open_generation(Path::new(""), idx.path(), &gen_a).unwrap();
    assert_eq!(normal.snapshot_id(), gen_a);
    drop(normal);

    let out = run_cli(&[
        "activate",
        "-i",
        idx_s,
        "--expected-current",
        &gen_b,
        "--generation",
        &gen_a,
        "--apply",
        "--json",
    ]);
    assert!(
        out.status.success(),
        "activation after WAL checkpoint recovery failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read(idx.path().join("CURRENT")).unwrap(),
        gen_a.as_bytes()
    );
    assert_wal_absent_or_zero(idx.path(), &gen_a);

    let port = free_port();
    let _server = start_server(idx.path(), repo.path(), port, &[]);
    let expected_a_lines = raw_blob_lines(repo.path(), &commit_a, "src/a.c");
    assert_eq!(file_lines(port, &gen_a, "src/a.c"), json!(expected_a_lines));
    let (status, wrong) = http_get(
        port,
        &format!("/api/v1/file?path=src/a.c&snapshot_id={gen_b}"),
    )
    .unwrap();
    assert_eq!(status, 409, "{wrong}");
    assert_eq!(wrong["code"], "snapshot_mismatch");
    let _ = commit_b;
}

#[cfg(unix)]
#[test]
fn activate_cli_unix_sidecar_permissions_and_missing_sidecar_dir_checks() {
    use std::os::unix::fs::PermissionsExt;

    let uid_is_root = Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim() == "0")
        .unwrap_or(false);
    if uid_is_root {
        eprintln!(
            "skipping Unix non-root permission negative checks because effective uid is root"
        );
        return;
    }

    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    write(
        repo.path(),
        "src/a.c",
        "int alpha_wal(void) {\n    return 41;\n}\n",
    );
    let commit_a = commit_all(repo.path(), "perm-A");
    write(
        repo.path(),
        "src/a.c",
        "int alpha_wal(void) {\n    return 42;\n}\n",
    );
    let commit_b = commit_all(repo.path(), "perm-B");
    let base = tempfile::tempdir().unwrap();
    checkout(repo.path(), &commit_a);
    let gen_a = build_generation(repo.path(), base.path());
    checkout(repo.path(), &commit_b);
    let gen_b = build_generation(repo.path(), base.path());

    // Ensure the normal build/read path has real checkpointed sidecars on A:
    // zero-length WAL + readable SHM (as left by the fixed build and normal
    // active read-only readers).
    let reader = Searcher::open_generation(Path::new(""), base.path(), &gen_a).unwrap();
    assert_eq!(reader.snapshot_id(), gen_a);
    drop(reader);
    let base_a = base.path().join("generations").join(&gen_a);
    let base_wal = base_a.join("index.sqlite-wal");
    let base_shm = base_a.join("index.sqlite-shm");
    let wal_meta = fs::symlink_metadata(&base_wal).expect("fixture A zero-length WAL");
    assert_eq!(wal_meta.len(), 0);
    let shm_meta = fs::symlink_metadata(&base_shm).expect("fixture A readable SHM");
    assert!(shm_meta.file_type().is_file());

    let make_case = || {
        let case = tempfile::tempdir().unwrap();
        copy_dir(base.path(), case.path());
        case
    };
    let case_s = |case: &tempfile::TempDir| case.path().to_str().unwrap().to_string();
    let check_cli_search = |index: &Path| {
        let out = run_cli(&[
            "search",
            "alpha_wal",
            "-i",
            index.to_str().unwrap(),
            "--json",
            "--snapshot",
            &gen_a,
        ]);
        assert!(
            out.status.success(),
            "normal CLI search failed after permission recovery: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let body: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(
            !body["hits"]
                .as_array()
                .map(|hits| hits.is_empty())
                .unwrap_or(true),
            "search hits must be non-empty: {body}"
        );
    };
    let assert_failed_activation_leaves_index = |case: &Path, needle_a: &str, needle_b: &str| {
        let current_b = gen_b.as_bytes().to_vec();
        let tree_before = tree_snapshot_excluding(case, &[".lock.sqlite"]);
        let idx_s = case.to_str().unwrap();
        let out = run_cli(&[
            "activate",
            "-i",
            idx_s,
            "--expected-current",
            &gen_b,
            "--generation",
            &gen_a,
            "--apply",
        ]);
        assert!(
            !out.status.success(),
            "activation must fail for unreadable sidecar state"
        );
        assert!(out.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(needle_a) && stderr.contains(needle_b),
            "stderr {stderr:?} must contain {needle_a:?} and {needle_b:?}"
        );
        assert_eq!(fs::read(case.join("CURRENT")).unwrap(), current_b);
        assert_eq!(
            tree_snapshot_excluding(case, &[".lock.sqlite"]),
            tree_before,
            "failed activation must leave CURRENT/sidecars/generation files byte-identical"
        );
        assert!(temp_staging_files(case).is_empty());
    };
    let recover_and_activate = |case: &Path| {
        let idx_s = case.to_str().unwrap();
        let out = run_cli(&[
            "activate",
            "-i",
            idx_s,
            "--expected-current",
            &gen_b,
            "--generation",
            &gen_a,
            "--apply",
        ]);
        assert!(
            out.status.success(),
            "activation after permission restore failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(fs::read(case.join("CURRENT")).unwrap(), gen_a.as_bytes());
        check_cli_search(case);
    };

    // Case 1: zero-length WAL with chmod 000 -> activation fails closed;
    // restore -> activation and normal CLI search succeed.
    let case1 = make_case();
    let wal1 = case1
        .path()
        .join("generations")
        .join(&gen_a)
        .join("index.sqlite-wal");
    let wal1_original = fs::metadata(&wal1).unwrap().permissions();
    let tree_before_case1 = tree_snapshot_excluding(case1.path(), &[".lock.sqlite"]);
    fs::set_permissions(&wal1, fs::Permissions::from_mode(0o000)).unwrap();
    assert_failed_activation_leaves_index(
        case1.path(),
        "index.sqlite-wal",
        "not readable by the current effective user",
    );
    assert_eq!(fs::metadata(&wal1).unwrap().permissions().mode() & 0o777, 0);
    fs::set_permissions(&wal1, wal1_original).unwrap();
    assert_eq!(
        tree_snapshot_excluding(case1.path(), &[".lock.sqlite"]),
        tree_before_case1,
        "restored Case 1 tree bytes must match pre-chmod bytes"
    );
    recover_and_activate(case1.path());

    // Case 2: zero-length/readable SHM semantics: SHM chmod 000 fails closed;
    // restore -> activation and normal CLI search succeed.
    let case2 = make_case();
    let shm2 = case2
        .path()
        .join("generations")
        .join(&gen_a)
        .join("index.sqlite-shm");
    let shm2_original = fs::metadata(&shm2).unwrap().permissions();
    let tree_before_case2 = tree_snapshot_excluding(case2.path(), &[".lock.sqlite"]);
    fs::set_permissions(&shm2, fs::Permissions::from_mode(0o000)).unwrap();
    assert_failed_activation_leaves_index(
        case2.path(),
        "index.sqlite-shm",
        "not readable by the current effective user",
    );
    assert_eq!(fs::metadata(&shm2).unwrap().permissions().mode() & 0o777, 0);
    fs::set_permissions(&shm2, shm2_original).unwrap();
    assert_eq!(
        tree_snapshot_excluding(case2.path(), &[".lock.sqlite"]),
        tree_before_case2,
        "restored Case 2 tree bytes must match pre-chmod bytes"
    );
    recover_and_activate(case2.path());

    // Case 3: WAL/SHM absent and generation directory chmod 0555 (normal
    // READ_ONLY reader would need to create sidecars) -> activation fails
    // closed under the real effective UID; restore -> succeed.
    let case3 = make_case();
    let dir3 = case3.path().join("generations").join(&gen_a);
    let dir3_original = fs::metadata(&dir3).unwrap().permissions();
    for name in ["index.sqlite-wal", "index.sqlite-shm"] {
        let sidecar = dir3.join(name);
        if fs::symlink_metadata(&sidecar).is_ok() {
            fs::remove_file(&sidecar).unwrap();
        }
    }
    let tree_before_case3 = tree_snapshot_excluding(case3.path(), &[".lock.sqlite"]);
    fs::set_permissions(&dir3, fs::Permissions::from_mode(0o555)).unwrap();
    assert_failed_activation_leaves_index(
        case3.path(),
        "directory is not writable/searchable by the current effective user",
        "missing WAL/SHM sidecars",
    );
    assert_eq!(
        fs::metadata(&dir3).unwrap().permissions().mode() & 0o777,
        0o555
    );
    fs::set_permissions(&dir3, dir3_original).unwrap();
    assert_eq!(
        tree_snapshot_excluding(case3.path(), &[".lock.sqlite"]),
        tree_before_case3,
        "restored Case 3 tree bytes must match pre-chmod bytes"
    );
    recover_and_activate(case3.path());

    // Case 4 positive control: readable zero-length WAL chmod 0444 succeeds.
    let case4 = make_case();
    let wal4 = case4
        .path()
        .join("generations")
        .join(&gen_a)
        .join("index.sqlite-wal");
    let wal4_original = fs::metadata(&wal4).unwrap().permissions();
    fs::set_permissions(&wal4, fs::Permissions::from_mode(0o444)).unwrap();
    let out = run_cli(&[
        "activate",
        "-i",
        &case_s(&case4),
        "--expected-current",
        &gen_b,
        "--generation",
        &gen_a,
        "--apply",
    ]);
    assert!(
        out.status.success(),
        "readable 0444 zero WAL positive control failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read(case4.path().join("CURRENT")).unwrap(),
        gen_a.as_bytes()
    );
    check_cli_search(case4.path());
    fs::set_permissions(&wal4, wal4_original).unwrap();
    let _ = commit_a;
    let _ = commit_b;
}

#[test]
fn activate_cli_real_cross_process_lock_and_expected_race() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "src/a.c", "int alpha(void) { return 1; }\n");
    let gen_a = build_generation(root.path(), idx.path());
    write(root.path(), "src/a.c", "int alpha(void) { return 2; }\n");
    let gen_b = build_generation(root.path(), idx.path());
    write(root.path(), "src/a.c", "int alpha(void) { return 3; }\n");
    let gen_c = build_generation(root.path(), idx.path());
    // Set CURRENT back to A through the public operation (C->A).
    let idx_s = idx.path().to_str().unwrap();
    let root_s = root.path().to_str().unwrap();
    let out = run_cli(&[
        "activate",
        "-i",
        idx_s,
        "--expected-current",
        &gen_c,
        "--generation",
        &gen_a,
        "--apply",
    ]);
    assert!(
        out.status.success(),
        "C->A setup failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let current_a = fs::read(idx.path().join("CURRENT")).unwrap();
    assert_eq!(current_a, gen_a.as_bytes());
    let snapshot_a = tree_snapshot_excluding(idx.path(), &[".lock.sqlite"]);

    // Real cross-process SQLite lock contention using the same BuildLock file
    // protocol as build/import/activation. The test process holds BEGIN
    // EXCLUSIVE; separately spawned xref commands must fail immediately.
    let lock_path = idx.path().join(".lock.sqlite");
    let lock_conn = rusqlite::Connection::open(&lock_path).unwrap();
    lock_conn.busy_timeout(Duration::ZERO).unwrap();
    lock_conn.execute_batch("BEGIN EXCLUSIVE").unwrap();

    let out = run_cli(&[
        "activate",
        "-i",
        idx_s,
        "--expected-current",
        &gen_a,
        "--generation",
        &gen_b,
        "--apply",
    ]);
    assert!(!out.status.success(), "activate must fail while lock held");
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("another build, import, or activation is running"),
        "stderr: {stderr}"
    );
    assert_eq!(fs::read(idx.path().join("CURRENT")).unwrap(), current_a);

    // Real builder process must fail immediately under the same lock.
    let out = run_cli(&["index", root_s, "-o", idx_s]);
    assert!(!out.status.success(), "builder must fail while lock held");
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("another build, import, or activation is running"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read(idx.path().join("CURRENT")).unwrap(), current_a);

    // Real importer process must fail immediately under the same lock.
    let missing_scip = root.path().join("missing.scip");
    let out = run_cli(&[
        "import-scip",
        missing_scip.to_str().unwrap(),
        "-i",
        idx_s,
        "--origin",
        "scip-test",
    ]);
    assert!(!out.status.success(), "importer must fail while lock held");
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("another build, import, or activation is running"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read(idx.path().join("CURRENT")).unwrap(), current_a);
    lock_conn.execute_batch("ROLLBACK").unwrap();
    drop(lock_conn);
    assert_eq!(
        tree_snapshot_excluding(idx.path(), &[".lock.sqlite"]),
        snapshot_a
    );
    assert!(temp_staging_files(idx.path()).is_empty());

    // Real concurrent activation processes with stale expected-current race:
    // both expect A (targets B and C); exactly one succeeds, the loser fails
    // immediately with lock-busy or expected-current mismatch, and CURRENT
    // ends at the winner's target with no corrupt pointer or leftover temp.
    let binary = env!("CARGO_BIN_EXE_xref");
    let spawn_activation = |target: &str| {
        Command::new(binary)
            .args([
                "activate",
                "-i",
                idx_s,
                "--expected-current",
                &gen_a,
                "--generation",
                target,
                "--apply",
                "--json",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn concurrent xref activate")
    };
    let child_b = spawn_activation(&gen_b);
    let child_c = spawn_activation(&gen_c);
    let out_b = child_b.wait_with_output().unwrap();
    let out_c = child_c.wait_with_output().unwrap();
    let b_ok = out_b.status.success();
    let c_ok = out_c.status.success();
    assert_ne!(
        b_ok,
        c_ok,
        "exactly one concurrent activation must win: b={:?} stderr={:?}; c={:?} stderr={:?}",
        out_b.status,
        String::from_utf8_lossy(&out_b.stderr),
        out_c.status,
        String::from_utf8_lossy(&out_c.stderr)
    );
    let (winner_target, loser_stderr) = if b_ok {
        (&gen_b, String::from_utf8_lossy(&out_c.stderr).to_string())
    } else {
        (&gen_c, String::from_utf8_lossy(&out_b.stderr).to_string())
    };
    assert!(
        loser_stderr.contains("another build, import, or activation is running")
            || loser_stderr.contains("expected-current mismatch"),
        "loser stderr must be lock-busy or expected mismatch: {loser_stderr}"
    );
    assert_eq!(
        fs::read(idx.path().join("CURRENT")).unwrap(),
        winner_target.as_bytes()
    );
    assert!(temp_staging_files(idx.path()).is_empty());
    let mut expected_after_race = snapshot_a;
    expected_after_race.insert("CURRENT".to_string(), winner_target.as_bytes().to_vec());
    assert_eq!(
        tree_snapshot_excluding(idx.path(), &[".lock.sqlite"]),
        expected_after_race
    );
    // Next sequential activation recovers normally.
    let other_target = if winner_target == &gen_b {
        &gen_c
    } else {
        &gen_b
    };
    let out = run_cli(&[
        "activate",
        "-i",
        idx_s,
        "--expected-current",
        winner_target,
        "--generation",
        other_target,
        "--apply",
    ]);
    assert!(
        out.status.success(),
        "sequential activation after race failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read(idx.path().join("CURRENT")).unwrap(),
        other_target.as_bytes()
    );
    let reader = Searcher::open(Path::new(""), idx.path()).unwrap();
    assert_eq!(reader.snapshot_id(), other_target);
}
