//! Headless system routes (`/v1/system/*`) and usage routes (`/v1/usage/*`,
//! `/v1/account/usage`) requested through the PRODUCTION router.
//!
//! No test here calls `/v1/system/update/apply` or an authenticated
//! `/v1/system/update/check`: both reach GitHub or replace the running binary.
//! They are only requested without credentials or with a read-only role, which
//! the auth and write-permission layers reject before the handler runs.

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
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, json)
}

/// A provider name no other test in this process can have used, because the
/// usage tables are a process-wide SQLite pool.
fn unique_provider(tag: &str) -> String {
    format!(
        "e2e-{tag}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

#[tokio::test]
async fn system_health_requires_auth_and_reports_headless_service() {
    let t = test_app().await;
    let (status, _) = send(&t.app, Method::GET, "/v1/system/health", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = send(
        &t.app,
        Method::GET,
        "/v1/system/health",
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["service"], "xavier-headless");
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
    assert!(body["status"].is_string());
}

#[tokio::test]
async fn system_info_requires_auth_and_reports_host_facts() {
    let t = test_app().await;
    let (status, _) = send(&t.app, Method::GET, "/v1/system/info", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = send(
        &t.app,
        Method::GET,
        "/v1/system/info",
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["os"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(body["arch"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(body["cpus"].as_u64().is_some_and(|n| n >= 1));
    assert!(body["memory_mb"].is_number());
    assert_eq!(body["xavier_version"], env!("CARGO_PKG_VERSION"));
}

#[tokio::test]
async fn system_scan_requires_auth_and_returns_a_scan_document() {
    let t = test_app().await;
    let (status, _) = send(&t.app, Method::GET, "/v1/system/scan", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = send(
        &t.app,
        Method::GET,
        "/v1/system/scan",
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.is_object(), "scan must return a JSON object: {body}");
}

#[tokio::test]
async fn system_update_check_rejects_anonymous_callers() {
    // Authenticated calls reach api.github.com, so only the auth edge is exercised.
    let t = test_app().await;
    let (status, _) = send(&t.app, Method::GET, "/v1/system/update/check", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn system_update_apply_is_refused_without_write_rights() {
    // An authenticated apply would replace the running binary, so only the
    // rejections that happen before the handler are requested.
    let t = test_app().await;
    let (status, _) = send(&t.app, Method::POST, "/v1/system/update/apply", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let readonly = jwt(UserRole::Readonly);
    let (status, body) = send(
        &t.app,
        Method::POST,
        "/v1/system/update/apply",
        Some(&readonly),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["message"], "Insufficient permissions");
}

/// Production startup calls `init_schema_async` on the rate manager (`start_http_server`),
/// which `build_app` does not, so the usage tables are created here before the router.
async fn usage_schema_ready() {
    xavier::agents::rate_limit::RateLimitManager::new()
        .init_schema_async()
        .await
        .expect("rate limit schema");
}

#[tokio::test]
async fn usage_summary_is_protected_and_counts_tracked_requests() {
    usage_schema_ready().await;
    let t = test_app().await;
    let provider = unique_provider("track");

    let (status, _) = send(&t.app, Method::GET, "/v1/usage", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = send(&t.app, Method::GET, "/v1/usage", Some(ROOT_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["process"]["requests"].is_number());
    assert!(body["process"]["providers_used"].is_array());

    let (status, _) = send(
        &t.app,
        Method::POST,
        "/v1/usage/track",
        None,
        Some(json!({"provider": provider, "tokens": 150, "status": 200})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let readonly = jwt(UserRole::Readonly);
    let (status, _) = send(
        &t.app,
        Method::POST,
        "/v1/usage/track",
        Some(&readonly),
        Some(json!({"provider": provider, "tokens": 150, "status": 200})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Validation edge: `tokens` is required.
    let (status, _) = send(
        &t.app,
        Method::POST,
        "/v1/usage/track",
        Some(ROOT_TOKEN),
        Some(json!({"provider": provider, "status": 200})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, body) = send(
        &t.app,
        Method::POST,
        "/v1/usage/track",
        Some(ROOT_TOKEN),
        Some(json!({"provider": provider, "tokens": 150, "status": 200, "cost_usd": 0.25})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");

    let (status, quota) = send(
        &t.app,
        Method::GET,
        &format!("/v1/usage/status/{provider}"),
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(quota["provider"], provider);
    assert_eq!(quota["used_hourly"], 150);

    let (status, summary) = send(
        &t.app,
        Method::GET,
        &format!("/v1/usage/summary/{provider}"),
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(summary["requests"].as_array().map(Vec::len), Some(1));
    assert_eq!(summary["daily_tokens"], 150);
    assert_eq!(summary["rate_limited"], false);
}

#[tokio::test]
async fn usage_status_for_unknown_provider_is_empty_not_an_error() {
    usage_schema_ready().await;
    let t = test_app().await;
    let provider = unique_provider("unknown");
    let (status, body) = send(
        &t.app,
        Method::GET,
        &format!("/v1/usage/status/{provider}"),
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["used_hourly"], 0);
    assert_eq!(body["used_today"], 0);
}

#[tokio::test]
async fn usage_cooldown_marks_provider_rate_limited() {
    usage_schema_ready().await;
    let t = test_app().await;
    let provider = unique_provider("cooldown");

    let (status, _) = send(
        &t.app,
        Method::POST,
        "/v1/usage/cooldown",
        None,
        Some(json!({"provider": provider, "minutes": 30})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let readonly = jwt(UserRole::Readonly);
    let (status, _) = send(
        &t.app,
        Method::POST,
        "/v1/usage/cooldown",
        Some(&readonly),
        Some(json!({"provider": provider, "minutes": 30})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, body) = send(
        &t.app,
        Method::POST,
        "/v1/usage/cooldown",
        Some(ROOT_TOKEN),
        Some(json!({"provider": provider, "minutes": 30})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");

    let (status, summary) = send(
        &t.app,
        Method::GET,
        &format!("/v1/usage/summary/{provider}"),
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(summary["rate_limited"], true);
    assert!(summary["cooldown_until"].is_string());
}

#[tokio::test]
async fn usage_update_accepts_manual_percentage_and_rejects_bad_types() {
    usage_schema_ready().await;
    let t = test_app().await;
    let provider = unique_provider("manual");

    let (status, _) = send(
        &t.app,
        Method::POST,
        "/v1/usage/update",
        None,
        Some(json!({"provider": provider, "percentage": 75.0})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _) = send(
        &t.app,
        Method::POST,
        "/v1/usage/update",
        Some(ROOT_TOKEN),
        Some(json!({"provider": provider, "percentage": "lots"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, body) = send(
        &t.app,
        Method::POST,
        "/v1/usage/update",
        Some(ROOT_TOKEN),
        Some(json!({"provider": provider, "percentage": 75.0})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
}

#[tokio::test]
async fn account_usage_requires_the_xavier_token_header() {
    let t = test_app().await;
    let (status, _) = send(&t.app, Method::GET, "/v1/account/usage", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // The handler reads the X-Xavier-Token header itself, not a Bearer token.
    let resp = t
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/v1/account/usage")
                .header("X-Xavier-Token", ROOT_TOKEN)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.expect("body");
    let body: Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(body["status"], "ok");
    assert!(body["requests_used"].is_number());
    assert!(body["provider_quotas"].is_object());
}
