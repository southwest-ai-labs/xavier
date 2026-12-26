//! E2E coverage for the `/xavier/agents/*`, `/xavier/openclaw/*`, per-IDE
//! `/xavier/*/index` and `/v1/agents/mini-experts*` routes on the production router.
//! Every importer runs against a tempdir HOME/XDG tree, so no real agent sessions are read.
xavier::isolate_test_process!();

mod router_harness;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use router_harness::{test_app, RestoreEnv, ROOT_TOKEN};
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
    let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .expect("body");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Keeps every XDG base dir inside the test's tempdir HOME so importers see nothing real.
fn isolate_xdg(home: &std::path::Path) -> RestoreEnv {
    RestoreEnv::set(&[
        ("XDG_DATA_HOME", &home.join("share")),
        ("XDG_CONFIG_HOME", &home.join("config")),
        ("XDG_STATE_HOME", &home.join("state")),
        ("XDG_CACHE_HOME", &home.join("cache")),
    ])
}

#[tokio::test]
#[serial_test::serial]
async fn agent_and_openclaw_routes_require_a_token() {
    let t = test_app().await;
    let cases: &[(Method, &str)] = &[
        (Method::POST, "/xavier/agents/register"),
        (Method::GET, "/xavier/agents/active"),
        (Method::GET, "/xavier/agents/scan"),
        (Method::POST, "/xavier/agents/index"),
        (Method::POST, "/xavier/agents/sync"),
        (Method::GET, "/xavier/openclaw/scan"),
        (Method::POST, "/xavier/openclaw/index"),
        (Method::POST, "/xavier/codex/index"),
        (Method::POST, "/xavier/jules/index"),
        (Method::POST, "/xavier/antigravity/index"),
        (Method::POST, "/xavier/opencode/index"),
        (Method::POST, "/xavier/agents/agent-x/heartbeat"),
        (Method::POST, "/xavier/agents/agent-x/push"),
        (Method::POST, "/xavier/agents/agent-x/unregister"),
        (Method::POST, "/xavier/agents/agent-x/task/complete"),
        (Method::POST, "/xavier/agents/agent-x/task/failed"),
        (Method::GET, "/v1/agents/mini-experts"),
        (Method::GET, "/v1/agents/mini-experts/any-name"),
    ];
    for (method, uri) in cases {
        let (status, _) = call(&t.app, method.clone(), uri, None, None).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{method} {uri} without token"
        );
    }
}

#[tokio::test]
#[serial_test::serial]
async fn agent_registry_lifecycle_over_http() {
    let t = test_app().await;
    let home = tempfile::tempdir().unwrap();
    let _xdg = isolate_xdg(home.path());
    let tok = Some(ROOT_TOKEN);

    // Register: session_id defaults to agent_id.
    let (status, body) = call(
        &t.app,
        Method::POST,
        "/xavier/agents/register",
        tok,
        Some(json!({"agent_id": "agent-alpha", "name": "Alpha", "capabilities": ["search"], "role": "worker"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "ok");
    assert_eq!(body["session_id"], "agent-alpha");

    // Active listing reflects the registration and its metadata.
    let (status, body) = call(&t.app, Method::GET, "/xavier/agents/active", tok, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["active_agents"], 1, "{body}");
    assert_eq!(body["agents"][0]["agent_id"], "agent-alpha");
    assert_eq!(body["agents"][0]["name"], "Alpha");
    assert_eq!(body["agents"][0]["role"], "worker");

    // Heartbeat: known agent ok, unknown agent reports error in the body.
    let (_, body) = call(
        &t.app,
        Method::POST,
        "/xavier/agents/agent-alpha/heartbeat",
        tok,
        None,
    )
    .await;
    assert_eq!(body["status"], "ok", "{body}");
    let (_, body) = call(
        &t.app,
        Method::POST,
        "/xavier/agents/ghost/heartbeat",
        tok,
        None,
    )
    .await;
    assert_eq!(body["status"], "error");
    assert_eq!(body["message"], "Agent not found");

    // Push context: unregistered agent is refused; registered agent stores a record.
    let (_, body) = call(
        &t.app,
        Method::POST,
        "/xavier/agents/ghost/push",
        tok,
        Some(json!({"context": "orphan context"})),
    )
    .await;
    assert_eq!(body["status"], "error");
    assert_eq!(body["message"], "Agent not registered");

    let (status, body) = call(
        &t.app,
        Method::POST,
        "/xavier/agents/agent-alpha/push",
        tok,
        Some(json!({"context": "alpha pushed fixture context", "metadata": {"kind": "note"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "ok");
    assert_eq!(body["path"], "agents/agent-alpha/context");
    assert!(
        body["document_id"].as_str().is_some_and(|s| !s.is_empty()),
        "{body}"
    );

    // Negative: push without the required `context` field is rejected.
    let (status, _) = call(
        &t.app,
        Method::POST,
        "/xavier/agents/agent-alpha/push",
        tok,
        Some(json!({"metadata": {}})),
    )
    .await;
    assert!(status.is_client_error(), "push without context: {status}");

    // Task completion callbacks are acknowledged.
    let (_, body) = call(
        &t.app,
        Method::POST,
        "/xavier/agents/agent-alpha/task/complete",
        tok,
        None,
    )
    .await;
    assert_eq!(body["status"], "ok");
    let (_, body) = call(
        &t.app,
        Method::POST,
        "/xavier/agents/agent-alpha/task/failed",
        tok,
        Some(json!({"reason": "fixture failure"})),
    )
    .await;
    assert_eq!(body["status"], "ok");

    // Unregister removes the agent; a second unregister reports error.
    let (_, body) = call(
        &t.app,
        Method::POST,
        "/xavier/agents/agent-alpha/unregister",
        tok,
        None,
    )
    .await;
    assert_eq!(body["status"], "ok", "{body}");
    let (_, body) = call(&t.app, Method::GET, "/xavier/agents/active", tok, None).await;
    assert_eq!(body["active_agents"], 0, "{body}");
    let (_, body) = call(
        &t.app,
        Method::POST,
        "/xavier/agents/agent-alpha/unregister",
        tok,
        None,
    )
    .await;
    assert_eq!(body["status"], "error");
    let (_, body) = call(
        &t.app,
        Method::POST,
        "/xavier/agents/agent-alpha/heartbeat",
        tok,
        None,
    )
    .await;
    assert_eq!(body["status"], "error", "heartbeat after unregister");

    // Negative: register without the required `agent_id`.
    let (status, _) = call(
        &t.app,
        Method::POST,
        "/xavier/agents/register",
        tok,
        Some(json!({"name": "no id"})),
    )
    .await;
    assert!(
        status.is_client_error(),
        "register without agent_id: {status}"
    );
}

#[tokio::test]
#[serial_test::serial]
async fn agent_scanners_and_indexers_report_empty_hermetic_home() {
    let t = test_app().await;
    let home = tempfile::tempdir().unwrap();
    let _xdg = isolate_xdg(home.path());
    let tok = Some(ROOT_TOKEN);

    let (status, body) = call(&t.app, Method::GET, "/xavier/openclaw/scan", tok, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "ok");
    assert_eq!(body["count"], 0, "{body}");

    let (status, body) = call(&t.app, Method::GET, "/xavier/agents/scan", tok, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "ok");
    assert_eq!(body["count"], 0, "{body}");

    for uri in [
        "/xavier/openclaw/index",
        "/xavier/agents/index",
        "/xavier/codex/index",
        "/xavier/antigravity/index",
        "/xavier/opencode/index",
    ] {
        let (status, body) = call(&t.app, Method::POST, uri, tok, None).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        assert_eq!(body["status"], "ok", "{uri}: {body}");
        assert_eq!(body["indexed_count"], 0, "{uri}: {body}");
    }

    // Jules is decommissioned: documented status, nothing indexed.
    let (status, body) = call(&t.app, Method::POST, "/xavier/jules/index", tok, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "decommissioned");
    assert_eq!(body["indexed_count"], 0);

    // Sync is wired to the store; a local-only node reports stats on success.
    let (status, body) = call(
        &t.app,
        Method::POST,
        "/xavier/agents/sync",
        tok,
        Some(json!({"mode": "push"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["status"] == "ok" || body["status"] == "error",
        "{body}"
    );
}

#[tokio::test]
#[serial_test::serial]
async fn mini_experts_listing_and_unknown_expert() {
    let t = test_app().await;
    let home = tempfile::tempdir().unwrap();
    let _xdg = isolate_xdg(home.path());
    let tok = Some(ROOT_TOKEN);

    let (status, body) = call(&t.app, Method::GET, "/v1/agents/mini-experts", tok, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.is_array(), "listing is a JSON array: {body}");

    let (status, body) = call(
        &t.app,
        Method::GET,
        "/v1/agents/mini-experts/no-such-expert",
        tok,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(body.to_string().contains("no-such-expert"), "{body}");
}
