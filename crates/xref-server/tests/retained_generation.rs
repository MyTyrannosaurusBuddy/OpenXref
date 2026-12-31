//! Explicit read-only selection of a retained generation (#34).

use std::fs;
use std::path::Path;
use std::process::Command;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn git(root: &Path, args: &[&str]) -> String {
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

fn init_repo(root: &Path) -> String {
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "openxref-test@example.com"]);
    git(root, &["config", "user.name", "OpenXref Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "initial"]);
    git(root, &["rev-parse", "HEAD"])
}

fn app_for(index: &Path, generation: Option<&str>) -> (axum::Router, String) {
    let pool = match generation {
        Some(generation) => SearcherPool::open_generation(index, generation, 2).unwrap(),
        None => SearcherPool::open(index, 2).unwrap(),
    };
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    (app, snapshot)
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

fn manifest(index: &Path, generation: &str) -> Value {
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

#[tokio::test]
async fn explicit_a_and_default_b_serve_own_content_provenance_and_points() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "a.c",
        "int alpha_a(void) { return 1; }\nint use_a(void) { return alpha_a(); }\n",
    );
    write(root.path(), "b.c", "int shared_b(void) { return 9; }\n");
    let commit_a = init_repo(root.path());
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen_a = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let manifest_a = manifest(idx.path(), &gen_a);
    assert_eq!(manifest_a["source_revision"]["commit"], commit_a.as_str());

    // Commit B changes a.c while b.c stays byte-identical. B's manifest must
    // reuse a content pack owned by A.
    write(
        root.path(),
        "a.c",
        "int beta_a(void) { return 2; }\nint use_b(void) { return beta_a(); }\n",
    );
    git(root.path(), &["add", "."]);
    git(root.path(), &["commit", "-q", "-m", "second"]);
    let commit_b = git(root.path(), &["rev-parse", "HEAD"]);
    assert_ne!(commit_a, commit_b);
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen_b = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(gen_a, gen_b);
    let manifest_b = manifest(idx.path(), &gen_b);
    assert_eq!(manifest_b["source_revision"]["commit"], commit_b.as_str());
    let pack_generations: Vec<&str> = manifest_b["content"]["packs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["generation"].as_str())
        .collect();
    assert!(
        pack_generations.contains(&gen_a.as_str()),
        "B should reference A's pack: {pack_generations:?}"
    );
    assert!(pack_generations.contains(&gen_b.as_str()));
    let current_before = fs::read(idx.path().join("CURRENT")).unwrap();

    // Explicit A and default B are independent bounded local instances.
    let (app_a, snap_a) = app_for(idx.path(), Some(&gen_a));
    let (app_b, snap_b) = app_for(idx.path(), None);
    assert_eq!(snap_a, gen_a);
    assert_eq!(snap_b, gen_b);

    let (s, stats_a) = get(&app_a, "/api/v1/stats").await;
    assert_eq!(s, StatusCode::OK, "{stats_a}");
    assert_eq!(stats_a["snapshot_id"], gen_a.as_str());
    assert_eq!(stats_a["generation"], gen_a.as_str());
    assert_eq!(stats_a["files"], 2);
    let (s, stats_b) = get(&app_b, "/api/v1/stats").await;
    assert_eq!(s, StatusCode::OK, "{stats_b}");
    assert_eq!(stats_b["snapshot_id"], gen_b.as_str());
    assert_eq!(stats_b["generation"], gen_b.as_str());

    let (s, file_a) = get(&app_a, "/api/v1/file?path=a.c").await;
    assert_eq!(s, StatusCode::OK, "{file_a}");
    assert!(file_a["lines"][0].as_str().unwrap().contains("alpha_a"));
    let (s, file_b) = get(&app_b, "/api/v1/file?path=a.c").await;
    assert_eq!(s, StatusCode::OK, "{file_b}");
    assert!(file_b["lines"][0].as_str().unwrap().contains("beta_a"));
    // Unchanged b.c is stored in A's pack referenced by B; both read it.
    for app in [&app_a, &app_b] {
        let (s, file) = get(app, "/api/v1/file?path=b.c").await;
        assert_eq!(s, StatusCode::OK, "{file}");
        assert!(file["lines"][0].as_str().unwrap().contains("shared_b"));
    }

    // Point xref: file body differs so each generation answers with its own
    // symbol target at the same 0-based line/character.
    let (s, xref_a) = get(&app_a, "/api/v1/xref?path=a.c&line=1&character=25").await;
    assert_eq!(s, StatusCode::OK, "{xref_a}");
    assert_eq!(xref_a["status"], "resolved");
    assert_eq!(xref_a["targets"][0]["name"], "alpha_a");
    let (s, xref_b) = get(&app_b, "/api/v1/xref?path=a.c&line=1&character=25").await;
    assert_eq!(s, StatusCode::OK, "{xref_b}");
    assert_eq!(xref_b["status"], "resolved");
    assert_eq!(xref_b["targets"][0]["name"], "beta_a");

    // Provenance is per immutable generation.
    let (s, ws_a) = get(&app_a, &format!("/api/v1/workspace?snapshot_id={gen_a}")).await;
    assert_eq!(s, StatusCode::OK, "{ws_a}");
    assert_eq!(ws_a["source_revision"]["commit"], commit_a.as_str());
    let (s, ws_b) = get(&app_b, "/api/v1/workspace").await;
    assert_eq!(s, StatusCode::OK, "{ws_b}");
    assert_eq!(ws_b["source_revision"]["commit"], commit_b.as_str());

    // Wrong pins are typed 409 on both instances.
    for (app, wrong) in [(&app_a, &gen_b), (&app_b, &gen_a)] {
        let (s, mismatch) = get(app, &format!("/api/v1/workspace?snapshot_id={wrong}")).await;
        assert_eq!(s, StatusCode::CONFLICT, "{mismatch}");
        assert_eq!(mismatch["code"], "snapshot_mismatch");
    }

    // Catalog reports loaded/current distinctly; explicit A does not move
    // CURRENT and default B stays current.
    let (s, snaps_a) = get(&app_a, "/api/v1/snapshots").await;
    assert_eq!(s, StatusCode::OK, "{snaps_a}");
    assert_eq!(snaps_a["loaded_generation"], gen_a.as_str());
    assert_eq!(snaps_a["current_generation"], gen_b.as_str());
    let entries = snaps_a["snapshots"].as_array().unwrap();
    let entry_a = entries
        .iter()
        .find(|e| e["generation"] == gen_a.as_str())
        .unwrap();
    let entry_b = entries
        .iter()
        .find(|e| e["generation"] == gen_b.as_str())
        .unwrap();
    assert_eq!(entry_a["loaded"], true);
    assert_eq!(entry_a["current"], false);
    assert_eq!(entry_b["loaded"], false);
    assert_eq!(entry_b["current"], true);

    let (s, health_a) = get(&app_a, "/api/v1/health").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(health_a["loaded_generation"], gen_a.as_str());
    assert_eq!(health_a["snapshot_id"], gen_a.as_str());
    assert_eq!(
        fs::read(idx.path().join("CURRENT")).unwrap(),
        current_before,
        "neither instance may modify CURRENT"
    );
}

#[tokio::test]
async fn explicit_generation_errors_never_fall_back_or_touch_current() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let current_before = fs::read(idx.path().join("CURRENT")).unwrap();

    let missing = SearcherPool::open_generation(idx.path(), "gen-does-not-exist", 2)
        .err()
        .expect("missing generation must fail");
    let message = format!("{missing:#}");
    assert!(message.contains("not available"), "{message}");
    assert!(message.contains("gen-does-not-exist"), "{message}");

    let traversal = SearcherPool::open_generation(idx.path(), "../escape", 2)
        .err()
        .expect("traversal generation id must fail");
    assert!(
        format!("{traversal:#}").contains("invalid generation id"),
        "{traversal:#}"
    );

    // Incompatible manifest format is rejected explicitly.
    let bad_format = idx.path().join("generations").join("gen-bad-format");
    fs::create_dir_all(&bad_format).unwrap();
    fs::write(
        bad_format.join("manifest.json"),
        serde_json::json!({
            "format": 999,
            "generation": "gen-bad-format",
        })
        .to_string(),
    )
    .unwrap();
    let err = SearcherPool::open_generation(idx.path(), "gen-bad-format", 2)
        .err()
        .expect("incompatible format must fail");
    let message = format!("{err:#}");
    assert!(
        message.contains("incompatible index format 999"),
        "{message}"
    );

    // Manifest generation mismatch is rejected explicitly.
    let mismatch = idx.path().join("generations").join("gen-wrong-name");
    fs::create_dir_all(&mismatch).unwrap();
    fs::write(
        mismatch.join("manifest.json"),
        serde_json::json!({
            "format": xref_index::pipeline::INDEX_FORMAT,
            "generation": gen.clone(),
        })
        .to_string(),
    )
    .unwrap();
    let err = SearcherPool::open_generation(idx.path(), "gen-wrong-name", 2)
        .err()
        .expect("manifest generation mismatch must fail");
    assert!(format!("{err:#}").contains("manifest mismatch"), "{err:#}");

    // Valid explicit generation still works after the failed attempts; CURRENT
    // was never changed or used as a fallback for failures.
    let pool = SearcherPool::open_generation(idx.path(), &gen, 1).unwrap();
    assert_eq!(pool.snapshot_id(), gen.as_str());
    let (app, snapshot) = app_for(idx.path(), Some(&gen));
    assert_eq!(snapshot, gen);
    let (s, stats) = get(&app, "/api/v1/stats").await;
    assert_eq!(s, StatusCode::OK, "{stats}");
    assert_eq!(stats["snapshot_id"], gen.as_str());
    assert_eq!(
        fs::read(idx.path().join("CURRENT")).unwrap(),
        current_before
    );
}
