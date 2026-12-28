//! Production-router regression test for pre-delete clearance checks,
//! real 400/403/404 status codes, and `/memory/delete` authentication.
xavier::isolate_test_process!();

#[path = "router_harness/mod.rs"]
mod router_harness;

use axum::body::{to_bytes, Body};
use axum::http::{Method as M, Request, StatusCode as Sc};
use axum::Router;
use router_harness::{create_test_cli_state, jwt, RestoreEnv, JWT_SECRET, ROOT_TOKEN};
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;
use xavier::cli::server::{build_app, AppDeps};
use xavier::security::auth::UserRole;
use xavier::server::mcp::server::advertised_tools;
use xavier::workspace::{WorkspaceContext, WorkspaceState};

async fn send(app: &Router, m: M, u: &str, tok: Option<&str>, b: Option<Value>) -> (Sc, Value) {
    let mut rb = Request::builder().method(m).uri(u);
    if let Some(t) = tok {
        rb = rb.header("authorization", format!("Bearer {t}"));
    }
    let body = if let Some(v) = b {
        rb = rb.header("content-type", "application/json");
        Body::from(v.to_string())
    } else {
        Body::empty()
    };
    let r = app.clone().oneshot(rb.body(body).unwrap()).await.unwrap();
    let st = r.status();
    let raw = to_bytes(r.into_body(), usize::MAX).await.unwrap();
    (st, serde_json::from_slice(&raw).unwrap_or(Value::Null))
}

#[tokio::test]
async fn delete_clearance_auth_and_http_status_codes_on_production_router() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    let _e1 = RestoreEnv::set(&[("HOME", p), ("XAVIER_DATA_DIR", p)]);
    let _e2 = RestoreEnv::set_str(&[("XAVIER_TOKEN", ROOT_TOKEN)]);
    let _e3 = RestoreEnv::set_str(&[("XAVIER_JWT_SECRET", JWT_SECRET)]);
    let st = create_test_cli_state(&tmp).await;
    st.qmd_memory.set_store(Arc::clone(&st.store)).await;
    let (q, s) = (Arc::clone(&st.qmd_memory), Arc::clone(&st.store));
    let ws = Arc::new(WorkspaceState::new_minimal("test-ws".into(), p.into(), q, s).await);
    let ctx = WorkspaceContext {
        workspace_id: "test-ws".into(),
        workspace: Arc::clone(&ws),
    };
    let deps = AppDeps {
        workspace_ctx: ctx.clone(),
        space_manager: None,
        maloca_router: Router::new(),
        event_bus_for_ws: st.event_bus.clone(),
        no_ui: true,
    };
    let app = build_app(st.clone(), deps);
    let (adm, usr) = (jwt(UserRole::Admin), jwt(UserRole::User));

    let mut ids = Vec::new();
    for (path, body, lvl) in [
        ("docs/spec.md", "Spec @Alice", "internal"),
        ("docs/v1.md", "Del @Bob", "internal"),
        ("docs/sec.md", "Secret", "secret"),
    ] {
        let m = json!({"clearance": lvl});
        let id = ws
            .ingest_typed(path.into(), body.into(), m, None, None, false)
            .await;
        ids.push(id.unwrap());
    }
    let g = || ws.entity_graph.export_json();
    let g0 = g().await.unwrap();
    assert!(ids[..2].iter().all(|id| g0.contains(id)));

    // 1. GET /v1/memories/{id} preserves the `memory` object and uses the memory ID.
    let (c, v1) = send(
        &app,
        M::GET,
        &format!("/v1/memories/{}", ids[0]),
        Some(&adm),
        None,
    )
    .await;
    assert_eq!((c, &v1["memory"]["id"]), (Sc::OK, &json!(ids[0])));
    assert_eq!(v1["memory"]["memory"], "Spec @Alice");
    assert_eq!(v1["memory"]["user_id"], "docs/spec.md");
    assert!(v1["memory"].get("embedding_status").is_some());

    // 2. Real 400/403/404 status codes on GET and DELETE /v1/memories/{id}; `%2F` stays blocked.
    for (m, u, t, e) in [
        (M::GET, "/v1/memories/bad$id", &adm, Sc::BAD_REQUEST),
        (M::GET, "/v1/memories/docs%2Fspec.md", &adm, Sc::BAD_REQUEST),
        (
            M::GET,
            &format!("/v1/memories/{}", ids[2]),
            &usr,
            Sc::FORBIDDEN,
        ),
        (M::GET, "/v1/memories/missing-id-123", &adm, Sc::NOT_FOUND),
        (M::DELETE, "/v1/memories/bad$id", &adm, Sc::BAD_REQUEST),
        (
            M::DELETE,
            "/v1/memories/docs%2Fv1.md",
            &adm,
            Sc::BAD_REQUEST,
        ),
        (
            M::DELETE,
            &format!("/v1/memories/{}", ids[2]),
            &usr,
            Sc::FORBIDDEN,
        ),
        (
            M::DELETE,
            "/v1/memories/missing-id-123",
            &adm,
            Sc::NOT_FOUND,
        ),
    ] {
        assert_eq!(send(&app, m, u, Some(t), None).await.0, e, "{u}");
    }
    // Secret memory survived the forbidden DELETE /v1/memories/{id}.
    assert!(ws.memory.get(&ids[2]).await.unwrap().is_some());

    // 3. POST /memory/delete on the production router rejects missing or invalid tokens with 401.
    let b = |p| Some(json!({"path": p}));
    assert_eq!(
        send(&app, M::POST, "/memory/delete", None, b("docs/spec.md"))
            .await
            .0,
        Sc::UNAUTHORIZED
    );
    assert_eq!(
        send(
            &app,
            M::POST,
            "/memory/delete",
            Some("not-a-valid-token"),
            b("docs/spec.md")
        )
        .await
        .0,
        Sc::UNAUTHORIZED
    );
    assert!(ws.memory.get(&ids[0]).await.unwrap().is_some());

    // 4. POST /memory/delete enforces clearance before delete and accepts path in body.
    assert_eq!(
        send(
            &app,
            M::POST,
            "/memory/delete",
            Some(&usr),
            b("docs/sec.md")
        )
        .await
        .0,
        Sc::FORBIDDEN
    );
    assert!(ws.memory.get(&ids[2]).await.unwrap().is_some());
    assert_eq!(
        send(
            &app,
            M::POST,
            "/memory/delete",
            Some(&adm),
            b("docs/no-such.md")
        )
        .await
        .0,
        Sc::NOT_FOUND
    );
    let (c, d) = send(
        &app,
        M::POST,
        "/memory/delete",
        Some(&adm),
        b("docs/spec.md"),
    )
    .await;
    assert_eq!((c, d["deleted"].as_bool()), (Sc::OK, Some(true)));
    assert!(!g().await.unwrap().contains(&ids[0]));

    // 5. DELETE /v1/memories/{id} succeeds for authorized caller and cleans entity graph.
    let (c, _) = send(
        &app,
        M::DELETE,
        &format!("/v1/memories/{}", ids[1]),
        Some(&adm),
        None,
    )
    .await;
    assert_eq!(c, Sc::OK);
    assert!(!g().await.unwrap().contains(&ids[1]));

    // 6. MCP keeps `memoryfragment_delete` HTTP-only.
    assert!(!advertised_tools(false)
        .iter()
        .any(|t| t.name == "memoryfragment_delete"));
}
