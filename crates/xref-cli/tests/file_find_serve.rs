//! Real `xref serve` TCP tests for `GET /api/v1/file/find` (#156).
//!
//! Real Git A/B generations, two fixed-pin `xref serve` processes, raw TCP
//! HTTP, #154 library parity plus independent Git-blob coordinate checks,
//! literal percent/single-decode contract, strict query whitelist, HEAD 405 +
//! Allow: GET, three outcomes (including a real >8 MiB partial and a UTF-8
//! character straddling the 8 MiB budget cut), typed/sanitized error states,
//! dirty worktree isolation, capabilities and old `/file`/`/search` regression.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    FileLiteralOutcome, FileLiteralPage, Searcher, DEFAULT_FILE_LITERAL_LIMIT,
    MAX_FILE_LITERAL_LIMIT, MAX_FILE_LITERAL_NEEDLE_BYTES, MAX_FILE_LITERAL_SCAN_BYTES,
};

fn write_bytes(root: &Path, rel: &str, content: &[u8]) {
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

fn git_blob(root: &Path, commit: &str, path: &str) -> Vec<u8> {
    let output = Command::new("git")
        .current_dir(root)
        .args(["show", &format!("{commit}:{path}")])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git show {commit}:{path}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(
        root,
        &["config", "user.email", "file-find-serve@example.test"],
    );
    git(root, &["config", "user.name", "File Find Serve Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    // Keep NFC/NFD literal path fixtures byte-faithful on macOS runners too.
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn build_with_large_capture(root: &Path, index: &Path) -> String {
    let options = IndexOptions {
        max_file_size: (MAX_FILE_LITERAL_SCAN_BYTES + 4096) as u64,
        ..IndexOptions::new(root, index)
    };
    build_index(&options).unwrap();
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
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

fn find_uri(pin: &str, path: &str, needle: &str, limit: Option<&str>) -> String {
    let mut uri = format!(
        "/api/v1/file/find?snapshot_id={}&path={}&needle={}",
        query_encode(pin),
        query_encode(path),
        query_encode(needle)
    );
    if let Some(limit) = limit {
        uri.push_str(&format!("&limit={limit}"));
    }
    uri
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

type HttpResponse = (u16, Vec<(String, String)>, Vec<u8>);

fn http_request(port: u16, method: &str, path: &str) -> io::Result<HttpResponse> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes())?;
    stream.flush()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let header_end = find_subsequence(&raw, b"\r\n\r\n").ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "missing HTTP response headers")
    })?;
    let headers_text = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid headers"))?;
    let status = headers_text
        .split("\r\n")
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid status line"))?;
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
    }
    Ok((status, headers, body))
}

fn http_get(port: u16, path: &str) -> io::Result<(u16, Value)> {
    let (status, _, body) = http_request(port, "GET", path)?;
    let value = serde_json::from_slice(&body)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    Ok((status, value))
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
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

fn start_server(binary: &str, index: &Path, repo: &Path, port: u16, snapshot: &str) -> Server {
    let child = Command::new(binary)
        .args(["serve", "-i"])
        .arg(index)
        .arg("-r")
        .arg(repo)
        .args(["--snapshot", snapshot])
        .args(["-p", &port.to_string(), "--bind", "127.0.0.1"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn xref serve");
    let mut server = Server(Some(child));
    let deadline = Instant::now() + Duration::from_secs(30);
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

fn expected_page_json(page: &FileLiteralPage) -> Value {
    let entries: Vec<Value> = page
        .entries
        .iter()
        .map(|entry| {
            json!({
                "line": entry.line,
                "character": entry.character,
                "end_line": entry.end_line,
                "end_character": entry.end_character,
                "byte_start": entry.byte_start,
                "byte_end": entry.byte_end,
            })
        })
        .collect();
    let outcome = match page.outcome {
        FileLiteralOutcome::Complete => "complete",
        FileLiteralOutcome::Truncated => "truncated",
        FileLiteralOutcome::BudgetExhausted => "budget_exhausted",
    };
    let work = &page.work;
    json!({
        "snapshot_id": page.snapshot_id,
        "path": page.path,
        "needle": page.needle,
        "limit": page.limit,
        "entries": entries,
        "outcome": outcome,
        "work": {
            "algorithm": work.algorithm,
            "scan_budget_bytes": work.scan_budget_bytes,
            "bytes_read": work.bytes_read,
            "bytes_scanned": work.bytes_scanned,
            "files_read": work.files_read,
            "files_scanned": work.files_scanned,
            "matches_seen": work.matches_seen,
            "entries_returned": work.entries_returned,
        },
    })
}

#[allow(clippy::too_many_arguments)]
fn assert_http_matches_library(
    port: u16,
    searcher: &Searcher,
    pin: &str,
    path: &str,
    needle: &str,
    limit: Option<usize>,
    label: &str,
) -> Value {
    let page = searcher
        .file_literal_find(pin, path, needle, limit)
        .unwrap_or_else(|error| panic!("{label}: library oracle failed: {error}"));
    let limit_text = limit.map(|value| value.to_string());
    let (status, body) =
        http_get(port, &find_uri(pin, path, needle, limit_text.as_deref())).unwrap();
    assert_eq!(status, 200, "{label}: {body}");
    let expected = expected_page_json(&page);
    assert_eq!(body, expected, "{label}: TCP HTTP vs #154 library parity");
    body
}

fn assert_error(status: u16, body: &Value, expected: u16, code: &str, label: &str) {
    assert_eq!(status, expected, "{label}: {body}");
    assert_eq!(body["code"], code, "{label}: {body}");
    assert_eq!(body["retryable"], false, "{label}: {body}");
    assert!(body.get("entries").is_none(), "{label}: {body}");
    assert!(body.get("outcome").is_none(), "{label}: {body}");
    assert!(body.get("work").is_none(), "{label}: {body}");
}

fn pack_path_for_file(
    index: &Path,
    generation: &str,
    searcher: &Searcher,
    path: &str,
) -> (std::path::PathBuf, u64) {
    let meta = searcher.store().file_by_path(path).unwrap().unwrap();
    let manifest: Value = serde_json::from_slice(
        &fs::read(
            index
                .join("generations")
                .join(generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let pack = manifest["content"]["packs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pack| pack["id"].as_str() == Some(meta.content_pack.as_str()))
        .unwrap_or_else(|| panic!("pack {} missing", meta.content_pack));
    let pack_generation = pack["generation"].as_str().unwrap_or(generation);
    let pack_file = pack["file"].as_str().unwrap();
    (
        index
            .join("generations")
            .join(pack_generation)
            .join(pack_file),
        meta.content_offset,
    )
}

fn overwrite_byte(pack_path: &Path, offset: u64, byte: u8) {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(pack_path)
        .unwrap();
    let mut current = [0u8; 1];
    file.seek(SeekFrom::Start(offset)).unwrap();
    file.read_exact(&mut current).unwrap();
    file.seek(SeekFrom::Start(offset)).unwrap();
    file.write_all(&[byte]).unwrap();
    file.sync_all().unwrap();
}

/// Independent raw-blob oracle for a single-line literal: only `\n` starts a
/// line, every byte start is reported ascending with overlaps preserved, and
/// UTF-16 columns come from `std::str::encode_utf16` (never the implementation
/// coordinates helpers).
fn oracle_hits(blob: &[u8], needle: &str, limit: usize) -> Vec<(u32, u32, u32, u32, u32, u32)> {
    let needle_bytes = needle.as_bytes();
    let needle_utf16 = needle.encode_utf16().count() as u32;
    let mut out = Vec::new();
    let mut matches_seen = 0usize;
    let mut line = 0u32;
    let mut line_start = 0usize;
    loop {
        let line_end = blob[line_start..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|offset| line_start + offset)
            .unwrap_or(blob.len());
        let line_bytes = &blob[line_start..line_end];
        if line_bytes.len() >= needle_bytes.len() {
            for offset in 0..=line_bytes.len() - needle_bytes.len() {
                if &line_bytes[offset..offset + needle_bytes.len()] == needle_bytes {
                    matches_seen += 1;
                    if out.len() < limit {
                        let character = std::str::from_utf8(&line_bytes[..offset])
                            .unwrap()
                            .encode_utf16()
                            .count() as u32;
                        out.push((
                            line,
                            character,
                            line,
                            character + needle_utf16,
                            (line_start + offset) as u32,
                            (line_start + offset + needle_bytes.len()) as u32,
                        ));
                    }
                    if matches_seen == limit + 1 {
                        return out;
                    }
                }
            }
        }
        if line_end == blob.len() {
            break;
        }
        line_start = line_end + 1;
        line += 1;
    }
    out
}

fn entry_tuple(entry: &Value) -> (u32, u32, u32, u32, u32, u32) {
    (
        entry["line"].as_u64().unwrap() as u32,
        entry["character"].as_u64().unwrap() as u32,
        entry["end_line"].as_u64().unwrap() as u32,
        entry["end_character"].as_u64().unwrap() as u32,
        entry["byte_start"].as_u64().unwrap() as u32,
        entry["byte_end"].as_u64().unwrap() as u32,
    )
}

#[test]
fn cli_serve_file_find_real_git_ab_tcp_oracle_states_and_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);

    let mut long = String::new();
    for line in 0..5200 {
        match line {
            0 => long.push_str("begin long_needle start\n"),
            2500 => long.push_str("mid long_needle mid\n"),
            5000 => long.push_str("line5000 long_needle tail\n"),
            5199 => long.push_str("last long_needle end\n"),
            _ => long.push_str("padding line without the pattern\n"),
        }
    }
    write_bytes(&repo, "src/long.txt", long.as_bytes());
    write_bytes(&repo, "src/overlap.txt", b"aaaa\nababa\n");
    write_bytes(
        &repo,
        "src/eol_crlf.txt",
        "first target\r\n😀 target\r\n".as_bytes(),
    );
    write_bytes(&repo, "src/eol_cr.txt", b"one\rtarget\rtwo target\n");
    write_bytes(
        &repo,
        "src/unicode.txt",
        "caf\u{00e9} literal %+ space  end\ncafe\u{0301} literal %+ space  end\n".as_bytes(),
    );
    write_bytes(&repo, "src/trim.txt", b" needle \nneedle\n");
    write_bytes(
        &repo,
        "src/nfc/caf\u{00e9}+%_ name.txt",
        b"nfc path needle\n",
    );
    write_bytes(
        &repo,
        "src/nfd/cafe\u{0301}+%_ name.txt",
        b"nfd path needle\n",
    );
    write_bytes(&repo, "src/nohit.txt", b"nothing here\n");
    write_bytes(&repo, "src/empty.txt", b"");
    write_bytes(&repo, "src/many.txt", "m ".repeat(250).as_bytes());
    let needle_4096 = format!("{}b", "a".repeat(4095));
    write_bytes(
        &repo,
        "src/needle_4096.txt",
        format!("{needle_4096}\n").as_bytes(),
    );
    write_bytes(&repo, "src/probe_binary.txt", b"probe needle\n");
    write_bytes(&repo, "src/probe_encoding.txt", b"probe needle\n");
    write_bytes(&repo, "src/skip_binary.bin", b"abc\0def\n");
    write_bytes(&repo, "src/skip_bad_utf8.txt", b"ok\xffbad\n");
    write_bytes(
        &repo,
        "src/gen_change.txt",
        b"alpha generation_a_token beta\n",
    );
    write_bytes(&repo, "src/shared.txt", b"shared_token line\n");

    // 8 MiB exact + 8 MiB+ file with a 2-byte character straddling the fixed
    // 8 MiB scan budget cut.
    const BUDGET: usize = MAX_FILE_LITERAL_SCAN_BYTES;
    let head = b"head_marker\n";
    let tail = b"\ntail_marker";
    let mut exact = Vec::with_capacity(BUDGET);
    exact.extend_from_slice(head);
    exact.extend(std::iter::repeat_n(b'a', BUDGET - head.len() - tail.len()));
    exact.extend_from_slice(tail);
    assert_eq!(exact.len(), BUDGET);
    write_bytes(&repo, "big/exact_8mib.txt", &exact);
    let head2 = b"prefix_marker\n";
    let tail2 = b"tail_beyond";
    let mut over = Vec::with_capacity(BUDGET + 8);
    over.extend_from_slice(head2);
    over.extend(std::iter::repeat_n(b'b', BUDGET - head2.len() - 1));
    over.extend_from_slice("é".as_bytes());
    over.extend_from_slice(tail2);
    assert!(over.len() > BUDGET);
    write_bytes(&repo, "big/over_cut.txt", &over);

    let commit_a = commit_all(&repo, "generation A");
    let gen_a = build_with_large_capture(&repo, &index);

    // Generation B: change one file, delete one, add one + unrelated files;
    // shared.txt is byte-identical and reuses the A pack range.
    fs::write(
        repo.join("src/gen_change.txt"),
        "alpha generation_b_token beta\n",
    )
    .unwrap();
    fs::remove_file(repo.join("src/overlap.txt")).unwrap();
    write_bytes(
        &repo,
        "src/gen_b_only.txt",
        b"fresh generation_b_only file\n",
    );
    for ordinal in 0..64 {
        write_bytes(
            &repo,
            &format!("bulk/unrelated_{ordinal:03}.txt"),
            format!("unrelated filler {ordinal}\n").as_bytes(),
        );
    }
    let commit_b = commit_all(&repo, "generation B");
    let gen_b = build_with_large_capture(&repo, &index);
    assert_ne!(gen_a, gen_b);
    assert_eq!(
        fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
        gen_b
    );

    // Corrupt A pack ranges (length unchanged) for typed content errors.
    {
        let before = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
        let (binary_pack, binary_offset) =
            pack_path_for_file(&index, &gen_a, &before, "src/probe_binary.txt");
        let (encoding_pack, encoding_offset) =
            pack_path_for_file(&index, &gen_a, &before, "src/probe_encoding.txt");
        drop(before);
        overwrite_byte(&binary_pack, binary_offset, 0x00);
        overwrite_byte(&encoding_pack, encoding_offset, 0xFF);
    }

    let oracle_a = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
    let oracle_b = Searcher::open_generation(Path::new(""), &index, &gen_b).unwrap();
    let current_before = fs::read(index.join("CURRENT")).unwrap();
    let gens_before: BTreeSet<String> = fs::read_dir(index.join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();

    let nfc_path: String = oracle_a
        .store()
        .conn()
        .query_row(
            "SELECT path FROM files WHERE path LIKE 'src/nfc/%' ORDER BY path LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let nfd_path: String = oracle_a
        .store()
        .conn()
        .query_row(
            "SELECT path FROM files WHERE path LIKE 'src/nfd/%' ORDER BY path LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();

    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let _server_a = start_server(binary, &index, &repo, port_a, &gen_a);
    let port_b = free_port();
    let _server_b = start_server(binary, &index, &repo, port_b, &gen_b);

    // Dirty live worktree after fixed B: fixed-pin HTTP responses unchanged.
    fs::write(repo.join("src/shared.txt"), "dirty_live_only\n").unwrap();
    write_bytes(&repo, "src/dirty_untracked.txt", b"dirty_live_only\n");

    // Long >5000-line file: parity with library + independent Git-blob oracle.
    let long_http = assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        "src/long.txt",
        "long_needle",
        None,
        "long default",
    );
    assert_eq!(long_http["outcome"], "complete");
    assert_eq!(long_http["limit"], DEFAULT_FILE_LITERAL_LIMIT);
    let long_blob = git_blob(&repo, &commit_a, "src/long.txt");
    let long_expected = oracle_hits(&long_blob, "long_needle", 20);
    let long_entries: Vec<_> = long_http["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(entry_tuple)
        .collect();
    assert_eq!(long_entries, long_expected);
    assert_eq!(
        long_entries.iter().map(|hit| hit.0).collect::<Vec<_>>(),
        vec![0, 2500, 5000, 5199]
    );
    assert_eq!(long_entries[0], (0, 6, 0, 17, 6, 17));

    // Overlap/CRLF/bare CR/emoji/CJK/literal %+/space/NFC/NFD.
    let overlap = assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        "src/overlap.txt",
        "aa",
        None,
        "overlap aa",
    );
    assert_eq!(
        overlap["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(entry_tuple)
            .collect::<Vec<_>>(),
        vec![(0, 0, 0, 2, 0, 2), (0, 1, 0, 3, 1, 3), (0, 2, 0, 4, 2, 4),]
    );
    let crlf = assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        "src/eol_crlf.txt",
        "target",
        None,
        "crlf target",
    );
    let crlf_blob = git_blob(&repo, &commit_a, "src/eol_crlf.txt");
    assert_eq!(
        crlf["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(entry_tuple)
            .collect::<Vec<_>>(),
        oracle_hits(&crlf_blob, "target", 20)
    );
    let crlf_entries: Vec<_> = crlf["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(entry_tuple)
        .collect();
    assert_eq!(
        crlf_entries
            .iter()
            .map(|hit| (hit.0, hit.1))
            .collect::<Vec<_>>(),
        vec![(0, 6), (1, 3)]
    );
    let bare_cr = assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        "src/eol_cr.txt",
        "target",
        None,
        "bare cr target",
    );
    assert_eq!(
        bare_cr["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| (
                entry["line"].as_u64().unwrap(),
                entry["character"].as_u64().unwrap()
            ))
            .collect::<Vec<_>>(),
        vec![(0, 4), (0, 15)]
    );
    let unicode_blob = git_blob(&repo, &commit_a, "src/unicode.txt");
    let nfc_http = assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        "src/unicode.txt",
        "caf\u{00e9} literal %+ space  end",
        None,
        "NFC literal",
    );
    assert_eq!(
        nfc_http["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(entry_tuple)
            .collect::<Vec<_>>(),
        oracle_hits(&unicode_blob, "caf\u{00e9} literal %+ space  end", 20)
    );
    assert_eq!(nfc_http["entries"].as_array().unwrap().len(), 1);
    let nfd_http = assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        "src/unicode.txt",
        "cafe\u{0301} literal %+ space  end",
        None,
        "NFD literal",
    );
    assert_eq!(nfd_http["entries"].as_array().unwrap().len(), 1);
    assert_eq!(nfd_http["entries"][0]["line"], 1);
    let literal_percent = assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        "src/unicode.txt",
        "%+",
        None,
        "literal percent plus",
    );
    assert_eq!(literal_percent["entries"].as_array().unwrap().len(), 2);
    let padded = assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        "src/trim.txt",
        " needle ",
        None,
        "padded needle",
    );
    assert_eq!(padded["entries"].as_array().unwrap().len(), 1);
    // Raw '+' form decode maps to space once: `needle=+needle+` => " needle ".
    let (status, raw_plus) = http_get(
        port_a,
        &format!(
            "/api/v1/file/find?snapshot_id={}&path=src%2Ftrim.txt&needle=+needle+",
            query_encode(&gen_a)
        ),
    )
    .unwrap();
    assert_eq!(status, 200, "{raw_plus}");
    assert_eq!(raw_plus["needle"], " needle ");
    assert_eq!(raw_plus["entries"].as_array().unwrap().len(), 1);

    // Literal Unicode/space/+/% path and NFC/NFD path/query isolation.
    let nfc_page = assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        &nfc_path,
        "nfc path needle",
        None,
        "nfc path",
    );
    assert_eq!(nfc_page["path"], nfc_path);
    assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        &nfd_path,
        "nfd path needle",
        None,
        "nfd path",
    );
    let flip = |path: &str| {
        if path.contains("caf\u{00e9}") {
            path.replace("caf\u{00e9}", "cafe\u{0301}")
        } else {
            path.replace("cafe\u{0301}", "caf\u{00e9}")
        }
    };
    for alias in [flip(&nfc_path), flip(&nfd_path)] {
        let (status, body) =
            http_get(port_a, &find_uri(&gen_a, &alias, "path needle", None)).unwrap();
        assert_error(status, &body, 404, "not_found", "NFC/NFD alias literal");
    }
    let double_encoded = query_encode(&query_encode(&nfc_path));
    let (status, body) = http_get(
        port_a,
        &format!(
            "/api/v1/file/find?snapshot_id={}&path={double_encoded}&needle={}",
            query_encode(&gen_a),
            query_encode("path needle")
        ),
    )
    .unwrap();
    assert_error(
        status,
        &body,
        404,
        "not_found",
        "double-encoded path decoded once only",
    );
    // Query NFC/NFD needle (literal, no normalization): NFC matches line0 only,
    // NFD matches line1 only.
    let (status, nfc_only) = http_get(
        port_a,
        &find_uri(&gen_a, "src/unicode.txt", "caf\u{00e9}", None),
    )
    .unwrap();
    assert_eq!(status, 200, "{nfc_only}");
    assert_eq!(nfc_only["entries"].as_array().unwrap().len(), 1);
    assert_eq!(nfc_only["entries"][0]["line"], 0);
    let (status, nfd_only) = http_get(
        port_a,
        &find_uri(&gen_a, "src/unicode.txt", "cafe\u{0301}", None),
    )
    .unwrap();
    assert_eq!(status, 200, "{nfd_only}");
    assert_eq!(nfd_only["entries"].as_array().unwrap().len(), 1);
    assert_eq!(nfd_only["entries"][0]["line"], 1);

    // K/K+1/limit boundaries.
    let truncated = assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        "src/many.txt",
        "m",
        Some(1),
        "many K=1",
    );
    assert_eq!(truncated["outcome"], "truncated");
    assert_eq!(truncated["work"]["matches_seen"], 2);
    let max_page = assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        "src/many.txt",
        "m",
        Some(MAX_FILE_LITERAL_LIMIT),
        "many limit=200",
    );
    assert_eq!(max_page["outcome"], "truncated");
    assert_eq!(max_page["entries"].as_array().unwrap().len(), 200);
    assert_eq!(max_page["work"]["matches_seen"], 201);

    // 8 MiB exact complete + >8 MiB budget_exhausted (empty partial / prefix /
    // tail invisible / K+1 truncated) and UTF-8 cut at the budget boundary.
    let exact_http = assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        "big/exact_8mib.txt",
        "tail_marker",
        None,
        "8MiB exact tail",
    );
    assert_eq!(exact_http["outcome"], "complete");
    assert_eq!(exact_http["work"]["bytes_read"], BUDGET);
    assert_eq!(exact_http["work"]["bytes_scanned"], BUDGET);
    assert_eq!(exact_http["entries"].as_array().unwrap().len(), 1);
    assert_eq!(exact_http["entries"][0]["line"], 2);
    assert_eq!(
        exact_http["entries"][0]["byte_start"],
        (BUDGET - b"tail_marker".len()) as u64
    );
    let empty_partial = assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        "big/over_cut.txt",
        "zz_not_present",
        None,
        "over-budget empty partial",
    );
    assert_eq!(empty_partial["outcome"], "budget_exhausted");
    assert!(empty_partial["entries"].as_array().unwrap().is_empty());
    assert_eq!(empty_partial["work"]["bytes_read"], BUDGET - 1);
    assert_eq!(empty_partial["work"]["bytes_scanned"], BUDGET - 1);
    let prefix_partial = assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        "big/over_cut.txt",
        "prefix_marker",
        None,
        "over-budget prefix partial",
    );
    assert_eq!(prefix_partial["outcome"], "budget_exhausted");
    assert_eq!(prefix_partial["entries"].as_array().unwrap().len(), 1);
    let tail_beyond = assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        "big/over_cut.txt",
        "tail_beyond",
        None,
        "over-budget tail invisible",
    );
    assert_eq!(tail_beyond["outcome"], "budget_exhausted");
    assert!(tail_beyond["entries"].as_array().unwrap().is_empty());
    let over_truncated = assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        "big/over_cut.txt",
        "b",
        Some(1),
        "over-budget K+1 truncated",
    );
    assert_eq!(over_truncated["outcome"], "truncated");
    assert_eq!(over_truncated["work"]["matches_seen"], 2);

    // No-hit/empty complete; missing/capture-skipped -> 404.
    let nohit = assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        "src/nohit.txt",
        "needle",
        None,
        "nohit",
    );
    assert_eq!(nohit["outcome"], "complete");
    assert!(nohit["entries"].as_array().unwrap().is_empty());
    let empty = assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        "src/empty.txt",
        "x",
        None,
        "empty file",
    );
    assert_eq!(empty["outcome"], "complete");
    assert_eq!(empty["work"]["bytes_read"], 0);
    for missing in [
        "src/missing.txt",
        "src/skip_binary.bin",
        "src/skip_bad_utf8.txt",
        "src/dirty_untracked.txt",
    ] {
        let (status, body) = http_get(port_a, &find_uri(&gen_a, missing, "needle", None)).unwrap();
        assert_error(status, &body, 404, "not_found", missing);
    }

    // 4096 UTF-8 needle boundary + 4097 negative controls.
    let boundary = assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        "src/needle_4096.txt",
        &needle_4096,
        None,
        "4096 needle",
    );
    assert_eq!(
        boundary["entries"][0]["byte_end"],
        MAX_FILE_LITERAL_NEEDLE_BYTES
    );
    let over_needle = format!("{}c", "a".repeat(MAX_FILE_LITERAL_NEEDLE_BYTES));
    let (status, body) = http_get(
        port_a,
        &find_uri(&gen_a, "src/needle_4096.txt", &over_needle, None),
    )
    .unwrap();
    assert_error(status, &body, 400, "bad_request", "4097 needle");
    let over_path = "a".repeat(4097);
    let (status, body) = http_get(port_a, &find_uri(&gen_a, &over_path, "x", None)).unwrap();
    assert_error(status, &body, 400, "bad_request", "4097 path");
    let boundary_path = "a".repeat(4096);
    let (status, body) = http_get(port_a, &find_uri(&gen_a, &boundary_path, "x", None)).unwrap();
    assert_error(status, &body, 404, "not_found", "4096 missing path legal");

    // Binary/invalid UTF-8 content: fixed sanitized 409 file_content_unavailable.
    for probe in ["src/probe_binary.txt", "src/probe_encoding.txt"] {
        let (status, body) = http_get(port_a, &find_uri(&gen_a, probe, "needle", None)).unwrap();
        assert_error(status, &body, 409, "file_content_unavailable", probe);
        let message = body["error"].as_str().unwrap();
        assert!(!message.contains("probe"), "{message}");
        assert!(!message.contains("src/"), "{message}");
        assert!(!message.contains("SELECT"), "{message}");
        assert!(!message.contains(&repo.display().to_string()), "{message}");
        assert!(!message.contains(&index.display().to_string()), "{message}");
    }

    // Strict limit and invalid/missing params on raw TCP.
    let pin = query_encode(&gen_a);
    for (uri, label) in [
        ("/api/v1/file/find?path=src%2Ftrim.txt&needle=needle".to_string(), "missing snapshot"),
        ("/api/v1/file/find?snapshot_id=&path=src%2Ftrim.txt&needle=needle".to_string(), "empty snapshot"),
        (format!("/api/v1/file/find?snapshot_id={pin}&needle=needle"), "missing path"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=src%2Ftrim.txt"), "missing needle"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=&needle=x"), "empty path"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=src%2Ftrim.txt&needle="), "empty needle"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=src%2Ftrim.txt&needle=needle&limit=0"), "limit 0"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=src%2Ftrim.txt&needle=needle&limit=201"), "limit 201"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=src%2Ftrim.txt&needle=needle&limit=-1"), "limit -1"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=src%2Ftrim.txt&needle=needle&limit=abc"), "limit abc"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=src%2Ftrim.txt&needle=needle&limit=1.0"), "limit float"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=src%2Ftrim.txt&needle=needle&limit=%2B1"), "limit +1"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=src%2Ftrim.txt&needle=needle&budget=99999"), "budget override rejected"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=src%2Ftrim.txt&needle=needle&cursor=x"), "cursor rejected"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=src%2Ftrim.txt&path=src%2Ftrim.txt&needle=needle"), "duplicate path"),
        (format!("/api/v1/file/find?snapshot_id={pin}&snapshot_id={pin}&path=src%2Ftrim.txt&needle=needle"), "duplicate snapshot"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=src%2Ftrim.txt&needle=x&needle=y"), "duplicate needle"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=src%2Ftrim.txt&needle=x&limit=1&limit=2"), "duplicate limit"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=%ZZ&needle=x"), "malformed value"),
        (format!("/api/v1/file/find?snapshot_id={pin}&%ZZ=x&path=src%2Ftrim.txt&needle=x"), "malformed key"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=%FF&needle=x"), "invalid UTF-8 value"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=..%2Fx&needle=x"), "traversal path"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=%2Fabs&needle=x"), "absolute path"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=src%5Clong.txt&needle=x"), "backslash path"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=src%2F%2Flong.txt&needle=x"), "empty component path"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=src%2Ftrim.txt&needle=a%00b"), "NUL needle"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=src%2Ftrim.txt&needle=a%0Ab"), "LF needle"),
        (format!("/api/v1/file/find?snapshot_id={pin}&path=src%2Ftrim.txt&needle=a%0Db"), "CR needle"),
    ] {
        let (status, body) = http_get(port_a, &uri).unwrap();
        assert_error(status, &body, 400, "bad_request", label);
    }

    // Wrong pin priority (including missing path/invalid limit) -> 409.
    for uri in [
        format!("/api/v1/file/find?snapshot_id={}", query_encode(&gen_b)),
        format!(
            "/api/v1/file/find?snapshot_id={}&limit=0",
            query_encode(&gen_b)
        ),
        format!(
            "/api/v1/file/find?snapshot_id={}&path=..%2Fx&needle=",
            query_encode(&gen_b)
        ),
    ] {
        let (status, body) = http_get(port_a, &uri).unwrap();
        assert_error(
            status,
            &body,
            409,
            "snapshot_mismatch",
            "A with B/wrong pin",
        );
    }
    let (status, body) =
        http_get(port_b, &find_uri(&gen_a, "src/trim.txt", "needle", None)).unwrap();
    assert_error(status, &body, 409, "snapshot_mismatch", "B with A pin");

    // A/B isolation: A sees only A content; B sees B content; shared file work
    // counters do not grow despite 64 unrelated files added in B; dirty
    // worktree is invisible.
    let (status, a_gen_change) = http_get(
        port_a,
        &find_uri(&gen_a, "src/gen_change.txt", "generation_a_token", None),
    )
    .unwrap();
    assert_eq!(status, 200, "{a_gen_change}");
    assert_eq!(a_gen_change["entries"].as_array().unwrap().len(), 1);
    for needle in ["generation_b_token", "dirty_live_only"] {
        let (status, miss) = http_get(
            port_a,
            &find_uri(&gen_a, "src/gen_change.txt", needle, None),
        )
        .unwrap();
        assert_eq!(status, 200, "{miss}");
        assert_eq!(miss["outcome"], "complete");
        assert!(miss["entries"].as_array().unwrap().is_empty());
    }
    let (status, b_gen_change) = http_get(
        port_b,
        &find_uri(&gen_b, "src/gen_change.txt", "generation_b_token", None),
    )
    .unwrap();
    assert_eq!(status, 200, "{b_gen_change}");
    assert_eq!(b_gen_change["snapshot_id"], gen_b);
    assert_eq!(b_gen_change["entries"].as_array().unwrap().len(), 1);
    assert_eq!(
        b_gen_change["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(entry_tuple)
            .collect::<Vec<_>>(),
        oracle_hits(
            &git_blob(&repo, &commit_b, "src/gen_change.txt"),
            "generation_b_token",
            20
        )
    );
    let (status, b_only) = http_get(
        port_b,
        &find_uri(&gen_b, "src/gen_b_only.txt", "generation_b_only", None),
    )
    .unwrap();
    assert_eq!(status, 200, "{b_only}");
    assert_eq!(b_only["entries"].as_array().unwrap().len(), 1);
    let (status, b_overlap) =
        http_get(port_b, &find_uri(&gen_b, "src/overlap.txt", "aa", None)).unwrap();
    assert_error(status, &b_overlap, 404, "not_found", "B deleted overlap");
    let shared_a = assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        "src/shared.txt",
        "shared_token",
        None,
        "shared A",
    );
    let shared_b = assert_http_matches_library(
        port_b,
        &oracle_b,
        &gen_b,
        "src/shared.txt",
        "shared_token",
        None,
        "shared B",
    );
    assert_eq!(shared_a["entries"], shared_b["entries"]);
    assert_eq!(shared_a["work"], shared_b["work"]);
    assert_eq!(shared_a["work"]["files_read"], 1);
    assert_eq!(
        shared_a["work"]["bytes_read"],
        b"shared_token line\n".len() as u64
    );

    // HEAD 405 + Allow: GET empty body (even malformed query); other methods
    // rejected without writes; GET still works after controls.
    for uri in [
        find_uri(&gen_a, "src/trim.txt", "needle", None),
        "/api/v1/file/find?snapshot_id=x&path=%ZZ&needle=x&limit=0".to_string(),
    ] {
        let (status, headers, body) = http_request(port_a, "HEAD", &uri).unwrap();
        assert_eq!(status, 405);
        assert_eq!(header_value(&headers, "allow"), Some("GET"));
        assert!(body.is_empty());
    }
    for method in ["POST", "PUT", "DELETE", "PATCH"] {
        let (status, _headers, body) = http_request(
            port_a,
            method,
            &find_uri(&gen_a, "src/trim.txt", "needle", None),
        )
        .unwrap();
        assert_eq!(status, 405, "{method}");
        assert!(!String::from_utf8_lossy(&body).contains("entries"));
    }
    assert_http_matches_library(
        port_a,
        &oracle_a,
        &gen_a,
        "src/trim.txt",
        "needle",
        None,
        "after HEAD/method controls",
    );

    // Capabilities advertise endpoint/feature/limits/outcome/bytes_read note.
    let (status, caps) = http_get(port_a, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/file/find"));
    assert_eq!(caps["features"]["file_literal_find"], true);
    assert_eq!(caps["limits"]["file_find_limit_default"], 20);
    assert_eq!(caps["limits"]["file_find_limit_max"], 200);
    assert_eq!(caps["limits"]["file_find_needle_max_bytes"], 4096);
    assert_eq!(caps["limits"]["file_find_path_max_bytes"], 4096);
    assert_eq!(caps["limits"]["file_find_scan_budget_bytes"], BUDGET);
    assert_eq!(caps["file_literal_find"]["enabled"], true);
    assert_eq!(caps["file_literal_find"]["limit_default"], 20);
    assert_eq!(caps["file_literal_find"]["limit_max"], 200);
    assert_eq!(caps["file_literal_find"]["needle_max_bytes"], 4096);
    assert_eq!(caps["file_literal_find"]["scan_budget_bytes"], BUDGET);
    assert_eq!(
        caps["file_literal_find"]["outcomes"],
        json!(["complete", "truncated", "budget_exhausted"])
    );
    let bytes_note = caps["file_literal_find"]["bytes_read_note"]
        .as_str()
        .unwrap();
    assert!(bytes_note.contains("logical"), "{bytes_note}");
    assert!(bytes_note.contains("not OS physical I/O"), "{bytes_note}");

    // Old /file and /search routes still work on both fixed-pinned servers.
    for (port, pin_text, label) in [(port_a, &gen_a, "A"), (port_b, &gen_b, "B")] {
        let (status, file_body) = http_get(
            port,
            &format!(
                "/api/v1/file?path=src%2Ftrim.txt&snapshot_id={}",
                query_encode(pin_text)
            ),
        )
        .unwrap();
        assert_eq!(status, 200, "{label} file: {file_body}");
        assert_eq!(file_body["snapshot_id"], pin_text.as_str());
        assert_eq!(file_body["path"], "src/trim.txt");
        let (status, search_body) = http_get(
            port,
            &format!(
                "/api/v1/search?q=long_needle&snapshot_id={}",
                query_encode(pin_text)
            ),
        )
        .unwrap();
        assert_eq!(status, 200, "{label} search: {search_body}");
        assert_eq!(search_body["snapshot_id"], pin_text.as_str());
        assert!(!search_body["hits"].as_array().unwrap().is_empty());
    }

    // #163 MCP stdio openxref_file_find through a recording proxy: exact one
    // GET per structurally valid call, literal single encoding, raw 7-field
    // HTTP parity, UTF-16/byte coordinates, three outcomes (including real
    // >8 MiB empty/prefix partial budget_exhausted), local structural errors
    // zero requests, pin-priority 409, dirty-worktree exclusion and 404/409.
    let proxy_a = RecordingProxy::start(port_a);
    let mut client_a = McpClient::start(binary, &proxy_a.url());
    let init_a = client_a.init();
    let instructions = init_a["result"]["instructions"].as_str().unwrap();
    for needle in [
        "openxref_file_find",
        "GET /api/v1/file/find",
        "budget_exhausted",
        "not no-hit or 404",
        "UTF-16",
    ] {
        assert!(instructions.contains(needle), "{needle}: {instructions}");
    }
    let listed = client_a.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 16);
    let find_tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_file_find")
        .expect("openxref_file_find tool");
    assert_eq!(
        find_tool["inputSchema"]["required"],
        json!(["snapshot_id", "path", "needle"])
    );
    assert_eq!(find_tool["inputSchema"]["additionalProperties"], false);
    assert_eq!(
        find_tool["inputSchema"]["properties"]["path"]["maxLength"],
        4096
    );
    assert_eq!(
        find_tool["inputSchema"]["properties"]["needle"]["maxLength"],
        4096
    );
    assert_eq!(
        find_tool["inputSchema"]["properties"]["limit"]["minimum"],
        1
    );
    assert_eq!(
        find_tool["inputSchema"]["properties"]["limit"]["maximum"],
        200
    );
    assert_eq!(
        find_tool["inputSchema"]["properties"]["limit"]["default"],
        20
    );

    let mcp_long = mcp_file_find_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &gen_a,
        "src/long.txt",
        "long_needle",
        None,
        "mcp long default",
    );
    let mcp_long_direct = &mcp_long["result"]["structuredContent"]["response"];
    assert_eq!(mcp_long_direct["outcome"], "complete");
    assert_eq!(mcp_long_direct["limit"], 20);
    assert_eq!(
        mcp_long_direct["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(entry_tuple)
            .collect::<Vec<_>>(),
        long_expected
    );
    assert_eq!(
        mcp_long_direct
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec![
            "entries",
            "limit",
            "needle",
            "outcome",
            "path",
            "snapshot_id",
            "work"
        ]
    );
    for entry in mcp_long_direct["entries"].as_array().unwrap() {
        assert_eq!(
            entry
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            vec![
                "byte_end",
                "byte_start",
                "character",
                "end_character",
                "end_line",
                "line"
            ]
        );
    }
    assert_eq!(
        mcp_long_direct["work"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec![
            "algorithm",
            "bytes_read",
            "bytes_scanned",
            "entries_returned",
            "files_read",
            "files_scanned",
            "matches_seen",
            "scan_budget_bytes"
        ]
    );

    let mcp_truncated = mcp_file_find_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &gen_a,
        "src/long.txt",
        "long_needle",
        Some(2),
        "mcp long limit=2",
    );
    let trunc = &mcp_truncated["result"]["structuredContent"]["response"];
    assert_eq!(trunc["outcome"], "truncated");
    assert_eq!(trunc["limit"], 2);
    assert_eq!(trunc["entries"].as_array().unwrap().len(), 2);
    assert_eq!(trunc["work"]["matches_seen"], 3);

    let mcp_overlap = mcp_file_find_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &gen_a,
        "src/overlap.txt",
        "aa",
        None,
        "mcp overlap",
    );
    assert_eq!(
        mcp_overlap["result"]["structuredContent"]["response"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(entry_tuple)
            .collect::<Vec<_>>(),
        vec![(0, 0, 0, 2, 0, 2), (0, 1, 0, 3, 1, 3), (0, 2, 0, 4, 2, 4)]
    );
    let mcp_crlf = mcp_file_find_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &gen_a,
        "src/eol_crlf.txt",
        "target",
        None,
        "mcp crlf",
    );
    assert_eq!(
        mcp_crlf["result"]["structuredContent"]["response"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(entry_tuple)
            .collect::<Vec<_>>(),
        oracle_hits(&crlf_blob, "target", 20)
    );
    let mcp_bare_cr = mcp_file_find_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &gen_a,
        "src/eol_cr.txt",
        "target",
        None,
        "mcp bare cr",
    );
    assert_eq!(
        mcp_bare_cr["result"]["structuredContent"]["response"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| (
                entry["line"].as_u64().unwrap(),
                entry["character"].as_u64().unwrap()
            ))
            .collect::<Vec<_>>(),
        vec![(0, 4), (0, 15)]
    );

    let before_plus = proxy_a.take_requests();
    assert!(before_plus.is_empty());
    let mcp_plus = client_a.call_tool(
        "openxref_file_find",
        json!({
            "snapshot_id": gen_a,
            "path": "src/unicode.txt",
            "needle": "%+",
        }),
    );
    let plus_requests = proxy_a.take_requests();
    assert_eq!(plus_requests.len(), 1);
    assert!(
        plus_requests[0].contains("needle=%25%2B"),
        "literal %+ must be encoded once: {}",
        plus_requests[0]
    );
    assert_mcp_text_matches_structured(&mcp_plus["result"]);
    let (plus_status, plus_direct) =
        http_get(port_a, &find_uri(&gen_a, "src/unicode.txt", "%+", None)).unwrap();
    assert_eq!(plus_status, 200);
    assert_eq!(
        mcp_plus["result"]["structuredContent"]["response"],
        plus_direct
    );
    assert_eq!(
        plus_direct["entries"].as_array().unwrap().len(),
        2,
        "literal %+ double-space literal matches both unicode lines"
    );

    mcp_file_find_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &gen_a,
        &nfc_path,
        "nfc path needle",
        None,
        "mcp nfc path",
    );
    mcp_file_find_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &gen_a,
        &nfd_path,
        "nfd path needle",
        None,
        "mcp nfd path",
    );
    let mcp_nohit = mcp_file_find_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &gen_a,
        "src/nohit.txt",
        "needle",
        None,
        "mcp no-hit",
    );
    assert_eq!(
        mcp_nohit["result"]["structuredContent"]["response"]["outcome"],
        "complete"
    );
    assert!(
        mcp_nohit["result"]["structuredContent"]["response"]["entries"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let mcp_budget_empty = mcp_file_find_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &gen_a,
        "big/over_cut.txt",
        "zz_not_present",
        None,
        "mcp real 8MiB empty partial",
    );
    let budget_empty = &mcp_budget_empty["result"]["structuredContent"]["response"];
    assert_eq!(budget_empty["outcome"], "budget_exhausted");
    assert!(budget_empty["entries"].as_array().unwrap().is_empty());
    assert_eq!(budget_empty["work"]["bytes_read"], BUDGET - 1);
    let mcp_budget_prefix = mcp_file_find_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &gen_a,
        "big/over_cut.txt",
        "prefix_marker",
        None,
        "mcp real 8MiB prefix partial",
    );
    let budget_prefix = &mcp_budget_prefix["result"]["structuredContent"]["response"];
    assert_eq!(budget_prefix["outcome"], "budget_exhausted");
    assert_eq!(budget_prefix["entries"].as_array().unwrap().len(), 1);
    let mcp_budget_tail = mcp_file_find_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &gen_a,
        "big/over_cut.txt",
        "tail_beyond",
        None,
        "mcp real 8MiB tail beyond budget invisible",
    );
    let budget_tail = &mcp_budget_tail["result"]["structuredContent"]["response"];
    assert_eq!(budget_tail["outcome"], "budget_exhausted");
    assert!(budget_tail["entries"].as_array().unwrap().is_empty());

    // Dirty live worktree after fixed B is invisible through the MCP tool.
    let mcp_dirty_miss = mcp_file_find_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &gen_a,
        "src/shared.txt",
        "dirty_live_only",
        None,
        "mcp dirty content invisible",
    );
    assert_eq!(
        mcp_dirty_miss["result"]["structuredContent"]["response"]["outcome"],
        "complete"
    );
    assert!(
        mcp_dirty_miss["result"]["structuredContent"]["response"]["entries"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let mcp_dirty_hit = mcp_file_find_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &gen_a,
        "src/shared.txt",
        "shared_token",
        None,
        "mcp shared content hit",
    );
    assert_eq!(
        mcp_dirty_hit["result"]["structuredContent"]["response"]["entries"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Local structural + boundary hard-validation errors: typed 400 with zero
    // backend requests (including oversized path/needle, NUL/CR/LF, wrong
    // normalized path and out-of-range limit).
    let over_needle_100k = "a".repeat(100_000);
    let cjk_30k = "汉".repeat(30_000);
    let needle_4096_utf8 = "é".repeat(2048);
    let needle_4097_utf8 = format!("{}x", "é".repeat(2048));
    let path_4096_utf8 = "é".repeat(2048);
    let path_4097_utf8 = format!("{}x", "é".repeat(2048));
    let over_path_10k = "a".repeat(10_000);
    let structural_cases = vec![
        json!({"path": "src/trim.txt", "needle": "needle"}),
        json!({"snapshot_id": "", "path": "src/trim.txt", "needle": "needle"}),
        json!({"snapshot_id": " ", "path": "src/trim.txt", "needle": "needle"}),
        json!({"snapshot_id": gen_a, "needle": "needle"}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt"}),
        json!({"snapshot_id": gen_a, "path": null, "needle": "needle"}),
        json!({"snapshot_id": gen_a, "path": 7, "needle": "needle"}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": null}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": 7}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": "needle", "limit": null}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": "needle", "limit": 1.5}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": "needle", "limit": "10"}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": "needle", "limit": true}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": "needle", "limit": []}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": "needle", "limit": {}}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": "needle", "extra": true}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": "needle", "budget": 99999}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": "needle", "cursor": "x"}),
        json!({"snapshot_id": gen_a, "path": "", "needle": "needle"}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": ""}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": "a\u{0000}b"}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": "a\nb"}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": "a\rb"}),
        json!({"snapshot_id": gen_a, "path": "a\u{0000}b", "needle": "needle"}),
        json!({"snapshot_id": gen_a, "path": "../escape", "needle": "needle"}),
        json!({"snapshot_id": gen_a, "path": "/abs/path", "needle": "needle"}),
        json!({"snapshot_id": gen_a, "path": "src\\trim.txt", "needle": "needle"}),
        json!({"snapshot_id": gen_a, "path": "src//trim.txt", "needle": "needle"}),
        json!({"snapshot_id": gen_a, "path": over_path, "needle": "x"}),
        json!({"snapshot_id": gen_a, "path": over_path_10k, "needle": "x"}),
        json!({"snapshot_id": gen_a, "path": path_4097_utf8, "needle": "x"}),
        json!({"snapshot_id": gen_a, "path": "src/needle_4096.txt", "needle": over_needle.clone()}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": over_needle_100k}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": cjk_30k}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": needle_4097_utf8}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": "needle", "limit": 0}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": "needle", "limit": 201}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": "needle", "limit": -1}),
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": "needle", "limit": 18446744073709551615u64}),
    ];
    for args in &structural_cases {
        mcp_file_find_error(
            &mut client_a,
            &proxy_a,
            port_a,
            args.clone(),
            400,
            "bad_request",
            0,
            "mcp structural/boundary local 400",
        );
    }
    // Valid within-boundary limits/paths/needles (including exact 4096 UTF-8
    // ASCII and multibyte byte boundaries) still forward exactly once and
    // preserve HTTP 200/404 parity.
    let mcp_needle_4096 = mcp_file_find_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &gen_a,
        "src/needle_4096.txt",
        &needle_4096,
        None,
        "mcp exact 4096-byte ASCII needle",
    );
    assert_eq!(
        mcp_needle_4096["result"]["structuredContent"]["response"]["entries"][0]["byte_end"],
        4096
    );
    mcp_file_find_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &gen_a,
        "src/trim.txt",
        &needle_4096_utf8,
        None,
        "mcp exact 4096-byte UTF-8 needle",
    );
    mcp_file_find_error(
        &mut client_a,
        &proxy_a,
        port_a,
        json!({"snapshot_id": gen_a, "path": boundary_path, "needle": "x"}),
        404,
        "not_found",
        1,
        "mcp exact 4096-byte path valid forwarded 404",
    );
    mcp_file_find_error(
        &mut client_a,
        &proxy_a,
        port_a,
        json!({"snapshot_id": gen_a, "path": path_4096_utf8, "needle": "x"}),
        404,
        "not_found",
        1,
        "mcp exact 4096-byte UTF-8 path valid forwarded 404",
    );

    // Missing/skipped content -> 404; sanitized content unavailability -> 409.
    for missing in [
        "src/missing.txt",
        "src/skip_binary.bin",
        "src/skip_bad_utf8.txt",
        "src/dirty_untracked.txt",
    ] {
        mcp_file_find_error(
            &mut client_a,
            &proxy_a,
            port_a,
            json!({"snapshot_id": gen_a, "path": missing, "needle": "needle"}),
            404,
            "not_found",
            1,
            "mcp missing/skipped 404",
        );
    }
    for probe in ["src/probe_binary.txt", "src/probe_encoding.txt"] {
        let result = mcp_file_find_error(
            &mut client_a,
            &proxy_a,
            port_a,
            json!({"snapshot_id": gen_a, "path": probe, "needle": "needle"}),
            409,
            "file_content_unavailable",
            1,
            "mcp content unavailable 409",
        );
        let message = result["result"]["structuredContent"]["error"]
            .as_str()
            .unwrap();
        assert!(!message.contains("probe"), "{message}");
        assert!(!message.contains("src/"), "{message}");
    }

    let _ = client_a.finish();

    // B server: wrong A pin is pin-priority 409 with invalid path/needle/limit
    // too, exactly one GET, no auto retry/re-pin or response fabrication.
    let proxy_b = RecordingProxy::start(port_b);
    let mut client_b = McpClient::start(binary, &proxy_b.url());
    let _ = client_b.init();
    let wrong_pin = mcp_file_find_error(
        &mut client_b,
        &proxy_b,
        port_b,
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": "needle", "limit": 1}),
        409,
        "snapshot_mismatch",
        1,
        "mcp valid-structure wrong pin 409",
    );
    let hint = wrong_pin["result"]["_meta"]["hint"].as_str().unwrap_or("");
    assert!(hint.contains("re-pin"), "{wrong_pin}");
    let wrong_pin_repeat = mcp_file_find_error(
        &mut client_b,
        &proxy_b,
        port_b,
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": "needle"}),
        409,
        "snapshot_mismatch",
        1,
        "mcp wrong pin repeat 409",
    );
    assert_eq!(wrong_pin_repeat["result"]["_meta"]["http_status"], 409);
    // Boundary-invalid arguments are rejected locally even when the pin is
    // wrong (zero backend request, not pin-priority 409).
    mcp_file_find_error(
        &mut client_b,
        &proxy_b,
        port_b,
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": over_needle.clone()}),
        400,
        "bad_request",
        0,
        "mcp wrong pin + overlong needle local 400",
    );
    mcp_file_find_error(
        &mut client_b,
        &proxy_b,
        port_b,
        json!({"snapshot_id": gen_a, "path": path_4097_utf8, "needle": "needle"}),
        400,
        "bad_request",
        0,
        "mcp wrong pin + overlong UTF-8 path local 400",
    );
    mcp_file_find_error(
        &mut client_b,
        &proxy_b,
        port_b,
        json!({"snapshot_id": gen_a, "path": "src/trim.txt", "needle": "needle", "limit": 0}),
        400,
        "bad_request",
        0,
        "mcp wrong pin + out-of-range limit local 400",
    );
    let mcp_b = mcp_file_find_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &gen_b,
        "src/gen_change.txt",
        "generation_b_token",
        None,
        "mcp explicit B pin",
    );
    assert_eq!(
        mcp_b["result"]["structuredContent"]["response"]["snapshot_id"],
        gen_b
    );
    assert_eq!(
        mcp_b["result"]["structuredContent"]["response"]["entries"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let _ = client_b.finish();
    assert_eq!(proxy_b.take_requests().len(), 0);

    // No request changed CURRENT or created/switched generations.
    assert_eq!(fs::read(index.join("CURRENT")).unwrap(), current_before);
    let gens_after: BTreeSet<String> = fs::read_dir(index.join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(gens_after, gens_before);
    assert!(fs::read_to_string(repo.join("src/shared.txt"))
        .unwrap()
        .contains("dirty_live_only"));
}

// ---------------------------------------------------------------------------
// #163 MCP stdio raw helper client + recording proxy

struct McpClient {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    rx: mpsc::Receiver<String>,
    reader: Option<thread::JoinHandle<()>>,
    stderr: Option<thread::JoinHandle<String>>,
    seen: Vec<String>,
    next_id: u64,
    expected_responses: usize,
}

impl McpClient {
    fn start(binary: &str, backend: &str) -> Self {
        let mut child = Command::new(binary)
            .args(["mcp", "--backend", backend])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn xref mcp");
        let stdin = child.stdin.take().expect("mcp stdin");
        let stdout = child.stdout.take().expect("mcp stdout");
        let stderr = child.stderr.take().expect("mcp stderr");
        let (tx, rx) = mpsc::channel();
        let reader = thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr = thread::spawn(move || {
            let mut text = String::new();
            let mut reader = BufReader::new(stderr);
            let _ = reader.read_to_string(&mut text);
            text
        });
        Self {
            child: Some(child),
            stdin: Some(stdin),
            rx,
            reader: Some(reader),
            stderr: Some(stderr),
            seen: Vec::new(),
            next_id: 0,
            expected_responses: 0,
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let mut message = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
        });
        if !params.is_null() {
            message["params"] = params;
        }
        self.expected_responses += 1;
        let stdin = self.stdin.as_mut().expect("mcp stdin open");
        writeln!(stdin, "{}", serde_json::to_string(&message).unwrap()).unwrap();
        stdin.flush().unwrap();
        let line = self
            .rx
            .recv_timeout(Duration::from_secs(15))
            .expect("timed out waiting for MCP stdout response");
        self.seen.push(line.clone());
        let value: Value = serde_json::from_str(&line)
            .unwrap_or_else(|error| panic!("MCP stdout line is not JSON: {error}: {line:?}"));
        assert_eq!(value["jsonrpc"], "2.0", "non JSON-RPC stdout line: {line}");
        assert_eq!(value["id"], id, "response id mismatch: {line}");
        value
    }

    fn notify(&mut self, method: &str, params: Value) {
        let mut message = json!({
            "jsonrpc": "2.0",
            "method": method,
        });
        if !params.is_null() {
            message["params"] = params;
        }
        let stdin = self.stdin.as_mut().expect("mcp stdin open");
        writeln!(stdin, "{}", serde_json::to_string(&message).unwrap()).unwrap();
        stdin.flush().unwrap();
    }

    fn init(&mut self) -> Value {
        let init = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "mcp-file-find-test", "version": "1.0"}
            }),
        );
        self.notify("notifications/initialized", json!({}));
        init
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }

    fn finish(mut self) -> (Vec<String>, String) {
        self.stdin.take();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut exited = false;
        while Instant::now() < deadline {
            if let Some(child) = self.child.as_mut() {
                if let Ok(Some(_)) = child.try_wait() {
                    exited = true;
                    break;
                }
            }
            thread::sleep(Duration::from_millis(25));
        }
        if !exited {
            if let Some(child) = self.child.as_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
            panic!("xref mcp did not exit after stdin close");
        }
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
        while let Ok(line) = self.rx.try_recv() {
            self.seen.push(line);
        }
        let stderr = self
            .stderr
            .take()
            .and_then(|handle| handle.join().ok())
            .unwrap_or_default();
        for line in &self.seen {
            let value: Value = serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("stdout contains non-JSON line {line:?}: {error}"));
            assert_eq!(value["jsonrpc"], "2.0");
            assert!(value.get("result").is_some() || value.get("error").is_some());
        }
        assert_eq!(self.seen.len(), self.expected_responses);
        (self.seen, stderr)
    }
}

struct RecordingProxy {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl RecordingProxy {
    fn start(target_port: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_requests = Arc::clone(&requests);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut client, _)) => {
                        client.set_nonblocking(false).ok();
                        client.set_read_timeout(Some(Duration::from_secs(15))).ok();
                        client.set_write_timeout(Some(Duration::from_secs(15))).ok();
                        let mut raw = Vec::new();
                        let mut buf = [0u8; 4096];
                        let header_end = loop {
                            match client.read(&mut buf) {
                                Ok(0) => break None,
                                Ok(n) => {
                                    raw.extend_from_slice(&buf[..n]);
                                    if let Some(pos) = find_subsequence(&raw, b"\r\n\r\n") {
                                        break Some(pos);
                                    }
                                }
                                Err(_) => break None,
                            }
                        };
                        let Some(header_end) = header_end else {
                            continue;
                        };
                        let request_line = String::from_utf8_lossy(&raw[..header_end])
                            .lines()
                            .next()
                            .unwrap_or("")
                            .to_string();
                        thread_requests.lock().unwrap().push(request_line);
                        let Ok(mut upstream) = TcpStream::connect(("127.0.0.1", target_port))
                        else {
                            continue;
                        };
                        upstream
                            .set_read_timeout(Some(Duration::from_secs(15)))
                            .ok();
                        upstream
                            .set_write_timeout(Some(Duration::from_secs(15)))
                            .ok();
                        if upstream.write_all(&raw[..header_end + 4]).is_err()
                            || upstream.flush().is_err()
                        {
                            continue;
                        }
                        let mut response = Vec::new();
                        let mut rbuf = [0u8; 8192];
                        loop {
                            match upstream.read(&mut rbuf) {
                                Ok(0) => break,
                                Ok(n) => response.extend_from_slice(&rbuf[..n]),
                                Err(_) => break,
                            }
                        }
                        let _ = client.write_all(&response);
                        let _ = client.flush();
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn take_requests(&self) -> Vec<String> {
        let mut guard = self.requests.lock().unwrap();
        std::mem::take(&mut *guard)
    }
}

impl Drop for RecordingProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn percent_decode_once(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
            out.push(u8::from_str_radix(hex, 16).unwrap());
            i += 3;
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

fn parse_captured_get(request_line: &str) -> (String, String, Vec<(String, String)>) {
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let (path, query) = target
        .split_once('?')
        .map(|(p, q)| (p.to_string(), q.to_string()))
        .unwrap_or_else(|| (target.clone(), String::new()));
    let mut pairs = Vec::new();
    if !query.is_empty() {
        for pair in query.split('&') {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            pairs.push((percent_decode_once(k), percent_decode_once(v)));
        }
    }
    (method, path, pairs)
}

fn query_value<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn assert_mcp_text_matches_structured(result: &Value) {
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 1, "{result}");
    assert_eq!(content[0]["type"], "text");
    let text_json: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text_json, result["structuredContent"]);
}

#[allow(clippy::too_many_arguments)]
fn mcp_file_find_success(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: u16,
    pin: &str,
    path: &str,
    needle: &str,
    limit: Option<usize>,
    label: &str,
) -> Value {
    let mut args = json!({"snapshot_id": pin, "path": path, "needle": needle});
    if let Some(limit) = limit {
        args["limit"] = json!(limit);
    }
    let result = client.call_tool("openxref_file_find", args);
    let requests = proxy.take_requests();
    assert_eq!(requests.len(), 1, "{label}: {requests:?}");
    let (method, req_path, pairs) = parse_captured_get(&requests[0]);
    assert_eq!(method, "GET", "{label}");
    assert_eq!(req_path, "/api/v1/file/find", "{label}");
    assert_eq!(query_value(&pairs, "snapshot_id"), Some(pin), "{label}");
    assert_eq!(query_value(&pairs, "path"), Some(path), "{label}");
    assert_eq!(query_value(&pairs, "needle"), Some(needle), "{label}");
    let limit_text = limit.map(|value| value.to_string());
    assert_eq!(
        query_value(&pairs, "limit"),
        limit_text.as_deref(),
        "{label}"
    );
    let (status, direct) =
        http_get(port, &find_uri(pin, path, needle, limit_text.as_deref())).unwrap();
    assert_eq!(status, 200, "{label}: {direct}");
    let outer = &result["result"];
    assert_eq!(outer["isError"], false, "{label}: {outer}");
    assert_mcp_text_matches_structured(outer);
    let structured = &outer["structuredContent"];
    assert_eq!(structured["snapshot_id"], pin, "{label}");
    assert_eq!(
        structured["requested"],
        json!({
            "path": path,
            "needle": needle,
            "limit": limit.map(|value| json!(value)).unwrap_or(Value::Null)
        }),
        "{label}"
    );
    assert_eq!(
        structured["provenance"],
        json!({"endpoint": "/api/v1/file/find", "snapshot_id": pin}),
        "{label}"
    );
    assert_eq!(structured["response"], direct, "{label}");
    assert_eq!(
        direct.as_object().unwrap().len(),
        7,
        "{label}: exact 7 response fields"
    );
    assert_eq!(direct["limit"], limit.unwrap_or(20), "{label}");
    result
}

#[allow(clippy::too_many_arguments)]
fn mcp_file_find_error(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: u16,
    args: Value,
    expected_status: u16,
    expected_code: &str,
    expected_requests: usize,
    label: &str,
) -> Value {
    let result = client.call_tool("openxref_file_find", args);
    let requests = proxy.take_requests();
    assert_eq!(requests.len(), expected_requests, "{label}: {requests:?}");
    let outer = &result["result"];
    assert_eq!(outer["isError"], true, "{label}: {outer}");
    assert_mcp_text_matches_structured(outer);
    assert!(
        outer["structuredContent"].get("response").is_none(),
        "{label}: {outer}"
    );
    assert!(
        outer["structuredContent"].get("entries").is_none(),
        "{label}: {outer}"
    );
    if expected_requests == 1 {
        let target = requests[0].split_whitespace().nth(1).unwrap();
        let (status, direct) = http_get(port, target).unwrap();
        assert_eq!(status, expected_status, "{label}: {direct}");
        assert_eq!(direct["code"], expected_code, "{label}: {direct}");
        assert_eq!(outer["structuredContent"], direct, "{label}");
        assert_eq!(outer["_meta"]["http_status"], expected_status, "{label}");
        if expected_status == 409 && expected_code == "snapshot_mismatch" {
            assert!(
                outer["_meta"]["hint"].as_str().unwrap().contains("re-pin"),
                "{label}: {outer}"
            );
        }
    } else {
        assert_eq!(expected_requests, 0, "{label}");
        assert_eq!(
            outer["structuredContent"]["code"], expected_code,
            "{label}: {outer}"
        );
        assert_eq!(outer["structuredContent"]["retryable"], false, "{label}");
        assert_eq!(outer["_meta"]["http_status"], 400, "{label}");
    }
    result
}

struct MockBackend {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockBackend {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_requests = Arc::clone(&requests);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).ok();
                        stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
                        let mut raw = Vec::new();
                        let mut buf = [0u8; 4096];
                        let header_end = loop {
                            match stream.read(&mut buf) {
                                Ok(0) => break None,
                                Ok(n) => {
                                    raw.extend_from_slice(&buf[..n]);
                                    if let Some(pos) = find_subsequence(&raw, b"\r\n\r\n") {
                                        break Some(pos);
                                    }
                                }
                                Err(_) => break None,
                            }
                        };
                        let Some(header_end) = header_end else {
                            continue;
                        };
                        let line = String::from_utf8_lossy(&raw[..header_end])
                            .lines()
                            .next()
                            .unwrap_or("")
                            .to_string();
                        thread_requests.lock().unwrap().push(line.clone());
                        let (_, _, pairs) = parse_captured_get(&line);
                        let pin = query_value(&pairs, "snapshot_id").unwrap_or("");
                        let path = query_value(&pairs, "path").unwrap_or("");
                        let needle = query_value(&pairs, "needle").unwrap_or("");
                        let (status, reason, body) = match needle {
                            "needs_auth" => (
                                401,
                                "Unauthorized",
                                json!({"error": "authentication required", "code": "unauthorized", "retryable": false}),
                            ),
                            "missing" => (
                                404,
                                "Not Found",
                                json!({"error": "file not found", "code": "not_found", "retryable": false}),
                            ),
                            "unavailable" => (
                                409,
                                "Conflict",
                                json!({"error": "file content unavailable", "code": "file_content_unavailable", "retryable": false}),
                            ),
                            "boom" => (
                                500,
                                "Internal Server Error",
                                json!({"error": "internal error", "code": "internal", "retryable": false}),
                            ),
                            "mismatch" => (
                                200,
                                "OK",
                                json!({
                                    "snapshot_id": "other-pin",
                                    "path": path,
                                    "needle": needle,
                                    "limit": 20,
                                    "entries": [],
                                    "outcome": "complete",
                                    "work": {
                                        "algorithm": "single-file-literal-v1",
                                        "scan_budget_bytes": 8388608,
                                        "bytes_read": 0,
                                        "bytes_scanned": 0,
                                        "files_read": 1,
                                        "files_scanned": 1,
                                        "matches_seen": 0,
                                        "entries_returned": 0
                                    }
                                }),
                            ),
                            "partial" => (
                                200,
                                "OK",
                                json!({
                                    "snapshot_id": pin,
                                    "path": path,
                                    "needle": needle,
                                    "limit": 20,
                                    "entries": [],
                                    "outcome": "budget_exhausted",
                                    "work": {
                                        "algorithm": "single-file-literal-v1",
                                        "scan_budget_bytes": 8388608,
                                        "bytes_read": 8388607,
                                        "bytes_scanned": 8388607,
                                        "files_read": 1,
                                        "files_scanned": 1,
                                        "matches_seen": 0,
                                        "entries_returned": 0
                                    }
                                }),
                            ),
                            _ => (
                                200,
                                "OK",
                                json!({
                                    "snapshot_id": pin,
                                    "path": path,
                                    "needle": needle,
                                    "limit": 20,
                                    "entries": [{"line": 0, "character": 0, "end_line": 0, "end_character": 1, "byte_start": 0, "byte_end": 1}],
                                    "outcome": "complete",
                                    "work": {
                                        "algorithm": "single-file-literal-v1",
                                        "scan_budget_bytes": 8388608,
                                        "bytes_read": 2,
                                        "bytes_scanned": 2,
                                        "files_read": 1,
                                        "files_scanned": 1,
                                        "matches_seen": 1,
                                        "entries_returned": 1
                                    }
                                }),
                            ),
                        };
                        let body_bytes = serde_json::to_vec(&body).unwrap();
                        let response = format!(
                            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body_bytes.len()
                        );
                        let _ = stream.write_all(response.as_bytes());
                        let _ = stream.write_all(&body_bytes);
                        let _ = stream.flush();
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn take_requests(&self) -> Vec<String> {
        let mut guard = self.requests.lock().unwrap();
        std::mem::take(&mut *guard)
    }
}

impl Drop for MockBackend {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[test]
fn mcp_stdio_file_find_controlled_backend_401_404_409_500_and_budget_partial() {
    let binary = env!("CARGO_BIN_EXE_xref");
    let mock = MockBackend::start();
    let mut client = McpClient::start(binary, &mock.url());
    let _ = client.init();
    let args = |needle: &str| {
        json!({
            "snapshot_id": "mock-pin",
            "path": "src/mock.c",
            "needle": needle,
        })
    };

    for (needle, status, code) in [
        ("needs_auth", 401, "unauthorized"),
        ("missing", 404, "not_found"),
        ("unavailable", 409, "file_content_unavailable"),
        ("boom", 500, "internal"),
    ] {
        let result = client.call_tool("openxref_file_find", args(needle));
        let requests = mock.take_requests();
        assert_eq!(requests.len(), 1, "{needle}: {requests:?}");
        let outer = &result["result"];
        assert_eq!(outer["isError"], true, "{needle}: {outer}");
        assert_mcp_text_matches_structured(outer);
        assert_eq!(outer["structuredContent"]["code"], code, "{needle}");
        assert_eq!(outer["_meta"]["http_status"], status, "{needle}");
        assert!(outer["structuredContent"].get("response").is_none());
        assert!(outer["structuredContent"].get("entries").is_none());
    }

    let partial = client.call_tool("openxref_file_find", args("partial"));
    assert_eq!(mock.take_requests().len(), 1);
    let outer = &partial["result"];
    assert_eq!(outer["isError"], false, "{partial}");
    assert_mcp_text_matches_structured(outer);
    let response = &outer["structuredContent"]["response"];
    assert_eq!(response["outcome"], "budget_exhausted");
    assert!(response["entries"].as_array().unwrap().is_empty());
    assert_eq!(response["work"]["bytes_read"], 8388607);
    assert_eq!(response["work"]["files_read"], 1);
    assert_eq!(
        outer["structuredContent"]["requested"]["limit"],
        Value::Null
    );

    let mismatch = client.call_tool("openxref_file_find", args("mismatch"));
    assert_eq!(mock.take_requests().len(), 1);
    let outer = &mismatch["result"];
    assert_eq!(outer["isError"], true, "{mismatch}");
    assert_eq!(outer["structuredContent"]["code"], "snapshot_mismatch");
    assert_eq!(outer["_meta"]["http_status"], 409);
    assert!(outer["_meta"]["hint"].as_str().unwrap().contains("re-pin"));
    assert!(outer["structuredContent"].get("response").is_none());
    let _ = client.finish();
    assert!(mock.take_requests().is_empty());
}
