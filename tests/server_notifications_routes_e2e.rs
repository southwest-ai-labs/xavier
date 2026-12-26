//! Notification routes (`/notifications/*`) requested through the PRODUCTION
//! router, including the SSE stream fed by a real `NOTIFICATIONS.notify`.
//!
//! Subscriptions use an IP-literal public URL (no DNS). Webhook delivery
//! iterates every stored subscription on notify, so each subscription is
//! removed before any test calls `notify`.

xavier::isolate_test_process!();

#[path = "router_harness/mod.rs"]
mod router_harness;

use std::time::Duration;

use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, StatusCode},
    Router,
};
use http_body_util::BodyExt;
use router_harness::{jwt, test_app, RestoreEnv, ROOT_TOKEN};
use serde_json::{json, Value};
use tower::ServiceExt;
use xavier::notifications::{IslandId, NOTIFICATIONS};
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

fn unique(tag: &str) -> String {
    format!("e2e-{tag}-{}", uuid::Uuid::new_v4().simple())
}

#[tokio::test]
async fn notification_list_requires_auth() {
    let t = test_app().await;
    let (status, _) = send(&t.app, Method::GET, "/notifications", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = send(
        &t.app,
        Method::GET,
        "/notifications",
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.is_array(),
        "notification list must be an array: {body}"
    );
}

#[tokio::test]
async fn notification_lifecycle_round_trips_through_every_route() {
    let _no_desktop = RestoreEnv::clear(&["XAVIER_DESKTOP_NOTIFY"]);
    let t = test_app().await;
    let title = unique("lifecycle");

    // A notification raised by the server side, then listed over HTTP.
    let created = NOTIFICATIONS
        .notify(IslandId::System, &title, "lifecycle body", "info")
        .await
        .expect("notify");
    let id = created.id.clone();

    let (status, list) = send(
        &t.app,
        Method::GET,
        "/notifications",
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let entry = list
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == id.as_str())
        .unwrap_or_else(|| panic!("notification {id} missing from list"));
    assert_eq!(entry["title"], title.as_str());
    assert_eq!(entry["read"], false);

    // Mark one read; a read-only role and an anonymous caller are refused first.
    let uri = format!("/notifications/{id}/read");
    let (status, _) = send(&t.app, Method::PATCH, &uri, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let readonly = jwt(UserRole::Readonly);
    let (status, _) = send(&t.app, Method::PATCH, &uri, Some(&readonly), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, body) = send(&t.app, Method::PATCH, &uri, Some(ROOT_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    let (_, list) = send(
        &t.app,
        Method::GET,
        "/notifications",
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    let entry = list
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == id.as_str())
        .expect("still listed");
    assert_eq!(entry["read"], true);

    // Mark everything read.
    let (status, _) = send(&t.app, Method::PATCH, "/notifications/read-all", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = send(
        &t.app,
        Method::PATCH,
        "/notifications/read-all",
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    let (_, list) = send(
        &t.app,
        Method::GET,
        "/notifications",
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert!(list.as_array().unwrap().iter().all(|n| n["read"] == true));

    // Delete everything: anonymous and read-only callers are refused first.
    let (status, _) = send(&t.app, Method::DELETE, "/notifications/all", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = send(
        &t.app,
        Method::DELETE,
        "/notifications/all",
        Some(&readonly),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = send(
        &t.app,
        Method::DELETE,
        "/notifications/all",
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    let (_, list) = send(
        &t.app,
        Method::GET,
        "/notifications",
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert!(list
        .as_array()
        .unwrap()
        .iter()
        .all(|n| n["id"] != id.as_str()));
}

#[tokio::test]
async fn notification_stream_pushes_notify_events_as_sse() {
    let _no_desktop = RestoreEnv::clear(&["XAVIER_DESKTOP_NOTIFY"]);
    let t = test_app().await;

    let (status, _) = send(&t.app, Method::GET, "/notifications/stream", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let resp = t
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/notifications/stream")
                .header(header::AUTHORIZATION, format!("Bearer {ROOT_TOKEN}"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(resp.status(), StatusCode::OK);
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        content_type.starts_with("text/event-stream"),
        "unexpected content type {content_type:?}"
    );

    // The handler subscribed to the broadcast before returning, so this event is seen.
    let title = unique("sse");
    NOTIFICATIONS
        .notify(IslandId::Agents, &title, "sse body", "info")
        .await
        .expect("notify");

    let mut body = resp.into_body();
    let mut seen = String::new();
    let found = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(frame) = body.frame().await {
            let frame = frame.expect("frame");
            if let Some(data) = frame.data_ref() {
                seen.push_str(&String::from_utf8_lossy(data));
            }
            if seen.contains(&title) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(
        found,
        "SSE stream did not carry the notification; saw: {seen}"
    );
    assert!(seen.contains("event: notification"));
}

#[tokio::test]
async fn notification_subscriptions_create_list_and_delete() {
    let t = test_app().await;
    let hook = "https://93.184.216.34/xavier-e2e-hook";

    // Anonymous and read-only callers are refused before the handler.
    let (status, _) = send(
        &t.app,
        Method::POST,
        "/notifications/subscriptions",
        None,
        Some(json!({"url": hook, "event_types": ["system"]})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let readonly = jwt(UserRole::Readonly);
    let (status, _) = send(
        &t.app,
        Method::POST,
        "/notifications/subscriptions",
        Some(&readonly),
        Some(json!({"url": hook, "event_types": ["system"]})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A plain user may write memory but not edit config, so the handler refuses.
    let user = jwt(UserRole::User);
    let (status, body) = send(
        &t.app,
        Method::POST,
        "/notifications/subscriptions",
        Some(&user),
        Some(json!({"url": hook, "event_types": ["system"]})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "Insufficient permissions");

    // Validation: a non-HTTP scheme and a loopback target are rejected.
    for bad in ["file:///etc/passwd", "http://127.0.0.1:9/hook"] {
        let (status, body) = send(
            &t.app,
            Method::POST,
            "/notifications/subscriptions",
            Some(ROOT_TOKEN),
            Some(json!({"url": bad, "event_types": ["system"]})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert!(body["error"]
            .as_str()
            .unwrap()
            .starts_with("Invalid webhook URL"));
    }
    let (status, _) = send(
        &t.app,
        Method::POST,
        "/notifications/subscriptions",
        Some(ROOT_TOKEN),
        Some(json!({"url": hook})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "event_types is required"
    );

    // Valid admin create, then list shows it.
    let (status, created) = send(
        &t.app,
        Method::POST,
        "/notifications/subscriptions",
        Some(ROOT_TOKEN),
        Some(json!({"url": hook, "event_types": ["system", "memory"]})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let id = created["id"].as_str().expect("subscription id").to_string();
    assert_eq!(created["url"], hook);
    assert_eq!(created["active"], true);

    let (status, _) = send(
        &t.app,
        Method::GET,
        "/notifications/subscriptions",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, list) = send(
        &t.app,
        Method::GET,
        "/notifications/subscriptions",
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(list
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == id.as_str()));

    // Delete: anonymous callers are refused; the admin delete removes it.
    let uri = format!("/notifications/subscriptions/{id}");
    let (status, _) = send(&t.app, Method::DELETE, &uri, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = send(&t.app, Method::DELETE, &uri, Some(ROOT_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");

    let (_, list) = send(
        &t.app,
        Method::GET,
        "/notifications/subscriptions",
        Some(ROOT_TOKEN),
        None,
    )
    .await;
    assert!(list
        .as_array()
        .unwrap()
        .iter()
        .all(|s| s["id"] != id.as_str()));
}
