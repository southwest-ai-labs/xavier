//! Cross-surface parity test: real HTTP router, CLI parser, and MCP `handle_tool_call`.
xavier::isolate_test_process!();

#[path = "router_harness/mod.rs"]
mod router_harness;

use axum::body::{to_bytes, Body};
use axum::http::{Method as M, Request, StatusCode as Sc};
use axum::Router;
use clap::Parser;
use router_harness::{create_test_cli_state, jwt, RestoreEnv, JWT_SECRET, ROOT_TOKEN};
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;
use xavier::cli::server::{build_app, AppDeps};
use xavier::cli::state::Cli;
use xavier::security::auth::{validate_jwt, Claims, UserRole};
use xavier::security::clearance::ClearanceLevel as Clr;
use xavier::server::mcp::server::{advertised_tools, handle_tool_call};
use xavier::server::mcp::tools_memory::{with_mcp_caller, McpCaller};
use xavier::server::mcp::types::{McpToolError, ToolErrorKind};
use xavier::workspace::{WorkspaceContext, WorkspaceState};

async fn send(app: &Router, m: M, u: &str, tok: &str, b: Option<Value>) -> (Sc, Value) {
    let mut rb = Request::builder().method(m).uri(u);
    rb = rb.header("authorization", format!("Bearer {tok}"));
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

async fn mcp(
    st: &xavier::AppState,
    ctx: &WorkspaceContext,
    c: &Claims,
    clearance: Clr,
    tool: &str,
    id: &str,
) -> anyhow::Result<Value> {
    let f = handle_tool_call(st.clone(), ctx.clone(), Some(c), tool, json!({"id": id}));
    with_mcp_caller(
        McpCaller {
            space: None,
            clearance,
        },
        f,
    )
    .await
}

#[tokio::test]
async fn get_and_delete_cross_surface_parity() {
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
        ("docs/mcp.md", "Mcp @Carol", "internal"),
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
    assert!(ids[..3].iter().all(|id| g0.contains(id)));
    let (c, v1) = send(&app, M::GET, "/v1/memories/docs%2Fspec.md", &adm, None).await;
    assert_eq!((c, &v1["id"]), (Sc::OK, &json!(ids[0])));
    assert_eq!(v1["path"], "docs/spec.md");
    assert_eq!(v1["content"], "Spec @Alice");
    assert!(v1.get("embedding_status").is_some());
    let (c, leg) = send(&app, M::GET, "/memory/get?path=docs/spec.md", &adm, None).await;
    assert_eq!(
        (c, &leg["id"], &leg["content"]),
        (Sc::OK, &v1["id"], &v1["content"])
    );
    for (m, u, t, e) in [
        (M::GET, "/v1/memories/..%2Fetc", &adm, Sc::BAD_REQUEST),
        (M::GET, "/v1/memories/bad%0Aid", &adm, Sc::BAD_REQUEST),
        (M::GET, "/v1/memories/docs%2Fsec.md", &usr, Sc::FORBIDDEN),
        (M::GET, "/v1/memories/docs%2Fno.md", &adm, Sc::NOT_FOUND),
        (M::DELETE, "/v1/memories/..%2Fetc", &adm, Sc::BAD_REQUEST),
        (M::DELETE, "/v1/memories/docs%2Fsec.md", &usr, Sc::FORBIDDEN),
        (M::DELETE, "/v1/memories/docs%2Fno.md", &adm, Sc::NOT_FOUND),
    ] {
        assert_eq!(send(&app, m, u, t, None).await.0, e, "{u}");
    }
    let b = |p| Some(json!({"path": p}));
    let (c, _) = send(&app, M::POST, "/memory/delete", &usr, b("docs/sec.md")).await;
    assert_eq!(c, Sc::FORBIDDEN);
    let (c, d) = send(&app, M::POST, "/memory/delete", &adm, b("docs/spec.md")).await;
    assert_eq!((c, d["deleted"].as_bool()), (Sc::OK, Some(true)));
    assert!(!g().await.unwrap().contains(&ids[0]));
    let (c, _) = send(&app, M::DELETE, "/v1/memories/docs%2Fv1.md", &adm, None).await;
    assert_eq!(c, Sc::OK);
    assert!(!g().await.unwrap().contains(&ids[1]));
    let (c, tools) = send(&app, M::GET, "/mcp/tools", &adm, None).await;
    assert_eq!(c, Sc::OK);
    let arr = tools["tools"].as_array().unwrap();
    assert!(!arr.iter().any(|t| t["name"] == "memory_delete"));
    assert!(Cli::try_parse_from(["xavier", "search", "spec"]).is_ok());
    assert!(Cli::try_parse_from(["xavier", "get", "docs/spec.md"]).is_err());
    assert!(Cli::try_parse_from(["xavier", "delete", "docs/spec.md"]).is_err());

    // 4. MCP advertised_tools & handle_tool_call parity.
    let del_t = "memoryfragment_delete";
    assert!(advertised_tools(false).iter().any(|t| t.name == del_t));
    let cg = st.code_graph.read().await;
    let fi = || xavier::memory::file_indexer::FileIndexer::new(Default::default(), None);
    let app_st = xavier::AppState {
        workspace_registry: Arc::new(xavier::workspace::WorkspaceRegistry::new()),
        code_indexer: cg.indexer.clone(),
        code_query: cg.query.clone(),
        code_db: cg.db.clone(),
        indexer: fi(),
        agent_indexer: xavier::memory::agent_indexer::AgentIndexer::new(fi()),
        security_service: Arc::new(xavier::app::security_service::SecurityService::new()),
        code_graph_dump_path: None,
        telecom: None,
    };
    drop(cg);
    let ac = validate_jwt(&adm, JWT_SECRET.as_bytes()).unwrap();
    let uc = validate_jwt(&usr, JWT_SECRET.as_bytes()).unwrap();
    let ok_sec = |r: anyhow::Result<Value>| {
        let e = r.unwrap_err();
        let k = e.downcast_ref::<McpToolError>().unwrap().kind;
        assert_eq!(k, ToolErrorKind::SecurityPolicy);
    };
    for tool in ["get_memory", "memoryfragment_get"] {
        let got = mcp(&app_st, &ctx, &ac, Clr::TopSecret, tool, "docs/mcp.md").await;
        let sc = &got.unwrap()["structuredContent"];
        assert_eq!(sc["id"], ids[2]);
        assert_eq!(sc["path"], "docs/mcp.md");
        assert_eq!(sc["content"], "Mcp @Carol");
        ok_sec(mcp(&app_st, &ctx, &uc, Clr::Confidential, tool, "docs/sec.md").await);
    }
    ok_sec(mcp(&app_st, &ctx, &ac, Clr::Confidential, del_t, "docs/sec.md").await);
    let del = mcp(&app_st, &ctx, &ac, Clr::TopSecret, del_t, "docs/mcp.md").await;
    assert_eq!(del.unwrap()["structuredContent"]["deleted"], true);
    assert!(!g().await.unwrap().contains(&ids[2]));
}
