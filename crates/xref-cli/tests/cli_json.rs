use std::fs;
use std::process::Command;

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;

fn fixture() -> (tempfile::TempDir, tempfile::TempDir, String) {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("a.c"),
        "int alpha(void) { return 0; }\r\n// 😀 needle\r\nneedle\r\n",
    )
    .unwrap();
    let idx = tempfile::tempdir().unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let pool = SearcherPool::open(idx.path(), 1).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    (root, idx, snapshot)
}

#[tokio::test]
async fn cli_json_search_is_field_equal_to_http() {
    let (_root, idx, snapshot) = fixture();
    let pool = SearcherPool::open(idx.path(), 1).unwrap();
    let app = xref_server::router(pool, None);
    let uri = format!("/api/v1/search?q=needle&limit=2&offset=0&snapshot_id={snapshot}");
    let response = app
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert!(response.status().is_success());
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let http: Value = serde_json::from_slice(&body).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_xref"))
        .args([
            "search",
            "needle",
            "-i",
            idx.path().to_str().unwrap(),
            "--json",
            "--limit",
            "2",
            "--offset",
            "0",
            "--snapshot",
            &snapshot,
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "cli failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cli: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(cli["snapshot_id"], snapshot);
    assert_eq!(cli, http, "CLI and HTTP JSON must be field-equal");
    assert_eq!(http["hits"].as_array().unwrap().len(), 2);
    assert_eq!(http["next_offset"], Value::Null);
    assert_eq!(http["complete"], true);
}

#[tokio::test]
async fn cli_json_pages_are_field_equal_to_http_and_do_not_repeat() {
    let (_root, idx, snapshot) = fixture();
    let cli = |offset: usize| {
        let out = Command::new(env!("CARGO_BIN_EXE_xref"))
            .args([
                "search",
                "needle",
                "-i",
                idx.path().to_str().unwrap(),
                "--json",
                "--limit",
                "1",
                "--offset",
                &offset.to_string(),
                "--snapshot",
                &snapshot,
            ])
            .output()
            .unwrap();
        assert!(out.status.success());
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let pool = SearcherPool::open(idx.path(), 1).unwrap();
    let app = xref_server::router(pool, None);
    let http = |offset: usize| {
        let app = app.clone();
        let snapshot = snapshot.clone();
        async move {
            let uri =
                format!("/api/v1/search?q=needle&limit=1&offset={offset}&snapshot_id={snapshot}");
            let response = app
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            let body = response.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice::<Value>(&body).unwrap()
        }
    };

    let first_cli = cli(0);
    let first_http = http(0).await;
    assert_eq!(first_cli, first_http);
    let first = &first_cli["hits"][0];
    assert_eq!(first["start_line"], 1);
    assert_eq!(first["start_character"], 6, "// + space + emoji(2) + space");
    assert_eq!(first_cli["next_offset"], 1);
    assert_eq!(first_cli["complete"], false);

    let last_cli = cli(1);
    let last_http = http(1).await;
    assert_eq!(last_cli, last_http);
    let last = &last_cli["hits"][0];
    assert_eq!(last["start_line"], 2);
    assert_eq!(last["start_character"], 0);
    assert_eq!(last_cli["next_offset"], Value::Null);
    assert_eq!(last_cli["complete"], true);
    assert_ne!(
        (
            first["start_line"].clone(),
            first["start_character"].clone()
        ),
        (last["start_line"].clone(), last["start_character"].clone())
    );
}

#[test]
fn cli_json_rejects_a_different_snapshot_on_stderr() {
    let (_root, idx, _snapshot) = fixture();
    let out = Command::new(env!("CARGO_BIN_EXE_xref"))
        .args([
            "search",
            "needle",
            "-i",
            idx.path().to_str().unwrap(),
            "--json",
            "--snapshot",
            "gen-wrong",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty(), "errors must not print JSON");
    assert!(String::from_utf8_lossy(&out.stderr).contains("snapshot mismatch"));
}

#[test]
fn cli_json_rejects_a_symbol_filter_with_nonzero_exit() {
    let (_root, idx, snapshot) = fixture();
    let out = Command::new(env!("CARGO_BIN_EXE_xref"))
        .args([
            "search",
            "needle sym:main",
            "-i",
            idx.path().to_str().unwrap(),
            "--json",
            "--snapshot",
            &snapshot,
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("sym:"));
}

#[tokio::test]
async fn typescript_language_family_filter_is_equal_over_cli_and_http() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("a.ts"), "export const a = \"needle\";\n").unwrap();
    fs::write(root.path().join("b.tsx"), "export const b = \"needle\";\n").unwrap();
    let idx = tempfile::tempdir().unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let snapshot = SearcherPool::open(idx.path(), 1)
        .unwrap()
        .snapshot_id()
        .to_string();

    let pool = SearcherPool::open(idx.path(), 1).unwrap();
    let app = xref_server::router(pool, None);
    let uri = format!("/api/v1/search?q=needle%20lang:typescript&snapshot_id={snapshot}");
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert!(response.status().is_success());
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let http: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(http["hits"].as_array().unwrap().len(), 2);
    assert_eq!(http["complete"], true);

    let cli = Command::new(env!("CARGO_BIN_EXE_xref"))
        .args([
            "search",
            "needle lang:typescript",
            "-i",
            idx.path().to_str().unwrap(),
            "--json",
            "--snapshot",
            &snapshot,
        ])
        .output()
        .unwrap();
    assert!(
        cli.status.success(),
        "{}",
        String::from_utf8_lossy(&cli.stderr)
    );
    assert_eq!(serde_json::from_slice::<Value>(&cli.stdout).unwrap(), http);

    for (query, want_path) in [
        ("needle%20lang:tsx", "b.tsx"),
        ("needle%20lang:plain-ts", "a.ts"),
    ] {
        let uri = format!("/api/v1/search?q={query}&snapshot_id={snapshot}");
        let response = app
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let v: Value = serde_json::from_slice(&body).unwrap();
        let hits = v["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1, "{v}");
        assert_eq!(hits[0]["path"], want_path);
    }
}

fn point_fixture(content: &str) -> (tempfile::TempDir, tempfile::TempDir, String) {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("a.c"), content).unwrap();
    let idx = tempfile::tempdir().unwrap();
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let snapshot = SearcherPool::open(idx.path(), 1)
        .unwrap()
        .snapshot_id()
        .to_string();
    (root, idx, snapshot)
}

async fn http_point_xref(
    app: &axum::Router,
    path: &str,
    line: u32,
    character: u32,
    snapshot: &str,
    origin: Option<&str>,
) -> Value {
    let origin_param = origin.map(|o| format!("&origin={o}")).unwrap_or_default();
    let uri = format!(
        "/api/v1/xref?path={path}&line={line}&character={character}&snapshot_id={snapshot}{origin_param}"
    );
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert!(response.status().is_success());
    let body = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap()
}

fn run_point_cli(
    idx: &std::path::Path,
    root: &std::path::Path,
    args: &[&str],
) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_xref"))
        .arg("xref")
        .arg("--index")
        .arg(idx)
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .unwrap()
}

#[tokio::test]
async fn cli_point_xref_json_is_field_equal_to_http_with_emoji_prefix() {
    let line0 = "/* 😀 */ int alpha(void) { return 0; }";
    let content = format!("{line0}\nint caller(void) {{ return alpha(); }}\n");
    let (_root, idx, snapshot) = point_fixture(&content);
    let character = line0[..line0.find("alpha").unwrap()].encode_utf16().count() as u32;
    assert_eq!(character, 13, "emoji counts as two UTF-16 units");
    let pool = SearcherPool::open(idx.path(), 1).unwrap();
    let app = xref_server::router(pool, None);
    let http = http_point_xref(&app, "a.c", 0, character, &snapshot, None).await;
    assert_eq!(http["status"], "resolved");
    assert_eq!(http["targets"][0]["name"], "alpha");
    assert_eq!(http["targets"][0]["definition"]["start_character"], 13);

    let out = run_point_cli(
        idx.path(),
        _root.path(),
        &[
            "a.c",
            "--json",
            "--snapshot",
            &snapshot,
            "--line-0",
            "0",
            "--character-utf16",
            &character.to_string(),
        ],
    );
    assert!(
        out.status.success(),
        "cli failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "diagnostics must not pollute success stderr"
    );
    let cli: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(cli, http, "point xref CLI JSON must equal HTTP");

    // Origin filter uses the same evidence path as HTTP.
    let http_origin = http_point_xref(&app, "a.c", 0, character, &snapshot, Some("l1")).await;
    let out_origin = run_point_cli(
        idx.path(),
        _root.path(),
        &[
            "a.c",
            "--json",
            "--snapshot",
            &snapshot,
            "--line-0",
            "0",
            "--character-utf16",
            &character.to_string(),
            "--origin",
            "l1",
        ],
    );
    assert!(out_origin.status.success());
    let cli_origin: Value = serde_json::from_slice(&out_origin.stdout).unwrap();
    assert_eq!(cli_origin, http_origin);
}

#[tokio::test]
async fn cli_point_xref_json_no_hit_and_legacy_text_compatibility() {
    let line0 = "int alpha(void) { return 0; }";
    let content = format!("{line0}\nint caller(void) {{ return alpha(); }}\n");
    let (root, idx, snapshot) = point_fixture(&content);
    let pool = SearcherPool::open(idx.path(), 1).unwrap();
    let app = xref_server::router(pool, None);
    let http = http_point_xref(&app, "a.c", 0, 0, &snapshot, None).await;
    assert_eq!(http["status"], "unresolved");
    assert_eq!(http["targets"], serde_json::json!([]));
    let out = run_point_cli(
        idx.path(),
        root.path(),
        &[
            "a.c",
            "--json",
            "--snapshot",
            &snapshot,
            "--line-0",
            "0",
            "--character-utf16",
            "0",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    let cli: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(cli, http);
    assert_eq!(cli["status"], "unresolved");

    // Legacy text mode keeps its 1-based line/column convention and output.
    let text = run_point_cli(idx.path(), root.path(), &["a.c", "1", "5"]);
    assert!(
        text.status.success(),
        "{}",
        String::from_utf8_lossy(&text.stderr)
    );
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(stdout.starts_with("status: resolved\n"), "{stdout}");
    assert!(
        stdout.contains("target: function alpha at a.c:1:5 (rank 0, heuristic, scope current)"),
        "{stdout}"
    );
    assert!(stdout.contains("references: 1"), "{stdout}");
    assert!(stdout.contains("a.c:2:"), "{stdout}");
    assert!(
        stdout.contains("(call, heuristic, scope current)"),
        "{stdout}"
    );
    assert!(
        !stdout.trim_start().starts_with('{'),
        "legacy output must remain text"
    );

    // Legacy text mode can also check an explicit matching snapshot.
    let text_pinned = run_point_cli(
        idx.path(),
        root.path(),
        &["a.c", "1", "5", "--snapshot", &snapshot],
    );
    assert!(text_pinned.status.success());
    assert_eq!(text_pinned.stdout, text.stdout);
}

#[tokio::test]
async fn cli_point_xref_requires_explicit_units_and_snapshot_and_rejects_stale_snapshot() {
    let (root, idx, snapshot) = point_fixture("int alpha(void) { return 0; }\n");

    // Missing snapshot, missing explicit units, mixed legacy/JSON modes.
    for (args, needle) in [
        (
            vec!["a.c", "--json", "--line-0", "0", "--character-utf16", "4"],
            "snapshot",
        ),
        (
            vec![
                "a.c",
                "--json",
                "--snapshot",
                snapshot.as_str(),
                "--line-0",
                "0",
            ],
            "character-utf16",
        ),
        (
            vec!["a.c", "1", "5", "--json", "--snapshot", snapshot.as_str()],
            "positional LINE/COL",
        ),
        (
            vec!["a.c", "1", "5", "--line-0", "0", "--character-utf16", "4"],
            "require --json",
        ),
    ] {
        let out = run_point_cli(idx.path(), root.path(), &args);
        assert!(!out.status.success(), "expected failure for {args:?}");
        assert!(
            out.stdout.is_empty(),
            "errors must not print JSON: {args:?}"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(needle), "{args:?}: {stderr}");
    }

    let wrong = run_point_cli(
        idx.path(),
        root.path(),
        &[
            "a.c",
            "--json",
            "--snapshot",
            "gen-wrong",
            "--line-0",
            "0",
            "--character-utf16",
            "4",
        ],
    );
    assert!(!wrong.status.success());
    assert!(wrong.stdout.is_empty());
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("snapshot mismatch"));

    // Rebuild to B: the old generation id must be rejected, not silently read
    // as the new CURRENT snapshot's content.
    let fresh_root = tempfile::tempdir().unwrap();
    let fresh_idx = tempfile::tempdir().unwrap();
    fs::write(
        fresh_root.path().join("a.c"),
        "int alpha(void) { return 0; }\n",
    )
    .unwrap();
    build_index(&IndexOptions::new(fresh_root.path(), fresh_idx.path())).unwrap();
    let old_snapshot = SearcherPool::open(fresh_idx.path(), 1)
        .unwrap()
        .snapshot_id()
        .to_string();
    fs::write(
        fresh_root.path().join("a.c"),
        "int beta(void) { return 0; }\n",
    )
    .unwrap();
    build_index(&IndexOptions::new(fresh_root.path(), fresh_idx.path())).unwrap();
    let new_snapshot = SearcherPool::open(fresh_idx.path(), 1)
        .unwrap()
        .snapshot_id()
        .to_string();
    assert_ne!(old_snapshot, new_snapshot);
    let stale = run_point_cli(
        fresh_idx.path(),
        fresh_root.path(),
        &[
            "a.c",
            "--json",
            "--snapshot",
            &old_snapshot,
            "--line-0",
            "0",
            "--character-utf16",
            "4",
        ],
    );
    assert!(!stale.status.success());
    assert!(stale.stdout.is_empty());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("snapshot mismatch"));
    let current = run_point_cli(
        fresh_idx.path(),
        fresh_root.path(),
        &[
            "a.c",
            "--json",
            "--snapshot",
            &new_snapshot,
            "--line-0",
            "0",
            "--character-utf16",
            "4",
        ],
    );
    assert!(
        current.status.success(),
        "{}",
        String::from_utf8_lossy(&current.stderr)
    );
    let current_json: Value = serde_json::from_slice(&current.stdout).unwrap();
    assert_eq!(current_json["snapshot_id"], new_snapshot.as_str());
    assert_eq!(current_json["targets"][0]["name"], "beta");
    assert!(!String::from_utf8_lossy(&current.stdout).contains("alpha"));
}

#[test]
fn cli_index_json_summary_diagnostics_and_legacy_text_output() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("ok.c"), "int needle(void) { return 0; }\n").unwrap();
    fs::write(root.path().join("notes.txt"), "l0 marker only\n").unwrap();
    fs::write(root.path().join("binary.dat"), [0xff, 0, b'x']).unwrap();
    fs::write(root.path().join("bad.dat"), [0xff, 0xfe]).unwrap();
    let root_s = root.path().to_str().unwrap();

    // Existing text output remains line-compatible and unchanged.
    let text_idx = tempfile::tempdir().unwrap();
    let text_idx_s = text_idx.path().to_str().unwrap();
    let first = Command::new(env!("CARGO_BIN_EXE_xref"))
        .args(["index", root_s, "-o", text_idx_s])
        .output()
        .unwrap();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let text = String::from_utf8(first.stdout).unwrap();
    assert!(
        text.contains("files:      2 (1 parsed, 2 skipped)"),
        "{text}"
    );
    assert!(text.contains("symbols:"));
    assert!(text.contains("refs:"));
    assert!(text.contains("elapsed:"));
    assert!(!text.trim_start().starts_with('{'));

    let noop = Command::new(env!("CARGO_BIN_EXE_xref"))
        .args(["index", root_s, "-o", text_idx_s])
        .output()
        .unwrap();
    assert!(noop.status.success());
    let noop_text = String::from_utf8(noop.stdout).unwrap();
    assert!(noop_text.contains("(noop, not published)"), "{noop_text}");
    assert!(noop_text.contains("noop:       true"), "{noop_text}");

    // Machine summary is a single JSON object on stdout, diagnostics only.
    let json_idx = tempfile::tempdir().unwrap();
    let json_idx_s = json_idx.path().to_str().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_xref"))
        .args(["index", root_s, "-o", json_idx_s, "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "index --json stderr must stay clean: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["schema_version"], 1);
    assert_eq!(json["kind"], "openxref-index-summary");
    assert_eq!(json["noop"], false);
    assert_eq!(json["files"], 2);
    assert_eq!(json["parsed_files"], 1);
    assert_eq!(json["skipped_files"], 2);
    assert_eq!(json["symbols"], 1);
    assert_eq!(json["resolve"]["resolved"], 0);
    let d = &json["diagnostics"];
    assert_eq!(
        d["denominator"],
        "walker_yielded_regular_files_after_pre_exclusions"
    );
    assert_eq!(d["discovered_files"], 4);
    assert_eq!(d["captured_files"], 2);
    assert_eq!(d["skipped_files_total"], 2);
    assert_eq!(d["legacy_skipped_files"], 2);
    assert_eq!(d["parsed_files"], 1);
    assert_eq!(d["captured_l0_only_files"], 1);
    assert_eq!(d["skip_by_reason"]["nul"], 1);
    assert_eq!(d["skip_by_reason"]["encoding"], 1);
    assert_eq!(d["skip_by_reason"]["size"], 0);
    assert_eq!(d["counts_consistent"], true);
    assert_eq!(d["skip_examples"]["nul"][0], "binary.dat");

    // The JSON no-op path keeps the same bounded summary shape.
    let again = Command::new(env!("CARGO_BIN_EXE_xref"))
        .args(["index", root_s, "-o", json_idx_s, "--json"])
        .output()
        .unwrap();
    assert!(again.status.success());
    let json2: Value = serde_json::from_slice(&again.stdout).unwrap();
    assert_eq!(json2["noop"], true);
    assert_eq!(json2["parsed_files"], 0);
    assert_eq!(json2["diagnostics"]["captured_files"], 2);
    assert_eq!(json2["diagnostics"]["captured_l0_only_files"], 1);
    assert_eq!(json2["diagnostics"]["skip_by_reason"]["nul"], 1);
    assert_eq!(json2["diagnostics"]["counts_consistent"], true);
}
