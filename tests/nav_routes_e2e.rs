//! E2E coverage for the six `/v1/nav/*` routes (feat-hormer-navigation) on the
//! production router built by `build_app`.
xavier::isolate_test_process!();

mod router_harness;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use router_harness::{test_app, ROOT_TOKEN};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(token) = bearer {
        req = req.header("Authorization", format!("Bearer {token}"));
    }
    let body = match body {
        Some(v) => {
            req = req.header("Content-Type", "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(req.body(body).expect("request"))
        .await
        .expect("response");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .expect("body");
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

const SEED_PATH: &str = "nav/fixture/alpha";

#[tokio::test]
#[serial_test::serial]
async fn nav_routes_reject_requests_without_token() {
    let t = test_app().await;
    let cases = [
        (Method::GET, "/v1/nav/ls"),
        (Method::POST, "/v1/nav/cd"),
        (Method::GET, "/v1/nav/pwd"),
        (Method::GET, "/v1/nav/affected?path=nav"),
        (Method::GET, "/v1/nav/visualize"),
        (Method::GET, "/v1/nav/telemetry"),
    ];
    for (method, uri) in cases {
        let (status, _) = call(&t.app, method.clone(), uri, None, None).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{method} {uri} without token"
        );
        let (status, _) = call(&t.app, method.clone(), uri, Some("not-a-token"), None).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{method} {uri} with bad token"
        );
    }
}

#[tokio::test]
#[serial_test::serial]
async fn nav_ls_and_cd_resolve_seeded_directory_and_document() {
    let t = test_app().await;
    let (status, body) = call(
        &t.app,
        Method::POST,
        "/memory/add",
        Some(ROOT_TOKEN),
        Some(json!({"content": "navigation fixture body", "path": SEED_PATH})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "seed via /memory/add: {body}");

    // ls on the parent directory lists the seeded document.
    let (status, body) = call(
        &t.app,
        Method::GET,
        "/v1/nav/ls?path=nav/fixture",
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "ok");
    assert_eq!(body["path"], "nav/fixture");
    let entries = body["entries"].as_array().expect("entries array");
    assert!(!entries.is_empty(), "seeded dir must list entries: {body}");

    // cd onto a directory reports is_dir.
    let (status, body) = call(
        &t.app,
        Method::POST,
        "/v1/nav/cd",
        Some(ROOT_TOKEN),
        Some(json!({"path": "nav/fixture"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["is_dir"], true);
    assert_eq!(body["is_doc"], false);

    // cd onto a leaf document reports is_doc.
    let (status, body) = call(
        &t.app,
        Method::POST,
        "/v1/nav/cd",
        Some(ROOT_TOKEN),
        Some(json!({"path": SEED_PATH})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["is_doc"], true);
    assert_eq!(body["is_dir"], false);

    // Negative: cd onto a missing path is 404 with the documented message.
    let (status, body) = call(
        &t.app,
        Method::POST,
        "/v1/nav/cd",
        Some(ROOT_TOKEN),
        Some(json!({"path": "nav/does-not-exist"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["status"], "error");
    assert_eq!(body["message"], "Path not found");

    // Negative: cd without the required `path` field is rejected before the handler.
    let (status, _) = call(
        &t.app,
        Method::POST,
        "/v1/nav/cd",
        Some(ROOT_TOKEN),
        Some(json!({"dir": "nav/fixture"})),
    )
    .await;
    assert!(
        status.is_client_error(),
        "cd without `path` must be a 4xx, got {status}"
    );
}

#[tokio::test]
#[serial_test::serial]
async fn nav_pwd_affected_and_visualize_answer_with_documented_shape() {
    let t = test_app().await;
    let (status, body) = call(&t.app, Method::GET, "/v1/nav/pwd", Some(ROOT_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");

    // affected: path is echoed and the affected list is always present.
    let (status, body) = call(
        &t.app,
        Method::GET,
        &format!("/v1/nav/affected?path={SEED_PATH}&depth=1"),
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "ok");
    assert_eq!(body["path"], SEED_PATH);
    assert!(body["affected"].is_array(), "{body}");

    // Negative: the required `path` query parameter is missing.
    let (status, _) = call(
        &t.app,
        Method::GET,
        "/v1/nav/affected",
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert!(status.is_client_error(), "affected without path: {status}");

    // visualize: graph payload with the policy weights and metrics blocks.
    let (status, body) = call(
        &t.app,
        Method::GET,
        "/v1/nav/visualize",
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "ok");
    assert!(body["documents"].is_array(), "{body}");
    assert!(body["edges"].is_array(), "{body}");
    assert!(body["weights"]["semantic"].is_number(), "{body}");
    assert!(body["metrics"]["total_visits"].is_number(), "{body}");
}

#[tokio::test]
#[serial_test::serial]
async fn nav_telemetry_summary_and_hotspot_modes() {
    let t = test_app().await;
    let (status, body) = call(
        &t.app,
        Method::GET,
        "/v1/nav/telemetry",
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "ok");
    assert!(body["telemetry"].is_object(), "summary mode: {body}");
    assert!(
        body.get("hotspots").is_none(),
        "summary mode has no hotspots"
    );

    let (status, body) = call(
        &t.app,
        Method::GET,
        "/v1/nav/telemetry?hotspots=true&top=3",
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "ok");
    let hotspots = body["hotspots"].as_array().expect("hotspots array");
    assert!(hotspots.len() <= 3, "top=3 caps hotspots: {body}");
    assert!(body["metrics"]["total_visits"].is_number(), "{body}");
}
