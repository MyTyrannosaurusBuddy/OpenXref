//! HTTP contract tests for the loopback-opt-in paged file-history adapter (#84).

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use xref_index::history::{
    open_file_history_session_for_snapshot, recent_file_history_for_snapshot, FileHistoryPage,
    FileHistorySessionOptions,
};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;

use xref_server::FileHistoryPagesOptions;

const TARGET: &str = "src/中文 空格%字面 file.c";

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
    git(root, &["config", "user.email", "http-pages@example.com"]);
    git(root, &["config", "user.name", "HTTP Pages Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn build_generation(root: &Path, index: &Path) -> String {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "test fixture expects a published generation");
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

struct Fixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    index: PathBuf,
    generation: String,
    manifest: Value,
    commits: Vec<String>,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    let mut commits = Vec::new();
    write(&repo, "other.txt", "prelude\n");
    commits.push(commit_all(&repo, "prelude non-hit"));
    write(&repo, TARGET, "v1\n");
    commits.push(commit_all(&repo, "A add target"));
    write(&repo, "other.txt", "other b\n");
    commits.push(commit_all(&repo, "B other only"));
    write(&repo, TARGET, "v2\n");
    commits.push(commit_all(&repo, "C edit target"));
    write(&repo, "other.txt", "other d\n");
    commits.push(commit_all(&repo, "D other only"));
    write(&repo, TARGET, "v3\n");
    commits.push(commit_all(&repo, "E edit target"));
    let generation = build_generation(&repo, &index);
    let manifest = read_manifest(&index, &generation);
    Fixture {
        _tmp: tmp,
        repo,
        index,
        generation,
        manifest,
        commits,
    }
}

fn advance_current_and_dirty(fx: &Fixture) -> (String, String) {
    write(&fx.repo, TARGET, "v4 after pinned session\n");
    let newer = commit_all(&fx.repo, "F after pinned snapshot");
    let newer_generation = build_generation(&fx.repo, &fx.index);
    assert_ne!(newer_generation, fx.generation);
    write(&fx.repo, TARGET, "dirty live worktree\n");
    write(&fx.repo, "untracked.txt", "untracked\n");
    (newer, newer_generation)
}

fn app_with_pages(
    index: &Path,
    generation: Option<&str>,
    root: Option<PathBuf>,
    pages: Option<FileHistoryPagesOptions>,
) -> (axum::Router, String) {
    let pool = match generation {
        Some(generation) => SearcherPool::open_generation(index, generation, 2).unwrap(),
        None => SearcherPool::open(index, 2).unwrap(),
    };
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers_and_file_history_pages(
        pool,
        None,
        2,
        Vec::new(),
        root,
        pages,
    );
    (app, snapshot)
}

fn enabled_pages() -> Option<FileHistoryPagesOptions> {
    Some(FileHistoryPagesOptions::default())
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let res = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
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
        .set_read_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(15)))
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

fn initial_uri(snapshot: &str, path: &str, page_size: Option<usize>) -> String {
    let mut uri = format!(
        "/api/v1/file/history/pages?snapshot_id={snapshot}&path={}",
        query_encode(path)
    );
    if let Some(size) = page_size {
        uri.push_str(&format!("&page_size={size}"));
    }
    uri
}

fn token_uri(token: &str) -> String {
    format!(
        "/api/v1/file/history/pages?page_token={}",
        query_encode(token)
    )
}

fn expected_page_json(
    page: &FileHistoryPage,
    snapshot_id: &str,
    next_page_token: Option<&str>,
) -> Value {
    json!({
        "snapshot_id": snapshot_id,
        "recorded_commit": page.recorded_commit,
        "path": page.path,
        "page_size": page.page_size,
        "max_commits_scanned": page.max_commits_scanned,
        "max_output_bytes": page.max_output_bytes,
        "entries": serde_json::to_value(&page.entries).unwrap(),
        "commits_scanned": page.commits_scanned,
        "output_bytes": page.output_bytes,
        "has_next": page.has_next,
        "range_exhausted": page.range_exhausted,
        "complete": page.complete,
        "truncated": page.truncated,
        "shallow": page.shallow,
        "renames_followed": page.renames_followed,
        "rename_boundary_note": page.rename_boundary_note,
        "incomplete_reasons": page
            .incomplete_reasons
            .iter()
            .map(|reason| reason.as_str())
            .collect::<Vec<_>>(),
        "next_page_token": next_page_token,
    })
}

fn library_pages(
    repo: &Path,
    manifest: &Value,
    path: &str,
    options: FileHistorySessionOptions,
    page_size: usize,
) -> Vec<FileHistoryPage> {
    let mut session =
        open_file_history_session_for_snapshot(repo, manifest, path, options).unwrap();
    let mut pages = Vec::new();
    loop {
        let page = session.next_page(page_size).unwrap();
        let more = page.has_next;
        pages.push(page);
        if !more {
            break;
        }
    }
    pages
}

fn flip_last_hex(token: &str) -> String {
    let mut chars: Vec<char> = token.chars().collect();
    let last = chars.last_mut().unwrap();
    *last = if *last == '0' { '1' } else { '0' };
    chars.into_iter().collect()
}

fn replace_sid_with_zeros(token: &str) -> String {
    let parts: Vec<&str> = token.split(':').collect();
    format!("{}:{}:{}:{}", parts[0], "0".repeat(32), parts[2], parts[3])
}

#[tokio::test]
async fn file_history_pages_disabled_opt_in_capabilities_and_strict_query_encoding() {
    let fx = fixture();
    let fixed_root = Some(fx.repo.clone());

    // Disabled by default: typed unavailable and capabilities feature false.
    let (disabled, disabled_snap) =
        app_with_pages(&fx.index, Some(&fx.generation), fixed_root.clone(), None);
    assert_eq!(disabled_snap, fx.generation);
    let (status, error) = get(&disabled, &initial_uri(&disabled_snap, TARGET, Some(1))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "file_history_pages_unavailable");
    assert_eq!(error["retryable"], false);
    let (status, caps) = get(&disabled, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(caps["features"]["file_history_pages"], false);
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value == "/api/v1/file/history/pages"));
    assert_eq!(caps["limits"]["history_pages_page_size_default"], 20);
    assert_eq!(caps["limits"]["history_pages_page_size_max"], 100);
    assert_eq!(caps["limits"]["history_pages_max_active_sessions"], 32);
    assert_eq!(caps["limits"]["history_pages_idle_timeout_ms"], 300_000);
    assert_eq!(caps["limits"]["history_pages_max_lifetime_ms"], 1_800_000);
    assert_eq!(caps["limits"]["history_pages_commit_scan_limit"], 256);
    assert_eq!(caps["limits"]["history_pages_output_bytes_limit"], 262_144);

    // Enabled explicitly with default server options.
    let (app, snap) = app_with_pages(
        &fx.index,
        Some(&fx.generation),
        fixed_root.clone(),
        enabled_pages(),
    );
    let (status, caps) = get(&app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(caps["features"]["file_history_pages"], true);
    assert_eq!(caps["snapshot_id"], snap);

    // Existing one-shot /api/v1/file/history is unchanged and still works.
    let (status, one_shot) = get(
        &app,
        &format!(
            "/api/v1/file/history?snapshot_id={}&path={}",
            snap,
            query_encode(TARGET)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{one_shot}");
    assert_eq!(one_shot["snapshot_id"], snap);
    assert_eq!(one_shot["complete"], true);
    assert_eq!(one_shot["entries"].as_array().unwrap().len(), 3);
    assert!(one_shot.get("next_page_token").is_none());

    // Strict initial query validation: missing/empty required fields,
    // malformed page sizes, unknown/budget/root/commit/revision params,
    // duplicate keys, malformed percent encoding and invalid UTF-8 are 400.
    let base = initial_uri(&snap, TARGET, None);
    let bad_uris = vec![
        "/api/v1/file/history/pages".to_string(),
        format!("/api/v1/file/history/pages?path={}", query_encode(TARGET)),
        format!("/api/v1/file/history/pages?snapshot_id={snap}"),
        format!(
            "/api/v1/file/history/pages?snapshot_id=&path={}",
            query_encode(TARGET)
        ),
        format!("/api/v1/file/history/pages?snapshot_id={snap}&path="),
        format!("{base}&page_size=0"),
        format!("{base}&page_size=101"),
        format!("{base}&page_size=abc"),
        format!("{base}&page_size=-1"),
        format!("{base}&page_size=%2B1"),
        format!("{base}&page_size=1.0"),
        format!("{base}&limit=1"),
        format!("{base}&max_commits_scanned=1"),
        format!("{base}&max_output_bytes=1"),
        format!("{base}&repo={}", query_encode("/tmp/other")),
        format!("{base}&root={}", query_encode("/tmp/other")),
        format!("{base}&commit={}", fx.commits[0]),
        format!("{base}&revision=HEAD"),
        format!("{base}&cursor=abc"),
        format!("{base}&%6cimit=1"),
        format!("{base}&path={}", query_encode("other.txt")),
        format!("{base}&snapshot_id={snap}"),
        format!("{base}&bad=%ZZ"),
        format!("{base}&bad=%FF"),
        format!("{base}&%ZZ=1"),
        format!("{base}&%FF=1"),
        format!("{base}&path=src%2F%E4%B8%AD%E6%96%87&path=other.txt"),
        format!("{base}&page_size=1&page_size=2"),
        format!("{base}&snapshot_id={snap}&snapshot_id={snap}"),
        format!("{base}&page_token="),
        format!(
            "{base}&page_token=fhp1:00000000000000000000000000000000:1:{}",
            "0".repeat(64)
        ),
        token_uri("not-a-token").replace("?page_token=", "?page_token=1&page_token="),
    ];
    for uri in bad_uris {
        let (status, error) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {error}");
        assert_eq!(error["code"], "bad_request", "{uri}: {error}");
        assert_eq!(error["retryable"], false);
    }

    // Wrong pin/path errors stay typed; literal percent/unicode path decodes
    // once and works with page_size=100.
    let (status, error) = get(&app, &initial_uri(&fx.commits[0], TARGET, Some(1))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "snapshot_mismatch");
    let (status, error) = get(&app, &initial_uri(&snap, "../escape", Some(1))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["code"], "bad_request");
    let (status, error) = get(&app, &initial_uri(&snap, "src/missing.c", Some(1))).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["code"], "not_found");
    let (status, body) = get(&app, &initial_uri(&snap, TARGET, Some(100))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["entries"].as_array().unwrap().len(), 3);
    assert_eq!(body["complete"], true);
    assert_eq!(body["next_page_token"], Value::Null);

    // Valid token creation, continuation whitelist, malformed/altered/unknown
    // tokens, and duplicate consumed-token conflict.
    let (status, first) = get(&app, &initial_uri(&snap, TARGET, Some(1))).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let token1 = first["next_page_token"].as_str().unwrap().to_string();
    assert!(token1.starts_with("fhp1:"));
    for bad in [
        format!("{}&snapshot_id={snap}", token_uri(&token1)),
        format!("{}&path={}", token_uri(&token1), query_encode(TARGET)),
        token_uri(&format!("{token1}&page_size=1")),
        token_uri(""),
        token_uri("fhp1:bad:1:0000"),
        token_uri(&flip_last_hex(&token1)),
    ] {
        let (status, error) = get(&app, &bad).await;
        if bad.contains("page_size=1") || bad.contains("snapshot_id=") || bad.contains("path=") {
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {error}");
            assert_eq!(error["code"], "bad_request", "{bad}: {error}");
        } else if bad == token_uri(&flip_last_hex(&token1)) {
            assert_eq!(status, StatusCode::CONFLICT, "{bad}: {error}");
            assert_eq!(
                error["code"], "file_history_page_mismatch",
                "{bad}: {error}"
            );
        } else {
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {error}");
            assert_eq!(error["code"], "invalid_page_token", "{bad}: {error}");
        }
    }
    let (status, error) = get(&app, &token_uri(&replace_sid_with_zeros(&token1))).await;
    assert_eq!(status, StatusCode::GONE, "{error}");
    assert_eq!(error["code"], "file_history_page_unavailable");

    let (status, second) = get(&app, &token_uri(&token1)).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert!(second["has_next"].as_bool().unwrap());
    let token2 = second["next_page_token"].as_str().unwrap().to_string();
    let (status, error) = get(&app, &token_uri(&token1)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "file_history_page_conflict");
    let (status, third) = get(&app, &token_uri(&token2)).await;
    assert_eq!(status, StatusCode::OK, "{third}");
    assert!(third["has_next"].as_bool().unwrap());
    let token3 = third["next_page_token"].as_str().unwrap().to_string();
    let (status, fourth) = get(&app, &token_uri(&token3)).await;
    assert_eq!(status, StatusCode::OK, "{fourth}");
    assert_eq!(fourth["has_next"], false);
    assert_eq!(fourth["complete"], true);
    assert_eq!(fourth["next_page_token"], Value::Null);
    let (status, error) = get(&app, &token_uri(&token3)).await;
    assert_eq!(status, StatusCode::GONE, "{error}");
    assert_eq!(error["code"], "file_history_page_unavailable");
}

#[tokio::test]
async fn file_history_pages_pin_compare_keeps_raw_pin_byte_literal_and_priority() {
    let fx = fixture();

    // Wrong/padded non-empty pins are compared byte-literally and rejected
    // before root/Git access: configure a non-Git authorized root, where the
    // exact valid pin would instead reach root validation.
    let non_git_root = fx.index.parent().unwrap().join("non-git-root");
    fs::create_dir_all(&non_git_root).unwrap();
    let (root_app, snap) = app_with_pages(
        &fx.index,
        Some(&fx.generation),
        Some(non_git_root),
        enabled_pages(),
    );
    assert_eq!(snap, fx.generation);
    for wrapped in [
        format!(" {snap}"),
        format!("{snap} "),
        format!(" {snap} "),
        format!("\t{snap}\t"),
        format!("\u{00a0}{snap}\u{00a0}"),
        fx.commits[0].clone(),
    ] {
        for path in [TARGET, "src/missing.c"] {
            let uri = format!(
                "/api/v1/file/history/pages?snapshot_id={}&path={}&page_size=1",
                query_encode(&wrapped),
                query_encode(path)
            );
            let (status, error) = get(&root_app, &uri).await;
            assert_eq!(status, StatusCode::CONFLICT, "{wrapped:?} {path}: {error}");
            assert_eq!(error["code"], "snapshot_mismatch", "{wrapped:?} {path}");
            assert_eq!(error["retryable"], false);
            assert!(error.get("entries").is_none());
        }
    }
    for blank in ["", " ", "\t", "\u{00a0}"] {
        let uri = format!(
            "/api/v1/file/history/pages?snapshot_id={}&path={}&page_size=1",
            query_encode(blank),
            query_encode(TARGET)
        );
        let (status, error) = get(&root_app, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{blank:?}: {error}");
        assert_eq!(error["code"], "bad_request");
    }
    let (status, error) = get(&root_app, &initial_uri(&snap, TARGET, Some(1))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "history_repository_unavailable");

    // With a valid root and max_active_sessions=1, wrong/padded pins must not
    // reserve capacity or open a session: the next exact valid initial page
    // succeeds, and only then is the single slot occupied.
    let options = FileHistoryPagesOptions {
        max_active_sessions: 1,
        ..Default::default()
    };
    let (capacity_app, cap_snap) = app_with_pages(
        &fx.index,
        Some(&fx.generation),
        Some(fx.repo.clone()),
        Some(options),
    );
    assert_eq!(cap_snap, fx.generation);
    for wrapped in [
        format!(" {cap_snap}"),
        format!("{cap_snap} "),
        format!("\t{cap_snap}\t"),
    ] {
        let uri = format!(
            "/api/v1/file/history/pages?snapshot_id={}&path={}&page_size=1",
            query_encode(&wrapped),
            query_encode(TARGET)
        );
        let (status, error) = get(&capacity_app, &uri).await;
        assert_eq!(status, StatusCode::CONFLICT, "{wrapped:?}: {error}");
        assert_eq!(error["code"], "snapshot_mismatch");
    }
    let (status, first) = get(&capacity_app, &initial_uri(&cap_snap, TARGET, Some(1))).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["snapshot_id"], cap_snap);
    assert_eq!(first["has_next"], true);
    let (status, error) = get(&capacity_app, &initial_uri(&cap_snap, TARGET, Some(1))).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{error}");
    assert_eq!(error["code"], "file_history_pages_capacity_reached");
}

#[tokio::test]
async fn file_history_pages_match_library_oracle_for_single_and_multi_pages_and_original_pin() {
    let fx = fixture();
    let (app, snap) = app_with_pages(
        &fx.index,
        Some(&fx.generation),
        Some(fx.repo.clone()),
        enabled_pages(),
    );
    assert_eq!(snap, fx.generation);
    let one_shot =
        recent_file_history_for_snapshot(&fx.repo, &fx.manifest, TARGET, Default::default())
            .unwrap();
    assert!(one_shot.complete);
    let one_shot_entries = serde_json::to_value(&one_shot.entries).unwrap();
    assert_eq!(one_shot_entries.as_array().unwrap().len(), 3);

    let mut mutated = false;
    for page_size in [1usize, 3, 4] {
        let expected_pages = library_pages(
            &fx.repo,
            &fx.manifest,
            TARGET,
            FileHistorySessionOptions::default(),
            page_size,
        );
        let mut token: Option<String> = None;
        let mut consumed_tokens: Vec<String> = Vec::new();
        let mut all_entries: Vec<Value> = Vec::new();
        for (index, expected) in expected_pages.iter().enumerate() {
            let uri = match &token {
                Some(token) => token_uri(token),
                None => initial_uri(&snap, TARGET, Some(page_size)),
            };
            let (status, body) = get(&app, &uri).await;
            assert_eq!(
                status,
                StatusCode::OK,
                "page_size={page_size} page={index}: {body}"
            );
            let next_token = body["next_page_token"].as_str().map(str::to_string);
            assert_eq!(
                next_token.is_some(),
                expected.has_next,
                "page_size={page_size} page={index}: token presence must equal has_next"
            );
            assert_eq!(
                body,
                expected_page_json(expected, &snap, next_token.as_deref()),
                "page_size={page_size} page={index}: response must match #83 library page field-by-field"
            );
            if let Some(next) = &next_token {
                assert!(next.starts_with("fhp1:"));
                assert_ne!(next, token.as_ref().unwrap_or(&String::new()));
            }
            all_entries.extend(body["entries"].as_array().unwrap().iter().cloned());

            // A consumed non-terminal token must be rejected explicitly and
            // must not consume the next page; the current token still works.
            if let Some(current) = &token {
                if index == 1 {
                    let (status, error) = get(&app, &token_uri(current)).await;
                    if next_token.is_some() {
                        assert_eq!(status, StatusCode::CONFLICT, "{error}");
                        assert_eq!(error["code"], "file_history_page_conflict");
                    } else {
                        // page_size=3 page 2 is terminal: the token was
                        // consumed by the terminal page and the session was
                        // cleaned up, so replay is explicit 410 unavailable.
                        assert_eq!(status, StatusCode::GONE, "{error}");
                        assert_eq!(error["code"], "file_history_page_unavailable");
                    }
                }
                consumed_tokens.push(current.clone());
            }

            // After page 1 of page_size=1, publish a newer generation, move
            // CURRENT, advance HEAD and dirty the worktree; the pinned server
            // and already-created session must still read only the old pin.
            if page_size == 1 && index == 0 && !mutated {
                let (newer, newer_gen) = advance_current_and_dirty(&fx);
                assert_ne!(newer_gen, fx.generation);
                assert_eq!(
                    fs::read_to_string(fx.index.join("CURRENT")).unwrap().trim(),
                    newer_gen
                );
                let (status, caps) = get(&app, "/api/v1/capabilities").await;
                assert_eq!(status, StatusCode::OK);
                assert_eq!(caps["snapshot_id"], snap);
                // The one-shot route on the same serving pool is also pinned.
                let (status, old_one_shot) = get(
                    &app,
                    &format!(
                        "/api/v1/file/history?snapshot_id={}&path={}",
                        snap,
                        query_encode(TARGET)
                    ),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{old_one_shot}");
                assert_eq!(old_one_shot["snapshot_id"], snap);
                assert_eq!(old_one_shot["entries"], one_shot_entries);
                assert!(!serde_json::to_string(&old_one_shot)
                    .unwrap()
                    .contains(&newer));
                mutated = true;
            }

            token = next_token;
            if token.is_none() {
                assert_eq!(index + 1, expected_pages.len());
            }
        }
        assert_eq!(
            Value::Array(all_entries),
            one_shot_entries,
            "page_size={page_size}"
        );
        if let Some(last_token) = consumed_tokens.last() {
            // `last_token` for page_size=1 was the page-3 token consumed by
            // the final terminal page; the session is cleaned up -> 410.
            let (status, error) = get(&app, &token_uri(last_token)).await;
            assert_eq!(status, StatusCode::GONE, "{error}");
            assert_eq!(error["code"], "file_history_page_unavailable");
        }
    }

    // Re-read the oracle after CURRENT moved and the worktree became dirty;
    // the fixed #83 manifest still produces the same entries.
    let after =
        recent_file_history_for_snapshot(&fx.repo, &fx.manifest, TARGET, Default::default())
            .unwrap();
    assert_eq!(
        serde_json::to_value(&after.entries).unwrap(),
        one_shot_entries
    );
    assert!(after.complete);
}

#[tokio::test]
async fn file_history_pages_scan_cap_output_cap_and_shallow_are_explicit_and_cleaned() {
    let fx = fixture();

    // Scan cap: bounded sequence is E,D,C with older ancestry hidden. Page 1
    // is a normal next-page state; page 2 reaches the bounded end with scan
    // partial, no token and session cleanup.
    let scan_options = FileHistoryPagesOptions {
        max_commits_scanned: 3,
        ..Default::default()
    };
    let (scan_app, snap) = app_with_pages(
        &fx.index,
        Some(&fx.generation),
        Some(fx.repo.clone()),
        Some(scan_options),
    );
    let (status, caps) = get(&scan_app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(caps["limits"]["history_pages_commit_scan_limit"], 3);
    let expected_scan_pages = library_pages(
        &fx.repo,
        &fx.manifest,
        TARGET,
        FileHistorySessionOptions {
            max_commits_scanned: 3,
            ..Default::default()
        },
        1,
    );
    assert_eq!(expected_scan_pages.len(), 2);
    assert!(expected_scan_pages[0].has_next);
    assert!(!expected_scan_pages[1].has_next);
    assert!(expected_scan_pages[1].truncated);
    assert!(!expected_scan_pages[1].complete);
    assert_eq!(
        expected_scan_pages[1]
            .incomplete_reasons
            .iter()
            .map(|reason| reason.as_str())
            .collect::<Vec<_>>(),
        vec!["commit_scan_limit_reached"]
    );
    let (status, page1) = get(&scan_app, &initial_uri(&snap, TARGET, Some(1))).await;
    assert_eq!(status, StatusCode::OK, "{page1}");
    let token1 = page1["next_page_token"].as_str().unwrap().to_string();
    assert_eq!(
        page1,
        expected_page_json(&expected_scan_pages[0], &snap, Some(&token1))
    );
    let (status, page2) = get(&scan_app, &token_uri(&token1)).await;
    assert_eq!(status, StatusCode::OK, "{page2}");
    assert_eq!(
        page2,
        expected_page_json(&expected_scan_pages[1], &snap, None)
    );
    assert_eq!(page2["has_next"], false);
    assert_eq!(page2["range_exhausted"], false);
    assert_eq!(page2["complete"], false);
    assert_eq!(page2["truncated"], true);
    assert_eq!(
        page2["incomplete_reasons"],
        json!(["commit_scan_limit_reached"])
    );
    assert_eq!(page2["next_page_token"], Value::Null);
    let (status, error) = get(&scan_app, &token_uri(&token1)).await;
    assert_eq!(status, StatusCode::GONE, "{error}");
    assert_eq!(error["code"], "file_history_page_unavailable");

    // Output byte cap: 1 byte cannot fit the first entry; still 200 partial
    // with empty entries, never an empty complete page, and cleaned up.
    let output_options = FileHistoryPagesOptions {
        max_output_bytes: 1,
        ..Default::default()
    };
    let (output_app, snap) = app_with_pages(
        &fx.index,
        Some(&fx.generation),
        Some(fx.repo.clone()),
        Some(output_options),
    );
    let expected_output_pages = library_pages(
        &fx.repo,
        &fx.manifest,
        TARGET,
        FileHistorySessionOptions {
            max_output_bytes: 1,
            ..Default::default()
        },
        1,
    );
    assert_eq!(expected_output_pages.len(), 1);
    let (status, output_page) = get(&output_app, &initial_uri(&snap, TARGET, Some(1))).await;
    assert_eq!(status, StatusCode::OK, "{output_page}");
    assert_eq!(
        output_page,
        expected_page_json(&expected_output_pages[0], &snap, None)
    );
    assert_eq!(output_page["entries"], json!([]));
    assert_eq!(output_page["output_bytes"], 0);
    assert_eq!(output_page["has_next"], false);
    assert_eq!(output_page["complete"], false);
    assert_eq!(output_page["truncated"], true);
    assert_eq!(
        output_page["incomplete_reasons"],
        json!(["output_byte_limit_reached"])
    );
    assert_eq!(output_page["next_page_token"], Value::Null);

    // Shallow repository: every page is explicit partial without being
    // truncated; final page is not complete and has no token.
    let shallow_tmp = tempfile::tempdir().unwrap();
    let shallow_repo = shallow_tmp.path().join("repo");
    let shallow_index = shallow_tmp.path().join("index");
    init_repo(&shallow_repo);
    write(&shallow_repo, TARGET, "shallow v1\n");
    commit_all(&shallow_repo, "shallow A");
    write(&shallow_repo, TARGET, "shallow v2\n");
    let boundary = commit_all(&shallow_repo, "shallow B");
    write(&shallow_repo, "other.txt", "other c\n");
    let _shallow_head = commit_all(&shallow_repo, "shallow C");
    fs::write(
        shallow_repo.join(".git").join("shallow"),
        format!("{boundary}\n"),
    )
    .unwrap();
    let shallow_gen = build_generation(&shallow_repo, &shallow_index);
    let shallow_manifest = read_manifest(&shallow_index, &shallow_gen);
    let (shallow_app, shallow_snap) = app_with_pages(
        &shallow_index,
        Some(&shallow_gen),
        Some(shallow_repo.clone()),
        enabled_pages(),
    );
    let expected_shallow_pages = library_pages(
        &shallow_repo,
        &shallow_manifest,
        TARGET,
        FileHistorySessionOptions::default(),
        1,
    );
    assert!(!expected_shallow_pages.is_empty());
    for page in &expected_shallow_pages {
        assert!(page.shallow);
        assert!(!page.complete);
        assert!(!page.truncated);
        assert_eq!(
            page.incomplete_reasons
                .iter()
                .map(|reason| reason.as_str())
                .collect::<Vec<_>>(),
            vec!["shallow_repository"]
        );
    }
    let (status, shallow_page1) =
        get(&shallow_app, &initial_uri(&shallow_snap, TARGET, Some(1))).await;
    assert_eq!(status, StatusCode::OK, "{shallow_page1}");
    let token = shallow_page1["next_page_token"]
        .as_str()
        .map(str::to_string);
    assert_eq!(
        shallow_page1,
        expected_page_json(&expected_shallow_pages[0], &shallow_snap, token.as_deref())
    );
    let mut token = token;
    for expected in expected_shallow_pages.iter().skip(1) {
        let current = token.as_ref().expect("active shallow session token");
        let (status, body) = get(&shallow_app, &token_uri(current)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let next = body["next_page_token"].as_str().map(str::to_string);
        assert_eq!(
            body,
            expected_page_json(expected, &shallow_snap, next.as_deref())
        );
        token = next;
    }
    assert!(token.is_none());
    assert_eq!(shallow_page1["shallow"], true);
    assert_eq!(shallow_page1["complete"], false);
    assert_eq!(shallow_page1["truncated"], false);
    assert_eq!(
        shallow_page1["incomplete_reasons"],
        json!(["shallow_repository"])
    );
}

#[tokio::test]
async fn file_history_pages_missing_object_failure_is_typed_and_cleans_session() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, TARGET, "v1\n");
    let c1 = commit_all(&repo, "c1 oldest target");
    write(&repo, TARGET, "v2\n");
    let _c2 = commit_all(&repo, "c2 target");
    write(&repo, "other.txt", "other\n");
    let _c3 = commit_all(&repo, "c3 other");
    write(&repo, TARGET, "v3\n");
    let _c4 = commit_all(&repo, "c4 target");
    let generation = build_generation(&repo, &index);
    let (app, snap) = app_with_pages(
        &index,
        Some(&generation),
        Some(repo.clone()),
        enabled_pages(),
    );
    // Page size 2: c4 hit + c3 non-hit + c2 hit fills page 1; c1 remains.
    let (status, page1) = get(&app, &initial_uri(&snap, TARGET, Some(2))).await;
    assert_eq!(status, StatusCode::OK, "{page1}");
    assert_eq!(page1["entries"].as_array().unwrap().len(), 2);
    assert_eq!(page1["has_next"], true);
    let token = page1["next_page_token"].as_str().unwrap().to_string();
    let object = repo
        .join(".git")
        .join("objects")
        .join(&c1[..2])
        .join(&c1[2..]);
    assert!(object.is_file(), "expected loose oldest commit object");
    fs::remove_file(&object).unwrap();
    let (status, error) = get(&app, &token_uri(&token)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "history_object_missing");
    assert_eq!(error["retryable"], false);
    assert!(error.get("entries").is_none());
    assert!(error.get("complete").is_none());
    // Failure cleaned the session; replaying the same token cannot produce an
    // empty successful page or complete=true.
    let (status, retry) = get(&app, &token_uri(&token)).await;
    assert_eq!(status, StatusCode::GONE, "{retry}");
    assert_eq!(retry["code"], "file_history_page_unavailable");
    assert_eq!(retry["retryable"], false);
}

#[tokio::test]
async fn file_history_pages_expiry_capacity_and_terminal_cleanup_use_injected_clock() {
    let fx = fixture();
    let clock = Arc::new(AtomicU64::new(1000));
    let clock_for_options = Arc::clone(&clock);
    let options = FileHistoryPagesOptions {
        max_active_sessions: 2,
        idle_timeout_ms: 100,
        max_lifetime_ms: 180,
        now_ms: Some(Arc::new(move || clock_for_options.load(Ordering::SeqCst))),
        ..Default::default()
    };
    let (app, snap) = app_with_pages(
        &fx.index,
        Some(&fx.generation),
        Some(fx.repo.clone()),
        Some(options),
    );
    let (status, caps) = get(&app, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(caps["limits"]["history_pages_max_active_sessions"], 2);
    assert_eq!(caps["limits"]["history_pages_idle_timeout_ms"], 100);
    assert_eq!(caps["limits"]["history_pages_max_lifetime_ms"], 180);

    // t=1000: two active sessions fill capacity; third initial is a stable
    // typed 429 rejection (repeated deterministically, no page/Git action).
    let (status, a1) = get(&app, &initial_uri(&snap, TARGET, Some(1))).await;
    assert_eq!(status, StatusCode::OK, "{a1}");
    let a1_token = a1["next_page_token"].as_str().unwrap().to_string();
    let (status, b1) = get(&app, &initial_uri(&snap, TARGET, Some(1))).await;
    assert_eq!(status, StatusCode::OK, "{b1}");
    let b1_token = b1["next_page_token"].as_str().unwrap().to_string();
    for _ in 0..2 {
        let (status, error) = get(&app, &initial_uri(&snap, TARGET, Some(1))).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{error}");
        assert_eq!(error["code"], "file_history_pages_capacity_reached");
        assert_eq!(error["retryable"], false);
        assert!(error.get("entries").is_none());
    }

    // t=1050: refresh A (idle 50 < 100); its old token is now consumed.
    clock.store(1050, Ordering::SeqCst);
    let (status, a2) = get(&app, &token_uri(&a1_token)).await;
    assert_eq!(status, StatusCode::OK, "{a2}");
    let a2_token = a2["next_page_token"].as_str().unwrap().to_string();
    let (status, error) = get(&app, &token_uri(&a1_token)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "file_history_page_conflict");

    // t=1100: B has been idle for 100ms -> expired/unavailable and its slot
    // is freed, so a new initial session C succeeds.
    clock.store(1100, Ordering::SeqCst);
    let (status, error) = get(&app, &token_uri(&b1_token)).await;
    assert_eq!(status, StatusCode::GONE, "{error}");
    assert_eq!(error["code"], "file_history_page_unavailable");
    let (status, c1) = get(&app, &initial_uri(&snap, TARGET, Some(1))).await;
    assert_eq!(status, StatusCode::OK, "{c1}");
    let c1_token = c1["next_page_token"].as_str().unwrap().to_string();

    // t=1150: refresh C; t=1200: A idle 150ms -> expired even though it is
    // within max_lifetime (200ms < 180? no: idle check expires it here).
    clock.store(1150, Ordering::SeqCst);
    let (status, c2) = get(&app, &token_uri(&c1_token)).await;
    assert_eq!(status, StatusCode::OK, "{c2}");
    let c2_token = c2["next_page_token"].as_str().unwrap().to_string();
    clock.store(1200, Ordering::SeqCst);
    let (status, error) = get(&app, &token_uri(&a2_token)).await;
    assert_eq!(status, StatusCode::GONE, "{error}");
    assert_eq!(error["code"], "file_history_page_unavailable");

    // Keep C's idle time low with a refresh at t=1240 (lifetime 140 < 180,
    // idle 90 < 100); at t=1300 max_lifetime 200 >= 180 expires it despite
    // idle 60 < 100.
    clock.store(1240, Ordering::SeqCst);
    let (status, c3) = get(&app, &token_uri(&c2_token)).await;
    assert_eq!(status, StatusCode::OK, "{c3}");
    let c3_token = c3["next_page_token"].as_str().unwrap().to_string();
    clock.store(1300, Ordering::SeqCst);
    let (status, error) = get(&app, &token_uri(&c3_token)).await;
    assert_eq!(status, StatusCode::GONE, "{error}");
    assert_eq!(error["code"], "file_history_page_unavailable");

    // Terminal cleanup frees capacity even with max_active_sessions=1.
    let cleanup_clock = Arc::new(AtomicU64::new(5000));
    let cleanup_clock_options = Arc::clone(&cleanup_clock);
    let cleanup_options = FileHistoryPagesOptions {
        max_active_sessions: 1,
        idle_timeout_ms: 5_000,
        max_lifetime_ms: 10_000,
        now_ms: Some(Arc::new(move || {
            cleanup_clock_options.load(Ordering::SeqCst)
        })),
        ..Default::default()
    };
    let (cleanup_app, cleanup_snap) = app_with_pages(
        &fx.index,
        Some(&fx.generation),
        Some(fx.repo.clone()),
        Some(cleanup_options),
    );
    let (status, active) = get(&cleanup_app, &initial_uri(&cleanup_snap, TARGET, Some(1))).await;
    assert_eq!(status, StatusCode::OK, "{active}");
    let active_token = active["next_page_token"].as_str().unwrap().to_string();
    let (status, error) = get(&cleanup_app, &initial_uri(&cleanup_snap, TARGET, Some(1))).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{error}");
    assert_eq!(error["code"], "file_history_pages_capacity_reached");
    // Drive the active session to its terminal empty page; the token before
    // that page is consumed by the terminal response and no new token is set.
    let (status, mut current) = get(&cleanup_app, &token_uri(&active_token)).await;
    assert_eq!(status, StatusCode::OK, "{current}");
    loop {
        assert!(current["has_next"].as_bool().unwrap());
        let token = current["next_page_token"].as_str().unwrap().to_string();
        let (status, next) = get(&cleanup_app, &token_uri(&token)).await;
        assert_eq!(status, StatusCode::OK, "{next}");
        if !next["has_next"].as_bool().unwrap() {
            assert_eq!(next["next_page_token"], Value::Null);
            break;
        }
        current = next;
    }
    // Terminal cleanup freed the single slot for a new initial session.
    let (status, fresh) = get(&cleanup_app, &initial_uri(&cleanup_snap, TARGET, Some(100))).await;
    assert_eq!(status, StatusCode::OK, "{fresh}");
    assert_eq!(fresh["complete"], true);
    assert_eq!(fresh["next_page_token"], Value::Null);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn file_history_pages_head_is_405_allow_get_without_side_effects_over_real_tcp() {
    let fx = fixture();
    let options = FileHistoryPagesOptions {
        max_active_sessions: 1,
        ..Default::default()
    };
    let (app, snap) = app_with_pages(
        &fx.index,
        Some(&fx.generation),
        Some(fx.repo.clone()),
        Some(options),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let expected_pages = library_pages(
        &fx.repo,
        &fx.manifest,
        TARGET,
        FileHistorySessionOptions::default(),
        1,
    );

    // HEAD on first request: 405 + Allow: GET, no session/capacity side effect.
    let (status, headers, body) = raw_http(port, "HEAD", &initial_uri(&snap, TARGET, Some(1)));
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    // With max_active_sessions=1, if the HEAD had executed the GET handler and
    // created a session, this GET would be 429 capacity_reached.
    let (status, _, body) = raw_http(port, "GET", &initial_uri(&snap, TARGET, Some(1)));
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let page1: Value = serde_json::from_slice(&body).unwrap();
    let token1 = page1["next_page_token"].as_str().unwrap().to_string();
    assert_eq!(
        page1,
        expected_page_json(&expected_pages[0], &snap, Some(&token1))
    );

    // While the one capacity slot is occupied by the active session, HEAD on
    // a fresh initial request must still be handled by the zero-side-effect
    // HEAD rejector (405), not by the GET capacity path (429), and HEAD on a
    // live continuation token must not consume page 2 or the token.
    let (status, headers, _) = raw_http(port, "HEAD", &initial_uri(&snap, TARGET, Some(1)));
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    let (status, headers, body) = raw_http(port, "HEAD", &token_uri(&token1));
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());

    let (status, _, body) = raw_http(port, "GET", &token_uri(&token1));
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let page2: Value = serde_json::from_slice(&body).unwrap();
    let token2 = page2["next_page_token"].as_str().unwrap().to_string();
    assert_eq!(
        page2,
        expected_page_json(&expected_pages[1], &snap, Some(&token2))
    );
    let (status, _, body) = raw_http(port, "GET", &token_uri(&token2));
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let page3: Value = serde_json::from_slice(&body).unwrap();
    let token3 = page3["next_page_token"].as_str().unwrap().to_string();
    assert_eq!(
        page3,
        expected_page_json(&expected_pages[2], &snap, Some(&token3))
    );
    let (status, _, body) = raw_http(port, "GET", &token_uri(&token3));
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let page4: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(page4, expected_page_json(&expected_pages[3], &snap, None));
    let mut entries = Vec::new();
    for page in [&page1, &page2, &page3, &page4] {
        entries.extend(page["entries"].as_array().unwrap().iter().cloned());
    }
    let oracle =
        recent_file_history_for_snapshot(&fx.repo, &fx.manifest, TARGET, Default::default())
            .unwrap();
    assert_eq!(
        Value::Array(entries),
        serde_json::to_value(&oracle.entries).unwrap()
    );
    assert_eq!(page4["complete"], true);
    server.abort();
}

#[tokio::test]
async fn file_history_pages_idle_deadline_uses_completion_time_not_request_start() {
    let fx = fixture();
    let script = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from(
        vec![
            1000, 1000, // initial open: capacity reservation + session last_used
            1020, 1020, 1120, // page 2: lookup, post-lock check, completion
            1130, 1130, 1140, // page 3: immediate next request
        ],
    )));
    let script_for_options = Arc::clone(&script);
    let options = FileHistoryPagesOptions {
        idle_timeout_ms: 100,
        max_lifetime_ms: 10_000,
        now_ms: Some(Arc::new(move || {
            script_for_options
                .lock()
                .unwrap()
                .pop_front()
                .expect("scripted clock values")
        })),
        ..Default::default()
    };
    let (app, snap) = app_with_pages(
        &fx.index,
        Some(&fx.generation),
        Some(fx.repo.clone()),
        Some(options),
    );
    let (status, page1) = get(&app, &initial_uri(&snap, TARGET, Some(1))).await;
    assert_eq!(status, StatusCode::OK, "{page1}");
    let token1 = page1["next_page_token"].as_str().unwrap().to_string();

    // Page 2 starts at t=1020 (inside the 100ms idle window since 1000) and
    // completes at t=1120 (after the old idle deadline). The completion time
    // must become last_used_ms so the immediate next request at t=1130 works.
    let (status, page2) = get(&app, &token_uri(&token1)).await;
    assert_eq!(status, StatusCode::OK, "{page2}");
    assert_eq!(page2["has_next"], true);
    let token2 = page2["next_page_token"].as_str().unwrap().to_string();

    let (status, page3) = get(&app, &token_uri(&token2)).await;
    assert_eq!(status, StatusCode::OK, "{page3}");
    assert_eq!(page3["has_next"], true);
    assert!(page3["next_page_token"].is_string());
    assert!(script.lock().unwrap().is_empty());
}

#[tokio::test]
async fn file_history_pages_concurrent_duplicate_token_yields_one_page_and_one_conflict() {
    let fx = fixture();
    let (app, snap) = app_with_pages(
        &fx.index,
        Some(&fx.generation),
        Some(fx.repo.clone()),
        enabled_pages(),
    );
    let (status, page1) = get(&app, &initial_uri(&snap, TARGET, Some(1))).await;
    assert_eq!(status, StatusCode::OK, "{page1}");
    let token1 = page1["next_page_token"].as_str().unwrap().to_string();

    let app_a = app.clone();
    let app_b = app.clone();
    let uri_a = token_uri(&token1);
    let uri_b = uri_a.clone();
    let (first, second) = tokio::join!(async move { get(&app_a, &uri_a).await }, async move {
        get(&app_b, &uri_b).await
    });
    let results = [first, second];
    let mut success: Option<Value> = None;
    let mut conflicts = 0usize;
    for (status, body) in results {
        if status == StatusCode::OK {
            assert!(
                success.is_none(),
                "only one concurrent request may win: {body}"
            );
            success = Some(body);
        } else {
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
            assert_eq!(body["code"], "file_history_page_conflict");
            conflicts += 1;
        }
    }
    assert_eq!(conflicts, 1);
    let page2 = success.expect("one concurrent request must return page 2");
    assert_eq!(page2["has_next"], true);
    let token2 = page2["next_page_token"].as_str().unwrap().to_string();

    let (status, page3) = get(&app, &token_uri(&token2)).await;
    assert_eq!(status, StatusCode::OK, "{page3}");
    let token3 = page3["next_page_token"].as_str().unwrap().to_string();
    let (status, page4) = get(&app, &token_uri(&token3)).await;
    assert_eq!(status, StatusCode::OK, "{page4}");
    assert_eq!(page4["entries"], json!([]));
    assert_eq!(page4["has_next"], false);
    assert_eq!(page4["complete"], true);
    assert_eq!(page4["range_exhausted"], true);
    assert_eq!(page4["next_page_token"], Value::Null);

    let mut entries = Vec::new();
    for page in [&page1, &page2, &page3, &page4] {
        entries.extend(page["entries"].as_array().unwrap().iter().cloned());
    }
    let oracle =
        recent_file_history_for_snapshot(&fx.repo, &fx.manifest, TARGET, Default::default())
            .unwrap();
    assert_eq!(
        Value::Array(entries),
        serde_json::to_value(&oracle.entries).unwrap()
    );
    assert_eq!(oracle.entries.len(), 3);
}
