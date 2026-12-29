//! Regression and cross-surface parity tests for `MemoryQueryFilters` forwarding
//! across MCP (`mem_search`, `search_memory`), HTTP (`POST /memory/query`,
//! `POST /v1/memories/search`), and CLI (`xavier search --cluster ... --level ...`).

use axum::{
    body::Body,
    http::{Request, StatusCode},
    routing::post,
    Extension, Router,
};
use serde_json::{json, Value};
use std::{collections::HashMap, process::Command, sync::Arc};
use tempfile::TempDir;
use tower::ServiceExt;
use xavier::memory::{qmd_memory::MemoryDocument, schema::MemoryLevel, store::MemoryBackend};
use xavier::security::clearance::ClearanceLevel;
use xavier::server::mcp::tools_memory::{handle_memory_search, with_mcp_caller, McpCaller};
use xavier::workspace::{
    EmbeddingProviderMode, PlanTier, SyncPolicy, WorkspaceConfig, WorkspaceContext,
    WorkspaceRegistry, WorkspaceState,
};
use xavier::AppState;

xavier::isolate_test_process!();

struct UnifiedFixture {
    _temp: TempDir,
    app_state: AppState,
    workspace_ctx: WorkspaceContext,
    router: Router,
}

async fn build_unified_fixture() -> UnifiedFixture {
    use xavier::agents::provider::router::{ProviderKind, ProviderRouter};
    use xavier::agents::{rate_limit::RateLimitManager, RuntimeConfig};
    use xavier::app::proxy_use_case::ProxyUseCase;
    use xavier::app::qmd_memory_adapter::QmdMemoryAdapter;
    use xavier::app::security_service::SecurityService;
    use xavier::cli::handlers::memory::{memory_query_handler, search_handler};
    use xavier::cli::state::{CliState, CodeGraphState};
    use xavier::memory::agent_indexer::AgentIndexer;
    use xavier::memory::file_indexer::{FileIndexer, FileIndexerConfig};

    let temp = TempDir::new().expect("tempdir");
    let ws_id = format!("parity-ws-{}", ulid::Ulid::new());
    let mut cfg = WorkspaceConfig {
        id: ws_id.clone(),
        token: "parity-token".into(),
        plan: PlanTier::Personal,
        memory_backend: MemoryBackend::Vec,
        storage_limit_bytes: Some(10 * 1024 * 1024),
        request_limit: Some(10_000),
        request_unit_limit: Some(20_000),
        embedding_provider_mode: EmbeddingProviderMode::BringYourOwn,
        managed_google_embeddings: false,
        sync_policy: SyncPolicy::CloudMirror,
        protocol: Default::default(),
        dedup: Default::default(),
    };
    cfg.protocol.storage.backend = MemoryBackend::Vec;

    let (ws_dir, st_dir) = (temp.path().join("ws"), temp.path().join("st"));
    let ws = WorkspaceState::new_for_space(cfg, RuntimeConfig::default(), ws_dir, st_dir)
        .await
        .expect("workspace state");
    let (qmd, store) = (Arc::clone(&ws.memory), ws.durable_store());
    let registry = Arc::new(WorkspaceRegistry::new());
    registry.insert(ws).await.expect("insert");
    let workspace_ctx = registry.authenticate("parity-token").await.expect("auth");

    let db = Arc::new(code_graph::db::CodeGraphDB::in_memory().expect("cg db"));
    let idx = Arc::new(code_graph::indexer::Indexer::new(Arc::clone(&db)));
    let qry = Arc::new(code_graph::query::QueryEngine::new(Arc::clone(&db)));
    let fi = |i| FileIndexer::new(FileIndexerConfig::default(), i);
    let app_state = AppState {
        workspace_registry: Arc::clone(&registry),
        code_indexer: Arc::clone(&idx),
        code_query: Arc::clone(&qry),
        code_db: Arc::clone(&db),
        indexer: fi(Some(Arc::clone(&idx))),
        agent_indexer: AgentIndexer::new(fi(Some(Arc::clone(&idx)))),
        security_service: Arc::new(SecurityService::new()),
        code_graph_dump_path: None,
        telecom: None,
    };
    let noop = Arc::new(xavier::embedding::NoopEmbedder);
    let tok = xavier_auth_guard::CachedXavierToken::from_startup_value(Some("parity-token".into()));
    let p_store = xavier::codebase::conversations_db::ConversationsDb::open_in_memory("parity")
        .await
        .unwrap();
    let audit = Box::new(xavier::secrets::audit::QmdAuditLogger::new());
    let t_store = Arc::new(xavier::tasks::store::InMemoryTaskStore::new());
    let rate = Arc::new(RateLimitManager::new());
    let cache = Arc::new(parking_lot::Mutex::new(HashMap::new()));
    let cg = CodeGraphState {
        db,
        indexer: idx,
        query: qry,
    };
    let cli_state = CliState {
        xavier_token: tok,
        memory: Arc::new(QmdMemoryAdapter::new(Arc::clone(&qmd))),
        qmd_memory: qmd,
        store,
        workspace_id: ws_id,
        workspace_dir: temp.path().to_path_buf(),
        state_dir: temp.path().to_path_buf(),
        auth_db: None,
        code_graph: Arc::new(tokio::sync::RwLock::new(cg)),
        security: Arc::new(SecurityService::new()),
        security_scan: Arc::new(SecurityService::new()),
        _time_store: None,
        agent_registry: xavier::coordination::SimpleAgentRegistry::new(None)
            as Arc<dyn xavier::ports::inbound::AgentLifecyclePort>,
        panel_store: Arc::new(p_store),
        secrets_engine: Arc::new(xavier::coordination::KeyLendingEngine::new(audit, None)),
        event_bus: xavier::coordination::XavierEventBus::new(10),
        tasks: Arc::new(xavier::tasks::store::TaskService::new(t_store)),
        rate_manager: rate.clone(),
        prompt_cache: cache.clone(),
        http_client: reqwest::Client::new(),
        proxy_use_case: Arc::new(ProxyUseCase::new(rate, cache)),
        usage_counters: Arc::new(xavier::observability::UsageCounters::new()),
        session_manager: Arc::new(xavier::security::sessions::SessionManager::new(60)),
        provider_router: Arc::new(tokio::sync::RwLock::new(ProviderRouter::new(
            ProviderKind::Local,
        ))),
        embedder: noop.clone(),
        agent_indexer: Arc::new(AgentIndexer::new(fi(None))),
        auth_store: None,
        openclaw_indexer: Arc::new(xavier::memory::openclaw_indexer::OpenClawAgentIndexer::new(
            noop,
        )),
        multi_db: xavier::storage::multi_db::MultiDbManager::new(),
        system_scan_cache: Arc::new(tokio::sync::RwLock::new(None)),
        #[cfg(feature = "maloca")]
        maloca: xavier::maloca::MalocaStore::open(&temp.path().join("xavier-maloca")),
    };
    let v1 = Router::new()
        .route(
            "/v1/memories/search",
            post(xavier::server::v1_api::v1_memories_search),
        )
        .layer(Extension(workspace_ctx.clone()))
        .layer(Extension(ClearanceLevel::TopSecret));
    let router = Router::new()
        .route("/memory/search", post(search_handler))
        .route("/memory/query", post(memory_query_handler))
        .layer(Extension(ClearanceLevel::TopSecret))
        .with_state(cli_state)
        .merge(v1);

    UnifiedFixture {
        _temp: temp,
        app_state,
        workspace_ctx,
        router,
    }
}

async fn post_json(router: &Router, uri: &str, payload: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(payload.to_string()))
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (st, body)
}

fn result_paths(items: &Value) -> Vec<String> {
    let mut paths: Vec<String> = items
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["path"].as_str().or_else(|| r["user_id"].as_str()))
        .map(str::to_string)
        .collect();
    paths.sort_unstable();
    paths
}

async fn post_paths(router: &Router, uri: &str, payload: Value) -> Vec<String> {
    let (st, body) = post_json(router, uri, payload).await;
    assert_eq!(st, StatusCode::OK, "{uri}: {body}");
    result_paths(&body["results"])
}

async fn mcp_paths(fx: &UnifiedFixture, tool: &str, args: Value) -> Vec<String> {
    let caller = McpCaller {
        space: None,
        clearance: ClearanceLevel::TopSecret,
    };
    let fut = handle_memory_search(&fx.app_state, &fx.workspace_ctx, tool, &args);
    let res = with_mcp_caller(caller, fut).await.unwrap();
    result_paths(&res["structuredContent"]["candidates"])
}

async fn seed_doc(fx: &UnifiedFixture, d: (&str, String, &str, MemoryLevel, Value)) {
    let (path, content, cid, level, mut meta) = d;
    if let Some(obj) = meta.as_object_mut() {
        obj.insert("cluster_id".into(), json!(cid));
        obj.insert("level".into(), json!(level.as_str()));
    }
    let doc = MemoryDocument {
        id: Some(format!("doc-{}", ulid::Ulid::new())),
        path: path.into(),
        content,
        metadata: meta,
        cluster_id: Some(cid.into()),
        level,
        ..Default::default()
    };
    fx.workspace_ctx.workspace.memory.add(doc).await.unwrap();
}

#[tokio::test]
async fn mcp_http_cli_memory_query_filter_forwarding_and_parity() {
    let fx = build_unified_fixture().await;
    let q = "cobalt_query_filter_probe";
    let m_a = json!({"tags":["alpha-tag"],"clearance":"unclassified","provenance":{"file_path":"src/alpha.rs","symbol":"alpha_symbol"}});
    let m_b = json!({"tags":["beta-tag"],"clearance":"internal","provenance":{"file_path":"src/beta.rs","symbol":"beta_symbol"}});
    for d in [
        (
            "notes/alpha",
            format!("{q} alpha routing telemetry"),
            "cluster-alpha",
            MemoryLevel::Processed,
            m_a,
        ),
        (
            "notes/beta",
            format!("{q} beta storage compaction"),
            "cluster-beta",
            MemoryLevel::Raw,
            m_b,
        ),
        (
            "activity/noise",
            format!("{q} activity event"),
            "cluster-act",
            MemoryLevel::Raw,
            json!({"tags":["activity"]}),
        ),
    ] {
        seed_doc(&fx, d).await;
    }

    let req = |f: Value| json!({ "query": q, "filters": f, "limit": 10 });
    for (lbl, f) in [
        ("tags_any", json!({"tags_any": ["alpha-tag"]})),
        ("clearances", json!({"clearances": ["unclassified"]})),
        ("cluster_ids", json!({"cluster_ids": ["cluster-alpha"]})),
        ("file_path", json!({"file_path": "src/alpha.rs"})),
        ("symbol", json!({"symbol": "alpha_symbol"})),
    ] {
        let got = post_paths(&fx.router, "/memory/query", req(f.clone())).await;
        assert_eq!(got, vec!["notes/alpha"], "/memory/query {lbl}");
        for tool in ["mem_search", "search_memory"] {
            let m = mcp_paths(&fx, tool, req(f.clone())).await;
            assert_eq!(m, vec!["notes/alpha"], "{tool} {lbl}");
        }
    }

    let both = vec!["notes/alpha", "notes/beta"];
    let all = vec!["activity/noise", "notes/alpha", "notes/beta"];
    for (lbl, p, q_exp) in [
        ("omitted", json!({ "query": q, "limit": 10 }), &all),
        ("empty", req(json!({})), &all),
        ("no_act", req(json!({"include_activity": false})), &both),
        ("empty_tags", req(json!({"tags_any": []})), &both),
    ] {
        let qgot = post_paths(&fx.router, "/memory/query", p.clone()).await;
        assert_eq!(qgot, *q_exp, "query {lbl}");
        assert_eq!(mcp_paths(&fx, "mem_search", p).await, both, "mcp {lbl}");
    }

    for bad in [json!("not-an-object"), json!({"kinds": "not-a-list"})] {
        let (st, _) = post_json(&fx.router, "/memory/query", req(bad.clone())).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "bad filters {bad}");
    }

    let pq = "obsidian parity anchor";
    let tag = json!({"tags": ["parity"]});
    for d in [
        (
            "parity/match",
            format!("{pq} red processed target"),
            "cluster-red",
            MemoryLevel::Processed,
            tag.clone(),
        ),
        (
            "parity/wrong-lvl",
            format!("{pq} red raw decoy"),
            "cluster-red",
            MemoryLevel::Raw,
            tag.clone(),
        ),
        (
            "parity/wrong-cid",
            format!("{pq} blue processed decoy"),
            "cluster-blue",
            MemoryLevel::Processed,
            tag,
        ),
    ] {
        seed_doc(&fx, d).await;
    }

    let pf = json!({"cluster_ids": ["cluster-red"], "levels": ["processed"]});
    let preq = json!({ "query": pq, "filters": pf, "limit": 10 });
    let v1req = json!({ "query": pq, "filters": pf, "limit": 10, "mode": "ids" });
    let one = vec!["parity/match"];
    assert_eq!(mcp_paths(&fx, "mem_search", preq.clone()).await, one, "MCP");
    assert_eq!(
        post_paths(&fx.router, "/memory/query", preq).await,
        one,
        "/memory/query"
    );
    assert_eq!(
        post_paths(&fx.router, "/v1/memories/search", v1req).await,
        one,
        "/v1/memories/search"
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = fx.router.clone();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let cli_tmp = TempDir::new().unwrap();
    let out = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_xavier"))
            .args([
                "search",
                pq,
                "--cluster",
                "cluster-red",
                "--level",
                "processed",
            ])
            .env("HOME", cli_tmp.path())
            .env("XAVIER_URL", &url)
            .env("XAVIER_TOKEN", "parity-token")
            .env("XAVIER_DATA_DIR", cli_tmp.path().join("data"))
            .output()
            .expect("run xavier search")
    })
    .await
    .unwrap();
    server.abort();

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "cli failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("parity/match"), "CLI output:\n{stdout}");
    assert!(
        !stdout.contains("parity/wrong-lvl") && !stdout.contains("parity/wrong-cid"),
        "CLI leaked:\n{stdout}"
    );
}
