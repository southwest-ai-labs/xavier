//! Plugin HTTP API (`/plugins/health`, `/plugins/sync`) through the PRODUCTION
//! router. These routes exist only in `enterprise` builds, so this file compiles
//! only with `--features enterprise`; default and ci-safe builds do not mount them.

#![cfg(feature = "enterprise")]

xavier::isolate_test_process!();

#[path = "router_harness/mod.rs"]
mod router_harness;

use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, StatusCode},
    Router,
};
use router_harness::{jwt, test_app, ROOT_TOKEN};
use serde_json::{json, Value};
use tower::ServiceExt;
use xavier::adapters::inbound::http::routes::init_plugin_registry;
use xavier::security::auth::UserRole;

async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = bearer {
        req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let body = match body {
        Some(value) => Body::from(value.to_string()),
        None => Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(req.body(body).expect("request"))
        .await
        .expect("response");
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body")
        .to_vec();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

/// The registry is set up in `start_http_server`, which the harness bypasses.
fn init_registry_as_startup_does() {
    init_plugin_registry();
}

#[tokio::test]
async fn plugins_health_requires_auth_and_reports_an_empty_registry() {
    init_registry_as_startup_does();
    let t = test_app().await;
    let (status, _) = send(&t.app, Method::GET, "/plugins/health", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = send(
        &t.app,
        Method::GET,
        "/plugins/health",
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // No plugin is auto-registered, so the aggregate is healthy with zero entries.
    assert_eq!(body["status"], "healthy");
    assert_eq!(body["plugins"], json!([]));
}

#[tokio::test]
async fn plugins_sync_requires_write_rights_and_validates_direction() {
    init_registry_as_startup_does();
    let t = test_app().await;
    let (status, _) = send(
        &t.app,
        Method::POST,
        "/plugins/sync",
        None,
        Some(json!({"direction": "push"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let readonly = jwt(UserRole::Readonly);
    let (status, _) = send(
        &t.app,
        Method::POST,
        "/plugins/sync",
        Some(&readonly),
        Some(json!({"direction": "push"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // An unknown direction is reported in the body, not as an HTTP error (current contract).
    let (status, body) = send(
        &t.app,
        Method::POST,
        "/plugins/sync",
        Some(ROOT_TOKEN),
        Some(json!({"direction": "sideways"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "error");
    assert_eq!(body["results"], json!([]));

    // A valid direction with no registered plugins succeeds with no results.
    let (status, body) = send(
        &t.app,
        Method::POST,
        "/plugins/sync",
        Some(ROOT_TOKEN),
        Some(json!({"direction": "both"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "success");
    assert_eq!(body["results"], json!([]));
}
