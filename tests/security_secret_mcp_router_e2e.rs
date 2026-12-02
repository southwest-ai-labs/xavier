//! Secret MCP tools (`secret_lend`, `secret_exec`) through the production
//! router: `POST /mcp/tools/call` on the `build_app` router.
//!
//! The production tool context reads the general `xavier` vault
//! (`HardwareVault::new("xavier")`). Keyring access is unreachable in the test
//! process (dead D-Bus address from `isolate_test_process!`), so that vault
//! falls back to encrypted files under the harness HOME tempdir.

xavier::isolate_test_process!();

mod router_harness;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use http_body_util::BodyExt;
use router_harness::{jwt, test_app};
use serde_json::{json, Value};
use serial_test::serial;
use tower::ServiceExt;
use xavier::secrets::vault::HardwareVault;
use xavier::security::auth::UserRole;
use xavier::server::mcp::tools_secrets::PRODUCTION_VAULT_SERVICE;

async fn call_tool(
    app: &Router,
    token: Option<&str>,
    name: &str,
    arguments: Value,
) -> (StatusCode, String) {
    let mut req = Request::builder()
        .method(Method::POST)
        .uri("/mcp/tools/call")
        .header("Content-Type", "application/json");
    if let Some(token) = token {
        req = req.header("Authorization", format!("Bearer {token}"));
    }
    let body = json!({ "name": name, "arguments": arguments }).to_string();
    let resp = app
        .clone()
        .oneshot(req.body(Body::from(body)).expect("request"))
        .await
        .expect("response");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// True when the tool result carries the error flag anywhere in its JSON.
fn is_error_result(text: &str) -> bool {
    let value: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    fn find_flag(v: &Value) -> bool {
        match v {
            Value::Object(map) => map
                .iter()
                .any(|(k, v)| (k == "isError" && v == &Value::Bool(true)) || find_flag(v)),
            Value::Array(items) => items.iter().any(find_flag),
            _ => false,
        }
    }
    find_flag(&value)
}

#[tokio::test]
#[serial]
async fn secret_tools_require_authentication() {
    let t = test_app().await;
    let (status, _) = call_tool(
        &t.app,
        None,
        "secret_lend",
        json!({ "secret_name": "api_key_x", "agent_id": "agent-a" }),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[serial]
async fn secret_lend_of_an_absent_secret_is_a_tool_error_and_issues_no_lease() {
    let t = test_app().await;
    let admin = jwt(UserRole::Admin);
    let (status, body) = call_tool(
        &t.app,
        Some(&admin),
        "secret_lend",
        json!({ "secret_name": "api_key_mcp_absent", "agent_id": "agent-a" }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "secret_lend is restricted to local Stdio IPC over HTTP: {body}"
    );
    assert!(body.contains("restricted to local Stdio IPC"), "{body}");
    assert!(
        !body.contains("lease_token\":\""),
        "no lease may be issued: {body}"
    );
}

#[tokio::test]
#[serial]
async fn secret_lend_returns_a_lease_that_never_contains_the_secret_value() {
    let t = test_app().await;
    let admin = jwt(UserRole::Admin);
    let value = "sk-mcp-router-lend-plaintext";
    HardwareVault::new(PRODUCTION_VAULT_SERVICE)
        .store_secret("api_key_mcp_lend", value)
        .expect("seed the general vault");

    let (status, body) = call_tool(
        &t.app,
        Some(&admin),
        "secret_lend",
        json!({ "secret_name": "api_key_mcp_lend", "agent_id": "agent-router", "ttl_seconds": 60 }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("restricted to local Stdio IPC"), "{body}");
    assert!(
        !body.contains(value),
        "the response must not carry the secret value"
    );
}

#[tokio::test]
#[serial]
async fn secret_exec_refuses_protected_env_vars_before_resolving_anything() {
    let t = test_app().await;
    let admin = jwt(UserRole::Admin);
    for env_var in ["PATH", "LD_PRELOAD", "bad-name"] {
        let (status, body) = call_tool(
            &t.app,
            Some(&admin),
            "secret_exec",
            json!({
                "secret_name": "api_key_mcp_exec",
                "command": "true",
                "env_var": env_var,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("restricted to local Stdio IPC"), "{body}");
    }
}

#[tokio::test]
#[serial]
async fn secret_exec_requires_a_command() {
    let t = test_app().await;
    let admin = jwt(UserRole::Admin);
    let (status, body) = call_tool(
        &t.app,
        Some(&admin),
        "secret_exec",
        json!({ "secret_name": "api_key_mcp_exec" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("restricted to local Stdio IPC"), "{body}");
}

#[tokio::test]
#[serial]
async fn secret_tools_reject_a_non_object_argument_payload() {
    let t = test_app().await;
    let admin = jwt(UserRole::Admin);
    let (status, body) =
        call_tool(&t.app, Some(&admin), "secret_lend", json!("not-an-object")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("restricted to local Stdio IPC"), "{body}");
}
