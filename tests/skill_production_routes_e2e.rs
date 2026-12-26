//! feat-skill-dispatch-confidence, feat-skill-registry-unify, feat-skill-usage-telemetry,
//! feat-skill-mcp-tool, feat-skill-context-fusion, feat-skill-store-config:
//! production-router e2e over HTTP (`/api/skill/*`, `/v1/context/regenerate`) and MCP
//! (`/mcp/tools/call` with the `xavier_*skill*` tools). Every request goes through
//! `build_app`, never a hand-built router.

#[path = "router_harness/mod.rs"]
mod router_harness;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use router_harness::{create_test_cli_state, RestoreEnv, ROOT_TOKEN};
use serde_json::{json, Value};
use serial_test::serial;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;
use xavier::cli::server::{build_app, AppDeps};
use xavier::workspace::{WorkspaceContext, WorkspaceState};

xavier::isolate_test_process!();

const ALPHA: &str = "trace-audit-alpha";
const ALPHA_BODY_MARKER: &str = "ALPHA-BODY-MARKER-4471";
const TASK_MATCH: &str = "Audit the failed CI traces";
const TASK_OFF_TOPIC: &str = "quantum chromodynamics lattice simulation";

fn write_skill(store: &Path, name: &str, description: &str, body: &str) {
    let dir = store.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!(
            "---\nname: {name}\ndescription: \"{description}\"\nvisibility: public\n---\n\n{body}\n"
        ),
    )
    .unwrap();
}

struct Fixture {
    app: Router,
    workspace: Arc<WorkspaceState>,
    workspace_id: String,
    _env: RestoreEnv,
    _temp: TempDir,
}

/// Production router over a tempdir store with three distinct skills.
async fn fixture() -> Fixture {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = temp.path().join("store");
    write_skill(
        &store,
        ALPHA,
        "Audit the failed CI traces of a run and summarize the failing jobs",
        ALPHA_BODY_MARKER,
    );
    write_skill(
        &store,
        "sourdough-beta",
        "Bake sourdough bread and pastries at home",
        "BETA-BODY",
    );
    write_skill(
        &store,
        "schema-gamma",
        "Plan and run database schema migrations safely",
        "GAMMA-BODY",
    );

    let env = RestoreEnv::set_str(&[
        ("HOME", temp.path().to_str().unwrap()),
        ("XAVIER_CONFIG_PATH", temp.path().to_str().unwrap()),
        ("XAVIER_RUNTIME_STATE_PATH", temp.path().to_str().unwrap()),
        ("XAVIER_DATA_DIR", temp.path().to_str().unwrap()),
        ("XAVIER_SKILL_STORE", store.to_str().unwrap()),
        ("XAVIER_TOKEN", ROOT_TOKEN),
        ("XAVIER_JWT_SECRET", "router-harness-jwt-secret"),
    ]);

    let mut state = create_test_cli_state(&temp).await;
    // Workspace-relative skill dirs resolve under this tempdir, never the repo checkout.
    state.workspace_id = temp.path().to_string_lossy().into_owned();
    state.workspace_dir = temp.path().to_path_buf();
    let workspace = Arc::new(
        WorkspaceState::new_minimal(
            state.workspace_id.clone(),
            state.workspace_dir.clone(),
            Arc::clone(&state.qmd_memory),
            Arc::clone(&state.store),
        )
        .await,
    );
    let workspace_id = state.workspace_id.clone();
    let deps = AppDeps {
        workspace_ctx: WorkspaceContext {
            workspace_id: workspace_id.clone(),
            workspace: Arc::clone(&workspace),
        },
        space_manager: None,
        maloca_router: Router::new(),
        event_bus_for_ws: xavier::coordination::XavierEventBus::new(10),
        no_ui: true,
    };
    Fixture {
        app: build_app(state, deps),
        workspace,
        workspace_id,
        _env: env,
        _temp: temp,
    }
}

/// Sends one request and returns the status plus the parsed JSON body (Null when empty).
async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("Content-Type", "application/json");
    if let Some(token) = token {
        req = req.header("Authorization", format!("Bearer {token}"));
    }
    let payload = body.map(|b| b.to_string()).unwrap_or_default();
    let resp = app
        .clone()
        .oneshot(req.body(Body::from(payload)).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

/// Calls one MCP tool through the production `/mcp/tools/call` route.
async fn mcp_call(app: &Router, name: &str, arguments: Value) -> (StatusCode, Value) {
    send(
        app,
        Method::POST,
        "/mcp/tools/call",
        Some(ROOT_TOKEN),
        Some(json!({ "name": name, "arguments": arguments })),
    )
    .await
}

/// Parses the JSON text carried by an MCP tool result.
fn mcp_payload(result: &Value) -> Value {
    let text = result["content"][0]["text"].as_str().expect("mcp text");
    serde_json::from_str(text).expect("mcp text is JSON")
}

#[tokio::test]
#[serial]
#[allow(clippy::await_holding_lock)]
async fn dispatch_route_matches_task_to_skill_and_requires_auth() {
    let _lock = crate::SUITE_ENV_LOCK.lock().await;
    let f = fixture().await;

    let (status, body) = send(
        &f.app,
        Method::POST,
        "/api/skill/dispatch",
        Some(ROOT_TOKEN),
        Some(json!({ "task": TASK_MATCH, "max_tokens": 4000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["data"]["skill_name"], ALPHA, "{body}");
    let confidence = body["data"]["confidence"].as_f64().expect("confidence");
    assert!(
        confidence >= 0.40,
        "matched skill below dispatch floor: {body}"
    );
    assert!(
        body["data"]["context_pack"]["system_instructions"]
            .as_str()
            .unwrap_or("")
            .contains(ALPHA),
        "dispatch must deliver the matched skill: {body}"
    );
    assert!(
        body["data"]["dispatch_id"].is_string(),
        "a delivered match must carry a dispatch_id: {body}"
    );

    // Negative: the dispatch route is behind the auth layer.
    let (status, _) = send(
        &f.app,
        Method::POST,
        "/api/skill/dispatch",
        None,
        Some(json!({ "task": TASK_MATCH })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[serial]
#[allow(clippy::await_holding_lock)]
async fn dispatch_route_returns_none_below_confidence_floor() {
    let _lock = crate::SUITE_ENV_LOCK.lock().await;
    let f = fixture().await;

    let (status, body) = send(
        &f.app,
        Method::POST,
        "/api/skill/dispatch",
        Some(ROOT_TOKEN),
        Some(json!({ "task": TASK_OFF_TOPIC })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["skill_name"], "_none", "{body}");
    assert_eq!(body["data"]["confidence"].as_f64(), Some(0.0), "{body}");
    assert_eq!(
        body["data"]["context_pack"]["system_instructions"], "",
        "no skill body may leak below the floor: {body}"
    );
}

#[tokio::test]
#[serial]
#[allow(clippy::await_holding_lock)]
async fn list_routes_require_auth_and_expose_every_store_skill() {
    let _lock = crate::SUITE_ENV_LOCK.lock().await;
    let f = fixture().await;

    for path in ["/api/skill/list", "/skills"] {
        let (status, _) = send(&f.app, Method::GET, path, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} without token");

        let (status, body) = send(&f.app, Method::GET, path, Some(ROOT_TOKEN), None).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        let mut names: Vec<String> = body["skills"]
            .as_array()
            .expect("skills array")
            .iter()
            .map(|s| s["name"].as_str().unwrap().to_string())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec!["schema-gamma", "sourdough-beta", ALPHA],
            "{path} must list the whole XAVIER_SKILL_STORE"
        );
    }
}

#[tokio::test]
#[serial]
#[allow(clippy::await_holding_lock)]
async fn ack_route_validates_stage_and_records_delivered_dispatch() {
    let _lock = crate::SUITE_ENV_LOCK.lock().await;
    let f = fixture().await;

    let (_, dispatched) = send(
        &f.app,
        Method::POST,
        "/api/skill/dispatch",
        Some(ROOT_TOKEN),
        Some(json!({ "task": TASK_MATCH })),
    )
    .await;
    let dispatch_id = dispatched["data"]["dispatch_id"]
        .as_str()
        .expect("dispatch id")
        .to_string();

    // Negative: an unknown lifecycle stage is rejected, not silently counted.
    let (status, body) = send(
        &f.app,
        Method::POST,
        "/api/skill/ack",
        Some(ROOT_TOKEN),
        Some(json!({ "dispatch_id": dispatch_id, "skill_name": ALPHA, "stage": "bogus", "tool": "e2e" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["ok"], false, "{body}");

    let (status, body) = send(
        &f.app,
        Method::POST,
        "/api/skill/ack",
        Some(ROOT_TOKEN),
        Some(json!({ "dispatch_id": dispatch_id, "skill_name": ALPHA, "stage": "invoked", "tool": "e2e", "workspace": f.workspace_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["recorded"], true, "{body}");

    // The recorded invocation shows up in the scoped usage summary for this workspace only.
    let uri = "/api/skill/usage".to_string();
    let (status, usage) = send(&f.app, Method::GET, &uri, Some(ROOT_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK, "{usage}");
    let alpha = usage["skills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["skill_name"] == ALPHA)
        .unwrap_or_else(|| panic!("alpha usage row missing in: {usage}"));
    assert_eq!(alpha["invoked"].as_i64(), Some(1), "{usage}");
}

#[tokio::test]
#[serial]
#[allow(clippy::await_holding_lock)]
async fn mcp_skill_tools_round_trip_through_production_router() {
    let _lock = crate::SUITE_ENV_LOCK.lock().await;
    let f = fixture().await;

    // xavier_dispatch_skill delivers the same match as POST /api/skill/dispatch.
    let (status, result) = mcp_call(
        &f.app,
        "xavier_dispatch_skill",
        json!({ "task": TASK_MATCH }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_ne!(result["isError"], true, "{result}");
    let dispatched = mcp_payload(&result);
    assert_eq!(dispatched["skill_name"], ALPHA, "{dispatched}");
    let dispatch_id = dispatched["dispatch_id"]
        .as_str()
        .expect("dispatch_id")
        .to_string();

    // xavier_skill_ack records against that delivery.
    let (_, result) = mcp_call(
        &f.app,
        "xavier_skill_ack",
        json!({ "dispatch_id": dispatch_id, "skill_name": ALPHA, "stage": "invoked", "tool": "mcp-e2e", "workspace": f.workspace_id }),
    )
    .await;
    let ack = mcp_payload(&result);
    assert_eq!(ack["ok"], true, "{ack}");
    assert_eq!(ack["recorded"], true, "{ack}");

    // xavier_skill_usage reflects it.
    let (_, result) = mcp_call(&f.app, "xavier_skill_usage", json!({})).await;
    let usage = mcp_payload(&result);
    let alpha = usage["skills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["skill_name"] == ALPHA)
        .unwrap_or_else(|| panic!("alpha usage row missing in: {usage}"));
    assert_eq!(alpha["invoked"].as_i64(), Some(1), "{usage}");

    // Negative: an ack for a dispatch that was never delivered is rejected as an MCP error.
    let (_, result) = mcp_call(
        &f.app,
        "xavier_skill_ack",
        json!({ "dispatch_id": "never-delivered", "skill_name": ALPHA, "stage": "invoked", "tool": "mcp-e2e" }),
    )
    .await;
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(mcp_payload(&result)["ok"], false);

    // Negative: an empty task is an MCP error, not a dispatch.
    let (_, result) = mcp_call(&f.app, "xavier_dispatch_skill", json!({ "task": "" })).await;
    assert_eq!(result["isError"], true, "{result}");

    // Negative: a non-string workspace filter is an invalid argument.
    let (_, result) = mcp_call(&f.app, "xavier_skill_usage", json!({ "workspace": 5 })).await;
    assert_eq!(result["isError"], true, "{result}");

    // Negative: the MCP route is behind the auth layer.
    let (status, _) = send(
        &f.app,
        Method::POST,
        "/mcp/tools/call",
        None,
        Some(json!({ "name": "xavier_skill_list", "arguments": {} })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[serial]
#[allow(clippy::await_holding_lock)]
async fn context_regenerate_deep_injects_matched_skill_on_production_router() {
    let _lock = crate::SUITE_ENV_LOCK.lock().await;
    let f = fixture().await;
    let db = Arc::clone(&f.workspace.conversations_db);

    let thread = db
        .create_thread(Some("skill-fusion-e2e"), None, None)
        .await
        .expect("create thread");
    db.store_message(
        &thread.id,
        "user",
        TASK_MATCH,
        None,
        None,
        None,
        None,
        Some(12),
    )
    .await
    .expect("seed user prompt");

    // Maximum level ("deep") with a non-trivial prompt injects the matched skill body.
    let (status, body) = send(
        &f.app,
        Method::POST,
        "/v1/context/regenerate",
        Some(ROOT_TOKEN),
        Some(json!({ "session_id": thread.id, "depth": "deep" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "ok", "{body}");
    assert!(
        body["context"].as_str().unwrap_or("").contains(ALPHA),
        "deep regenerate must fuse the matched skill: {body}"
    );
    assert!(
        body["context"]
            .as_str()
            .unwrap_or("")
            .contains("## Selected skills"),
        "deep regenerate must include Selected skills section: {body}"
    );

    // Negative: a shallow (Minimal) regenerate never runs skill fusion.
    let (status, body) = send(
        &f.app,
        Method::POST,
        "/v1/context/regenerate",
        Some(ROOT_TOKEN),
        Some(json!({ "session_id": thread.id, "depth": "shallow" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        !body["context"]
            .as_str()
            .unwrap_or("")
            .contains(ALPHA_BODY_MARKER),
        "shallow regenerate must not inject skills: {body}"
    );

    // Negative: a trivial acknowledgement prompt never dispatches a skill.
    let trivial = db
        .create_thread(Some("skill-fusion-trivial"), None, None)
        .await
        .expect("create thread");
    db.store_message(
        &trivial.id,
        "user",
        "thanks",
        None,
        None,
        None,
        None,
        Some(2),
    )
    .await
    .expect("seed trivial prompt");
    let (status, body) = send(
        &f.app,
        Method::POST,
        "/v1/context/regenerate",
        Some(ROOT_TOKEN),
        Some(json!({ "session_id": trivial.id, "depth": "deep" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        !body["context"]
            .as_str()
            .unwrap_or("")
            .contains(ALPHA_BODY_MARKER),
        "trivial prompt must skip dispatch: {body}"
    );
}
