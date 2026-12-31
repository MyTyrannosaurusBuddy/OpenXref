//! Real HTTP tests for the bounded full-text search execution deadline (#56).

use std::fs;
use std::path::Path;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{Searcher, SearcherPool};

fn write(root: &Path, rel: &str, content: &str) {
    fs::write(root.join(rel), content).unwrap();
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Value, Option<String>) {
    let res = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let content_type = res
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        content_type,
    )
}

#[tokio::test]
async fn search_deadline_http_is_typed_worker_stops_slot_recovers_and_normal_is_unchanged() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    for index in 0..5 {
        write(
            root.path(),
            &format!("f{index}.c"),
            &format!("int needle_{index}(void) {{ return 0; }}\n"),
        );
    }
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let baseline = xref_server::full_search_json(
        &Searcher::open(root.path(), idx.path()).unwrap(),
        "needle",
        100,
        0,
    )
    .unwrap();
    assert_eq!(baseline["hits"].as_array().unwrap().len(), 5);

    // One worker and an exhausted execution deadline: the started search
    // returns typed 504 from the cooperative checkpoint, not an outer timeout.
    let pool = SearcherPool::open(idx.path(), 1).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers_and_limits(
        pool,
        None,
        1,
        Vec::new(),
        None,
        Some(Duration::ZERO),
    );
    let (status, error, content_type) = get(
        &app,
        &format!("/api/v1/search?q=needle&snapshot_id={snapshot}"),
    )
    .await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{error}");
    assert!(
        content_type
            .as_deref()
            .is_some_and(|value| value.starts_with("application/json")),
        "504 must use the JSON error envelope: {content_type:?}"
    );
    assert_eq!(error["code"], "search_deadline_exceeded");
    assert_eq!(error["retryable"], false);
    assert!(error["error"]
        .as_str()
        .unwrap()
        .contains("deadline exceeded"));

    // The worker actually finished and freed the slot: a light request and
    // the admission counters prove no background search is still running.
    let (status, health, _) = get(&app, "/api/v1/health").await;
    assert_eq!(status, StatusCode::OK, "{health}");
    assert_eq!(health["active_jobs"], 0);
    assert_eq!(health["available_workers"], 1);
    assert_eq!(health["admission"]["executions_started_total"], 1);
    assert_eq!(health["admission"]["executions_finished_total"], 1);
    assert_eq!(health["admission"]["executions_errored_total"], 1);
    assert_eq!(health["admission"]["executions_succeeded_total"], 0);
    assert_eq!(health["admission"]["in_flight_now"], 0);
    let (status, light, _) = get(
        &app,
        &format!("/api/v1/file?path=f0.c&snapshot_id={snapshot}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{light}");
    assert!(light["lines"][0].as_str().unwrap().contains("needle_0"));

    // Normal HTTP search with the default deadline has exact unchanged JSON.
    let normal_pool = SearcherPool::open(idx.path(), 1).unwrap();
    let normal_app =
        xref_server::router_with_workers_and_limits(normal_pool, None, 1, Vec::new(), None, None);
    let (status, normal, _) = get(
        &normal_app,
        &format!("/api/v1/search?q=needle&snapshot_id={snapshot}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{normal}");
    assert_eq!(normal, baseline);

    // Empty-candidate queries also check the deadline: expired -> typed 504,
    // unexpired -> normal empty 200.
    let empty_uri = format!("/api/v1/search?q=zzzz_no_such_candidate_9f3a&snapshot_id={snapshot}");
    let (status, error, _) = get(&app, &empty_uri).await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{error}");
    assert_eq!(error["code"], "search_deadline_exceeded");
    let (status, empty, _) = get(&normal_app, &empty_uri).await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert_eq!(empty["hits"], serde_json::json!([]));
    assert_eq!(empty["candidate_files"], 0);
    assert_eq!(empty["complete"], true);
}
