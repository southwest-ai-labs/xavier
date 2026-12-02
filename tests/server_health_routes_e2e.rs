//! Health, readiness, build and version routes, plus the protected health
//! routes (`/health/history`, `/health/cloud`, `/system/alerts`) and `/metrics`,
//! requested through the PRODUCTION router (`build_app` via the router harness).

xavier::isolate_test_process!();

#[path = "router_harness/mod.rs"]
mod router_harness;

use axum::{
    body::{to_bytes, Body},
    http::{header, HeaderMap, Method, Request, StatusCode},
    Router,
};
use router_harness::{jwt, test_app, RestoreEnv, ROOT_TOKEN};
use serde_json::Value;
use tower::ServiceExt;
use xavier::security::auth::UserRole;

async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(token) = bearer {
        req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let resp = app
        .clone()
        .oneshot(req.body(Body::empty()).expect("request"))
        .await
        .expect("response");
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body")
        .to_vec();
    (status, headers, bytes)
}

async fn get_json(app: &Router, uri: &str, bearer: Option<&str>) -> (StatusCode, Value) {
    let (status, _, bytes) = call(app, Method::GET, uri, bearer).await;
    let json = serde_json::from_slice(&bytes)
        .unwrap_or_else(|e| panic!("{uri} did not return JSON ({e}): {bytes:?}"));
    (status, json)
}

#[tokio::test]
async fn health_route_is_public_and_reports_health_status() {
    let t = test_app().await;
    let (status, body) = get_json(&t.app, "/health", None).await;
    assert_eq!(status, StatusCode::OK);
    let level = body["status"].as_str().expect("status string");
    assert!(
        ["healthy", "degraded", "unhealthy"].contains(&level),
        "unexpected health level {level}"
    );
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
}

#[tokio::test]
async fn healthz_reports_embedder_and_maps_down_to_503() {
    let t = test_app().await;
    let (status, body) = get_json(&t.app, "/healthz", None).await;
    let embedder = body["embedder"]["status"]
        .as_str()
        .expect("embedder status");
    assert!(["ok", "degraded", "down"].contains(&embedder));
    // Edge contract: only an embedder that is down makes the probe fail.
    if embedder == "down" {
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["status"], "degraded");
    } else {
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "ok");
    }
}

#[tokio::test]
async fn version_route_reports_crate_version_and_features() {
    let t = test_app().await;
    let (status, body) = get_json(&t.app, "/v1/version", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["service"], "xavier");
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(body["build"], env!("CARGO_PKG_VERSION"));
    let features = body["features"].as_array().expect("features array");
    assert!(features.iter().any(|f| f == "gllm-embeddings"));
}

#[tokio::test]
async fn build_route_reports_the_state_workspace() {
    let t = test_app().await;
    let (status, body) = get_json(&t.app, "/build", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["service"], "xavier");
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
    // The harness builds CliState with workspace_id "test-ws"; the route must echo it.
    assert_eq!(body["workspace_id"], "test-ws");
    assert!(body["memory_backend"].is_string());
    assert!(body["code_graph_db_path"].is_string());
}

#[tokio::test]
async fn readiness_routes_answer_ok_for_a_healthy_store_and_graph() {
    let t = test_app().await;
    for uri in ["/ready", "/readiness", "/v1/health/ready"] {
        let (status, body) = get_json(&t.app, uri, None).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_eq!(body["status"], "ok", "{uri}");
        assert_eq!(body["service"], "xavier", "{uri}");
        assert_eq!(body["workspace_id"], "test-ws", "{uri}");
        assert_eq!(body["memory_store"]["ready"], true, "{uri}");
        assert_eq!(body["code_graph"]["ready"], true, "{uri}");
    }
}

#[tokio::test]
async fn headless_health_is_public_and_names_the_headless_service() {
    let t = test_app().await;
    let (status, body) = get_json(&t.app, "/headless/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["service"], "xavier-headless");
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(body["status"], "ok");
}

#[tokio::test]
async fn health_history_requires_auth_and_returns_entries_envelope() {
    let t = test_app().await;
    let (status, _) = get_json(&t.app, "/health/history", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = get_json(&t.app, "/health/history", Some(ROOT_TOKEN)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["window_secs"].is_u64());
    assert!(body["entries"].is_array());
    assert_eq!(
        body["total_entries"],
        body["entries"].as_array().unwrap().len()
    );
}

#[tokio::test]
async fn cloud_health_requires_auth_and_reports_unconfigured_backends() {
    let _clear = RestoreEnv::clear(&[
        "XAVIER_SUPABASE_URL",
        "XAVIER_SUPABASE_KEY",
        "XAVIER_POSTGRES_URL",
    ]);
    let t = test_app().await;
    let (status, _) = get_json(&t.app, "/health/cloud", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = get_json(&t.app, "/health/cloud", Some(ROOT_TOKEN)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["supabase"]["status"], "not configured");
    assert_eq!(body["postgres"]["status"], "not configured");
    assert!(body["supabase"]["detail"].is_string());
}

#[tokio::test]
async fn system_alerts_requires_auth_and_returns_alert_list() {
    let t = test_app().await;
    let (status, _) = get_json(&t.app, "/system/alerts", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let jwt_user = jwt(UserRole::User);
    let (status, body) = get_json(&t.app, "/system/alerts", Some(&jwt_user)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["alerts"].is_array());
}

#[tokio::test]
async fn metrics_is_protected_and_serves_prometheus_text() {
    let _enabled = RestoreEnv::clear(&["XAVIER_METRICS_AUTH_DISABLED"]);
    let t = test_app().await;
    let (status, _, _) = call(&t.app, Method::GET, "/metrics", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, headers, _) = call(&t.app, Method::GET, "/metrics", Some(ROOT_TOKEN)).await;
    assert_eq!(status, StatusCode::OK);
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(
        content_type.starts_with("text/plain"),
        "unexpected content type {content_type:?}"
    );
}

#[tokio::test]
async fn metrics_is_public_when_metrics_auth_is_disabled() {
    let _disabled = RestoreEnv::set_str(&[("XAVIER_METRICS_AUTH_DISABLED", "true")]);
    let t = test_app().await;
    let (status, _, _) = call(&t.app, Method::GET, "/metrics", None).await;
    assert_eq!(status, StatusCode::OK);
}
