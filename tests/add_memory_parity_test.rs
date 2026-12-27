//! Cross-surface parity test suite for `AddMemoryService` across HTTP
//! (`POST /v1/memories`, `POST /memory/add`, `POST /v1/memory/add`), MCP
//! (`create_memory`, `save_fragment`, `memory_save`), and CLI (`xavier add`).

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    body::Body,
    http::{Request, StatusCode},
    routing::post,
    Extension, Router,
};
use serde_json::{json, Value};
use serial_test::serial;
use tempfile::TempDir;
use tower::ServiceExt;

use xavier::adapters::inbound::http::middleware::rate_limit::MemoryWriteCallerKey;
use xavier::agents::provider::router::{ProviderKind, ProviderRouter};
use xavier::agents::rate_limit::RateLimitManager;
use xavier::agents::RuntimeConfig;
use xavier::app::add_memory_service::{
    AddMemoryAction, MAX_MEMORY_CONTENT_CHARS, MAX_MEMORY_PATH_CHARS, MAX_MEMORY_TITLE_CHARS,
};
use xavier::app::proxy_use_case::ProxyUseCase;
use xavier::app::qmd_memory_adapter::QmdMemoryAdapter;
use xavier::app::security_service::SecurityService;
use xavier::cli::handlers::memory::{
    add_handler, add_memory_hierarchical_to_url, build_cli_add_request,
};
use xavier::cli::state::{CliState, CodeGraphState};
use xavier::codebase::conversations_db::ConversationsDb;
use xavier::coordination::{KeyLendingEngine, SimpleAgentRegistry};
use xavier::embedding::NoopEmbedder;
use xavier::memory::agent_indexer::AgentIndexer;
use xavier::memory::file_indexer::{FileIndexer, FileIndexerConfig};
use xavier::memory::sqlite_vec_store::{VecSqliteMemoryStore, VecSqliteStoreConfig};
use xavier::memory::store::MemoryBackend;
use xavier::ports::inbound::AgentLifecyclePort;
use xavier::secrets::audit::QmdAuditLogger;
use xavier::security::clearance::ClearanceLevel;
use xavier::server::mcp::tools_memory::{
    handle_memory_create, with_mcp_caller, with_memory_write_caller_key, McpCaller,
};
use xavier::settings::types::DedupSettings;
use xavier::tasks::store::{InMemoryTaskStore, TaskService};
use xavier::workspace::{
    EmbeddingProviderMode, PlanTier, SyncPolicy, WorkspaceConfig, WorkspaceContext, WorkspaceState,
};
use xavier::AppState;

xavier::isolate_test_process!();

const FAKE_SECRET: &str = "FAKEkey0123456789ABCDEFGH";

struct EnvGuard {
    key: &'static str,
    prev: Option<String>,
}

impl EnvGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let prev = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, prev }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var(self.key, v),
            None => std::env::remove_var(self.key),
        }
    }
}

async fn make_workspace(temp_dir: &TempDir, storage_limit_bytes: Option<u64>) -> WorkspaceContext {
    let config = WorkspaceConfig {
        id: "parity-ws".to_string(),
        token: "parity-token".to_string(),
        plan: PlanTier::Personal,
        memory_backend: MemoryBackend::Memory,
        storage_limit_bytes,
        request_limit: None,
        request_unit_limit: None,
        embedding_provider_mode: EmbeddingProviderMode::BringYourOwn,
        managed_google_embeddings: false,
        sync_policy: SyncPolicy::LocalOnly,
        dedup: DedupSettings::default(),
        protocol: Default::default(),
    };
    let ws = WorkspaceState::new(
        config,
        RuntimeConfig::default(),
        temp_dir.path().to_path_buf(),
    )
    .await
    .expect("workspace state");
    WorkspaceContext {
        workspace_id: "parity-ws".to_string(),
        workspace: Arc::new(ws),
    }
}

async fn make_cli_state(temp_dir: &TempDir, ws: &WorkspaceContext) -> CliState {
    let qmd_memory = ws.workspace.memory.clone();
    let memory_port = Arc::new(QmdMemoryAdapter::new(Arc::clone(&qmd_memory)));
    let store = Arc::new(
        VecSqliteMemoryStore::new(VecSqliteStoreConfig {
            path: temp_dir.path().join("parity_cli_store.db"),
            embedding_dimensions: 1536,
        })
        .await
        .unwrap(),
    );
    let cg_db = Arc::new(code_graph::db::CodeGraphDB::in_memory().unwrap());
    let cg_state = Arc::new(tokio::sync::RwLock::new(CodeGraphState {
        db: cg_db.clone(),
        indexer: Arc::new(code_graph::indexer::Indexer::new(cg_db.clone())),
        query: Arc::new(code_graph::query::QueryEngine::new(cg_db)),
    }));
    CliState {
        xavier_token: xavier_auth_guard::CachedXavierToken::from_startup_value(Some(
            "parity-token".to_string(),
        )),
        memory: memory_port,
        qmd_memory,
        store,
        workspace_id: ws.workspace_id.clone(),
        workspace_dir: temp_dir.path().to_path_buf(),
        state_dir: temp_dir.path().to_path_buf(),
        auth_db: None,
        code_graph: cg_state,
        security: Arc::new(SecurityService::new()),
        security_scan: Arc::new(SecurityService::new()),
        _time_store: None,
        agent_registry: SimpleAgentRegistry::new(None) as Arc<dyn AgentLifecyclePort>,
        panel_store: Arc::new(
            ConversationsDb::open_in_memory("parity-project")
                .await
                .unwrap(),
        ),
        secrets_engine: Arc::new(KeyLendingEngine::new(Box::new(QmdAuditLogger::new()), None)),
        event_bus: xavier::coordination::XavierEventBus::new(10),
        tasks: Arc::new(TaskService::new(Arc::new(InMemoryTaskStore::new()))),
        rate_manager: Arc::new(RateLimitManager::new()),
        prompt_cache: Arc::new(parking_lot::Mutex::new(HashMap::new())),
        http_client: reqwest::Client::new(),
        proxy_use_case: Arc::new(ProxyUseCase::new(
            Arc::new(RateLimitManager::new()),
            Arc::new(parking_lot::Mutex::new(HashMap::new())),
        )),
        usage_counters: Arc::new(xavier::observability::UsageCounters::new()),
        session_manager: Arc::new(xavier::security::sessions::SessionManager::new(60)),
        provider_router: Arc::new(tokio::sync::RwLock::new(ProviderRouter::new(
            ProviderKind::Local,
        ))),
        embedder: Arc::new(NoopEmbedder),
        agent_indexer: Arc::new(AgentIndexer::new(FileIndexer::new(
            FileIndexerConfig::default(),
            None,
        ))),
        auth_store: None,
        openclaw_indexer: Arc::new(xavier::memory::openclaw_indexer::OpenClawAgentIndexer::new(
            Arc::new(NoopEmbedder),
        )),
        multi_db: xavier::storage::multi_db::MultiDbManager::new(),
        system_scan_cache: Arc::new(tokio::sync::RwLock::new(None)),
        maloca: xavier::maloca::MalocaStore::open(&temp_dir.path().join("xavier-maloca")),
    }
}

fn make_app_state() -> AppState {
    let cg_db = Arc::new(code_graph::db::CodeGraphDB::in_memory().unwrap());
    let code_indexer = Arc::new(code_graph::indexer::Indexer::new(cg_db.clone()));
    let code_query = Arc::new(code_graph::query::QueryEngine::new(cg_db.clone()));
    AppState {
        workspace_registry: Arc::new(xavier::workspace::WorkspaceRegistry::new()),
        code_indexer: code_indexer.clone(),
        code_query,
        code_db: cg_db,
        indexer: FileIndexer::new(FileIndexerConfig::default(), Some(code_indexer.clone())),
        agent_indexer: AgentIndexer::new(FileIndexer::new(
            FileIndexerConfig::default(),
            Some(code_indexer),
        )),
        security_service: Arc::new(SecurityService::new()),
        code_graph_dump_path: None,
        telecom: None,
    }
}

fn make_http_router(
    state: CliState,
    ws: WorkspaceContext,
    clearance: ClearanceLevel,
    caller_key: &str,
) -> Router {
    Router::new()
        .route("/v1/memories", post(add_handler))
        .route("/memory/add", post(add_handler))
        .route("/v1/memory/add", post(add_handler))
        .layer(Extension(ws))
        .layer(Extension(clearance))
        .layer(Extension(MemoryWriteCallerKey(caller_key.to_string())))
        .with_state(state)
}

async fn post_json(app: &Router, uri: &str, payload: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(payload.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    (status, json)
}

async fn call_mcp(
    state: &AppState,
    ws: &WorkspaceContext,
    tool: &str,
    args: Value,
    clearance: ClearanceLevel,
    caller_key: &str,
) -> anyhow::Result<Value> {
    with_memory_write_caller_key(
        caller_key.to_string(),
        with_mcp_caller(
            McpCaller {
                space: None,
                clearance,
            },
            handle_memory_create(state, ws, tool, &args),
        ),
    )
    .await
}

#[tokio::test]
#[serial]
async fn parity_valid_writes_aliases_and_canonical_response() {
    let _embed = EnvGuard::set("XAVIER_EMBEDDER", "disabled");
    let _rpm = EnvGuard::set("XAVIER_MEMORY_WRITE_RPM", "600");
    let temp = TempDir::new().unwrap();
    let ws = make_workspace(&temp, None).await;
    let cli_state = make_cli_state(&temp, &ws).await;
    let app_state = make_app_state();
    let http = make_http_router(
        cli_state,
        ws.clone(),
        ClearanceLevel::TopSecret,
        "parity-valid",
    );

    // HTTP accepts content, text, and messages across all three routes.
    for (route, payload) in [
        (
            "/v1/memories",
            json!({"content": "hello from content", "path": "parity/http/content"}),
        ),
        (
            "/v1/memories",
            json!({"text": "hello from text", "path": "parity/http/text"}),
        ),
        (
            "/memory/add",
            json!({
                "messages": [
                    {"role": "user", "content": "hi"},
                    {"role": "assistant", "content": "hello"}
                ],
                "path": "parity/http/messages"
            }),
        ),
        (
            "/v1/memory/add",
            json!({"text": "hello from v1 memory add", "path": "parity/http/v1-memory-add"}),
        ),
    ] {
        let (status, body) = post_json(&http, route, payload).await;
        assert_eq!(status, StatusCode::OK, "route={route} body={body}");
        assert_eq!(body["status"], "ok");
        assert_eq!(body["action"], "created");
        assert!(!body["id"].as_str().unwrap_or_default().is_empty());
        assert!(!body["path"].as_str().unwrap_or_default().is_empty());
    }

    // MCP create_memory, save_fragment, and memory_save all return canonical structuredContent.
    let mcp_create = call_mcp(
        &app_state,
        &ws,
        "create_memory",
        json!({"path": "parity/mcp/create", "content": "hello from mcp create"}),
        ClearanceLevel::TopSecret,
        "parity-valid-mcp",
    )
    .await
    .expect("create_memory");
    assert_eq!(mcp_create["structuredContent"]["status"], "ok");
    assert_eq!(mcp_create["structuredContent"]["path"], "parity/mcp/create");
    assert_eq!(mcp_create["structuredContent"]["action"], "created");
    assert!(!mcp_create["structuredContent"]["id"]
        .as_str()
        .unwrap_or_default()
        .is_empty());

    let mcp_frag = call_mcp(
        &app_state,
        &ws,
        "save_fragment",
        json!({"agent_id": "agent1", "context": "observation", "content": "hello fragment"}),
        ClearanceLevel::TopSecret,
        "parity-valid-mcp",
    )
    .await
    .expect("save_fragment");
    assert_eq!(mcp_frag["structuredContent"]["status"], "ok");
    assert_eq!(mcp_frag["structuredContent"]["action"], "created");
    assert!(mcp_frag["structuredContent"]["path"]
        .as_str()
        .unwrap_or_default()
        .starts_with("gestalt/agent1/observation/"));

    let mcp_save = call_mcp(
        &app_state,
        &ws,
        "memory_save",
        json!({"text": "hello memory_save", "namespace": {"project": "proj-x"}}),
        ClearanceLevel::TopSecret,
        "parity-valid-mcp",
    )
    .await
    .expect("memory_save");
    assert_eq!(mcp_save["structuredContent"]["status"], "ok");
    assert_eq!(mcp_save["structuredContent"]["action"], "created");
    assert!(mcp_save["structuredContent"]["path"]
        .as_str()
        .unwrap_or_default()
        .starts_with("mcp/proj-x/"));

    // CLI adapter over live ephemeral HTTP server with --metadata, --namespace, --json.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, http).await;
    });
    let cli_req = build_cli_add_request(
        "hello from cli",
        Some("CLI Title"),
        Some("fact"),
        None,
        None,
        None,
        Some("parity/cli/item"),
        Some(r#"{"team":"core"}"#),
        Some("proj-cli"),
        None,
    )
    .expect("build_cli_add_request");
    let cli_resp = add_memory_hierarchical_to_url(
        &format!("http://{addr}"),
        "parity-token",
        "parity-ws",
        &cli_req,
        true,
        false,
    )
    .await
    .expect("cli add");
    assert_eq!(cli_resp.status, "ok");
    assert_eq!(cli_resp.path, "parity/cli/item");
    assert_eq!(cli_resp.action, AddMemoryAction::Created);
    assert!(!cli_resp.id.is_empty());
    server.abort();
}

#[tokio::test]
#[serial]
async fn parity_invalid_paths_and_oversized_payloads_rejected_everywhere() {
    let _embed = EnvGuard::set("XAVIER_EMBEDDER", "disabled");
    let _rpm = EnvGuard::set("XAVIER_MEMORY_WRITE_RPM", "600");
    let temp = TempDir::new().unwrap();
    let ws = make_workspace(&temp, None).await;
    let cli_state = make_cli_state(&temp, &ws).await;
    let app_state = make_app_state();
    let http = make_http_router(
        cli_state,
        ws.clone(),
        ClearanceLevel::TopSecret,
        "parity-invalid",
    );

    let oversized_path = "p".repeat(MAX_MEMORY_PATH_CHARS + 1);
    let invalid_paths = [
        "../etc/passwd",
        "a/../../secret",
        "/absolute/path",
        "bad\0path",
        "   ",
        oversized_path.as_str(),
    ];

    for bad_path in invalid_paths {
        for route in ["/v1/memories", "/memory/add"] {
            let (status, body) = post_json(
                &http,
                route,
                json!({"content": "valid content", "path": bad_path}),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "route={route} path={bad_path:?} body={body}"
            );
            assert_eq!(body["status"], "error");
        }

        let mcp_err = call_mcp(
            &app_state,
            &ws,
            "create_memory",
            json!({"path": bad_path, "content": "valid content"}),
            ClearanceLevel::TopSecret,
            "parity-invalid-mcp",
        )
        .await
        .expect_err("MCP must reject invalid path");
        assert!(
            !mcp_err.to_string().is_empty(),
            "MCP rejection error must be non-empty"
        );
    }

    // Oversized content and title rejected consistently across HTTP and MCP.
    let huge_content = "a".repeat(MAX_MEMORY_CONTENT_CHARS + 1);
    let huge_title = "t".repeat(MAX_MEMORY_TITLE_CHARS + 1);

    let (status_content, _) = post_json(
        &http,
        "/v1/memories",
        json!({"content": huge_content, "path": "parity/oversize/content"}),
    )
    .await;
    assert_eq!(status_content, StatusCode::BAD_REQUEST);

    let (status_title, _) = post_json(
        &http,
        "/v1/memories",
        json!({"content": "ok", "title": huge_title, "path": "parity/oversize/title"}),
    )
    .await;
    assert_eq!(status_title, StatusCode::BAD_REQUEST);

    assert!(call_mcp(
        &app_state,
        &ws,
        "create_memory",
        json!({"path": "parity/oversize/mcp", "content": huge_content}),
        ClearanceLevel::TopSecret,
        "parity-invalid-mcp",
    )
    .await
    .is_err());

    // CLI delegates invalid path and oversized title validation to server without silent fallback.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, http).await;
    });
    let bad_cli_req = build_cli_add_request(
        "ok",
        Some(&huge_title),
        None,
        None,
        None,
        None,
        Some("../escape"),
        None,
        None,
        None,
    )
    .expect("CLI builds request and delegates validation to server");
    let cli_err = add_memory_hierarchical_to_url(
        &format!("http://{addr}"),
        "parity-token",
        "parity-ws",
        &bad_cli_req,
        true,
        true,
    )
    .await
    .expect_err("server must reject invalid CLI payload without offline bypass");
    assert!(cli_err.to_string().contains("400"), "{cli_err}");
    server.abort();
}

#[tokio::test]
#[serial]
async fn parity_security_clearance_storage_limit_rate_limit_and_upsert() {
    let _embed = EnvGuard::set("XAVIER_EMBEDDER", "disabled");
    let _rpm = EnvGuard::set("XAVIER_MEMORY_WRITE_RPM", "600");
    let temp = TempDir::new().unwrap();

    // 1. Security screening + clearance checks across HTTP and MCP.
    let ws = make_workspace(&temp, None).await;
    let cli_state = make_cli_state(&temp, &ws).await;
    let app_state = make_app_state();
    let http_unclassified = make_http_router(
        cli_state.clone(),
        ws.clone(),
        ClearanceLevel::Unclassified,
        "parity-sec-http",
    );

    let (sec_status, sec_body) = post_json(
        &http_unclassified,
        "/v1/memories",
        json!({"text": format!("API_KEY={FAKE_SECRET}"), "path": "parity/sec/http"}),
    )
    .await;
    assert_eq!(sec_status, StatusCode::OK);
    assert_eq!(sec_body["status"], "blocked");

    let mcp_sec = call_mcp(
        &app_state,
        &ws,
        "create_memory",
        json!({"path": "parity/sec/mcp", "content": format!("API_KEY={FAKE_SECRET}")}),
        ClearanceLevel::Unclassified,
        "parity-sec-mcp",
    )
    .await
    .expect("blocked MCP returns isError result");
    assert_eq!(mcp_sec["isError"], true);
    assert!(mcp_sec["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .contains("blocked"));

    // Clearance fail-closed: TopSecret payload rejected for Unclassified caller on HTTP & MCP.
    let (clr_status, _) = post_json(
        &http_unclassified,
        "/v1/memories",
        json!({
            "content": "classified note",
            "path": "parity/clr/http",
            "metadata": {"clearance": "top_secret"}
        }),
    )
    .await;
    assert_eq!(clr_status, StatusCode::FORBIDDEN);

    let mcp_clr_err = call_mcp(
        &app_state,
        &ws,
        "create_memory",
        json!({
            "path": "parity/clr/mcp",
            "content": "classified note",
            "metadata": {"clearance": "top_secret"}
        }),
        ClearanceLevel::Unclassified,
        "parity-sec-mcp",
    )
    .await
    .expect_err("MCP must reject clearance above caller ceiling");
    assert!(
        mcp_clr_err.to_string().to_lowercase().contains("clearance"),
        "{mcp_clr_err}"
    );

    // 2. Upsert behavior: UpsertByPath updates in place on HTTP and MCP.
    let http_admin = make_http_router(
        cli_state,
        ws.clone(),
        ClearanceLevel::TopSecret,
        "parity-upsert-http",
    );
    let (_, first_http) = post_json(
        &http_admin,
        "/v1/memories",
        json!({
            "content": "v1 body",
            "path": "parity/upsert/http",
            "upsert_mode": "upsert_by_path"
        }),
    )
    .await;
    assert_eq!(first_http["action"], "created");
    let (_, second_http) = post_json(
        &http_admin,
        "/v1/memories",
        json!({
            "content": "v2 body",
            "path": "parity/upsert/http",
            "upsert_mode": "upsert_by_path"
        }),
    )
    .await;
    assert_eq!(second_http["action"], "updated");
    assert_eq!(second_http["id"], first_http["id"]);

    let first_mcp = call_mcp(
        &app_state,
        &ws,
        "create_memory",
        json!({"path": "parity/upsert/mcp", "content": "mcp v1"}),
        ClearanceLevel::TopSecret,
        "parity-upsert-mcp",
    )
    .await
    .expect("first mcp upsert");
    assert_eq!(first_mcp["structuredContent"]["action"], "created");
    let second_mcp = call_mcp(
        &app_state,
        &ws,
        "create_memory",
        json!({"path": "parity/upsert/mcp", "content": "mcp v2"}),
        ClearanceLevel::TopSecret,
        "parity-upsert-mcp",
    )
    .await
    .expect("second mcp upsert");
    assert_eq!(second_mcp["structuredContent"]["action"], "updated");
    assert_eq!(
        second_mcp["structuredContent"]["id"],
        first_mcp["structuredContent"]["id"]
    );

    // 3. Storage-limit enforcement across HTTP and MCP.
    let temp_limit = TempDir::new().unwrap();
    let ws_limited = make_workspace(&temp_limit, Some(32)).await;
    let cli_limited = make_cli_state(&temp_limit, &ws_limited).await;
    let http_limited = make_http_router(
        cli_limited,
        ws_limited.clone(),
        ClearanceLevel::TopSecret,
        "parity-limit-http",
    );
    let (limit_status, limit_body) = post_json(
        &http_limited,
        "/v1/memories",
        json!({"content": "this payload definitely exceeds 32 bytes of quota", "path": "parity/limit/http"}),
    )
    .await;
    assert_eq!(limit_status, StatusCode::PAYLOAD_TOO_LARGE, "{limit_body}");

    let mcp_limit_err = call_mcp(
        &app_state,
        &ws_limited,
        "create_memory",
        json!({"path": "parity/limit/mcp", "content": "this payload definitely exceeds 32 bytes of quota"}),
        ClearanceLevel::TopSecret,
        "parity-limit-mcp",
    )
    .await
    .expect_err("MCP must enforce storage limit");
    assert!(
        mcp_limit_err.to_string().contains("storage quota exceeded"),
        "{mcp_limit_err}"
    );

    // 4. Rate-limit enforcement across HTTP and MCP (RPM=1).
    let _low_rpm = EnvGuard::set("XAVIER_MEMORY_WRITE_RPM", "1");
    let http_rl = make_http_router(
        make_cli_state(&temp, &ws).await,
        ws.clone(),
        ClearanceLevel::TopSecret,
        "parity-rl-http-unique",
    );
    let (ok1, _) = post_json(
        &http_rl,
        "/v1/memories",
        json!({"content": "first write", "path": "parity/rl/1"}),
    )
    .await;
    assert_eq!(ok1, StatusCode::OK);
    let (rl_status, _) = post_json(
        &http_rl,
        "/v1/memories",
        json!({"content": "second write", "path": "parity/rl/2"}),
    )
    .await;
    assert_eq!(rl_status, StatusCode::TOO_MANY_REQUESTS);

    call_mcp(
        &app_state,
        &ws,
        "memory_save",
        json!({"text": "first mcp write"}),
        ClearanceLevel::TopSecret,
        "parity-rl-mcp-unique",
    )
    .await
    .expect("first mcp write under rpm=1");
    let mcp_rl_err = call_mcp(
        &app_state,
        &ws,
        "memory_save",
        json!({"text": "second mcp write"}),
        ClearanceLevel::TopSecret,
        "parity-rl-mcp-unique",
    )
    .await
    .expect_err("second mcp write must be rate limited");
    assert!(
        mcp_rl_err.to_string().contains("rate limit"),
        "{mcp_rl_err}"
    );
}
