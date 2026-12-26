//! #192: loaded workspace provenance metadata fail-closed normalization.
//!
//! Real Git/.repo/index fixtures copied at the immutable generation level,
//! with only the manifest metadata mutated, served over real TCP GET/HEAD.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{json, Value};

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;

fn write(root: &Path, rel: &str, content: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, content).unwrap();
}

fn git_in(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("git {args:?} failed to start: {e}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_mount(root: &Path, branch: &str, content: &str) -> String {
    write(root, "src/same.c", content);
    git_in(root, &["init", "-q"]);
    git_in(root, &["config", "user.email", "openxref-test@example.com"]);
    git_in(root, &["config", "user.name", "OpenXref Test"]);
    git_in(root, &["config", "core.autocrlf", "false"]);
    git_in(root, &["config", "commit.gpgsign", "false"]);
    git_in(
        root,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
    );
    git_in(root, &["add", "."]);
    git_in(root, &["commit", "-q", "-m", "initial"]);
    git_in(root, &["rev-parse", "HEAD"])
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

async fn start_server(index: &Path) -> (u16, tokio::task::JoinHandle<()>) {
    let pool = SearcherPool::open(index, 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (port, server)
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

fn current_generation(index: &Path) -> String {
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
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

struct WorkspaceFixture {
    _root: tempfile::TempDir,
    workspace: PathBuf,
    base_index: tempfile::TempDir,
    subset_index: tempfile::TempDir,
    snap_a: String,
    snap_subset: String,
    commit_one: String,
    commit_two: String,
    commit_three: String,
}

fn workspace_fixture() -> WorkspaceFixture {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    write(
        &workspace,
        ".repo/manifest.xml",
        r#"<manifest><include name="default.xml"/></manifest>"#,
    );
    write(
        &workspace,
        ".repo/manifests/default.xml",
        r#"<manifest>
  <project name="shared/project" path="mount-one" revision="declared/one"/>
  <project name="shared/project" path="mount-two" revision="declared/two"/>
  <project name="unique/project" path="mount-three" revision="declared/three"/>
  <project name="vendor/project" path="vendor/non-git" revision="declared/vendor"/>
  <project name="missing/project" path="missing-mount" revision="declared/missing"/>
</manifest>
"#,
    );
    write(
        &workspace,
        ".repo/local_manifests/local.xml",
        r#"<manifest><extend-project name="unique/project" revision="local/override-one"/></manifest>"#,
    );
    let commit_one = init_mount(
        &workspace.join("mount-one"),
        "actual-one",
        "int same(void) { return 1; }\n",
    );
    let commit_two = init_mount(
        &workspace.join("mount-two"),
        "actual-two",
        "int same(void) { return 2; }\n",
    );
    let commit_three = init_mount(
        &workspace.join("mount-three"),
        "actual-three",
        "int three(void) { return 3; }\n",
    );
    write(
        &workspace,
        "vendor/non-git/src/same.c",
        "int vendor(void) { return 5; }\n",
    );
    write(&workspace, "loose.c", "int loose(void) { return 6; }\n");

    let base_index = tempfile::tempdir().unwrap();
    build_index(&IndexOptions::new(&workspace, base_index.path())).unwrap();
    let snap_a = current_generation(base_index.path());

    let subset_index = tempfile::tempdir().unwrap();
    let mut subset_opts = IndexOptions::new(&workspace, subset_index.path());
    subset_opts.selected_mounts = Some(vec!["mount-one".to_string(), "mount-two".to_string()]);
    build_index(&subset_opts).unwrap();
    let snap_subset = current_generation(subset_index.path());

    WorkspaceFixture {
        _root: root,
        workspace,
        base_index,
        subset_index,
        snap_a,
        snap_subset,
        commit_one,
        commit_two,
        commit_three,
    }
}

fn assert_unknown_source(source: &Value, reason_fragment: &str, label: &str) {
    let obj = source
        .as_object()
        .unwrap_or_else(|| panic!("{label}: source not object: {source}"));
    assert_eq!(obj.len(), 7, "{label}: {source}");
    for field in [
        "schema_version",
        "kind",
        "status",
        "commit",
        "observed_head",
        "dirty",
        "reason",
    ] {
        assert!(
            obj.contains_key(field),
            "{label}: missing {field}: {source}"
        );
    }
    assert_eq!(source["schema_version"], 1, "{label}: {source}");
    assert_eq!(source["kind"], "unknown", "{label}: {source}");
    assert_eq!(source["status"], "unknown", "{label}: {source}");
    assert!(source["commit"].is_null(), "{label}: {source}");
    assert!(source["observed_head"].is_null(), "{label}: {source}");
    assert!(source["dirty"].is_null(), "{label}: {source}");
    assert!(
        source["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains(reason_fragment)),
        "{label}: {source}"
    );
}

type TestMutation = Box<dyn Fn(&mut Value)>;
type NamedMutation = (&'static str, TestMutation);
type RepoMutation = (&'static str, &'static str, TestMutation);

fn find_repo_mut<'a>(manifest: &'a mut Value, mount: &str) -> &'a mut Value {
    manifest["workspace_repositories"]["repositories"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|repo| repo["mount"] == mount)
        .unwrap_or_else(|| panic!("missing repository mount {mount}"))
}

fn repos_by_mount(payload: &Value) -> std::collections::HashMap<String, Value> {
    payload["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|repo| (repo["mount"].as_str().unwrap().to_string(), repo.clone()))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_preserves_real_generation_contract_over_tcp() {
    let fx = workspace_fixture();
    let (port, server) = start_server(fx.base_index.path()).await;

    let (status, headers, payload) = get_json(port, "/api/v1/workspace");
    assert_eq!(status, 200, "{payload}");
    assert_eq!(payload["snapshot_id"], fx.snap_a.as_str());
    assert_eq!(payload["generation"], fx.snap_a.as_str());
    assert_eq!(payload["selection"], Value::Null);
    // Top-level workspace root is non-Git directory, full 16-field capture.
    let top = &payload["source_revision"];
    assert_eq!(top["kind"], "directory");
    assert_eq!(top["status"], "unknown");
    assert!(top["commit"].is_null());
    assert_eq!(top["capture"]["captured_files"], 5);
    assert_eq!(top["capture"].as_object().unwrap().len(), 16);
    assert_eq!(
        top["capture"]["source_fingerprint"].as_str().unwrap().len(),
        64
    );
    let repos = repos_by_mount(&payload);
    assert_eq!(repos.len(), 5);
    assert_eq!(repos["mount-one"]["name"], "shared/project");
    assert_eq!(repos["mount-two"]["name"], "shared/project");
    assert_eq!(repos["mount-one"]["files"], 1);
    assert_eq!(repos["mount-two"]["files"], 1);
    // Legal non-selection workspace may have an unowned root file: fixed
    // mount counts sum to 4 while the top-level captured count is 5 (loose.c).
    let repo_files_sum: u64 = repos
        .values()
        .map(|repo| repo["files"].as_u64().unwrap())
        .sum();
    assert_eq!(repo_files_sum, 4);
    assert_eq!(top["capture"]["captured_files"], 5);
    assert_eq!(repos["mount-one"]["revision"], fx.commit_one.as_str());
    assert_eq!(repos["mount-two"]["revision"], fx.commit_two.as_str());
    assert_eq!(repos["mount-three"]["revision"], fx.commit_three.as_str());
    assert_eq!(
        repos["mount-three"]["revision_override"],
        json!({
            "source": "local_manifest",
            "form": "extend_project",
            "declared_revision": "local/override-one"
        })
    );
    assert_eq!(repos["vendor/non-git"]["revision_status"], "unknown");
    assert_eq!(
        repos["vendor/non-git"]["source_revision"]["kind"],
        "directory"
    );
    assert_eq!(
        repos["vendor/non-git"]["source_revision"]["capture"]
            .as_object()
            .unwrap()
            .len(),
        16
    );
    assert_eq!(repos["missing-mount"]["files"], 0);
    assert_eq!(repos["missing-mount"]["revision_status"], "unknown");
    assert_eq!(
        repos["missing-mount"]["source_revision"]["capture"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec![
            "captured_files".to_string(),
            "source_fingerprint".to_string()
        ]
    );

    // Same real TCP GET pinned to current snapshot; HEAD mirrors status and
    // headers with empty body; wrong/empty pins stay typed 409.
    let (status, _, pinned) = get_json(
        port,
        &format!("/api/v1/workspace?snapshot_id={}", fx.snap_a),
    );
    assert_eq!(status, 200, "{pinned}");
    assert_eq!(pinned, payload);
    let (head_status, head_headers, head_body) = raw_http(port, "HEAD", "/api/v1/workspace");
    assert_eq!(head_status, 200);
    assert!(head_body.is_empty());
    assert_eq!(
        header_value(&head_headers, "content-type"),
        header_value(&headers, "content-type")
    );
    let body_len = raw_http(port, "GET", "/api/v1/workspace")
        .2
        .len()
        .to_string();
    assert_eq!(
        header_value(&head_headers, "content-length"),
        Some(body_len.as_str())
    );
    for raw_pin in ["", "   ", "gen-wrong", &format!(" {} ", fx.snap_a)] {
        let encoded = query_encode(raw_pin);
        let (status, _, err) = get_json(port, &format!("/api/v1/workspace?snapshot_id={encoded}"));
        assert_eq!(status, 409, "raw pin {raw_pin:?}: {err}");
        assert_eq!(err["code"], "snapshot_mismatch");
        assert_eq!(err["retryable"], false);
        assert!(err.get("data").is_none());
        assert!(!err.to_string().contains(fx.workspace.to_str().unwrap()));
    }

    server.abort();

    // Valid subset generation keeps its exact selection and selected mounts.
    let (port, subset_server) = start_server(fx.subset_index.path()).await;
    let (status, _, subset) = get_json(port, "/api/v1/workspace");
    assert_eq!(status, 200, "{subset}");
    assert_eq!(subset["snapshot_id"], fx.snap_subset.as_str());
    assert_eq!(
        subset["selection"],
        json!({
            "schema_version": 1,
            "kind": "openxref-manifest-mount-subset",
            "mode": "explicit_mounts",
            "selected_mounts": ["mount-one", "mount-two"],
            "captured_files": 2
        })
    );
    let subset_repos = subset["repositories"].as_array().unwrap();
    assert_eq!(subset_repos.len(), 2);
    assert_eq!(subset_repos[0]["mount"], "mount-one");
    assert_eq!(subset_repos[1]["mount"], "mount-two");
    // Same project name at two distinct mounts keeps independent per-mount
    // fixed-snapshot file ownership counts of 1 each.
    assert_eq!(subset_repos[0]["name"], "shared/project");
    assert_eq!(subset_repos[1]["name"], "shared/project");
    assert_eq!(subset_repos[0]["files"], 1);
    assert_eq!(subset_repos[1]["files"], 1);
    assert_eq!(subset_repos[0]["revision"], fx.commit_one.as_str());
    assert_eq!(subset_repos[1]["revision"], fx.commit_two.as_str());
    subset_server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_normalizes_malformed_source_revision_per_entry_and_falls_back_safely() {
    let fx = workspace_fixture();
    let cases_root = tempfile::TempDir::new().unwrap();
    let mut case_no = 0usize;

    async fn fetch_case(
        cases_root: &Path,
        source_index: &Path,
        generation: &str,
        case_no: &mut usize,
        mutate: impl FnOnce(&mut Value),
    ) -> (Value, String) {
        let case_index = cases_root.join(format!("case-{}", *case_no));
        *case_no += 1;
        copy_dir_all(source_index, &case_index);
        edit_manifest(&case_index, generation, mutate);
        let (port, server) = start_server(&case_index).await;
        let (status, _headers, payload) = get_json(port, "/api/v1/workspace");
        assert_eq!(status, 200, "{payload}");
        server.abort();
        (payload, format!("{}", case_index.display()))
    }

    // 1) Top-level supported shapes: clean builder fixture remains untouched;
    // malformed v1 partial/bad OID/fingerprint/count/extra/kind/status/version
    // all normalize to exact 7-field unknown while repositories/runtime stay.
    let top_cases: Vec<NamedMutation> = vec![
        (
            "partial clean header",
            Box::new(|m| {
                m["source_revision"] =
                    json!({"schema_version": 1, "kind": "git", "status": "clean"});
            }),
        ),
        (
            "partial capture",
            Box::new(|m| {
                m["source_revision"]["capture"]
                    .as_object_mut()
                    .unwrap()
                    .remove("source_fingerprint");
            }),
        ),
        (
            "bad OID",
            Box::new(|m| {
                let c = "deadbeef";
                let s = &mut m["source_revision"];
                s["commit"] = json!(c);
                s["observed_head"] = json!(c);
                s["capture"]["head_before"] = json!(c);
                s["capture"]["head_after"] = json!(c);
            }),
        ),
        (
            "bad nonhex OID",
            Box::new(|m| {
                let c = "z".repeat(40);
                m["source_revision"]["capture"]["head_before"] = json!(c);
                m["source_revision"]["capture"]["head_after"] = json!(c);
            }),
        ),
        (
            "bad fingerprint",
            Box::new(|m| {
                m["source_revision"]["capture"]["source_fingerprint"] = json!("not-blake3");
            }),
        ),
        (
            "bad capture count",
            Box::new(|m| {
                m["source_revision"]["capture"]["captured_files"] = json!(999);
            }),
        ),
        (
            "bad matched count",
            Box::new(|m| {
                m["source_revision"]["capture"]["matched_head_blobs"] = json!(1);
            }),
        ),
        (
            "extra top field",
            Box::new(|m| {
                m["source_revision"]["future_field"] = json!({"kept": true});
            }),
        ),
        (
            "extra capture field",
            Box::new(|m| {
                m["source_revision"]["capture"]["future_capture_field"] = json!(1);
            }),
        ),
        (
            "invalid kind",
            Box::new(|m| {
                m["source_revision"]["kind"] = json!("mercurial");
            }),
        ),
        (
            "invalid status",
            Box::new(|m| {
                m["source_revision"]["status"] = json!("ready");
            }),
        ),
        (
            "partial clean top override",
            Box::new(|m| {
                m["source_revision"] = json!({
                    "schema_version": 1,
                    "kind": "git",
                    "status": "clean",
                    "commit": "0".repeat(40),
                    "future": true
                });
            }),
        ),
    ];
    for (label, mutate) in top_cases {
        let (payload, _) = fetch_case(
            cases_root.path(),
            fx.base_index.path(),
            &fx.snap_a,
            &mut case_no,
            mutate,
        )
        .await;
        assert_unknown_source(
            &payload["source_revision"],
            "unsupported source_revision block",
            label,
        );
        assert!(!payload["source_revision"].to_string().contains("future"));
        let repos = repos_by_mount(&payload);
        assert_eq!(
            repos["mount-one"]["revision"],
            fx.commit_one.as_str(),
            "{label}"
        );
        assert_eq!(
            repos["mount-two"]["revision"],
            fx.commit_two.as_str(),
            "{label}"
        );
        assert_eq!(
            repos["mount-three"]["revision_override"]["declared_revision"],
            "local/override-one"
        );
        assert_eq!(payload["runtime_build"]["index_format"], 22, "{label}");
    }

    // 2) Per-repository malformed source_revision: only that entry's source
    // and derived fields degrade; entry metadata, override and unrelated repos
    // remain intact.
    let repo_cases: Vec<RepoMutation> = vec![
        (
            "mount-one",
            "partial clean header",
            Box::new(|m| {
                let entry = m["workspace_repositories"]["repositories"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|r| r["mount"] == "mount-one")
                    .unwrap();
                entry["source_revision"] =
                    json!({"schema_version": 1, "kind": "git", "status": "clean"});
            }),
        ),
        (
            "mount-two",
            "bad OID",
            Box::new(|m| {
                let entry = m["workspace_repositories"]["repositories"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|r| r["mount"] == "mount-two")
                    .unwrap();
                let source = &mut entry["source_revision"];
                source["commit"] = json!("deadbeef");
                source["observed_head"] = json!("deadbeef");
                source["capture"]["head_before"] = json!("deadbeef");
                source["capture"]["head_after"] = json!("deadbeef");
            }),
        ),
        (
            "mount-three",
            "bad fingerprint",
            Box::new(|m| {
                let entry = m["workspace_repositories"]["repositories"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|r| r["mount"] == "mount-three")
                    .unwrap();
                entry["source_revision"]["capture"]["source_fingerprint"] =
                    json!("UPPERCASE".repeat(8));
            }),
        ),
        (
            "mount-three",
            "extra source field",
            Box::new(|m| {
                let entry = m["workspace_repositories"]["repositories"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|r| r["mount"] == "mount-three")
                    .unwrap();
                entry["source_revision"]["future_revision_field"] = json!({"kept": true});
            }),
        ),
        (
            "mount-three",
            "bad capture count vs entry files",
            Box::new(|m| {
                let entry = m["workspace_repositories"]["repositories"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|r| r["mount"] == "mount-three")
                    .unwrap();
                entry["source_revision"]["capture"]["captured_files"] = json!(2);
            }),
        ),
        (
            "mount-one",
            "missing source block",
            Box::new(|m| {
                let entry = m["workspace_repositories"]["repositories"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|r| r["mount"] == "mount-one")
                    .unwrap();
                entry.as_object_mut().unwrap().remove("source_revision");
            }),
        ),
        (
            "mount-two",
            "unsupported version",
            Box::new(|m| {
                let entry = m["workspace_repositories"]["repositories"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|r| r["mount"] == "mount-two")
                    .unwrap();
                entry["source_revision"] = json!({"schema_version": 2});
            }),
        ),
    ];
    for (mount, label, mutate) in repo_cases {
        let (payload, _) = fetch_case(
            cases_root.path(),
            fx.base_index.path(),
            &fx.snap_a,
            &mut case_no,
            mutate,
        )
        .await;
        let repos = repos_by_mount(&payload);
        let bad = &repos[mount];
        let expected_reason = if label == "missing source block" {
            "repository source_revision block is missing"
        } else {
            "repository source_revision block is unsupported"
        };
        assert_unknown_source(
            &bad["source_revision"],
            expected_reason,
            &format!("{mount} {label}"),
        );
        assert_eq!(bad["revision"], "unknown", "{mount} {label}");
        assert_eq!(bad["revision_status"], "unknown", "{mount} {label}");
        assert!(bad["observed_head"].is_null(), "{mount} {label}");
        assert!(bad["dirty"].is_null(), "{mount} {label}");
        assert_eq!(
            bad["reason"].as_str().unwrap(),
            bad["source_revision"]["reason"].as_str().unwrap()
        );
        assert_eq!(bad["name"], repos[mount]["name"]);
        assert_eq!(bad["files"], 1, "{mount} {label}");
        if mount == "mount-three" {
            assert_eq!(
                bad["revision_override"]["declared_revision"], "local/override-one",
                "{mount} {label}"
            );
        }
        // Unrelated repos stay valid and never inherit the fallback reason.
        for other in ["mount-one", "mount-two", "mount-three"] {
            if other == mount {
                continue;
            }
            let expected_commit = match other {
                "mount-one" => &fx.commit_one,
                "mount-two" => &fx.commit_two,
                "mount-three" => &fx.commit_three,
                _ => unreachable!(),
            };
            assert_eq!(
                repos[other]["revision"],
                expected_commit.as_str(),
                "{other} after {mount} {label}"
            );
        }
        assert_eq!(repos["missing-mount"]["source_revision"]["kind"], "unknown");
        assert_eq!(repos["missing-mount"]["revision_status"], "unknown");
        assert!(repos["missing-mount"]["reason"]
            .as_str()
            .unwrap()
            .contains("mapped mount"));
    }

    // 3) Entry-level malformed metadata falls back to the existing whole
    // legacy repository list (mount=null, unknown, legacy reason); selection
    // is nulled consistently. Valid same-name mounts/override remain in the
    // positive baseline above.
    let entry_cases: Vec<RepoMutation> = vec![
        (
            "block bogus mode",
            "unsupported workspace_repositories block",
            Box::new(|m| {
                m["workspace_repositories"]["mode"] = json!("bogus");
            }),
        ),
        (
            "block missing mode",
            "unsupported workspace_repositories block",
            Box::new(|m| {
                m["workspace_repositories"]
                    .as_object_mut()
                    .unwrap()
                    .remove("mode");
            }),
        ),
        (
            "files count mismatch vs fixed snapshot",
            "malformed workspace_repositories entry",
            Box::new(|m| {
                find_repo_mut(m, "mount-one")["files"] = json!(2);
            }),
        ),
        (
            "empty name",
            "malformed workspace_repositories entry",
            Box::new(|m| {
                find_repo_mut(m, "mount-one")["name"] = json!("");
            }),
        ),
        (
            "control name",
            "malformed workspace_repositories entry",
            Box::new(|m| {
                find_repo_mut(m, "mount-one")["name"] = json!("bad\u{0007}name");
            }),
        ),
        (
            "non-string name",
            "malformed workspace_repositories entry",
            Box::new(|m| {
                find_repo_mut(m, "mount-one")["name"] = json!(1);
            }),
        ),
        (
            "empty mount",
            "malformed workspace_repositories entry",
            Box::new(|m| {
                find_repo_mut(m, "mount-one")["mount"] = json!("");
            }),
        ),
        (
            "escaping mount",
            "malformed workspace_repositories entry",
            Box::new(|m| {
                find_repo_mut(m, "mount-one")["mount"] = json!("../escape");
            }),
        ),
        (
            "absolute mount",
            "malformed workspace_repositories entry",
            Box::new(|m| {
                find_repo_mut(m, "mount-one")["mount"] = json!("/abs");
            }),
        ),
        (
            "duplicate mount",
            "malformed workspace_repositories entry",
            Box::new(|m| {
                find_repo_mut(m, "mount-two")["mount"] = json!("mount-one");
            }),
        ),
        (
            "missing files",
            "malformed workspace_repositories entry",
            Box::new(|m| {
                find_repo_mut(m, "mount-one")
                    .as_object_mut()
                    .unwrap()
                    .remove("files");
            }),
        ),
        (
            "bad override control char",
            "unsupported workspace_repositories revision_override block",
            Box::new(|m| {
                find_repo_mut(m, "mount-three")["revision_override"]["declared_revision"] =
                    json!("local/\u{0007}override");
            }),
        ),
        (
            "bad override >1024 utf8 bytes",
            "unsupported workspace_repositories revision_override block",
            Box::new(|m| {
                find_repo_mut(m, "mount-three")["revision_override"]["declared_revision"] =
                    json!("é".repeat(513));
            }),
        ),
        (
            "bad override blank",
            "unsupported workspace_repositories revision_override block",
            Box::new(|m| {
                find_repo_mut(m, "mount-three")["revision_override"]["declared_revision"] =
                    json!("   ");
            }),
        ),
        (
            "bad override extra key",
            "unsupported workspace_repositories revision_override block",
            Box::new(|m| {
                find_repo_mut(m, "mount-three")["revision_override"]["extra"] = json!(true);
            }),
        ),
    ];
    for (label, reason_fragment, mutate) in entry_cases {
        let (payload, _) = fetch_case(
            cases_root.path(),
            fx.base_index.path(),
            &fx.snap_a,
            &mut case_no,
            mutate,
        )
        .await;
        assert_eq!(payload["selection"], Value::Null, "{label}");
        let repos = payload["repositories"].as_array().unwrap();
        assert!(!repos.is_empty(), "{label}");
        for repo in repos {
            assert!(repo["mount"].is_null(), "{label}: {repo}");
            assert_eq!(repo["revision"], "unknown", "{label}: {repo}");
            assert_eq!(repo["revision_status"], "unknown", "{label}: {repo}");
            assert!(repo["observed_head"].is_null(), "{label}: {repo}");
            assert!(repo["dirty"].is_null(), "{label}: {repo}");
            assert!(repo["revision_override"].is_null(), "{label}: {repo}");
            assert_unknown_source(
                &repo["source_revision"],
                reason_fragment,
                &format!("{label} legacy repo"),
            );
            assert!(
                repo["reason"].as_str().unwrap().contains(reason_fragment),
                "{label}: {repo}"
            );
        }
        // Top-level metadata remains intact and never becomes legacy.
        assert_eq!(payload["source_revision"]["kind"], "directory", "{label}");
        assert_eq!(payload["source_revision"]["status"], "unknown", "{label}");
        assert_eq!(
            payload["source_revision"]["capture"]
                .as_object()
                .unwrap()
                .len(),
            16
        );
        assert_eq!(payload["runtime_build"]["index_format"], 22, "{label}");
    }

    // 4) Selection: valid subset baseline above; malformed/extra/duplicate/
    // unsorted/unknown/count-mismatched selection becomes null while
    // repositories stay authoritative.
    let selection_cases: Vec<NamedMutation> = vec![
        (
            "extra field",
            Box::new(|m| {
                m["workspace_repositories"]["selection"]["extra"] = json!(1);
            }),
        ),
        (
            "duplicate mounts",
            Box::new(|m| {
                m["workspace_repositories"]["selection"]["selected_mounts"] =
                    json!(["mount-one", "mount-one"]);
            }),
        ),
        (
            "unsorted mounts",
            Box::new(|m| {
                m["workspace_repositories"]["selection"]["selected_mounts"] =
                    json!(["mount-three", "mount-one"]);
            }),
        ),
        (
            "unknown mount",
            Box::new(|m| {
                m["workspace_repositories"]["selection"]["selected_mounts"] =
                    json!(["mount-one", "mount-nine"]);
            }),
        ),
        (
            "captured files mismatch",
            Box::new(|m| {
                m["workspace_repositories"]["selection"]["captured_files"] = json!(3);
            }),
        ),
        (
            "wrong kind",
            Box::new(|m| {
                m["workspace_repositories"]["selection"]["kind"] = json!("wrong");
            }),
        ),
        (
            "wrong mode",
            Box::new(|m| {
                m["workspace_repositories"]["selection"]["mode"] = json!("all");
            }),
        ),
        (
            "wrong version",
            Box::new(|m| {
                m["workspace_repositories"]["selection"]["schema_version"] = json!(2);
            }),
        ),
        (
            "missing field",
            Box::new(|m| {
                m["workspace_repositories"]["selection"]
                    .as_object_mut()
                    .unwrap()
                    .remove("captured_files");
            }),
        ),
        (
            "empty mounts",
            Box::new(|m| {
                m["workspace_repositories"]["selection"]["selected_mounts"] = json!([]);
            }),
        ),
        (
            "empty mount string",
            Box::new(|m| {
                m["workspace_repositories"]["selection"]["selected_mounts"] = json!([""]);
            }),
        ),
        (
            "non-string mount",
            Box::new(|m| {
                m["workspace_repositories"]["selection"]["selected_mounts"] = json!([1]);
            }),
        ),
        (
            "non-object selection",
            Box::new(|m| {
                m["workspace_repositories"]["selection"] = json!("bad");
            }),
        ),
        (
            "malformed selection plus duplicate repo mount",
            Box::new(|m| {
                m["workspace_repositories"]["selection"]["extra"] = json!(1);
                m["workspace_repositories"]["repositories"][1]["mount"] = json!("mount-one");
            }),
        ),
    ];
    for (label, mutate) in selection_cases {
        let (payload, _) = fetch_case(
            cases_root.path(),
            fx.subset_index.path(),
            &fx.snap_subset,
            &mut case_no,
            mutate,
        )
        .await;
        assert_eq!(payload["selection"], Value::Null, "{label}");
        if label == "malformed selection plus duplicate repo mount" {
            for repo in payload["repositories"].as_array().unwrap() {
                assert!(repo["mount"].is_null(), "{label}: {repo}");
                assert_eq!(repo["revision_status"], "unknown", "{label}: {repo}");
            }
        } else {
            let repos = repos_by_mount(&payload);
            assert_eq!(repos.len(), 2, "{label}");
            assert_eq!(
                repos["mount-one"]["revision"],
                fx.commit_one.as_str(),
                "{label}"
            );
            assert_eq!(
                repos["mount-two"]["revision"],
                fx.commit_two.as_str(),
                "{label}"
            );
            assert_eq!(repos["mount-one"]["name"], "shared/project", "{label}");
            assert_eq!(repos["mount-two"]["name"], "shared/project", "{label}");
            assert!(repos["mount-one"]["revision_override"].is_null(), "{label}");
            assert!(repos["mount-two"]["revision_override"].is_null(), "{label}");
        }
    }

    // P1 coordinated count tampering: changing the per-repo files, its
    // source capture counts and selection.captured_files together still
    // contradicts the fixed snapshot's actual mount file counts/global count.
    // Whole-block legacy fallback + null selection; no fake clean/3-count.
    let (payload, _) = fetch_case(
        cases_root.path(),
        fx.subset_index.path(),
        &fx.snap_subset,
        &mut case_no,
        |m| {
            let one = find_repo_mut(m, "mount-one");
            one["files"] = json!(2);
            one["source_revision"]["capture"]["captured_files"] = json!(2);
            one["source_revision"]["capture"]["matched_head_blobs"] = json!(2);
            m["workspace_repositories"]["selection"]["captured_files"] = json!(3);
        },
    )
    .await;
    assert_eq!(payload["selection"], Value::Null);
    assert_eq!(payload["source_revision"]["capture"]["captured_files"], 2);
    for repo in payload["repositories"].as_array().unwrap() {
        assert!(repo["mount"].is_null(), "coordinated tamper: {repo}");
        assert_eq!(repo["revision"], "unknown", "coordinated tamper: {repo}");
        assert_eq!(
            repo["revision_status"], "unknown",
            "coordinated tamper: {repo}"
        );
        assert!(repo["source_revision"]["commit"].is_null(), "{repo}");
    }
    let body = payload.to_string();
    assert!(!body.contains("\"revision_status\":\"clean\""), "{body}");

    // Non-selection full workspace count tampering similarly falls back; the
    // legal unowned root file positive above is not rejected.
    let (payload, _) = fetch_case(
        cases_root.path(),
        fx.base_index.path(),
        &fx.snap_a,
        &mut case_no,
        |m| {
            let one = find_repo_mut(m, "mount-one");
            one["files"] = json!(2);
            one["source_revision"]["capture"]["captured_files"] = json!(2);
            one["source_revision"]["capture"]["matched_head_blobs"] = json!(2);
        },
    )
    .await;
    assert_eq!(payload["selection"], Value::Null);
    for repo in payload["repositories"].as_array().unwrap() {
        assert!(repo["mount"].is_null(), "full count tamper: {repo}");
        assert_eq!(
            repo["revision_status"], "unknown",
            "full count tamper: {repo}"
        );
    }
    assert!(!payload
        .to_string()
        .contains("\"revision_status\":\"clean\""));

    // Selection explicitly null remains a normal no-selection shape.
    let (payload, _) = fetch_case(
        cases_root.path(),
        fx.subset_index.path(),
        &fx.snap_subset,
        &mut case_no,
        |m| {
            m["workspace_repositories"]["selection"] = Value::Null;
        },
    )
    .await;
    assert_eq!(payload["selection"], Value::Null);
    assert_eq!(payload["repositories"].as_array().unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_normalization_preserves_real_pins_rollback_and_typed_errors() {
    let fx = workspace_fixture();
    let commit_one_b = {
        git_in(
            &fx.workspace.join("mount-one"),
            &["commit", "-q", "--allow-empty", "-m", "B"],
        );
        git_in(&fx.workspace.join("mount-one"), &["rev-parse", "HEAD"])
    };
    assert_ne!(commit_one_b, fx.commit_one);
    let report_b = build_index(&IndexOptions::new(&fx.workspace, fx.base_index.path())).unwrap();
    assert!(!report_b.noop);
    let snap_b = current_generation(fx.base_index.path());
    assert_ne!(snap_b, fx.snap_a);

    let (port, server_b) = start_server(fx.base_index.path()).await;
    // Pinned A in a process loaded with B stays typed mismatch, never stale
    // success or fallback to CURRENT.
    let (status, _, err) = get_json(
        port,
        &format!("/api/v1/workspace?snapshot_id={}", fx.snap_a),
    );
    assert_eq!(status, 409, "{err}");
    assert_eq!(err["code"], "snapshot_mismatch");
    assert_eq!(err["retryable"], false);
    assert!(err.get("data").is_none());
    let (status, _, payload_b) = get_json(port, "/api/v1/workspace");
    assert_eq!(status, 200, "{payload_b}");
    assert_eq!(payload_b["snapshot_id"], snap_b.as_str());
    assert_eq!(
        repos_by_mount(&payload_b)["mount-one"]["revision"],
        commit_one_b.as_str()
    );
    let (status, _, pinned_b) = get_json(port, &format!("/api/v1/workspace?snapshot_id={snap_b}"));
    assert_eq!(status, 200, "{pinned_b}");
    assert_eq!(pinned_b, payload_b);
    let (head_status, head_headers, head_body) = raw_http(
        port,
        "HEAD",
        &format!("/api/v1/workspace?snapshot_id={}", fx.snap_a),
    );
    assert_eq!(head_status, 409, "{head_headers:?}");
    assert!(head_body.is_empty());
    server_b.abort();

    // Roll CURRENT back to the immutable A generation: a fresh new process
    // serves A's captured commit and rejects B pin with the same typed error.
    fs::write(fx.base_index.path().join("CURRENT"), &fx.snap_a).unwrap();
    let (port, server_a) = start_server(fx.base_index.path()).await;
    let (status, _, payload_a) = get_json(port, "/api/v1/workspace");
    assert_eq!(status, 200, "{payload_a}");
    assert_eq!(payload_a["snapshot_id"], fx.snap_a.as_str());
    assert_eq!(
        repos_by_mount(&payload_a)["mount-one"]["revision"],
        fx.commit_one.as_str()
    );
    let (status, _, pinned_a) = get_json(
        port,
        &format!("/api/v1/workspace?snapshot_id={}", fx.snap_a),
    );
    assert_eq!(status, 200, "{pinned_a}");
    assert_eq!(pinned_a, payload_a);
    let (status, _, err) = get_json(port, &format!("/api/v1/workspace?snapshot_id={snap_b}"));
    assert_eq!(status, 409, "{err}");
    assert_eq!(err["code"], "snapshot_mismatch");
    assert_eq!(err["retryable"], false);
    assert!(err.get("data").is_none());

    // Live Git changes after loading/rollback never leak into A.
    git_in(
        &fx.workspace.join("mount-one"),
        &["commit", "-q", "--allow-empty", "-m", "C live"],
    );
    write(
        &fx.workspace.join("mount-two"),
        "src/dirty_live.c",
        "int dirty_live(void) { return 99; }\n",
    );
    let (status, _, again) = get_json(
        port,
        &format!("/api/v1/workspace?snapshot_id={}", fx.snap_a),
    );
    assert_eq!(status, 200, "{again}");
    assert_eq!(again, payload_a);
    server_a.abort();
}
