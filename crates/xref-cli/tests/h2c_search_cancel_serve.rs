//! Real `xref serve` CLI tests for #182 explicit opt-in loopback-only h2c
//! HTTP/2 prior-knowledge search cancellation mode: help text, loopback gate,
//! default HTTP/1 unchanged, real h2c prior-knowledge search/file requests,
//! and rejection of the wrong wire protocol in each mode.

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use axum::http::Request;
use serde_json::{json, Value};
use xref_index::pipeline::{build_index, IndexOptions};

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
    git(root, &["config", "user.email", "cli-h2c@example.invalid"]);
    git(root, &["config", "user.name", "CLI H2C Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

struct Fixture {
    _tmp: tempfile::TempDir,
    repo: std::path::PathBuf,
    index: std::path::PathBuf,
    snapshot: String,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, "src/a.c", "int order_needle_a(void) { return 0; }\n");
    let commit_a = commit_all(&repo, "A");
    let commit_b = {
        write(
            &repo,
            "src/a.c",
            "int order_needle_a(void) { return 0; }\nint order_needle_b(void) { return 1; }\n",
        );
        commit_all(&repo, "B")
    };
    assert_ne!(commit_a, commit_b);
    let report = build_index(&IndexOptions::new(&repo, &index)).unwrap();
    assert!(!report.noop);
    // Dirty worktree and future untracked file must not affect the immutable
    // fixed snapshot indexed at commit B.
    write(&repo, "src/a.c", "DIRTY_FUTURE_ORDER_NEEDLE\n");
    write(&repo, "src/future.c", "int FUTURE_ORDER_NEEDLE(void);\n");
    let snapshot = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    Fixture {
        _tmp: tmp,
        repo,
        index,
        snapshot,
    }
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

struct ChildServer(Option<Child>);

impl Drop for ChildServer {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn try_http1_health(port: u16) -> Option<Value> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    stream
        .write_all(
            format!("GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .ok()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).ok()?;
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n")?;
    if !head.starts_with("HTTP/1.1 200") {
        return None;
    }
    serde_json::from_str(body).ok()
}

async fn h2_health(port: u16) -> Option<Value> {
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .ok()?;
    let (mut send, connection) = h2::client::handshake(tcp).await.ok()?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let request = Request::builder()
        .method("GET")
        .uri(format!("http://127.0.0.1:{port}/api/v1/health"))
        .body(())
        .unwrap();
    let (response_future, _body) = send.send_request(request, true).ok()?;
    let response = response_future.await.ok()?;
    let mut body = response.into_body();
    let mut raw = Vec::new();
    while let Some(chunk) = body.data().await {
        let chunk = chunk.ok()?;
        let len = chunk.len();
        body.flow_control().release_capacity(len).ok()?;
        raw.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&raw).ok()
}

async fn h2_request_json(port: u16, path_query: &str) -> Result<(u16, Value), String> {
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .map_err(|error| error.to_string())?;
    let (mut send, connection) = h2::client::handshake(tcp)
        .await
        .map_err(|error| error.to_string())?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let request = Request::builder()
        .method("GET")
        .uri(format!("http://127.0.0.1:{port}{path_query}"))
        .body(())
        .unwrap();
    let (response_future, _body) = send
        .send_request(request, true)
        .map_err(|error| error.to_string())?;
    let response = response_future.await.map_err(|error| error.to_string())?;
    let status = response.status().as_u16();
    let mut body = response.into_body();
    let mut raw = Vec::new();
    while let Some(chunk) = body.data().await {
        let chunk = chunk.map_err(|error| error.to_string())?;
        let len = chunk.len();
        body.flow_control()
            .release_capacity(len)
            .map_err(|error| error.to_string())?;
        raw.extend_from_slice(&chunk);
    }
    let json = serde_json::from_slice::<Value>(&raw).map_err(|error| error.to_string())?;
    Ok((status, json))
}

fn spawn_server(binary: &str, fx: &Fixture, port: u16, extra_args: &[&str]) -> ChildServer {
    let child = Command::new(binary)
        .args([
            "serve",
            "-i",
            fx.index.to_str().unwrap(),
            "-r",
            fx.repo.to_str().unwrap(),
            "-p",
            &port.to_string(),
            "--bind",
            "127.0.0.1",
        ])
        .args(extra_args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn xref serve");
    ChildServer(Some(child))
}

fn wait_http1_ready(server: &mut ChildServer, port: u16) -> Value {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = server.0.as_mut().unwrap().try_wait().unwrap() {
            panic!("xref serve exited early: {status}");
        }
        if let Some(health) = try_http1_health(port) {
            if health["ready"] == true {
                return health;
            }
        }
        assert!(
            Instant::now() < deadline,
            "HTTP/1 server did not become ready"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

async fn wait_h2_ready(server: &mut ChildServer, port: u16) -> Value {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = server.0.as_mut().unwrap().try_wait().unwrap() {
            panic!("xref serve exited early: {status}");
        }
        if let Ok(Some(health)) =
            tokio::time::timeout(Duration::from_secs(2), h2_health(port)).await
        {
            if health["ready"] == true {
                return health;
            }
        }
        assert!(Instant::now() < deadline, "h2c server did not become ready");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn wait_startup_failure(binary: &str, args: &[&str], expected_stderr: &str) {
    let mut child = Command::new(binary)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn xref serve");
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        match child.try_wait().unwrap() {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("xref serve did not fail startup as expected: {args:?}");
            }
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    };
    assert!(!status.success(), "startup must fail: {args:?}");
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(expected_stderr),
        "expected stderr containing {expected_stderr:?}, got: {stderr}"
    );
}

#[tokio::test]
async fn cli_serve_h2c_search_cancel_help_loopback_and_mode_boundaries() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");

    let help = Command::new(binary)
        .args(["serve", "--help"])
        .output()
        .expect("serve --help");
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("--h2c-search-cancel"), "{help_text}");
    assert!(help_text.contains("HTTP/2 prior-knowledge"), "{help_text}");
    assert!(help_text.contains("loopback"), "{help_text}");
    assert!(help_text.contains("RST_STREAM(CANCEL)"), "{help_text}");

    // Non-loopback bind rejected before startup/serving for both valid and
    // missing index paths (default HTTP/1 mode remains unchanged).
    for index in [fx.index.to_str().unwrap().to_string(), {
        let missing = fx._tmp.path().join("missing-index");
        missing.to_str().unwrap().to_string()
    }] {
        let port = free_port();
        wait_startup_failure(
            binary,
            &[
                "serve",
                "-i",
                &index,
                "-r",
                fx.repo.to_str().unwrap(),
                "-p",
                &port.to_string(),
                "--bind",
                "0.0.0.0",
                "--h2c-search-cancel",
            ],
            "loopback",
        );
    }

    // Default mode (flag absent): real HTTP/1 health/search/file work; an
    // HTTP/2 prior-knowledge client cannot get a valid h2 response.
    let port = free_port();
    let mut default_server = spawn_server(binary, &fx, port, &[]);
    let health = wait_http1_ready(&mut default_server, port);
    assert_eq!(health["ready"], true);
    let (status, search) = {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .write_all(
                format!(
                    "GET /api/v1/search?q=order_needle&snapshot_id={} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n",
                    fx.snapshot
                )
                .as_bytes(),
            )
            .unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        let text = String::from_utf8_lossy(&raw);
        let (head, body) = text.split_once("\r\n\r\n").expect("HTTP/1 response");
        let status: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str::<Value>(body).unwrap())
    };
    assert_eq!(status, 200, "{search}");
    assert_eq!(search["hits"].as_array().unwrap().len(), 2);
    let deadline = Instant::now() + Duration::from_secs(3);
    let default_h2_rejected = loop {
        let attempt = tokio::time::timeout(
            Duration::from_secs(1),
            h2_request_json(port, "/api/v1/health"),
        )
        .await;
        if let Ok(Ok((200, _))) = attempt {
            break false;
        }
        if Instant::now() >= deadline {
            break true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert!(
        default_h2_rejected,
        "default HTTP/1 mode must not accept h2c prior-knowledge"
    );
    drop(default_server);

    // Explicit loopback h2c opt-in: real h2 prior-knowledge health/search/file
    // work, and a raw HTTP/1 request is not answered as HTTP/1.
    let port = free_port();
    let mut h2c_server = spawn_server(binary, &fx, port, &["--h2c-search-cancel"]);
    wait_h2_ready(&mut h2c_server, port).await;
    let (status, search) = h2_request_json(
        port,
        &format!("/api/v1/search?q=order_needle&snapshot_id={}", fx.snapshot),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "{search}");
    assert_eq!(search["hits"].as_array().unwrap().len(), 2);
    for hit in search["hits"].as_array().unwrap() {
        assert_eq!(hit["path"], "src/a.c");
    }
    let (status, file) = h2_request_json(
        port,
        &format!("/api/v1/file?path=src/a.c&snapshot_id={}", fx.snapshot),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "{file}");
    assert_eq!(
        file["lines"],
        json!([
            "int order_needle_a(void) { return 0; }",
            "int order_needle_b(void) { return 1; }",
            ""
        ])
    );
    // HTTP/1 request to h2c prior-knowledge mode must not yield 200.
    let mut raw_stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    raw_stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let _ = raw_stream.write_all(
        format!(
            "GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        )
        .as_bytes(),
    );
    let mut raw = Vec::new();
    let _ = raw_stream.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw);
    assert!(
        !text.starts_with("HTTP/1.1 200"),
        "h2c prior-knowledge mode must not answer HTTP/1 requests: {text}"
    );
    let health = h2_health(port).await.unwrap();
    assert_eq!(health["ready"], true);
    drop(h2c_server);
}

#[tokio::test]
async fn cli_serve_h2c_search_cancel_real_h2_wire_oracle_and_mode_rejection() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let mut server = spawn_server(binary, &fx, port, &["--h2c-search-cancel"]);
    wait_h2_ready(&mut server, port).await;

    let (status, search) = h2_request_json(
        port,
        &format!("/api/v1/search?q=order_needle&snapshot_id={}", fx.snapshot),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "{search}");
    let hits = search["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0]["path"], "src/a.c");
    assert_eq!(hits[0]["start_line"], 0);
    assert_eq!(hits[0]["start_character"], 4);
    assert_eq!(hits[1]["start_line"], 1);
    assert_eq!(hits[1]["start_character"], 4);

    // File recovery on the same h2c production server.
    let (status, file) = h2_request_json(
        port,
        &format!("/api/v1/file?path=src/a.c&snapshot_id={}", fx.snapshot),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "{file}");
    assert_eq!(file["snapshot_id"], fx.snapshot);
    assert_eq!(
        file["lines"],
        json!([
            "int order_needle_a(void) { return 0; }",
            "int order_needle_b(void) { return 1; }",
            ""
        ])
    );

    // Wrong protocol on h2c mode: raw HTTP/1 gets no HTTP/1 200 response.
    let mut tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    tcp.write_all(
        format!(
            "GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        )
        .as_bytes(),
    )
    .unwrap();
    let mut raw = Vec::new();
    let _ = tcp.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw);
    assert!(!text.contains("HTTP/1.1 200"), "{text}");
    drop(server);

    // Default HTTP/1 mode still works and rejects h2c prior-knowledge.
    let port = free_port();
    let mut default_server = spawn_server(binary, &fx, port, &[]);
    wait_http1_ready(&mut default_server, port);
    let deadline = Instant::now() + Duration::from_secs(3);
    let rejected = loop {
        let attempt = tokio::time::timeout(
            Duration::from_secs(1),
            h2_request_json(port, "/api/v1/health"),
        )
        .await;
        if let Ok(Ok((200, _))) = attempt {
            break false;
        }
        if Instant::now() >= deadline {
            break true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert!(
        rejected,
        "default HTTP/1 mode must reject HTTP/2 prior knowledge"
    );
}
