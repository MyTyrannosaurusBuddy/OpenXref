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
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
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
