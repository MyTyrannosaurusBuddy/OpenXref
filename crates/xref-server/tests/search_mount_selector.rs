//! HTTP mount selector tests for GET /api/v1/search (#273).
//!
//! Real `.repo` multi-mount Git fixtures (duplicate project names, nested
//! parent/child mounts, same-prefix siblings, non-Git mount, Unicode/space/`+`/
//! `%` mounts), fixed commit SHAs, A/B pinned generations, raw `git show`
//! blob/content oracle, independent SQLite ownership checks, real TCP default
//! and opt-in retained fixed-generation routers, and typed error/decoding/
//! deadline/ownership regressions.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;
use xref_index::RetainedPoolRegistryOptions;
use xref_server::{
    retained_file_xref_history_refs_blame_search_router,
    retained_file_xref_history_refs_blame_search_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router as retained_context_batch_router,
    FileHistoryPagesOptions, RetainedService, RetainedServiceOptions,
};

const MOUNT_PARENT: &str = "a";
const MOUNT_NESTED: &str = "a/tools";
const MOUNT_SIBLING: &str = "a2";
const MOUNT_OTHER: &str = "b";
const MOUNT_NO_GIT: &str = "vendor dir+50% 空格";
const MOUNT_UNICODE: &str = "z target+100% 中文 空格";
const ALL_MOUNTS: [&str; 6] = [
    MOUNT_PARENT,
    MOUNT_NESTED,
    MOUNT_SIBLING,
    MOUNT_OTHER,
    MOUNT_NO_GIT,
    MOUNT_UNICODE,
];

// Fixed deterministic fixture SHAs (fixed identities, timestamps, branches,
// LF contents and core.autocrlf=false). Only the target mount changes A -> B.
const PARENT_INITIAL_SHA: &str = "1808a379f83aa54ce411843797f63b64ee16eaff";
const PARENT_A_SHA: &str = "44cf543983cafb5a5b39803cec0ed9cfed1960cc";
const NESTED_A_SHA: &str = "1e06ce55661e28ed97c0f83699ceac2809bbefbf";
const SIBLING_A_SHA: &str = "12310103b7392a53153b1a3ef0194dc6d857516e";
const OTHER_A_SHA: &str = "110a76d9d3642f4515f68f8045d7b6e1460423b8";
const TARGET_A_SHA: &str = "ac35322782998f02646494ae79cb85ed48a7b838";
const TARGET_B_SHA: &str = "abcd207d7b60d373ddca547ccba117589f3109fb";

const A_SAME: &str = "int mount_a(void) { return 11; } /* shared_needle */\nint mount_a_two(void) { return 12; } /* shared_needle */\nint mount_a_three(void) { return 13; } /* shared_needle */\nint mount_a_four(void) { return 14; } /* shared_needle */\n";
const A_TOOLS2: &str = "int mount_a_tools2(void) { return 15; } /* shared_needle */\n";
const NESTED_SAME: &str = "int mount_nested(void) { return 21; } /* shared_needle */\n";
const SIBLING_SAME: &str = "int mount_a2(void) { return 31; } /* shared_needle */\n";
const OTHER_SAME: &str = "int mount_b(void) { return 41; } /* shared_needle */\n";
const NOGIT_SAME: &str = "int mount_nogit(void) { return 51; } /* shared_needle */\n";
const NOGIT_LEAK: &str = "int mount_nogit_leak(void) { return 52; } /* shared_needle */\n";
const LOOSE_SAME: &str = "int loose(void) { return 61; } /* shared_needle */\n";
const TARGET_A_SAME: &str = "/* TARGET_A_MARKER shared_needle_alpha 1 */\nint target_a_one(void) { return 101; } /* shared_needle_beta 2 */\nint target_a_two(void) { return 102; } /* shared_needle_alpha 3 shared_needle_beta 4 */\nint target_a_three(void) { return 103; } /* shared_needle_gamma 5 */\nint target_a_four(void) { return 104; } /* shared_needle_omega 6 */\n";
const TARGET_A_SECOND: &str =
    "int target_second(void) { return 201; } /* shared_needle_second 7 */\n";
const TARGET_A_CRLF: &str =
    "标题 😀 shared_needle 中文\r\n第二行 😀😀 shared_needle end\r\nſhared_needle tail\r\n";
const TARGET_A_FOLD: &str = "ſhared_needle\n";
const TARGET_B_SAME: &str = "/* TARGET_B_MARKER shared_needle_delta 7 */\nint target_b_one(void) { return 301; } /* shared_needle_epsilon 8 */\n";
const TARGET_B_ONLY: &str = "int target_b_only(void) { return 302; } /* shared_needle_zeta 9 */\n";
const TARGET_B_CRLF: &str =
    "标题 😀 shared_needle B 中文\r\n第二行 😀😀 shared_needle end B\r\nſhared_needle tail B\r\n";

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

fn init_git_mount(
    root: &Path,
    mount: &str,
    branch: &str,
    timestamp: u64,
    files: &[(&str, &str)],
    message: &str,
) -> String {
    let mount_dir = root.join(mount);
    fs::create_dir_all(&mount_dir).unwrap();
    for (rel, content) in files {
        write(&mount_dir, rel, content);
    }
    git(&mount_dir, &["init", "-q"]);
    git(
        &mount_dir,
        &["config", "user.email", "mount-search@example.test"],
    );
    git(&mount_dir, &["config", "user.name", "Mount Search Test"]);
    git(&mount_dir, &["config", "core.autocrlf", "false"]);
    git(&mount_dir, &["config", "commit.gpgsign", "false"]);
    git(
        &mount_dir,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
    );
    git(&mount_dir, &["add", "."]);
    commit_all(&mount_dir, message, timestamp)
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

    fn advance_target_to_b(&mut self) -> String {
        let target = self.mount_dir(MOUNT_UNICODE);
        write(&target, "src/same.c", TARGET_B_SAME);
        write(&target, "src/b_only.c", TARGET_B_ONLY);
        write(&target, "src/crlf_unicode.txt", TARGET_B_CRLF);
        let commit_b = commit_all(&target, "target B", 1700000300);
        self.commits_b.insert(MOUNT_UNICODE, commit_b.clone());
        let mut opts = IndexOptions::new(&self.root, &self.idx);
        opts.selected_mounts = None;
        let report = build_index(&opts).unwrap();
        assert!(!report.noop, "changed mount content/HEAD must publish B");
        assert_ne!(report.generation, self.generation_a);
        self.generation_b = Some(report.generation.clone());
        commit_b
    }

    fn commit_for(&self, mount: &str, generation: &str) -> String {
        if generation == self.generation_a {
            self.commits_a
                .get(mount)
                .or_else(|| self.commits_b.get(mount))
                .unwrap_or_else(|| panic!("missing fixture commit for {mount:?}"))
                .clone()
        } else {
            assert_eq!(generation, self.generation_b.as_deref().unwrap());
            self.commits_b
                .get(mount)
                .or_else(|| self.commits_a.get(mount))
                .unwrap_or_else(|| panic!("missing fixture commit for {mount:?}"))
                .clone()
        }
    }

    fn blobs(&self, generation: &str) -> Vec<(String, String)> {
        let mut out = Vec::new();
        // Non-Git captured mount.
        out.push((format!("{MOUNT_NO_GIT}/src/same.c"), NOGIT_SAME.to_string()));
        // Git mounts: raw `git show <fixed commit>:<path>` bytes.
        let mounts: &[(&str, &[&str])] = &[
            (MOUNT_PARENT, &["src/same.c", "tools2/sibling_prefix.c"]),
            (MOUNT_NESTED, &["src/same.c"]),
            (MOUNT_SIBLING, &["src/same.c"]),
            (MOUNT_OTHER, &["src/same.c"]),
            (
                MOUNT_UNICODE,
                &[
                    "src/same.c",
                    "src/second.c",
                    "src/b_only.c",
                    "src/crlf_unicode.txt",
                    "src/fold_only.txt",
                ],
            ),
        ];
        for (mount, paths) in mounts {
            let commit = self.commit_for(mount, generation);
            let dir = self.mount_dir(mount);
            for rel in *paths {
                let spec = format!("{commit}:{rel}");
                let probe = Command::new("git")
                    .current_dir(&dir)
                    .args(["-c", "core.quotepath=false", "cat-file", "-e", &spec])
                    .output()
                    .unwrap();
                if !probe.status.success() {
                    continue;
                }
                let bytes = git_output(&dir, &["show", &spec]);
                let text = String::from_utf8(bytes).expect("fixture blobs are UTF-8");
                out.push((format!("{mount}/{rel}"), text));
            }
        }
        out.push(("loose.c".to_string(), LOOSE_SAME.to_string()));
        out.push((format!("{MOUNT_NO_GIT}2/leak.c"), NOGIT_LEAK.to_string()));
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }
}

fn fixture() -> Fixture {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("workspace");
    let idx = base.path().join("index");
    fs::create_dir_all(&root).unwrap();
    write(&root, ".repo/manifest.xml", &manifest_xml());

    let parent_dir = root.join(MOUNT_PARENT);
    let parent_initial = init_git_mount(
        &root,
        MOUNT_PARENT,
        "actual-a",
        1700000100,
        &[
            ("src/same.c", A_SAME),
            ("tools2/sibling_prefix.c", A_TOOLS2),
        ],
        "parent initial",
    );
    assert_eq!(parent_initial, PARENT_INITIAL_SHA);
    let nested_a = init_git_mount(
        &root,
        MOUNT_NESTED,
        "actual-tools",
        1700000101,
        &[("src/same.c", NESTED_SAME)],
        "nested initial",
    );
    assert_eq!(nested_a, NESTED_A_SHA);
    git(&parent_dir, &["add", "tools"]);
    let parent_a = commit_all(&parent_dir, "record nested tools gitlink", 1700000102);
    assert_eq!(parent_a, PARENT_A_SHA);

    let sibling_a = init_git_mount(
        &root,
        MOUNT_SIBLING,
        "actual-a2",
        1700000103,
        &[("src/same.c", SIBLING_SAME)],
        "sibling initial",
    );
    assert_eq!(sibling_a, SIBLING_A_SHA);
    let other_a = init_git_mount(
        &root,
        MOUNT_OTHER,
        "actual-b",
        1700000104,
        &[("src/same.c", OTHER_SAME)],
        "other initial",
    );
    assert_eq!(other_a, OTHER_A_SHA);
    let target_a = init_git_mount(
        &root,
        MOUNT_UNICODE,
        "actual-target",
        1700000105,
        &[
            ("src/same.c", TARGET_A_SAME),
            ("src/second.c", TARGET_A_SECOND),
            ("src/crlf_unicode.txt", TARGET_A_CRLF),
            ("src/fold_only.txt", TARGET_A_FOLD),
        ],
        "target initial",
    );
    assert_eq!(target_a, TARGET_A_SHA);

    write(&root, &format!("{MOUNT_NO_GIT}/src/same.c"), NOGIT_SAME);
    write(&root, &format!("{MOUNT_NO_GIT}2/leak.c"), NOGIT_LEAK);
    write(&root, "loose.c", LOOSE_SAME);

    let report = build_index(&IndexOptions::new(&root, &idx)).unwrap();
    assert!(!report.noop);
    assert_eq!(report.files, 12, "six mounts plus two unowned files");

    let mut commits_a = BTreeMap::new();
    commits_a.insert(MOUNT_PARENT, parent_a);
    commits_a.insert(MOUNT_NESTED, nested_a);
    commits_a.insert(MOUNT_SIBLING, sibling_a);
    commits_a.insert(MOUNT_OTHER, other_a);
    commits_a.insert(MOUNT_UNICODE, target_a.clone());

    let mut commits_b = BTreeMap::new();
    commits_b.insert(MOUNT_UNICODE, target_a);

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

fn manifest_for_generation(idx: &Path, generation: &str) -> Value {
    serde_json::from_slice(
        &fs::read(
            idx.join("generations")
                .join(generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap()
}

fn repository_by_mount<'a>(manifest: &'a Value, mount: &str) -> &'a Value {
    manifest["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["mount"] == mount)
        .unwrap_or_else(|| panic!("missing mount {mount}"))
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

fn search_url_with_mount(
    mount: Option<&str>,
    snapshot_id: Option<&str>,
    q: &str,
    limit: Option<usize>,
    offset: Option<usize>,
) -> String {
    let mut url = format!("/api/v1/search?q={}", query_encode(q));
    if let Some(snapshot_id) = snapshot_id {
        url.push_str(&format!("&snapshot_id={}", query_encode(snapshot_id)));
    }
    if let Some(limit) = limit {
        url.push_str(&format!("&limit={limit}"));
    }
    if let Some(offset) = offset {
        url.push_str(&format!("&offset={offset}"));
    }
    if let Some(mount) = mount {
        url.push_str(&format!("&mount={}", query_encode(mount)));
    }
    url
}

fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (index, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(index + 1);
        }
    }
    starts
}

fn hit_from_bytes(path: &str, content: &str, start: usize, end: usize) -> Value {
    let bytes = content.as_bytes();
    assert!(start < end && end <= bytes.len());
    assert!(content.is_char_boundary(start));
    assert!(content.is_char_boundary(end));
    let starts = line_starts(content);
    let line_idx = match starts.binary_search(&start) {
        Ok(index) => index,
        Err(index) => index.saturating_sub(1),
    };
    let line_start = starts[line_idx];
    let line_end = starts.get(line_idx + 1).copied().unwrap_or(content.len());
    let line_text = content[line_start..line_end].trim_end_matches(['\n', '\r']);
    let match_end_in_line = end
        .min(line_end)
        .saturating_sub(line_start)
        .min(line_text.len());
    let start_in_line = start - line_start;
    assert!(
        line_text.len() <= 200,
        "oracle fixture lines are short; got {} bytes",
        line_text.len()
    );
    let start_character = content[line_start..start].encode_utf16().count() as u64;
    let end_character = content[line_start..end].encode_utf16().count() as u64;
    let highlight_start = line_text[..start_in_line].encode_utf16().count() as u64;
    let highlight_end = line_text[..match_end_in_line].encode_utf16().count() as u64;
    json!({
        "path": path,
        "kind": "match",
        "text": line_text,
        "start_byte": start as u64,
        "end_byte": end as u64,
        "start_line": line_idx as u64,
        "start_character": start_character,
        "end_line": line_idx as u64,
        "end_character": end_character,
        "highlight_start": highlight_start,
        "highlight_end": highlight_end,
    })
}

/// Independent literal oracle over raw Git/fixture content. For case-sensitive
/// queries it scans the literal bytes only. For the default case-insensitive
/// query it additionally recognizes the fixture's long-s (U+017F) Unicode
/// simple-fold match, which the trigram index cannot prove by ASCII bytes.
fn oracle_literal_hits(
    blobs: &[(String, String)],
    literal: &str,
    case_sensitive: bool,
    allowed: impl Fn(&str) -> bool,
) -> Vec<Value> {
    assert!(!literal.is_empty());
    let mut out = Vec::new();
    let needles: Vec<String> = if !case_sensitive && literal.strip_prefix('s').is_some() {
        vec![
            literal.to_string(),
            format!("ſ{}", literal.strip_prefix('s').unwrap_or("")),
        ]
    } else {
        vec![literal.to_string()]
    };
    for (path, content) in blobs {
        if !allowed(path) {
            continue;
        }
        let mut matches: Vec<(usize, usize)> = Vec::new();
        for needle in &needles {
            let mut from = 0usize;
            while let Some(relative) = content[from..].find(needle) {
                let start = from + relative;
                let end = start + needle.len();
                matches.push((start, end));
                from = end;
            }
        }
        matches.sort_unstable();
        matches.dedup();
        for (start, end) in matches {
            out.push(hit_from_bytes(path, content, start, end));
        }
    }
    out.sort_by(|a, b| {
        a["path"]
            .as_str()
            .cmp(&b["path"].as_str())
            .then(a["start_line"].as_u64().cmp(&b["start_line"].as_u64()))
            .then(
                a["start_character"]
                    .as_u64()
                    .cmp(&b["start_character"].as_u64()),
            )
    });
    out
}

fn owner_from_fixture_catalog(path: &str) -> Option<&'static str> {
    let mut mounts: Vec<&'static str> = ALL_MOUNTS.to_vec();
    mounts.sort_by_key(|mount| std::cmp::Reverse(mount.len()));
    mounts.into_iter().find(|mount| {
        path == *mount
            || path
                .strip_prefix(mount)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

fn owned_paths_for(blobs: &[(String, String)], mount: &str) -> Vec<String> {
    blobs
        .iter()
        .filter(|(path, _)| owner_from_fixture_catalog(path) == Some(mount))
        .map(|(path, _)| path.clone())
        .collect()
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

async fn http_post_json(
    port: u16,
    target: &str,
    payload: &Value,
) -> (u16, Vec<(String, String)>, Value, Vec<u8>) {
    let body = serde_json::to_vec(payload).unwrap();
    tokio::time::timeout(Duration::from_secs(20), async move {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let headers = format!(
            "POST {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(headers.as_bytes()).await.unwrap();
        stream.write_all(&body).await.unwrap();
        stream.flush().await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let (status, headers, body) = parse_http_response("POST", &raw);
        let value = serde_json::from_slice(&body).unwrap_or_else(|error| {
            panic!(
                "invalid JSON ({error}) for POST {target}: {}",
                String::from_utf8_lossy(&body)
            )
        });
        (status, headers, value, body)
    })
    .await
    .expect("HTTP POST timed out")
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

fn assert_safe_error(body: &Value, forbidden: &[&str]) {
    let text = body.to_string();
    for needle in forbidden {
        assert!(
            !text.contains(needle),
            "error leaked forbidden {needle:?}: {body}"
        );
    }
    assert!(!text.contains("internal"), "{body}");
}

fn assert_search_shape(body: &Value) {
    let object = body
        .as_object()
        .unwrap_or_else(|| panic!("not object: {body}"));
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "candidate_files",
            "complete",
            "full_scan",
            "hits",
            "next_offset",
            "scanned_files",
            "snapshot_id",
            "truncated"
        ],
        "{body}"
    );
    for hit in body["hits"].as_array().unwrap() {
        let hit = hit
            .as_object()
            .unwrap_or_else(|| panic!("not hit object: {hit}"));
        let mut keys: Vec<&str> = hit.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "end_byte",
                "end_character",
                "end_line",
                "highlight_end",
                "highlight_start",
                "kind",
                "path",
                "start_byte",
                "start_character",
                "start_line",
                "text"
            ],
            "{hit:?}"
        );
    }
}

fn assert_scope_search_shape(body: &Value, expected_mount: &str) {
    let object = body
        .as_object()
        .unwrap_or_else(|| panic!("not object: {body}"));
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "candidate_files",
            "complete",
            "full_scan",
            "hits",
            "mount",
            "next_offset",
            "scanned_files",
            "snapshot_id",
            "truncated"
        ],
        "{body}"
    );
    assert_eq!(body["mount"], expected_mount, "{body}");
    let mut old_eight = object.clone();
    old_eight.remove("mount");
    assert_search_shape(&Value::Object(old_eight));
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
    deadline: Option<Duration>,
) -> (u16, tokio::task::JoinHandle<()>) {
    let pool = SearcherPool::open_generation(index, generation, 2).unwrap();
    let app =
        xref_server::router_with_workers_and_limits(pool, None, 2, Vec::new(), None, deadline);
    start_router(app).await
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

fn sqlite_file_paths(index: &Path, generation: &str) -> Vec<String> {
    let db_path = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let con =
        rusqlite::Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let mut stmt = con.prepare("SELECT path FROM files ORDER BY path").unwrap();
    let rows = stmt.query_map([], |row| row.get::<_, String>(0)).unwrap();
    rows.map(Result::unwrap).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn default_http_mount_selector_real_git_ab_oracle_pagination_isolation_and_errors() {
    let mut fx = fixture();
    let commit_b = fx.advance_target_to_b();
    assert_eq!(commit_b, TARGET_B_SHA);
    assert_eq!(fx.commits_a[MOUNT_UNICODE], TARGET_A_SHA);
    let gen_a = fx.generation_a.clone();
    let gen_b = fx.generation_b.clone().unwrap();
    let manifest_a = manifest_for_generation(&fx.idx, &gen_a);
    let manifest_b = manifest_for_generation(&fx.idx, &gen_b);
    assert_eq!(
        repository_by_mount(&manifest_a, MOUNT_UNICODE)["source_revision"]["commit"],
        TARGET_A_SHA
    );
    assert_eq!(
        repository_by_mount(&manifest_b, MOUNT_UNICODE)["source_revision"]["commit"],
        TARGET_B_SHA
    );
    assert_eq!(repository_by_mount(&manifest_a, MOUNT_UNICODE)["files"], 4);
    assert_eq!(repository_by_mount(&manifest_b, MOUNT_UNICODE)["files"], 5);

    // Independent SQLite ownership oracle for the captured files.
    let sqlite_paths_b = sqlite_file_paths(&fx.idx, &gen_b);
    let blobs_a = fx.blobs(&gen_a);
    let blobs_b = fx.blobs(&gen_b);
    for mount in ALL_MOUNTS {
        let expected_owned = owned_paths_for(&blobs_b, mount);
        let sqlite_owned: Vec<String> = sqlite_paths_b
            .iter()
            .filter(|path| owner_from_fixture_catalog(path) == Some(mount))
            .cloned()
            .collect();
        assert_eq!(
            expected_owned, sqlite_owned,
            "SQLite ownership for {mount:?}"
        );
        // Unowned files never belong to any mount.
        assert!(!expected_owned.iter().any(|path| path == "loose.c"));
        assert!(!expected_owned
            .iter()
            .any(|path| path == &format!("{MOUNT_NO_GIT}2/leak.c")));
    }

    let (port_a, server_a) = start_default_router(&fx.idx, &gen_a, None).await;
    let (port_b, server_b) = start_default_router(&fx.idx, &gen_b, None).await;

    // Exact A/B pinned generations: target mount returns its own raw-Git blob
    // hits with CRLF/non-BMP UTF-16 and Unicode simple-fold finite superset.
    let oracle_a_ci = oracle_literal_hits(&blobs_a, "shared_needle", false, |path| {
        owner_from_fixture_catalog(path) == Some(MOUNT_UNICODE)
    });
    let oracle_a_cs = oracle_literal_hits(&blobs_a, "shared_needle", true, |path| {
        owner_from_fixture_catalog(path) == Some(MOUNT_UNICODE)
    });
    let oracle_b_ci = oracle_literal_hits(&blobs_b, "shared_needle", false, |path| {
        owner_from_fixture_catalog(path) == Some(MOUNT_UNICODE)
    });
    let oracle_b_cs = oracle_literal_hits(&blobs_b, "shared_needle", true, |path| {
        owner_from_fixture_catalog(path) == Some(MOUNT_UNICODE)
    });
    assert_eq!(oracle_a_ci.len(), 11);
    assert_eq!(oracle_a_cs.len(), 9);
    assert_eq!(oracle_b_ci.len(), 8);
    assert_eq!(oracle_b_cs.len(), 6);

    let url = search_url_with_mount(
        Some(MOUNT_UNICODE),
        Some(&gen_a),
        "shared_needle",
        Some(100),
        None,
    );
    let (status, headers, payload, raw) = http_json(port_a, "GET", &url).await;
    assert_eq!(status, 200, "{payload}");
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(
        header_value(&headers, "content-length"),
        Some(raw.len().to_string().as_str())
    );
    assert_search_shape(&payload);
    assert_eq!(payload["snapshot_id"], gen_a);
    assert_eq!(payload["hits"], json!(oracle_a_ci));
    assert_eq!(payload["candidate_files"], 4);
    assert_eq!(payload["scanned_files"], 4);
    assert_eq!(payload["full_scan"], false);
    assert_eq!(payload["truncated"], false);
    assert_eq!(payload["complete"], true);
    assert_eq!(payload["next_offset"], Value::Null);
    // Explicit UTF-16 CRLF/non-BMP coordinates from raw blob oracle.
    let crlf_hit = oracle_a_ci
        .iter()
        .find(|hit| {
            hit["path"] == format!("{MOUNT_UNICODE}/src/crlf_unicode.txt") && hit["start_line"] == 1
        })
        .expect("CRLF second-line hit");
    let expected_text = "第二行 😀😀 shared_needle end";
    assert_eq!(crlf_hit["text"], expected_text);
    assert_eq!(crlf_hit["start_character"], 9);
    assert_eq!(crlf_hit["end_character"], 22);
    assert_eq!(crlf_hit["start_byte"], 53);
    assert_eq!(crlf_hit["end_byte"], 66);
    let fold_hit = oracle_a_ci
        .iter()
        .find(|hit| hit["path"] == format!("{MOUNT_UNICODE}/src/fold_only.txt"))
        .expect("Unicode simple-fold hit");
    assert_eq!(fold_hit["text"], "ſhared_needle");
    assert_eq!(fold_hit["start_byte"], 0);
    assert_eq!(fold_hit["end_byte"], 14);
    assert_eq!(fold_hit["start_character"], 0);
    assert_eq!(fold_hit["end_character"], 13);

    let url_cs = search_url_with_mount(
        Some(MOUNT_UNICODE),
        Some(&gen_a),
        "case:yes shared_needle",
        Some(100),
        None,
    );
    let (status, _, payload_cs, _) = http_json(port_a, "GET", &url_cs).await;
    assert_eq!(status, 200, "{payload_cs}");
    assert_eq!(payload_cs["hits"], json!(oracle_a_cs));
    assert_eq!(payload_cs["candidate_files"], 3);
    assert_eq!(payload_cs["scanned_files"], 3);
    assert_eq!(payload_cs["full_scan"], false);

    // B generation target: changed blob content and added file.
    let url_b = search_url_with_mount(
        Some(MOUNT_UNICODE),
        Some(&gen_b),
        "shared_needle",
        Some(100),
        None,
    );
    let (status, _, payload_b, _) = http_json(port_b, "GET", &url_b).await;
    assert_eq!(status, 200, "{payload_b}");
    assert_search_shape(&payload_b);
    assert_eq!(payload_b["snapshot_id"], gen_b);
    assert_eq!(payload_b["hits"], json!(oracle_b_ci));
    assert_eq!(payload_b["candidate_files"], 5);
    assert_eq!(payload_b["scanned_files"], 5);
    let url_b_cs = search_url_with_mount(
        Some(MOUNT_UNICODE),
        Some(&gen_b),
        "case:yes shared_needle",
        Some(100),
        None,
    );
    let (status, _, payload_b_cs, _) = http_json(port_b, "GET", &url_b_cs).await;
    assert_eq!(status, 200, "{payload_b_cs}");
    assert_eq!(payload_b_cs["hits"], json!(oracle_b_cs));
    assert_eq!(payload_b_cs["candidate_files"], 4);

    // No cross-generation fallback: old A pin is 409 on B router; B pin on A
    // router is 409, and neither reads candidates.
    for (port, pin) in [(port_b, gen_a.as_str()), (port_a, gen_b.as_str())] {
        let url =
            search_url_with_mount(Some(MOUNT_UNICODE), Some(pin), "shared_needle", None, None);
        let (status, _, error, _) = http_json(port, "GET", &url).await;
        assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    }

    // Same project name, nested/prefix siblings, non-Git mount, Unicode/space/
    // `+`/`%` literal mount identities all isolate exactly.
    for mount in ALL_MOUNTS {
        let expected_hits = oracle_literal_hits(&blobs_b, "shared_needle", false, |path| {
            owner_from_fixture_catalog(path) == Some(mount)
        });
        assert!(!expected_hits.is_empty(), "{mount}");
        let url =
            search_url_with_mount(Some(mount), Some(&gen_b), "shared_needle", Some(100), None);
        let (status, _, payload, _) = http_json(port_b, "GET", &url).await;
        assert_eq!(status, 200, "{mount}: {payload}");
        assert_search_shape(&payload);
        assert_eq!(payload["snapshot_id"], gen_b, "{mount}");
        assert_eq!(payload["hits"], json!(expected_hits), "{mount}");
        assert_eq!(
            payload["candidate_files"],
            owned_paths_for(&blobs_b, mount).len(),
            "{mount}"
        );
        for hit in payload["hits"].as_array().unwrap() {
            assert_eq!(
                owner_from_fixture_catalog(hit["path"].as_str().unwrap()),
                Some(mount),
                "hit leaked outside {mount:?}: {hit}"
            );
        }
    }

    // Form decoding: `+` = space, `%2B` = literal '+', `%25` = literal '%',
    // Unicode percent escapes; no second decode. Double-encoded mounts are
    // unknown (404), never silently normalized.
    let form_url = format!(
        "/api/v1/search?q=shared_needle&snapshot_id={}&mount=z+target%2B100%25+%E4%B8%AD%E6%96%87+%E7%A9%BA%E6%A0%BC",
        query_encode(&gen_b)
    );
    let (status, _, payload, _) = http_json(port_b, "GET", &form_url).await;
    assert_eq!(status, 200, "{payload}");
    assert_eq!(
        payload["hits"],
        json!(oracle_literal_hits(
            &blobs_b,
            "shared_needle",
            false,
            |path| { owner_from_fixture_catalog(path) == Some(MOUNT_UNICODE) }
        ))
    );
    let vendor_form_url = format!(
        "/api/v1/search?q=shared_needle&snapshot_id={}&mount=vendor+dir%2B50%25+%E7%A9%BA%E6%A0%BC",
        query_encode(&gen_b)
    );
    let (status, _, payload, _) = http_json(port_b, "GET", &vendor_form_url).await;
    assert_eq!(status, 200, "{payload}");
    assert_eq!(payload["hits"].as_array().unwrap().len(), 1);
    assert_eq!(
        payload["hits"][0]["path"],
        format!("{MOUNT_NO_GIT}/src/same.c")
    );
    let double_encoded = format!(
        "/api/v1/search?q=shared_needle&snapshot_id={}&mount=z%20target%252B100%25%20%E4%B8%AD%E6%96%87%20%E7%A9%BA%E6%A0%BC",
        query_encode(&gen_b)
    );
    let (status, _, error, _) = http_json(port_b, "GET", &double_encoded).await;
    assert_error_envelope(status, &error, 404, "not_found");

    // Negative control: unscoped global top-K is entirely in mount `a`, yet
    // mount-scoped target still returns its own true first K before top-K
    // truncation (not post-filtered global hits).
    let global_url =
        search_url_with_mount(None, Some(&gen_b), "case:yes shared_needle", Some(3), None);
    let (status, _, global, _) = http_json(port_b, "GET", &global_url).await;
    assert_eq!(status, 200, "{global}");
    assert_search_shape(&global);
    assert_eq!(global["hits"].as_array().unwrap().len(), 3);
    assert!(global["hits"]
        .as_array()
        .unwrap()
        .iter()
        .all(|hit| hit["path"] == "a/src/same.c"));
    let scoped_k_url = search_url_with_mount(
        Some(MOUNT_UNICODE),
        Some(&gen_b),
        "case:yes shared_needle",
        Some(3),
        None,
    );
    let (status, _, scoped_k, _) = http_json(port_b, "GET", &scoped_k_url).await;
    assert_eq!(status, 200, "{scoped_k}");
    assert_eq!(scoped_k["hits"], json!(oracle_b_cs[..3]));
    assert_eq!(scoped_k["truncated"], true);
    assert_eq!(scoped_k["next_offset"], 3);
    assert_eq!(scoped_k["complete"], false);

    // Deep pages, limit clamp 1..=200, offset<=10000, exact end, truncation,
    // no-hit, and short literal full scan scoped to owned files only.
    let page_url = |limit, offset| {
        search_url_with_mount(
            Some(MOUNT_UNICODE),
            Some(&gen_a),
            "shared_needle",
            limit,
            offset,
        )
    };
    let (status, _, page, _) = http_json(port_a, "GET", &page_url(Some(3), Some(0))).await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["hits"], json!(oracle_a_ci[..3]));
    assert_eq!(page["next_offset"], 3);
    assert_eq!(page["complete"], false);
    assert_eq!(page["truncated"], true);
    assert_eq!(page["candidate_files"], 4);
    let (status, _, page, _) = http_json(port_a, "GET", &page_url(Some(2), Some(4))).await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["hits"], json!(oracle_a_ci[4..6]));
    assert_eq!(page["next_offset"], 6);
    assert_eq!(page["complete"], false);
    assert_eq!(page["truncated"], true);
    let (status, _, page, _) = http_json(port_a, "GET", &page_url(Some(2), Some(9))).await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["hits"], json!(oracle_a_ci[9..11]));
    assert_eq!(page["next_offset"], Value::Null);
    assert_eq!(page["complete"], true);
    assert_eq!(page["truncated"], false);
    let (status, _, page, _) = http_json(port_a, "GET", &page_url(Some(0), None)).await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["hits"], json!(oracle_a_ci[..1]));
    assert_eq!(page["next_offset"], 1);
    assert_eq!(page["complete"], false);
    assert_eq!(page["truncated"], true);
    let (status, _, page, _) = http_json(port_a, "GET", &page_url(Some(201), None)).await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["hits"], json!(oracle_a_ci));
    assert_eq!(page["complete"], true);
    assert_eq!(page["truncated"], false);
    let (status, _, page, _) = http_json(port_a, "GET", &page_url(None, Some(10000))).await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["hits"], json!([]));
    assert_eq!(page["next_offset"], Value::Null);
    assert_eq!(page["complete"], true);
    assert_eq!(page["truncated"], false);
    let (status, _, error, _) = http_json(port_a, "GET", &page_url(None, Some(10001))).await;
    assert_error_envelope(status, &error, 400, "bad_request");
    let no_hit_url = search_url_with_mount(
        Some(MOUNT_UNICODE),
        Some(&gen_a),
        "case:yes no_such_mount_needle_xyz",
        Some(10),
        None,
    );
    let (status, _, no_hit, _) = http_json(port_a, "GET", &no_hit_url).await;
    assert_eq!(status, 200, "{no_hit}");
    assert_eq!(no_hit["hits"], json!([]));
    assert_eq!(no_hit["candidate_files"], 0);
    assert_eq!(no_hit["scanned_files"], 0);
    assert_eq!(no_hit["full_scan"], false);
    assert_eq!(no_hit["complete"], true);
    let short_url = search_url_with_mount(
        Some(MOUNT_UNICODE),
        Some(&gen_a),
        "case:yes qz",
        Some(10),
        None,
    );
    let (status, _, short, _) = http_json(port_a, "GET", &short_url).await;
    assert_eq!(status, 200, "{short}");
    assert_eq!(short["hits"], json!([]));
    assert_eq!(short["candidate_files"], 4);
    assert_eq!(short["scanned_files"], 4);
    assert_eq!(short["full_scan"], true);
    assert_eq!(short["complete"], true);

    // No-selector response shape/default limit/offset/behavior unchanged and
    // equal to the public shared full_search_json core.
    let unscoped = search_url_with_mount(None, Some(&gen_b), "shared_needle", Some(5), Some(1));
    let (status, _, unscoped_payload, _) = http_json(port_b, "GET", &unscoped).await;
    assert_eq!(status, 200, "{unscoped_payload}");
    assert_search_shape(&unscoped_payload);
    let searcher_b =
        xref_index::search::Searcher::open_generation(&fx.root, &fx.idx, &gen_b).unwrap();
    let baseline = xref_server::full_search_json(&searcher_b, "shared_needle", 5, 1).unwrap();
    assert_eq!(unscoped_payload, baseline);
    // Existing unscoped unknown/malformed parameter policy is retained.
    let (status, _, _, _) = http_json(
        port_b,
        "GET",
        &format!(
            "/api/v1/search?q=shared_needle&snapshot_id={}&future=%ZZ&future=%FF",
            query_encode(&gen_b)
        ),
    )
    .await;
    assert_eq!(status, 200);
    let (status, _, error, _) = http_json(
        port_b,
        "GET",
        &format!(
            "/api/v1/search?q=shared_needle&snapshot_id={}&mount={}",
            query_encode(&gen_b),
            query_encode(MOUNT_UNICODE)
        ),
    )
    .await;
    assert_eq!(status, 200, "{error}");

    // Selector/query/pin validation matrix and pin-priority ordering.
    let base_pin = query_encode(&gen_b);
    let valid_mount = query_encode(MOUNT_UNICODE);
    for (uri, expected_status, expected_code) in [
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id={base_pin}&mount="),
            400,
            "bad_request",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id={base_pin}&mount={valid_mount}&mount={valid_mount}"),
            400,
            "bad_request",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id={base_pin}&mount={valid_mount}&m%6Funt={valid_mount}"),
            400,
            "bad_request",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id={base_pin}&snapshot_id={base_pin}&mount={valid_mount}"),
            400,
            "bad_request",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id={base_pin}&snapshot%5Fid={base_pin}&mount={valid_mount}"),
            400,
            "bad_request",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id={base_pin}&mount=%ZZ"),
            400,
            "bad_request",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id={base_pin}&mount=%FF"),
            400,
            "bad_request",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id=%FF&mount={valid_mount}"),
            400,
            "bad_request",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id=%ZZ&mount={valid_mount}"),
            400,
            "bad_request",
        ),
        (
            format!("/api/v1/search?q=shared_needle&mount={valid_mount}"),
            400,
            "bad_request",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id=&mount={valid_mount}"),
            400,
            "bad_request",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id=wrong&mount={valid_mount}"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id=%20{base_pin}%20&mount={valid_mount}"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id=CURRENT&mount={valid_mount}"),
            409,
            "snapshot_mismatch",
        ),
        // Wrong pin beats mount semantics (empty/invalid/unknown).
        (
            "/api/v1/search?q=shared_needle&snapshot_id=wrong&mount=".to_string(),
            409,
            "snapshot_mismatch",
        ),
        (
            "/api/v1/search?q=shared_needle&snapshot_id=wrong&mount=missing".to_string(),
            409,
            "snapshot_mismatch",
        ),
        (
            "/api/v1/search?q=shared_needle&snapshot_id=wrong&mount=a%2F".to_string(),
            409,
            "snapshot_mismatch",
        ),
        // Invalid non-normalized selectors.
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id={base_pin}&mount=a%2F"),
            400,
            "bad_request",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id={base_pin}&mount=./a"),
            400,
            "bad_request",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id={base_pin}&mount=a//tools"),
            400,
            "bad_request",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id={base_pin}&mount=a%2F..%2Fb"),
            400,
            "bad_request",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id={base_pin}&mount=%2Fa"),
            400,
            "bad_request",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id={base_pin}&mount=a%5Ctools"),
            400,
            "bad_request",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id={base_pin}&mount=a%3Ab"),
            400,
            "bad_request",
        ),
        // Unknown/untrimmed/project-name/child selectors are 404.
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id={base_pin}&mount=shared%2Fproject"),
            404,
            "not_found",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id={base_pin}&mount=A"),
            404,
            "not_found",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id={base_pin}&mount=a%20"),
            404,
            "not_found",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id={base_pin}&mount=a%2Fsame.c"),
            404,
            "not_found",
        ),
        (
            format!("/api/v1/search?q=shared_needle&snapshot_id={base_pin}&mount=missing"),
            404,
            "not_found",
        ),
    ] {
        let (status, _, error, _) = http_json(port_b, "GET", &uri).await;
        assert_error_envelope(status, &error, expected_status, expected_code);
        if expected_status >= 400 {
            assert_safe_error(&error, &["/workspace", "temp", "workspace_repositories", "src/"]);
        }
    }
    // offset > 10000 remains 400 with valid selector; malformed query still
    // shares existing 400 bad_request before pin validation.
    let (status, _, error, _) = http_json(
        port_b,
        "GET",
        &search_url_with_mount(
            Some(MOUNT_UNICODE),
            Some(&gen_b),
            "shared_needle",
            None,
            Some(10001),
        ),
    )
    .await;
    assert_error_envelope(status, &error, 400, "bad_request");

    // Deadline exhaustion maps typed MountOwnedSearchError::DeadlineExceeded
    // to the existing 504 search_deadline_exceeded (no Retry-After), while
    // wrong pin and invalid selector keep their pre-deadline 400/409 errors.
    let (zero_port, zero_server) =
        start_default_router(&fx.idx, &gen_b, Some(Duration::ZERO)).await;
    let (status, headers, error, _) = http_json(
        zero_port,
        "GET",
        &search_url_with_mount(
            Some(MOUNT_UNICODE),
            Some(&gen_b),
            "shared_needle",
            None,
            None,
        ),
    )
    .await;
    assert_error_envelope(status, &error, 504, "search_deadline_exceeded");
    assert_eq!(header_value(&headers, "retry-after"), None);
    let (status, _, error, _) = http_json(
        zero_port,
        "GET",
        &format!("/api/v1/search?q=shared_needle&snapshot_id={base_pin}&mount=a%2F"),
    )
    .await;
    assert_error_envelope(status, &error, 400, "bad_request");
    let (status, _, error, _) = http_json(
        zero_port,
        "GET",
        &format!("/api/v1/search?q=shared_needle&snapshot_id=wrong&mount={valid_mount}"),
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    let (status, _, error, _) = http_json(
        zero_port,
        "GET",
        &search_url_with_mount(
            Some(MOUNT_UNICODE),
            Some(&gen_b),
            "zzzz_no_such_mount_candidate_9f3a",
            None,
            None,
        ),
    )
    .await;
    assert_error_envelope(status, &error, 504, "search_deadline_exceeded");

    // Plain single-repository snapshot: catalog unavailable is typed 409 with
    // fixed safe message, no unscoped fallback, no local path/metadata leak;
    // unscoped search still works and wrong pin keeps snapshot_mismatch.
    let plain_root = fx.base.path().join("plain-root");
    let plain_idx = fx.base.path().join("plain-index");
    write(
        &plain_root,
        "src/main.c",
        "int helper(void) { return 1; }\n",
    );
    let plain_report = build_index(&IndexOptions::new(&plain_root, &plain_idx)).unwrap();
    let plain_gen = plain_report.generation.clone();
    let (plain_port, plain_server) = start_default_router(&plain_idx, &plain_gen, None).await;
    let (status, _, error, _) = http_json(
        plain_port,
        "GET",
        &search_url_with_mount(Some("src"), Some(&plain_gen), "helper", None, None),
    )
    .await;
    assert_error_envelope(status, &error, 409, "mount_search_catalog_unavailable");
    assert_safe_error(
        &error,
        &[
            &plain_root.to_string_lossy(),
            &plain_idx.to_string_lossy(),
            "workspace_repositories",
            "legacy",
        ],
    );
    let (status, _, unscoped_plain, _) = http_json(
        plain_port,
        "GET",
        &search_url_with_mount(None, Some(&plain_gen), "helper", None, None),
    )
    .await;
    assert_eq!(status, 200, "{unscoped_plain}");
    assert_search_shape(&unscoped_plain);
    let (status, _, error, _) = http_json(
        plain_port,
        "GET",
        &search_url_with_mount(Some("missing"), Some("wrong-pin"), "helper", None, None),
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");

    // Malformed/unsupported catalog: typed 409 fixed safe code/message, no
    // internal metadata content/path leak, unscoped search still works.
    // Stop the A/B routers first so no open SQLite/Snapshot pool can hold a
    // Windows file lock while copying the fixture index tree.
    stop_router(server_a).await;
    stop_router(server_b).await;
    stop_router(zero_server).await;
    let unsupported_idx = fx.base.path().join("index-unsupported");
    copy_dir_all(&fx.idx, &unsupported_idx);
    let manifest_path = unsupported_idx
        .join("generations")
        .join(&gen_b)
        .join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["workspace_repositories"]["unexpected_internal_field"] = Value::from(true);
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let (unsupported_port, unsupported_server) =
        start_default_router(&unsupported_idx, &gen_b, None).await;
    let (status, _, error, _) = http_json(
        unsupported_port,
        "GET",
        &search_url_with_mount(
            Some(MOUNT_UNICODE),
            Some(&gen_b),
            "shared_needle",
            None,
            None,
        ),
    )
    .await;
    assert_error_envelope(status, &error, 409, "mount_search_catalog_unsupported");
    assert_safe_error(
        &error,
        &[
            "unexpected_internal_field",
            &unsupported_idx.to_string_lossy(),
            "workspace_repositories",
        ],
    );
    let (status, _, unscoped_unsupported, _) = http_json(
        unsupported_port,
        "GET",
        &search_url_with_mount(None, Some(&gen_b), "shared_needle", None, None),
    )
    .await;
    assert_eq!(status, 200, "{unscoped_unsupported}");
    assert_search_shape(&unscoped_unsupported);

    // Explicit capture selection snapshot: unselected/unknown mount -> 404
    // fixed not_found, selected mount works.
    let subset_idx = fx.base.path().join("index-subset");
    let mut opts = IndexOptions::new(&fx.root, &subset_idx);
    opts.selected_mounts = Some(vec![MOUNT_NESTED.to_string(), MOUNT_UNICODE.to_string()]);
    let subset_report = build_index(&opts).unwrap();
    let subset_gen = subset_report.generation.clone();
    let (subset_port, subset_server) = start_default_router(&subset_idx, &subset_gen, None).await;
    for unselected in [MOUNT_PARENT, MOUNT_SIBLING, MOUNT_OTHER, "missing"] {
        let (status, _, error, _) = http_json(
            subset_port,
            "GET",
            &search_url_with_mount(
                Some(unselected),
                Some(&subset_gen),
                "shared_needle",
                None,
                None,
            ),
        )
        .await;
        assert_error_envelope(status, &error, 404, "not_found");
        assert_safe_error(&error, &[&subset_idx.to_string_lossy()]);
    }
    let (status, _, subset_ok, _) = http_json(
        subset_port,
        "GET",
        &search_url_with_mount(
            Some(MOUNT_NESTED),
            Some(&subset_gen),
            "shared_needle",
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, 200, "{subset_ok}");
    assert_eq!(subset_ok["hits"].as_array().unwrap().len(), 1);

    stop_router(plain_server).await;
    stop_router(unsupported_server).await;
    stop_router(subset_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_mount_selector_old_generation_pin_parity_errors_and_deadline() {
    let mut fx = fixture();
    let commit_b = fx.advance_target_to_b();
    assert_eq!(commit_b, TARGET_B_SHA);
    let gen_a = fx.generation_a.clone();
    let gen_b = fx.generation_b.clone().unwrap();
    let blobs_a = fx.blobs(&gen_a);
    let blobs_b = fx.blobs(&gen_b);
    let oracle_a = oracle_literal_hits(&blobs_a, "shared_needle", false, |path| {
        owner_from_fixture_catalog(path) == Some(MOUNT_UNICODE)
    });
    let oracle_b = oracle_literal_hits(&blobs_b, "shared_needle", false, |path| {
        owner_from_fixture_catalog(path) == Some(MOUNT_UNICODE)
    });

    let service = RetainedService::new(
        &fx.idx,
        &fx.root,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&gen_a).unwrap());
    drop(service.pin_generation(&gen_b).unwrap());
    service.switch_default(&gen_a, &gen_b).unwrap();

    let (retained_port, retained_server) = start_router(
        retained_file_xref_history_refs_blame_search_router(Arc::clone(&service)),
    )
    .await;
    let (zero_port, zero_server) = start_router(
        retained_file_xref_history_refs_blame_search_router_with_deadline(
            Arc::clone(&service),
            Duration::ZERO,
        ),
    )
    .await;
    let (default_a_port, default_a) = start_default_router(&fx.idx, &gen_a, None).await;
    let (default_b_port, default_b) = start_default_router(&fx.idx, &gen_b, None).await;

    // Old retained resident generation A still serves its own captured mount
    // content with exact pin A; default B router rejects old pin A (409).
    let url_a = search_url_with_mount(
        Some(MOUNT_UNICODE),
        Some(&gen_a),
        "shared_needle",
        Some(100),
        None,
    );
    let (status, _, payload_a, body_a) = http_json(retained_port, "GET", &url_a).await;
    assert_eq!(status, 200, "{payload_a}");
    assert_search_shape(&payload_a);
    assert_eq!(payload_a["snapshot_id"], gen_a);
    assert_eq!(payload_a["hits"], json!(oracle_a));
    let (d_status, d_headers, d_body) = http_raw(default_a_port, "GET", &url_a).await;
    assert_eq!(d_status, 200);
    assert_eq!(body_a, d_body, "retained A mount response bytes differ");
    let (default_b_status, _, default_b_error, _) = http_json(default_b_port, "GET", &url_a).await;
    assert_eq!(default_b_status, 409, "{default_b_error}");
    assert_eq!(default_b_error["code"], "snapshot_mismatch");
    assert_eq!(
        header_value(&d_headers, "content-type"),
        Some("application/json")
    );

    // New default B generation with explicit pin B: retained/default parity.
    let url_b = search_url_with_mount(
        Some(MOUNT_UNICODE),
        Some(&gen_b),
        "shared_needle",
        Some(3),
        Some(0),
    );
    let (status, retained_headers, payload_b, retained_body) =
        http_json(retained_port, "GET", &url_b).await;
    assert_eq!(status, 200, "{payload_b}");
    assert_search_shape(&payload_b);
    assert_eq!(payload_b["snapshot_id"], gen_b);
    assert_eq!(payload_b["hits"], json!(oracle_b[..3]));
    let (status, default_headers, default_body) = http_raw(default_b_port, "GET", &url_b).await;
    assert_eq!(status, 200);
    assert_eq!(retained_body, default_body);
    assert_eq!(
        header_value(&retained_headers, "content-type"),
        header_value(&default_headers, "content-type")
    );
    assert_eq!(
        header_value(&retained_headers, "content-length"),
        header_value(&default_headers, "content-length")
    );

    // No-pin mount request on retained is 400 before admission; malformed/
    // duplicate encoding also 400 before admission; wrong pin is 409 before
    // admission and before mount semantics; catalog/unknown selector still
    // safe.
    let before = service.admission_stats();
    for (uri, expected_status, expected_code) in [
        (
            format!(
                "/api/v1/search?q=shared_needle&mount={}",
                query_encode(MOUNT_UNICODE)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount={}&mount={}",
                query_encode(&gen_a),
                query_encode(MOUNT_UNICODE),
                query_encode(MOUNT_UNICODE)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount=%ZZ",
                query_encode(&gen_a)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount={}",
                query_encode("wrong-pin"),
                query_encode(MOUNT_UNICODE)
            ),
            409,
            "snapshot_mismatch",
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount=missing",
                query_encode(&gen_a)
            ),
            404,
            "not_found",
        ),
    ] {
        let (status, _, error, _) = http_json(retained_port, "GET", &uri).await;
        assert_error_envelope(status, &error, expected_status, expected_code);
        assert_safe_error(
            &error,
            &[&fx.root.to_string_lossy(), &fx.idx.to_string_lossy()],
        );
    }
    let after_errors = service.admission_stats();
    // Pre-admission structural failures never queue/start a worker; the
    // unknown mount with valid resident pin enters one started worker (failed
    // closed before any candidate read) like default search validation.
    assert_eq!(
        after_errors.queue_entries_total,
        before.queue_entries_total + 1
    );
    assert_eq!(
        after_errors.executions_started_total,
        before.executions_started_total + 1
    );
    assert_eq!(service.status().waiting_queued_requests, 0);
    assert_eq!(service.history_stats().active_sessions, 0);

    // Explicit zero-deadline retained router maps mount-scoped deadline to
    // typed 504 search_deadline_exceeded without cancellation counters and
    // releases worker/lease for subsequent A/B reads.
    let zero_before = service.admission_stats();
    let (status, headers, error, _) = http_json(zero_port, "GET", &url_b).await;
    assert_error_envelope(status, &error, 504, "search_deadline_exceeded");
    assert_eq!(header_value(&headers, "retry-after"), None);
    let zero_after = service.admission_stats();
    assert_eq!(
        zero_after.executions_started_total,
        zero_before.executions_started_total + 1
    );
    assert_eq!(
        zero_after.executions_errored_total,
        zero_before.executions_errored_total + 1
    );
    assert_eq!(zero_after.executing_now, 0);
    assert_eq!(zero_after.in_flight_now, 0);
    assert_eq!(zero_after.search_cancelled_executions_total, 0);
    assert_eq!(zero_after.search_cancelled_before_start_total, 0);
    let (status, _, after_deadline_a, _) = http_json(retained_port, "GET", &url_a).await;
    assert_eq!(status, 200, "{after_deadline_a}");
    assert_eq!(after_deadline_a["snapshot_id"], gen_a);
    let (status, _, after_deadline_b, _) = http_json(retained_port, "GET", &url_b).await;
    assert_eq!(status, 200, "{after_deadline_b}");
    assert_eq!(after_deadline_b["snapshot_id"], gen_b);

    // Structural selector errors win over zero deadline as well.
    let (status, _, error, _) = http_json(
        zero_port,
        "GET",
        &search_url_with_mount(Some("missing"), Some(&gen_b), "shared_needle", None, None),
    )
    .await;
    assert_error_envelope(status, &error, 404, "not_found");
    let (status, _, error, _) = http_json(
        zero_port,
        "GET",
        &format!(
            "/api/v1/search?q=shared_needle&snapshot_id={}&mount=a%2F",
            query_encode(&gen_b)
        ),
    )
    .await;
    assert_error_envelope(status, &error, 400, "bad_request");

    // HEAD GET fallback on retained scoped success/error has empty body and
    // matching status/content-length.
    let (get_status, get_headers, get_body) = http_raw(retained_port, "GET", &url_b).await;
    let (head_status, head_headers, head_body) = http_raw(retained_port, "HEAD", &url_b).await;
    assert_eq!(get_status, 200);
    assert_eq!(head_status, get_status);
    assert!(head_body.is_empty());
    assert_eq!(
        header_value(&head_headers, "content-length"),
        Some(get_body.len().to_string().as_str())
    );
    assert_eq!(
        header_value(&get_headers, "content-type"),
        header_value(&head_headers, "content-type")
    );

    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    stop_router(retained_server).await;
    stop_router(zero_server).await;
    stop_router(default_a).await;
    stop_router(default_b).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scope_evidence_opt_in_real_tcp_default_retained_schema_pages_errors_and_deadline() {
    let mut fx = fixture();
    let commit_b = fx.advance_target_to_b();
    assert_eq!(commit_b, TARGET_B_SHA);
    let gen_a = fx.generation_a.clone();
    let gen_b = fx.generation_b.clone().unwrap();
    let blobs_b = fx.blobs(&gen_b);
    let oracle_b = oracle_literal_hits(&blobs_b, "shared_needle", false, |path| {
        owner_from_fixture_catalog(path) == Some(MOUNT_UNICODE)
    });
    let oracle_b_cs = oracle_literal_hits(&blobs_b, "shared_needle", true, |path| {
        owner_from_fixture_catalog(path) == Some(MOUNT_UNICODE)
    });

    // Untracked live content written after the fixed B index build must never
    // leak into either old or opt-in scoped fixed-snapshot results.
    write(
        &fx.mount_dir(MOUNT_UNICODE),
        "src/dirty_scope_only.txt",
        "dirty_scope_only shared_needle\n",
    );
    // Malformed/unsupported catalog copy for the #309 error matrix. Prepared
    // before any router opens the fixture index.
    let unsupported_scope_idx = fx.base.path().join("index-scope-unsupported");
    copy_dir_all(&fx.idx, &unsupported_scope_idx);
    let unsupported_manifest_path = unsupported_scope_idx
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

    let service = RetainedService::new(
        &fx.idx,
        &fx.root,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&gen_a).unwrap());
    drop(service.pin_generation(&gen_b).unwrap());
    service.switch_default(&gen_a, &gen_b).unwrap();
    let (retained_port, retained_server) = start_router(
        retained_file_xref_history_refs_blame_search_router(Arc::clone(&service)),
    )
    .await;
    let (retained_zero_port, retained_zero_server) = start_router(
        retained_file_xref_history_refs_blame_search_router_with_deadline(
            Arc::clone(&service),
            Duration::ZERO,
        ),
    )
    .await;
    let (port_b, server_b) = start_default_router(&fx.idx, &gen_b, None).await;
    let (zero_port, zero_server) =
        start_default_router(&fx.idx, &gen_b, Some(Duration::ZERO)).await;

    let with_scope = |base: &str| format!("{base}&scope_evidence=1");
    let old_url = search_url_with_mount(
        Some(MOUNT_UNICODE),
        Some(&gen_b),
        "shared_needle",
        Some(3),
        Some(0),
    );
    let scope_url = with_scope(&old_url);
    let (status, _headers, old_page, _) = http_json(port_b, "GET", &old_url).await;
    assert_eq!(status, 200, "{old_page}");
    assert_search_shape(&old_page);
    let (status, headers, scoped_page, raw_scoped) = http_json(port_b, "GET", &scope_url).await;
    assert_eq!(status, 200, "{scoped_page}");
    assert_scope_search_shape(&scoped_page, MOUNT_UNICODE);
    assert_eq!(scoped_page["snapshot_id"], gen_b);
    assert_eq!(scoped_page["hits"], json!(oracle_b[..3]));
    assert_eq!(scoped_page["truncated"], true);
    assert_eq!(scoped_page["complete"], false);
    assert_eq!(scoped_page["next_offset"], 3);
    let mut old_eight = scoped_page.as_object().unwrap().clone();
    old_eight.remove("mount");
    assert_eq!(Value::Object(old_eight), old_page);
    assert_eq!(
        header_value(&headers, "content-length"),
        Some(raw_scoped.len().to_string().as_str())
    );
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );

    // Retained router shares exact scoped response bytes and HEAD GET fallback.
    let (status, _, retained_scoped, retained_raw) =
        http_json(retained_port, "GET", &scope_url).await;
    assert_eq!(status, 200, "{retained_scoped}");
    assert_eq!(retained_scoped, scoped_page);
    assert_eq!(retained_raw, raw_scoped);
    let (head_status, head_headers, head_body) = http_raw(retained_port, "HEAD", &scope_url).await;
    assert_eq!(head_status, 200);
    assert!(head_body.is_empty());
    assert_eq!(
        header_value(&head_headers, "content-length"),
        Some(raw_scoped.len().to_string().as_str())
    );

    // Retained fixed-generation router applies the same #309 opt-in strict
    // query, pin, selector and catalog errors with no fabricated evidence.
    let retained_base = search_url_with_mount(
        Some(MOUNT_UNICODE),
        Some(&gen_b),
        "shared_needle",
        None,
        None,
    );
    for (query_suffix, expected_status, expected_code) in [
        ("scope_evidence=0", 400, "bad_request"),
        ("scope_evidence=1&scope_evidence=1", 400, "bad_request"),
        ("scope_evidence=1&%73cope_evidence=1", 400, "bad_request"),
        ("scope_evidence=1&foo=bar", 400, "bad_request"),
        ("scope_evidence=1&snapshot_id=wrong", 400, "bad_request"),
    ] {
        let (status, _, error, _) = http_json(
            retained_port,
            "GET",
            &format!("{retained_base}&{query_suffix}"),
        )
        .await;
        assert_error_envelope(status, &error, expected_status, expected_code);
        assert!(error.get("mount").is_none(), "{query_suffix}: {error}");
        assert_safe_error(
            &error,
            &[
                &fx.root.to_string_lossy(),
                &fx.idx.to_string_lossy(),
                "workspace_repositories",
            ],
        );
    }
    for (uri, expected_status, expected_code) in [
        (
            "/api/v1/search?q=shared_needle&snapshot_id=wrong&mount=missing&scope_evidence=1"
                .to_string(),
            409,
            "snapshot_mismatch",
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&scope_evidence=1",
                query_encode(&gen_b)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount={}&scope_evidence=1",
                query_encode(&gen_b),
                query_encode("a/")
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount=missing&scope_evidence=1",
                query_encode(&gen_b)
            ),
            404,
            "not_found",
        ),
    ] {
        let (status, _, error, _) = http_json(retained_port, "GET", &uri).await;
        assert_error_envelope(status, &error, expected_status, expected_code);
        assert!(error.get("mount").is_none(), "{uri}: {error}");
        assert_safe_error(
            &error,
            &[
                &fx.root.to_string_lossy(),
                &fx.idx.to_string_lossy(),
                "workspace_repositories",
            ],
        );
    }

    // Retained compound-invalid order: raw literal 400 before pin, pin 409
    // before mount/offset, opt-in mount 400 before offset, limit clamp is not
    // an error, and offset>10000 400 precedes selector/catalog/selection (old
    // non-opt-in requests keep exact #273 parity, including empty mount).
    let retained_compound: Vec<(String, u16, &str, Option<&str>)> = vec![
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount=missing&offset=10001&scope_evidence=1",
                query_encode(&gen_b)
            ),
            400,
            "bad_request",
            Some("offset 10001 exceeds the server limit of 10000"),
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount=missing&offset=100&scope_evidence=1",
                query_encode(&gen_b)
            ),
            404,
            "not_found",
            Some("mount selector is not present in this snapshot's workspace mount catalog"),
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount=missing&limit=999999&scope_evidence=1",
                query_encode(&gen_b)
            ),
            404,
            "not_found",
            Some("mount selector is not present in this snapshot's workspace mount catalog"),
        ),
        (
            "/api/v1/search?q=shared_needle&snapshot_id=wrong&mount=missing&offset=10001&scope_evidence=1"
                .to_string(),
            409,
            "snapshot_mismatch",
            None,
        ),
        (
            "/api/v1/search?q=shared_needle&snapshot_id=wrong&mount=missing&offset=10001&scope_evidence=true"
                .to_string(),
            400,
            "bad_request",
            Some("scope_evidence must be exactly 1"),
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&offset=10001&scope_evidence=1",
                query_encode(&gen_b)
            ),
            400,
            "bad_request",
            Some("scope_evidence=1 requires an explicit non-empty mount selector"),
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount=missing&offset=10001",
                query_encode(&gen_b)
            ),
            400,
            "bad_request",
            Some("offset 10001 exceeds the server limit of 10000"),
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount=missing&offset=100",
                query_encode(&gen_b)
            ),
            404,
            "not_found",
            Some("mount selector is not present in this snapshot's workspace mount catalog"),
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount=&offset=10001",
                query_encode(&gen_b)
            ),
            400,
            "bad_request",
            Some("offset 10001 exceeds the server limit of 10000"),
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount=missing&limit=999999",
                query_encode(&gen_b)
            ),
            404,
            "not_found",
            Some("mount selector is not present in this snapshot's workspace mount catalog"),
        ),
    ];
    for (uri, expected_status, expected_code, expected_error) in retained_compound {
        let (status, _, error, _) = http_json(retained_port, "GET", &uri).await;
        assert_error_envelope(status, &error, expected_status, expected_code);
        if let Some(expected_error) = expected_error {
            assert_eq!(error["error"], expected_error, "{uri}: {error}");
        }
        assert!(error.get("mount").is_none(), "{uri}: {error}");
        assert_safe_error(
            &error,
            &[
                &fx.root.to_string_lossy(),
                &fx.idx.to_string_lossy(),
                "workspace_repositories",
            ],
        );
    }

    // Every mount returns the exact evaluator-resolved canonical literal in
    // mount, including nested/sibling/Unicode/+/% mounts, and old 8 fields
    // are field-equal to the same non-opt-in request.
    for mount in ALL_MOUNTS {
        let url =
            search_url_with_mount(Some(mount), Some(&gen_b), "shared_needle", Some(100), None);
        let (status, _, old, _) = http_json(port_b, "GET", &url).await;
        assert_eq!(status, 200, "{mount}: {old}");
        assert_search_shape(&old);
        let (status, _, scoped, _) = http_json(port_b, "GET", &with_scope(&url)).await;
        assert_eq!(status, 200, "{mount}: {scoped}");
        assert_scope_search_shape(&scoped, mount);
        let mut old_eight = scoped.as_object().unwrap().clone();
        old_eight.remove("mount");
        assert_eq!(Value::Object(old_eight), old, "{mount}");
        for hit in scoped["hits"].as_array().unwrap() {
            assert_eq!(
                owner_from_fixture_catalog(hit["path"].as_str().unwrap()),
                Some(mount)
            );
        }
    }

    // Once-decoded opt-in value/key variants (`%31`, `%73cope_evidence`) are
    // accepted, and empty hits / complete=false / subsequent pages all carry
    // the scope evidence.
    let encoded_key = format!(
        "/api/v1/search?q=shared_needle&snapshot_id={}&mount={}&%73cope_evidence=%31",
        query_encode(&gen_b),
        query_encode(MOUNT_UNICODE)
    );
    let (status, _, encoded_scoped, _) = http_json(port_b, "GET", &encoded_key).await;
    assert_eq!(status, 200, "{encoded_scoped}");
    assert_scope_search_shape(&encoded_scoped, MOUNT_UNICODE);
    let no_hit_old = search_url_with_mount(
        Some(MOUNT_UNICODE),
        Some(&gen_b),
        "case:yes no_such_mount_needle_xyz",
        Some(10),
        None,
    );
    let (status, _, no_hit_old_payload, _) = http_json(port_b, "GET", &no_hit_old).await;
    assert_eq!(status, 200, "{no_hit_old_payload}");
    let (status, _, no_hit_scoped, _) = http_json(port_b, "GET", &with_scope(&no_hit_old)).await;
    assert_eq!(status, 200, "{no_hit_scoped}");
    assert_scope_search_shape(&no_hit_scoped, MOUNT_UNICODE);
    assert_eq!(no_hit_scoped["hits"], json!([]));
    assert_eq!(no_hit_scoped["complete"], true);
    let mut no_hit_eight = no_hit_scoped.as_object().unwrap().clone();
    no_hit_eight.remove("mount");
    assert_eq!(Value::Object(no_hit_eight), no_hit_old_payload);

    let short_old = search_url_with_mount(
        Some(MOUNT_UNICODE),
        Some(&gen_b),
        "case:yes qz",
        Some(10),
        None,
    );
    let (status, _, short_old_payload, _) = http_json(port_b, "GET", &short_old).await;
    assert_eq!(status, 200, "{short_old_payload}");
    let (status, _, short_scoped, _) = http_json(port_b, "GET", &with_scope(&short_old)).await;
    assert_eq!(status, 200, "{short_scoped}");
    assert_scope_search_shape(&short_scoped, MOUNT_UNICODE);
    assert_eq!(short_scoped["full_scan"], true);
    assert_eq!(short_scoped["hits"], json!([]));
    let mut short_eight = short_scoped.as_object().unwrap().clone();
    short_eight.remove("mount");
    assert_eq!(Value::Object(short_eight), short_old_payload);

    // Dirty/untracked live content written after the fixed B snapshot must
    // still return a 200 with evaluator scope evidence and empty hits.
    let dirty_old = search_url_with_mount(
        Some(MOUNT_UNICODE),
        Some(&gen_b),
        "dirty_scope_only",
        Some(10),
        None,
    );
    let (status, _, dirty_old_payload, _) = http_json(port_b, "GET", &dirty_old).await;
    assert_eq!(status, 200, "{dirty_old_payload}");
    assert_search_shape(&dirty_old_payload);
    assert_eq!(dirty_old_payload["hits"], json!([]));
    let (status, _, dirty_scoped, _) = http_json(port_b, "GET", &with_scope(&dirty_old)).await;
    assert_eq!(status, 200, "{dirty_scoped}");
    assert_scope_search_shape(&dirty_scoped, MOUNT_UNICODE);
    assert_eq!(dirty_scoped["hits"], json!([]));
    let mut dirty_eight = dirty_scoped.as_object().unwrap().clone();
    dirty_eight.remove("mount");
    assert_eq!(Value::Object(dirty_eight), dirty_old_payload);

    let regex_q = "case:yes /shared_needle_epsilon/";
    let regex_old =
        search_url_with_mount(Some(MOUNT_UNICODE), Some(&gen_b), regex_q, Some(100), None);
    let (status, _, regex_old_payload, _) = http_json(port_b, "GET", &regex_old).await;
    assert_eq!(status, 200, "{regex_old_payload}");
    let (status, _, regex_scoped, _) = http_json(port_b, "GET", &with_scope(&regex_old)).await;
    assert_eq!(status, 200, "{regex_scoped}");
    assert_scope_search_shape(&regex_scoped, MOUNT_UNICODE);
    assert!(!regex_scoped["hits"].as_array().unwrap().is_empty());
    let mut regex_eight = regex_scoped.as_object().unwrap().clone();
    regex_eight.remove("mount");
    assert_eq!(Value::Object(regex_eight), regex_old_payload);

    let page2_old = search_url_with_mount(
        Some(MOUNT_UNICODE),
        Some(&gen_b),
        "shared_needle",
        Some(3),
        Some(3),
    );
    let (status, _, page2_old_payload, _) = http_json(port_b, "GET", &page2_old).await;
    assert_eq!(status, 200, "{page2_old_payload}");
    let (status, _, page2_scoped, _) = http_json(port_b, "GET", &with_scope(&page2_old)).await;
    assert_eq!(status, 200, "{page2_scoped}");
    assert_scope_search_shape(&page2_scoped, MOUNT_UNICODE);
    assert_eq!(page2_scoped["hits"], json!(oracle_b[3..6]));
    assert_eq!(page2_scoped["next_offset"], 6);
    assert_eq!(page2_scoped["complete"], false);
    let mut page2_eight = page2_scoped.as_object().unwrap().clone();
    page2_eight.remove("mount");
    assert_eq!(Value::Object(page2_eight), page2_old_payload);

    // Scoped K vs global K filled by another mount; opt-in evidence present.
    let global_k =
        search_url_with_mount(None, Some(&gen_b), "case:yes shared_needle", Some(3), None);
    let (status, _, global_top, _) = http_json(port_b, "GET", &global_k).await;
    assert_eq!(status, 200, "{global_top}");
    assert!(global_top["hits"]
        .as_array()
        .unwrap()
        .iter()
        .all(|hit| hit["path"] == "a/src/same.c"));
    let scoped_k = with_scope(&search_url_with_mount(
        Some(MOUNT_UNICODE),
        Some(&gen_b),
        "case:yes shared_needle",
        Some(3),
        None,
    ));
    let (status, _, scoped_k_payload, _) = http_json(port_b, "GET", &scoped_k).await;
    assert_eq!(status, 200, "{scoped_k_payload}");
    assert_scope_search_shape(&scoped_k_payload, MOUNT_UNICODE);
    assert_eq!(scoped_k_payload["hits"], json!(oracle_b_cs[..3]));
    assert_eq!(scoped_k_payload["truncated"], true);
    assert_eq!(scoped_k_payload["next_offset"], 3);

    // Old requests omitting opt-in (including unknown query parameters on old
    // branches) keep exact old behavior and never gain mount.
    let old_unknown = format!(
        "/api/v1/search?q=shared_needle&snapshot_id={}&mount={}&foo=bar",
        query_encode(&gen_b),
        query_encode(MOUNT_UNICODE)
    );
    let (status, _, old_unknown_payload, _) = http_json(port_b, "GET", &old_unknown).await;
    assert_eq!(status, 200, "{old_unknown_payload}");
    assert_search_shape(&old_unknown_payload);
    assert!(old_unknown_payload.get("mount").is_none());

    // Opt-in structural/error matrix: strict one-decode/closed query shape,
    // missing/empty mount/pin, duplicate decoded keys, malformed values and
    // unknown params are 400 before admission/candidate reads; pin mismatch
    // keeps #273 priority; unknown/invalid mount keeps safe typed errors.
    let valid_mount = query_encode(MOUNT_UNICODE);
    let error_urls: Vec<(String, u16, &str)> = vec![
        (format!("/api/v1/search?q=shared_needle&snapshot_id={}&mount={}&scope_evidence=0", query_encode(&gen_b), valid_mount), 400, "bad_request"),
        (format!("/api/v1/search?q=shared_needle&snapshot_id={}&mount={}&scope_evidence=true", query_encode(&gen_b), valid_mount), 400, "bad_request"),
        (format!("/api/v1/search?q=shared_needle&snapshot_id={}&mount={}&scope_evidence=", query_encode(&gen_b), valid_mount), 400, "bad_request"),
        (format!("/api/v1/search?q=shared_needle&snapshot_id={}&mount={}&scope_evidence=null", query_encode(&gen_b), valid_mount), 400, "bad_request"),
        (format!("/api/v1/search?q=shared_needle&snapshot_id={}&mount={}&scope_evidence=01", query_encode(&gen_b), valid_mount), 400, "bad_request"),
        (format!("/api/v1/search?q=shared_needle&snapshot_id={}&mount={}&scope_evidence=%ZZ", query_encode(&gen_b), valid_mount), 400, "bad_request"),
        (format!("/api/v1/search?q=shared_needle&snapshot_id={}&mount={}&scope_evidence=%FF", query_encode(&gen_b), valid_mount), 400, "bad_request"),
        (format!("/api/v1/search?q=shared_needle&snapshot_id={}&mount={}&scope_evidence=1&scope_evidence=1", query_encode(&gen_b), valid_mount), 400, "bad_request"),
        (format!("/api/v1/search?q=shared_needle&snapshot_id={}&mount={}&%73cope_evidence=1&scope_evidence=1", query_encode(&gen_b), valid_mount), 400, "bad_request"),
        (format!("/api/v1/search?q=shared_needle&snapshot_id={}&mount={}&scope_evidence=1&foo=bar", query_encode(&gen_b), valid_mount), 400, "bad_request"),
        (format!("/api/v1/search?q=shared_needle&q=shared_needle&snapshot_id={}&mount={}&scope_evidence=1", query_encode(&gen_b), valid_mount), 400, "bad_request"),
        (format!("/api/v1/search?q=shared_needle&snapshot_id={}&snapshot_id={}&mount={}&scope_evidence=1", query_encode(&gen_b), query_encode(&gen_b), valid_mount), 400, "bad_request"),
        (format!("/api/v1/search?q=shared_needle&snapshot_id={}&mount={}&mount={}&scope_evidence=1", query_encode(&gen_b), valid_mount, valid_mount), 400, "bad_request"),
        (format!("/api/v1/search?q=shared_needle&snapshot_id={}&scope_evidence=1", query_encode(&gen_b)), 400, "bad_request"),
        (format!("/api/v1/search?q=shared_needle&snapshot_id={}&mount=&scope_evidence=1", query_encode(&gen_b)), 400, "bad_request"),
        (format!("/api/v1/search?q=shared_needle&mount={}&scope_evidence=1", valid_mount), 400, "bad_request"),
        (format!("/api/v1/search?q=shared_needle&snapshot_id=&mount={}&scope_evidence=1", valid_mount), 400, "bad_request"),
        (format!("/api/v1/search?q=shared_needle&snapshot_id={}&mount={}&scope_evidence=1", query_encode(&gen_a), valid_mount), 409, "snapshot_mismatch"),
        (format!("/api/v1/search?q=shared_needle&snapshot_id=wrong&mount={}&scope_evidence=0", valid_mount), 400, "bad_request"),
        ("/api/v1/search?q=shared_needle&snapshot_id=wrong&mount=missing&scope_evidence=true".to_string(), 400, "bad_request"),
        ("/api/v1/search?q=shared_needle&snapshot_id=wrong&scope_evidence=1".to_string(), 409, "snapshot_mismatch"),
        ("/api/v1/search?q=shared_needle&snapshot_id=wrong&mount=missing&scope_evidence=1".to_string(), 409, "snapshot_mismatch"),
        (format!("/api/v1/search?q=shared_needle&snapshot_id={}&mount={}&scope_evidence=1", query_encode(&format!(" {gen_b} ")), valid_mount), 409, "snapshot_mismatch"),
        (format!("/api/v1/search?q=shared_needle&snapshot_id={}&mount=a%2F&scope_evidence=1", query_encode(&gen_b)), 400, "bad_request"),
        (format!("/api/v1/search?q=shared_needle&snapshot_id={}&mount=missing&scope_evidence=1", query_encode(&gen_b)), 404, "not_found"),
        (format!("/api/v1/search?q=shared_needle&snapshot_id={}&mount=shared%2Fproject&scope_evidence=1", query_encode(&gen_b)), 404, "not_found"),
        ("/api/v1/search?q=shared_needle&snapshot_id=x&scope_evidence=1&%ZZ=1".to_string(), 400, "bad_request"),
    ];
    for (uri, expected_status, expected_code) in error_urls {
        let (status, _, error, _) = http_json(port_b, "GET", &uri).await;
        assert_error_envelope(status, &error, expected_status, expected_code);
        assert!(error.get("mount").is_none(), "{uri}: {error}");
        assert_safe_error(
            &error,
            &[
                &fx.root.to_string_lossy(),
                &fx.idx.to_string_lossy(),
                "workspace_repositories",
            ],
        );
    }
    for mount in ["a/", "./a", "a//tools", "a/../b", "/a", "a\\tools", "a:b"] {
        let uri = format!(
            "/api/v1/search?q=shared_needle&snapshot_id={}&mount={}&scope_evidence=1",
            query_encode(&gen_b),
            query_encode(mount)
        );
        let (status, _, error, _) = http_json(port_b, "GET", &uri).await;
        assert_error_envelope(status, &error, 400, "bad_request");
        assert_eq!(
            error["error"],
            "mount selector must be a non-empty normalized workspace-relative mount identity"
        );
        assert!(error.get("mount").is_none());
        assert_safe_error(
            &error,
            &[
                &fx.root.to_string_lossy(),
                &fx.idx.to_string_lossy(),
                "workspace_repositories",
            ],
        );
    }
    for mount in ["A", "a ", "a/src/same.c", "shared/project"] {
        let uri = format!(
            "/api/v1/search?q=shared_needle&snapshot_id={}&mount={}&scope_evidence=1",
            query_encode(&gen_b),
            query_encode(mount)
        );
        let (status, _, error, _) = http_json(port_b, "GET", &uri).await;
        assert_error_envelope(status, &error, 404, "not_found");
        assert!(error.get("mount").is_none());
        assert_safe_error(
            &error,
            &[
                &fx.root.to_string_lossy(),
                &fx.idx.to_string_lossy(),
                "workspace_repositories",
            ],
        );
    }

    // Default-router compound-invalid order (same boundaries as retained):
    // literal 400 before pin, pin 409 before mount/offset, opt-in mount 400
    // before offset, limit clamp never 400, offset hard bound 400 before
    // selector/catalog/selection; old non-opt-in requests keep #273 parity.
    let default_compound: Vec<(String, u16, &str, Option<&str>)> = vec![
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount=missing&offset=10001&scope_evidence=1",
                query_encode(&gen_b)
            ),
            400,
            "bad_request",
            Some("offset 10001 exceeds the server limit of 10000"),
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount=a%2F&offset=10001&scope_evidence=1",
                query_encode(&gen_b)
            ),
            400,
            "bad_request",
            Some("offset 10001 exceeds the server limit of 10000"),
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount=missing&offset=100&scope_evidence=1",
                query_encode(&gen_b)
            ),
            404,
            "not_found",
            Some("mount selector is not present in this snapshot's workspace mount catalog"),
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount=missing&limit=999999&scope_evidence=1",
                query_encode(&gen_b)
            ),
            404,
            "not_found",
            Some("mount selector is not present in this snapshot's workspace mount catalog"),
        ),
        (
            "/api/v1/search?q=shared_needle&snapshot_id=wrong&mount=missing&offset=10001&scope_evidence=1"
                .to_string(),
            409,
            "snapshot_mismatch",
            None,
        ),
        (
            "/api/v1/search?q=shared_needle&snapshot_id=wrong&mount=missing&offset=10001&scope_evidence=true"
                .to_string(),
            400,
            "bad_request",
            Some("scope_evidence must be exactly 1"),
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&offset=10001&scope_evidence=1",
                query_encode(&gen_b)
            ),
            400,
            "bad_request",
            Some("scope_evidence=1 requires an explicit non-empty mount selector"),
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount=missing&offset=10001",
                query_encode(&gen_b)
            ),
            400,
            "bad_request",
            Some("offset 10001 exceeds the server limit of 10000"),
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount=missing&offset=100",
                query_encode(&gen_b)
            ),
            404,
            "not_found",
            Some("mount selector is not present in this snapshot's workspace mount catalog"),
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount=&offset=10001",
                query_encode(&gen_b)
            ),
            400,
            "bad_request",
            Some("offset 10001 exceeds the server limit of 10000"),
        ),
        (
            format!(
                "/api/v1/search?q=shared_needle&snapshot_id={}&mount=missing&limit=999999",
                query_encode(&gen_b)
            ),
            404,
            "not_found",
            Some("mount selector is not present in this snapshot's workspace mount catalog"),
        ),
        (
            "/api/v1/search?q=shared_needle&snapshot_id=wrong&mount=missing&offset=10001"
                .to_string(),
            409,
            "snapshot_mismatch",
            None,
        ),
    ];
    for (uri, expected_status, expected_code, expected_error) in default_compound {
        let (status, _, error, _) = http_json(port_b, "GET", &uri).await;
        assert_error_envelope(status, &error, expected_status, expected_code);
        if let Some(expected_error) = expected_error {
            assert_eq!(error["error"], expected_error, "{uri}: {error}");
        }
        assert!(error.get("mount").is_none(), "{uri}: {error}");
        assert_safe_error(
            &error,
            &[
                &fx.root.to_string_lossy(),
                &fx.idx.to_string_lossy(),
                "workspace_repositories",
            ],
        );
    }

    // Zero deadline: valid opt-in maps typed 504 without scope evidence;
    // structural missing-mount error wins over deadline; wrong pin keeps 409.
    let (status, _, error, _) = http_json(zero_port, "GET", &scope_url).await;
    assert_error_envelope(status, &error, 504, "search_deadline_exceeded");
    assert!(error.get("mount").is_none());
    let missing_mount_zero = format!(
        "/api/v1/search?q=shared_needle&snapshot_id={}&scope_evidence=1",
        query_encode(&gen_b)
    );
    let (status, _, error, _) = http_json(zero_port, "GET", &missing_mount_zero).await;
    assert_error_envelope(status, &error, 400, "bad_request");
    let (status, _, error, _) = http_json(
        zero_port,
        "GET",
        &format!(
            "/api/v1/search?q=shared_needle&snapshot_id=wrong&mount={}&scope_evidence=1",
            valid_mount
        ),
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    let (status, _, error, _) = http_json(retained_zero_port, "GET", &scope_url).await;
    assert_error_envelope(status, &error, 504, "search_deadline_exceeded");
    assert!(error.get("mount").is_none());

    // Subset snapshot: selected mount works with evidence, unselected mount is
    // 404 not_found under opt-in; unscoped old behavior unchanged.
    stop_router(server_b).await;
    stop_router(zero_server).await;
    stop_router(retained_server).await;
    stop_router(retained_zero_server).await;

    // Malformed/unsupported catalog: typed safe 409 under opt-in, no evidence,
    // old unscoped search still returns the exact eight-field shape.
    let (unsupported_scope_port, unsupported_scope_server) =
        start_default_router(&unsupported_scope_idx, &gen_b, None).await;
    let unsupported_scope_uri = with_scope(&search_url_with_mount(
        Some(MOUNT_UNICODE),
        Some(&gen_b),
        "shared_needle",
        None,
        None,
    ));
    let (status, _, error, _) =
        http_json(unsupported_scope_port, "GET", &unsupported_scope_uri).await;
    assert_error_envelope(status, &error, 409, "mount_search_catalog_unsupported");
    assert!(error.get("mount").is_none());
    assert_safe_error(
        &error,
        &[
            &unsupported_scope_idx.to_string_lossy(),
            "workspace_repositories",
            "unexpected_internal_field",
        ],
    );
    let (status, _, old_unsupported, _) = http_json(
        unsupported_scope_port,
        "GET",
        &search_url_with_mount(None, Some(&gen_b), "shared_needle", None, None),
    )
    .await;
    assert_eq!(status, 200, "{old_unsupported}");
    assert_search_shape(&old_unsupported);
    assert!(old_unsupported.get("mount").is_none());
    stop_router(unsupported_scope_server).await;

    let subset_idx = fx.base.path().join("index-scope-subset");
    let mut opts = IndexOptions::new(&fx.root, &subset_idx);
    opts.selected_mounts = Some(vec![MOUNT_NESTED.to_string(), MOUNT_UNICODE.to_string()]);
    let subset_report = build_index(&opts).unwrap();
    let subset_gen = subset_report.generation.clone();
    let (subset_port, subset_server) = start_default_router(&subset_idx, &subset_gen, None).await;
    let nested_url = with_scope(&search_url_with_mount(
        Some(MOUNT_NESTED),
        Some(&subset_gen),
        "shared_needle",
        Some(10),
        None,
    ));
    let (status, _, nested_payload, _) = http_json(subset_port, "GET", &nested_url).await;
    assert_eq!(status, 200, "{nested_payload}");
    assert_scope_search_shape(&nested_payload, MOUNT_NESTED);
    let unselected_url = with_scope(&search_url_with_mount(
        Some(MOUNT_PARENT),
        Some(&subset_gen),
        "shared_needle",
        None,
        None,
    ));
    let (status, _, error, _) = http_json(subset_port, "GET", &unselected_url).await;
    assert_error_envelope(status, &error, 404, "not_found");
    assert_safe_error(
        &error,
        &[&subset_idx.to_string_lossy(), "workspace_repositories"],
    );
    stop_router(subset_server).await;

    // Legacy plain single-repo snapshot: opt-in mount error 409 unavailable,
    // unscoped old search still returns old eight-field shape.
    let plain_root = fx.base.path().join("plain-scope-root");
    let plain_idx = fx.base.path().join("plain-scope-index");
    write(
        &plain_root,
        "src/main.c",
        "int plain_scope_helper(void) { return 1; }\n",
    );
    let plain_report = build_index(&IndexOptions::new(&plain_root, &plain_idx)).unwrap();
    let plain_gen = plain_report.generation.clone();
    let (plain_port, plain_server) = start_default_router(&plain_idx, &plain_gen, None).await;
    let plain_opt = format!(
        "/api/v1/search?q=plain_scope_helper&snapshot_id={}&mount=src&scope_evidence=1",
        query_encode(&plain_gen)
    );
    let (status, _, error, _) = http_json(plain_port, "GET", &plain_opt).await;
    assert_error_envelope(status, &error, 409, "mount_search_catalog_unavailable");
    assert!(error.get("mount").is_none());
    let plain_old = search_url_with_mount(None, Some(&plain_gen), "plain_scope_helper", None, None);
    let (status, _, old_payload, _) = http_json(plain_port, "GET", &plain_old).await;
    assert_eq!(status, 200, "{old_payload}");
    assert_search_shape(&old_payload);
    assert!(old_payload.get("mount").is_none());
    stop_router(plain_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn context_search_explicit_mount_real_git_ab_oracle_errors_and_retained_parity() {
    let mut fx = fixture();
    let commit_b = fx.advance_target_to_b();
    assert_eq!(commit_b, TARGET_B_SHA);
    let gen_a = fx.generation_a.clone();
    let gen_b = fx.generation_b.clone().unwrap();
    let blobs_b = fx.blobs(&gen_b);
    let oracle_unicode = oracle_literal_hits(&blobs_b, "shared_needle", false, |path| {
        owner_from_fixture_catalog(path) == Some(MOUNT_UNICODE)
    });
    let oracle_parent = oracle_literal_hits(&blobs_b, "shared_needle", false, |path| {
        owner_from_fixture_catalog(path) == Some(MOUNT_PARENT)
    });
    assert!(!oracle_unicode.is_empty());
    assert!(!oracle_parent.is_empty());

    // Unsupported catalog copy and explicit mount subset index are prepared
    // before the dirty/untracked live file is written.
    let unsupported_idx = fx.base.path().join("index-context-unsupported");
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

    let subset_idx = fx.base.path().join("index-context-subset");
    let mut subset_opts = IndexOptions::new(&fx.root, &subset_idx);
    subset_opts.selected_mounts = Some(vec![MOUNT_NESTED.to_string(), MOUNT_UNICODE.to_string()]);
    let subset_report = build_index(&subset_opts).unwrap();
    let subset_gen = subset_report.generation.clone();

    let plain_root = fx.base.path().join("plain-context-root");
    let plain_idx = fx.base.path().join("plain-context-index");
    write(
        &plain_root,
        "src/main.c",
        "int plain_context_helper(void) { return 1; }\n",
    );
    let plain_report = build_index(&IndexOptions::new(&plain_root, &plain_idx)).unwrap();
    let plain_gen = plain_report.generation.clone();

    // Live dirty/untracked content under the scoped mount after fixed B index
    // build must not leak into either scoped context items or direct GET.
    write(
        &fx.mount_dir(MOUNT_UNICODE),
        "src/dirty_context_scope.txt",
        "dirty_context_scope shared_needle\n",
    );

    let service = RetainedService::new(
        &fx.idx,
        &fx.root,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&gen_a).unwrap());
    drop(service.pin_generation(&gen_b).unwrap());
    service.switch_default(&gen_a, &gen_b).unwrap();
    let (retained_port, retained_server) =
        start_router(retained_context_batch_router(Arc::clone(&service), &gen_a, &gen_b).unwrap())
            .await;
    let (port_b, server_b) = start_default_router(&fx.idx, &gen_b, None).await;

    let scope_url = |mount: &str, q: &str, limit: Option<usize>| {
        format!(
            "{}&scope_evidence=1",
            search_url_with_mount(Some(mount), Some(&gen_b), q, limit, Some(0))
        )
    };
    let old_url = search_url_with_mount(
        Some(MOUNT_UNICODE),
        Some(&gen_b),
        "shared_needle",
        Some(100),
        Some(0),
    );
    let (status, _, old_mount_data, _) = http_json(port_b, "GET", &old_url).await;
    assert_eq!(status, 200, "{old_mount_data}");
    assert_search_shape(&old_mount_data);
    let unscoped_old_url =
        search_url_with_mount(None, Some(&gen_b), "shared_needle", Some(100), Some(0));
    let (status, _, old_unscoped_data, _) = http_json(port_b, "GET", &unscoped_old_url).await;
    assert_eq!(status, 200, "{old_unscoped_data}");
    assert_search_shape(&old_unscoped_data);

    let (status, _, unicode_scoped, _) = http_json(
        port_b,
        "GET",
        &scope_url(MOUNT_UNICODE, "shared_needle", Some(100)),
    )
    .await;
    assert_eq!(status, 200, "{unicode_scoped}");
    assert_scope_search_shape(&unicode_scoped, MOUNT_UNICODE);
    assert_eq!(unicode_scoped["hits"], json!(oracle_unicode));
    let mut unicode_old_eight = unicode_scoped.as_object().unwrap().clone();
    unicode_old_eight.remove("mount");
    assert_eq!(Value::Object(unicode_old_eight), old_mount_data);

    let (status, _, unicode_page1, _) = http_json(
        port_b,
        "GET",
        &scope_url(MOUNT_UNICODE, "shared_needle", Some(1)),
    )
    .await;
    assert_eq!(status, 200, "{unicode_page1}");
    assert_scope_search_shape(&unicode_page1, MOUNT_UNICODE);
    assert_eq!(unicode_page1["hits"], json!(oracle_unicode[..1]));
    assert_eq!(unicode_page1["complete"], false);
    assert_eq!(unicode_page1["truncated"], true);
    assert_eq!(unicode_page1["next_offset"], 1);
    // Global unscoped top-K is owned by another mount, while the scoped K
    // still returns the selected mount's real first hit.
    let (status, _, global_k, _) = http_json(
        port_b,
        "GET",
        &search_url_with_mount(None, Some(&gen_b), "shared_needle", Some(1), None),
    )
    .await;
    assert_eq!(status, 200, "{global_k}");
    assert_eq!(
        global_k["hits"][0]["path"],
        format!("{MOUNT_PARENT}/src/same.c")
    );
    assert_eq!(
        unicode_page1["hits"][0]["path"],
        oracle_unicode[0]["path"].as_str().unwrap()
    );

    let mut direct_items = Vec::new();
    let mut expected_direct = Vec::new();
    for (mount, q, limit) in [
        (MOUNT_UNICODE, "shared_needle", Some(100)),
        (MOUNT_UNICODE, "shared_needle", Some(3)),
        (MOUNT_UNICODE, "shared_needle", Some(1)),
        (MOUNT_UNICODE, "case:yes qz", Some(10)),
        (MOUNT_UNICODE, "case:yes /shared_needle_epsilon/", Some(100)),
        (MOUNT_UNICODE, "dirty_context_scope", Some(10)),
        (MOUNT_PARENT, "shared_needle", Some(100)),
    ] {
        direct_items.push(json!({"kind": "search", "q": q, "limit": limit, "mount": mount}));
        let url = scope_url(mount, q, limit);
        let (status, _, data, _) = http_json(port_b, "GET", &url).await;
        assert_eq!(status, 200, "{url}: {data}");
        assert_scope_search_shape(&data, mount);
        expected_direct.push(data);
    }
    assert!(expected_direct[3]["full_scan"].as_bool().unwrap());
    assert_eq!(expected_direct[3]["hits"], json!([]));
    assert_eq!(expected_direct[4]["hits"].as_array().unwrap().len(), 1);
    assert_eq!(expected_direct[5]["hits"], json!([]));
    assert_eq!(expected_direct[6]["hits"], json!(oracle_parent));
    for data in &expected_direct {
        let mount = data["mount"].as_str().unwrap();
        for hit in data["hits"].as_array().unwrap() {
            let path = hit["path"].as_str().unwrap();
            assert!(
                path == mount || path.starts_with(&format!("{mount}/")),
                "scoped hit {path:?} outside {mount:?}"
            );
        }
    }

    // A scoped item must read/charge only the selected mount's source. Mount
    // `a/tools` has one small owned candidate NESTED_SAME; query `shared_needle`
    // scans it once and renders its one hit once, so the shared work must be
    // exactly 2 * NESTED_SAME bytes (never other mounts' larger blobs).
    let (status, _, single_scoped, _) = http_post_json(
        port_b,
        "/api/v1/context",
        &json!({
            "snapshot_id": gen_b,
            "items": [{
                "kind": "search",
                "q": "shared_needle",
                "limit": 100,
                "mount": MOUNT_NESTED
            }]
        }),
    )
    .await;
    assert_eq!(status, 200, "{single_scoped}");
    assert_eq!(single_scoped["items"][0]["ok"], true, "{single_scoped}");
    assert_eq!(
        single_scoped["items"][0]["data"]["mount"], MOUNT_NESTED,
        "{single_scoped}"
    );
    assert_eq!(
        single_scoped["work"]["file_bytes_read"].as_u64().unwrap(),
        (2 * NESTED_SAME.len()) as u64,
        "scoped item must charge scan+render only for its selected mount: {single_scoped}"
    );
    assert_eq!(
        single_scoped["work"]["search_items_ok"], 1,
        "{single_scoped}"
    );

    let mut items = vec![
        json!({"kind": "search", "q": "shared_needle"}),
        json!({"kind": "search", "q": "shared_needle", "limit": 100, "mount": MOUNT_UNICODE}),
        json!({"kind": "search", "q": "shared_needle", "limit": 3, "mount": MOUNT_UNICODE}),
        json!({"kind": "search", "q": "shared_needle", "limit": 1, "mount": MOUNT_UNICODE}),
    ];
    items.extend(direct_items[3..].iter().cloned());
    items.extend([
        json!({"kind": "search", "q": "shared_needle", "mount": ""}),
        json!({"kind": "search", "q": "shared_needle", "mount": "a/"}),
        json!({"kind": "search", "q": "shared_needle", "mount": "shared/project"}),
        json!({"kind": "search", "q": "shared_needle", "mount": "a/src/same.c"}),
        json!({"kind": "search", "q": "shared_needle"}),
    ]);
    assert_eq!(items.len(), 13);
    let body = json!({"snapshot_id": gen_b, "items": items});
    let (status, headers, batch, raw) = http_post_json(port_b, "/api/v1/context", &body).await;
    assert_eq!(status, 200, "{batch}");
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(
        batch["response_bytes"].as_u64().unwrap() as usize,
        raw.len()
    );
    assert_eq!(batch["complete"], true, "{batch}");
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out[0]["data"], old_unscoped_data);
    assert!(out[0]["data"].get("mount").is_none());
    assert_eq!(out[1]["data"], expected_direct[0]);
    assert_eq!(out[2]["data"], expected_direct[1]);
    let expected_k = unicode_page1.clone();
    assert_eq!(expected_k["mount"], MOUNT_UNICODE);
    assert_eq!(out[3]["data"], expected_k);
    for (expected_index, data) in (4..).zip(expected_direct[3..].iter()) {
        assert_eq!(out[expected_index]["ok"], true, "{}", out[expected_index]);
        assert_eq!(out[expected_index]["data"], *data);
    }
    assert_eq!(out[8]["ok"], false, "{}", out[8]);
    assert_eq!(out[8]["error"]["code"], "bad_request", "{}", out[8]);
    assert_eq!(out[9]["error"]["code"], "bad_request", "{}", out[9]);
    assert_eq!(out[10]["error"]["code"], "not_found", "{}", out[10]);
    assert_eq!(out[11]["error"]["code"], "not_found", "{}", out[11]);
    for item in &out[8..12] {
        assert!(item.get("data").is_none(), "{item}");
        assert_eq!(item["error"]["retryable"], false, "{item}");
    }
    assert_eq!(out[12]["ok"], true, "{}", out[12]);
    assert_eq!(out[12]["data"], old_unscoped_data);
    assert_eq!(batch["work"]["search_items_ok"], 9, "{batch}");
    assert_eq!(batch["work"]["successful_items"], 9, "{batch}");
    assert_eq!(batch["work"]["failed_items"], 4, "{batch}");
    assert_eq!(batch["work"]["skipped_items"], 0, "{batch}");
    assert!(batch["work"]["file_bytes_read"].as_u64().unwrap() > 0);

    // Structural mount type errors are request-level 400 with zero item work;
    // wrong top-level pin is batch 409 snapshot_mismatch before item errors.
    for (label, mount) in [
        ("null", json!(null)),
        ("number", json!(1)),
        ("bool", json!(true)),
        ("array", json!(["a"])),
        ("object", json!({"mount": "a"})),
    ] {
        let (status, _, error, _) = http_post_json(
            port_b,
            "/api/v1/context",
            &json!({
                "snapshot_id": gen_b,
                "items": [{"kind": "search", "q": "shared_needle", "mount": mount}]
            }),
        )
        .await;
        assert_error_envelope(status, &error, 400, "bad_request");
        assert!(error.get("items").is_none(), "{label}: {error}");
    }
    let (status, _, wrong, _) = http_post_json(
        port_b,
        "/api/v1/context",
        &json!({
            "snapshot_id": "wrong-pin",
            "items": [{"kind": "search", "q": "shared_needle", "mount": ""}]
        }),
    )
    .await;
    assert_error_envelope(status, &wrong, 409, "snapshot_mismatch");
    assert!(wrong.get("items").is_none(), "{wrong}");

    // Retained fixed-generation context router reuses the same evaluator,
    // budget and response bytes as the default fixed-generation router.
    let parity_body = json!({
        "snapshot_id": gen_b,
        "items": [
            {"kind": "search", "q": "shared_needle", "limit": 3, "mount": MOUNT_UNICODE},
            {"kind": "search", "q": "shared_needle", "limit": 2},
            {"kind": "search", "q": "shared_needle", "mount": "missing"}
        ]
    });
    let (default_status, _, default_batch, default_raw) =
        http_post_json(port_b, "/api/v1/context", &parity_body).await;
    let (retained_status, _, retained_batch, retained_raw) =
        http_post_json(retained_port, "/api/v1/context", &parity_body).await;
    assert_eq!(default_status, 200, "{default_batch}");
    assert_eq!(retained_status, 200, "{retained_batch}");
    assert_eq!(
        retained_raw, default_raw,
        "retained/default scoped context bytes differ"
    );
    assert_eq!(retained_batch["items"][0]["data"], expected_direct[1]);
    assert_eq!(retained_batch["items"][2]["error"]["code"], "not_found");
    assert_eq!(retained_batch["work"]["search_items_ok"], 2);

    stop_router(retained_server).await;
    stop_router(server_b).await;

    // Unsupported catalog maps to item-local 409 and preserves siblings.
    let (unsupported_port, unsupported_server) =
        start_default_router(&unsupported_idx, &gen_b, None).await;
    let (status, _, unsupported, _) = http_post_json(
        unsupported_port,
        "/api/v1/context",
        &json!({
            "snapshot_id": gen_b,
            "items": [
                {"kind": "search", "q": "shared_needle", "mount": MOUNT_UNICODE},
                {"kind": "search", "q": "shared_needle"}
            ]
        }),
    )
    .await;
    assert_eq!(status, 200, "{unsupported}");
    assert_eq!(
        unsupported["items"][0]["error"]["code"], "mount_search_catalog_unsupported",
        "{unsupported}"
    );
    assert_eq!(unsupported["items"][1]["ok"], true, "{unsupported}");
    assert_eq!(unsupported["work"]["search_items_ok"], 1, "{unsupported}");
    stop_router(unsupported_server).await;

    // Explicit mount subset: selected mount succeeds with evidence; an
    // unselected catalog mount is item-local 404 preserving siblings.
    let (subset_port, subset_server) = start_default_router(&subset_idx, &subset_gen, None).await;
    let (status, _, subset, _) = http_post_json(
        subset_port,
        "/api/v1/context",
        &json!({
            "snapshot_id": subset_gen,
            "items": [
                {"kind": "search", "q": "shared_needle", "mount": MOUNT_PARENT},
                {"kind": "search", "q": "shared_needle", "limit": 10, "mount": MOUNT_NESTED}
            ]
        }),
    )
    .await;
    assert_eq!(status, 200, "{subset}");
    assert_eq!(subset["items"][0]["error"]["code"], "not_found", "{subset}");
    assert_eq!(subset["items"][1]["ok"], true, "{subset}");
    assert_eq!(
        subset["items"][1]["data"]["mount"], MOUNT_NESTED,
        "{subset}"
    );
    assert_eq!(subset["work"]["search_items_ok"], 1, "{subset}");
    stop_router(subset_server).await;

    // Legacy plain single-repo catalog: explicit mount is item-local 409
    // unavailable; unscoped sibling stays byte-shape compatible.
    let (plain_port, plain_server) = start_default_router(&plain_idx, &plain_gen, None).await;
    let (status, _, plain, _) = http_post_json(
        plain_port,
        "/api/v1/context",
        &json!({
            "snapshot_id": plain_gen,
            "items": [
                {"kind": "search", "q": "plain_context_helper", "mount": "src"},
                {"kind": "search", "q": "plain_context_helper"}
            ]
        }),
    )
    .await;
    assert_eq!(status, 200, "{plain}");
    assert_eq!(
        plain["items"][0]["error"]["code"], "mount_search_catalog_unavailable",
        "{plain}"
    );
    assert_eq!(plain["items"][1]["ok"], true, "{plain}");
    assert!(plain["items"][1]["data"].get("mount").is_none(), "{plain}");
    assert_eq!(plain["work"]["search_items_ok"], 1, "{plain}");
    stop_router(plain_server).await;

    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
}
