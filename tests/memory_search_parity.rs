//! Cross-surface memory search parity test suite.
//!
//! Verifies that HTTP (`/memory/search`, `/v1/memories/search`, `/headless/memory/search`),
//! MCP (`mem_search` / `search_memory`), CLI helpers (`CliSearchOptions`), and the shared
//! [`MemorySearchCoordinator`] execute the same retrieval pipeline and produce consistent:
//! - ranked document IDs for identical corpora and queries,
//! - limit clamping (`1..=100`, default `10`),
//! - `primary_only` default (`true`) and explicit opt-out (`false`),
//! - `include_activity` default (`false`) and opt-in (`true`),
//! - prompt zone inference (`parse_zones_from_prompt`) and explicit disable (`infer_zones: false` or `active_zones: []`),
//! - `search_mode` (`bm25`, `semantic`, `hybrid`) and graceful lexical degradation,
//! - filter combinations (`project`, `agent_id`, `scope`, `kinds`, `path_prefix`),
//! - normalized result fields (`id`, `path`, `score`, `kind`, `search_mode`, `degraded`),
//! - clearance ceiling enforcement (`ClearanceLevel`), and
//! - v1 payload `max_bytes` truncation guardrail.

use axum::{
    body::Body,
    http::{Request, StatusCode},
    routing::post,
    Extension, Router,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::TcpListener;
use std::process::{Child, Stdio};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tower::ServiceExt;

use xavier::agents::provider::router::{ProviderKind, ProviderRouter};
use xavier::agents::rate_limit::RateLimitManager;
use xavier::agents::RuntimeConfig;
use xavier::app::proxy_use_case::ProxyUseCase;
use xavier::app::qmd_memory_adapter::QmdMemoryAdapter;
use xavier::cli::state::{CliState, CodeGraphState};
use xavier::cli::types::CliSearchOptions;
use xavier::codebase::conversations_db::ConversationsDb;
use xavier::coordination::{KeyLendingEngine, SimpleAgentRegistry};
use xavier::embedding::NoopEmbedder;
use xavier::memory::agent_indexer::AgentIndexer;
use xavier::memory::file_indexer::{FileIndexer, FileIndexerConfig};
use xavier::memory::hybrid_retrieval::RequestedSearchMode;
use xavier::memory::qmd_memory::QmdMemory;
use xavier::memory::schema::MemoryQueryFilters;
use xavier::memory::search_coordinator::{
    clamp_search_limit, CoordinatedSearchRequest, MemorySearchCoordinator, DEFAULT_INFER_ZONES,
    DEFAULT_PRIMARY_ONLY,
};
use xavier::memory::sqlite_vec_store::{VecSqliteMemoryStore, VecSqliteStoreConfig};
use xavier::memory::store::MemoryBackend;
use xavier::ports::inbound::AgentLifecyclePort;
use xavier::secrets::audit::QmdAuditLogger;
use xavier::security::clearance::ClearanceLevel;
use xavier::server::headless::routes::{memory_search_coordinated, SearchRequest};
use xavier::server::mcp::tools_memory::{handle_memory_search, with_mcp_caller, McpCaller};
use xavier::server::v1_api::v1_memories_search;
use xavier::settings::types::DedupSettings;
use xavier::tasks::store::{InMemoryTaskStore, TaskService};
use xavier::workspace::{
    EmbeddingProviderMode, PlanTier, SyncPolicy, WorkspaceConfig, WorkspaceContext,
    WorkspaceRegistry, WorkspaceState,
};
use xavier::AppState;

const PARITY_TOKEN: &str = "parity-test-token";

xavier::isolate_test_process!();

struct ParityFixture {
    _tmp: TempDir,
    app_state: AppState,
    workspace: WorkspaceContext,
    cli_state: CliState,
}

impl ParityFixture {
    async fn new() -> Self {
        std::env::set_var("XAVIER_TOKEN", PARITY_TOKEN);
        std::env::set_var("XAVIER_EMBEDDING_PROVIDER_MODE", "disabled");
        std::env::remove_var("XAVIER_EMBEDDING_URL");
        std::env::remove_var("XAVIER_EMBEDDER");
        std::env::remove_var("OPENAI_API_KEY");
        std::env::remove_var("XAVIER_SPACES");

        let tmp = TempDir::new().expect("tempdir");
        let code_db = Arc::new(code_graph::db::CodeGraphDB::in_memory().expect("code_graph db"));
        let code_indexer = Arc::new(code_graph::indexer::Indexer::new(Arc::clone(&code_db)));
        let code_query = Arc::new(code_graph::query::QueryEngine::new(Arc::clone(&code_db)));

        let workspace_registry = Arc::new(WorkspaceRegistry::new());
        let workspace_state = WorkspaceState::new(
            WorkspaceConfig {
                id: format!("parity-ws-{}", ulid::Ulid::new()),
                token: PARITY_TOKEN.to_string(),
                plan: PlanTier::Personal,
                memory_backend: MemoryBackend::Memory,
                storage_limit_bytes: None,
                request_limit: None,
                request_unit_limit: None,
                embedding_provider_mode: EmbeddingProviderMode::BringYourOwn,
                managed_google_embeddings: false,
                sync_policy: SyncPolicy::LocalOnly,
                dedup: DedupSettings::default(),
                protocol: Default::default(),
            },
            RuntimeConfig::default(),
            tmp.path().join("workspace-data"),
        )
        .await
        .expect("workspace state");

        workspace_registry
            .insert(workspace_state)
            .await
            .expect("insert workspace");
        let workspace = workspace_registry
            .authenticate(PARITY_TOKEN)
            .await
            .expect("authenticate workspace");

        let app_state = AppState {
            workspace_registry,
            indexer: FileIndexer::new(FileIndexerConfig::default(), Some(code_indexer.clone())),
            agent_indexer: AgentIndexer::new(FileIndexer::new(
                FileIndexerConfig::default(),
                Some(code_indexer.clone()),
            )),
            code_indexer: code_indexer.clone(),
            code_query: code_query.clone(),
            code_db: code_db.clone(),
            security_service: Arc::new(xavier::app::security_service::SecurityService::new()),
            code_graph_dump_path: None,
            telecom: None,
        };

        // Share the exact same QmdMemory backing store with CliState so /memory/search
        // queries the identical corpus as /v1/memories/search, /headless/memory/search,
        // and MCP mem_search.
        let qmd_memory = Arc::clone(&workspace.workspace.memory);
        let memory_port = Arc::new(QmdMemoryAdapter::new(Arc::clone(&qmd_memory)));
        let store = Arc::new(
            VecSqliteMemoryStore::new(VecSqliteStoreConfig {
                path: tmp.path().join("parity_store.db"),
                embedding_dimensions: 1536,
            })
            .await
            .expect("vec sqlite store"),
        );
        let cg_state = Arc::new(tokio::sync::RwLock::new(CodeGraphState {
            db: code_db,
            indexer: code_indexer,
            query: code_query,
        }));

        let cli_state = CliState {
            xavier_token: xavier_auth_guard::CachedXavierToken::from_startup_value(Some(
                PARITY_TOKEN.to_string(),
            )),
            memory: memory_port,
            qmd_memory,
            store,
            workspace_id: workspace.workspace_id.clone(),
            workspace_dir: tmp.path().to_path_buf(),
            state_dir: tmp.path().to_path_buf(),
            auth_db: None,
            code_graph: cg_state,
            security: Arc::new(xavier::app::security_service::SecurityService::new()),
            security_scan: Arc::new(xavier::app::security_service::SecurityService::new()),
            _time_store: None,
            agent_registry: SimpleAgentRegistry::new(None) as Arc<dyn AgentLifecyclePort>,
            panel_store: Arc::new(
                ConversationsDb::open_in_memory("parity-project")
                    .await
                    .expect("conversations db"),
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
            openclaw_indexer: Arc::new(
                xavier::memory::openclaw_indexer::OpenClawAgentIndexer::new(Arc::new(NoopEmbedder)),
            ),
            multi_db: xavier::storage::multi_db::MultiDbManager::new(),
            system_scan_cache: Arc::new(tokio::sync::RwLock::new(None)),
            maloca: xavier::maloca::MalocaStore::open(&tmp.path().join("xavier-maloca")),
        };

        Self {
            _tmp: tmp,
            app_state,
            workspace,
            cli_state,
        }
    }

    fn memory(&self) -> &QmdMemory {
        self.workspace.workspace.memory.as_ref()
    }

    async fn call_http_memory_search(
        &self,
        body: Value,
        clearance: ClearanceLevel,
    ) -> (StatusCode, Value) {
        let app = xavier::cli::server::memory_routes()
            .layer(Extension(self.workspace.clone()))
            .layer(Extension(clearance))
            .with_state(self.cli_state.clone());
        send_json_post(app, "/memory/search", body).await
    }

    async fn call_v1_memories_search(
        &self,
        body: Value,
        clearance: ClearanceLevel,
    ) -> (StatusCode, Value) {
        let app = Router::new()
            .route("/v1/memories/search", post(v1_memories_search))
            .layer(Extension(self.workspace.clone()))
            .layer(Extension(clearance));
        send_json_post(app, "/v1/memories/search", body).await
    }

    async fn call_headless_memory_search(
        &self,
        body: Value,
        clearance: ClearanceLevel,
    ) -> (StatusCode, Value) {
        let req: SearchRequest = serde_json::from_value(body).expect("valid SearchRequest");
        let resp = memory_search_coordinated(
            self.memory(),
            Some(self.workspace.workspace.memory_manager.as_ref()),
            req,
            clearance,
            None,
        )
        .await;
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn call_mcp_mem_search(
        &self,
        arguments: Value,
        clearance: ClearanceLevel,
    ) -> anyhow::Result<Value> {
        let caller = McpCaller {
            space: None,
            clearance,
        };
        let raw = with_mcp_caller(
            caller,
            handle_memory_search(&self.app_state, &self.workspace, "mem_search", &arguments),
        )
        .await?;
        Ok(raw.get("structuredContent").cloned().unwrap_or(raw))
    }
}

async fn send_json_post(app: Router, uri: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("build request");
    let resp = app.oneshot(req).await.expect("execute request");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn result_items(payload: &Value) -> &[Value] {
    payload
        .get("results")
        .or_else(|| payload.get("candidates"))
        .and_then(|v| v.as_array())
        .expect("results or candidates array")
        .as_slice()
}

fn extract_ids(payload: &Value) -> Vec<String> {
    result_items(payload)
        .iter()
        .map(|item| item["id"].as_str().expect("result.id").to_string())
        .collect()
}

fn assert_normalized_fields(surface: &str, payload: &Value) {
    assert!(
        payload["search_mode"].as_str().is_some(),
        "{surface}: missing top-level search_mode: {payload}"
    );
    assert!(
        payload["degraded"].as_bool().is_some(),
        "{surface}: missing top-level degraded: {payload}"
    );
    for item in result_items(payload) {
        assert!(
            item["id"].as_str().is_some_and(|s| !s.is_empty()),
            "{surface}: result missing id: {item}"
        );
        assert!(
            item["path"].as_str().is_some_and(|s| !s.is_empty()),
            "{surface}: result missing path: {item}"
        );
        assert!(
            item["score"].as_f64().is_some(),
            "{surface}: result missing score: {item}"
        );
        assert!(
            item["kind"].as_str().is_some_and(|s| !s.is_empty()),
            "{surface}: result missing kind: {item}"
        );
    }
}

struct SeededIds {
    primary_alpha_decision: String,
    primary_alpha_global: String,
    derived_chunk: String,
    activity_trace: String,
    secret_decision: String,
    other_project: String,
}

async fn seed_parity_corpus(memory: &QmdMemory) -> SeededIds {
    let primary_alpha_decision = memory
        .add_document(
            "decisions/alpha/unified-pipeline".to_string(),
            "aurora beacon unified pipeline primary decision for alpha project".to_string(),
            json!({
                "kind": "decision",
                "zone": "atomic",
                "clearance": "internal",
                "namespace": {
                    "project": "alpha",
                    "agent_id": "agent-1",
                    "scope": "project"
                }
            }),
        )
        .await
        .expect("seed primary_alpha_decision");

    let primary_alpha_global = memory
        .add_document(
            "patterns/alpha/global-strategy".to_string(),
            "aurora beacon global architecture strategy for alpha project".to_string(),
            json!({
                "kind": "pattern",
                "zone": "global",
                "clearance": "internal",
                "namespace": {
                    "project": "alpha",
                    "agent_id": "agent-2",
                    "scope": "global"
                }
            }),
        )
        .await
        .expect("seed primary_alpha_global");

    let derived_chunk = memory
        .add_document(
            "decisions/alpha/derived-chunk".to_string(),
            "aurora beacon derived chunk copied from spec for alpha project".to_string(),
            json!({
                "kind": "decision",
                "zone": "atomic",
                "clearance": "internal",
                "source_path": "docs/spec.md",
                "namespace": {
                    "project": "alpha",
                    "agent_id": "agent-1",
                    "scope": "project"
                }
            }),
        )
        .await
        .expect("seed derived_chunk");

    let activity_trace = memory
        .add_document(
            "activity/alpha/trace-01".to_string(),
            "aurora beacon telemetry activity trace for alpha project".to_string(),
            json!({
                "kind": "activity",
                "zone": "atomic",
                "clearance": "internal",
                "namespace": {
                    "project": "alpha",
                    "agent_id": "agent-1",
                    "scope": "project"
                }
            }),
        )
        .await
        .expect("seed activity_trace");

    let secret_decision = memory
        .add_document(
            "decisions/alpha/secret-key".to_string(),
            "aurora beacon classified secret decision for alpha project".to_string(),
            json!({
                "kind": "decision",
                "zone": "atomic",
                "clearance": "secret",
                "namespace": {
                    "project": "alpha",
                    "agent_id": "agent-1",
                    "scope": "project"
                }
            }),
        )
        .await
        .expect("seed secret_decision");

    let other_project = memory
        .add_document(
            "decisions/beta/unrelated".to_string(),
            "aurora beacon beta project decision".to_string(),
            json!({
                "kind": "decision",
                "zone": "atomic",
                "clearance": "internal",
                "namespace": {
                    "project": "beta",
                    "agent_id": "agent-9",
                    "scope": "project"
                }
            }),
        )
        .await
        .expect("seed other_project");

    SeededIds {
        primary_alpha_decision,
        primary_alpha_global,
        derived_chunk,
        activity_trace,
        secret_decision,
        other_project,
    }
}

#[tokio::test]
async fn cross_surface_parity_ranked_ids_filters_zones_modes_and_clearance() {
    let fx = ParityFixture::new().await;
    let ids = seed_parity_corpus(fx.memory()).await;

    // 1. Default query (primary_only=true, include_activity=false, infer_zones=true, clearance=Internal)
    //    Query "aurora beacon" infers default zones [Atomic, Cluster], so it matches
    //    primary_alpha_decision and other_project, while excluding derived_chunk,
    //    activity_trace, secret_decision, and primary_alpha_global (Global zone).
    let coord = MemorySearchCoordinator::search(
        fx.memory(),
        Some(fx.workspace.workspace.memory_manager.as_ref()),
        CoordinatedSearchRequest {
            query: "aurora beacon".to_string(),
            requester_clearance: ClearanceLevel::Internal,
            ..Default::default()
        },
    )
    .await
    .expect("coordinator default search");
    let expected_default_ids: Vec<String> = coord
        .docs
        .iter()
        .map(|d| d.id.clone().expect("doc.id"))
        .collect();
    assert_eq!(coord.effective_limit, 10);
    const { assert!(DEFAULT_PRIMARY_ONLY) };
    const { assert!(DEFAULT_INFER_ZONES) };
    assert!(expected_default_ids.contains(&ids.primary_alpha_decision));
    assert!(expected_default_ids.contains(&ids.other_project));
    assert!(!expected_default_ids.contains(&ids.derived_chunk));
    assert!(!expected_default_ids.contains(&ids.activity_trace));
    assert!(!expected_default_ids.contains(&ids.secret_decision));
    assert!(!expected_default_ids.contains(&ids.primary_alpha_global));

    let (st_http, body_http) = fx
        .call_http_memory_search(
            json!({ "query": "aurora beacon" }),
            ClearanceLevel::Internal,
        )
        .await;
    assert_eq!(st_http, StatusCode::OK, "{body_http}");
    assert_normalized_fields("/memory/search", &body_http);
    assert_eq!(extract_ids(&body_http), expected_default_ids);

    let (st_v1, body_v1) = fx
        .call_v1_memories_search(
            json!({ "query": "aurora beacon" }),
            ClearanceLevel::Internal,
        )
        .await;
    assert_eq!(st_v1, StatusCode::OK, "{body_v1}");
    assert_normalized_fields("/v1/memories/search", &body_v1);
    assert_eq!(extract_ids(&body_v1), expected_default_ids);

    let (st_hl, body_hl) = fx
        .call_headless_memory_search(json!({ "text": "aurora beacon" }), ClearanceLevel::Internal)
        .await;
    assert_eq!(st_hl, StatusCode::OK, "{body_hl}");
    assert_normalized_fields("/headless/memory/search", &body_hl);
    assert_eq!(extract_ids(&body_hl), expected_default_ids);

    let body_mcp = fx
        .call_mcp_mem_search(
            json!({ "query": "aurora beacon" }),
            ClearanceLevel::Internal,
        )
        .await
        .expect("mcp default search");
    assert_normalized_fields("mcp:mem_search", &body_mcp);
    assert_eq!(extract_ids(&body_mcp), expected_default_ids);

    // 2. primary_only = false includes derived_chunk consistently across all surfaces.
    let (_, http_po) = fx
        .call_http_memory_search(
            json!({ "query": "aurora beacon", "primary_only": false }),
            ClearanceLevel::Internal,
        )
        .await;
    let (_, v1_po) = fx
        .call_v1_memories_search(
            json!({ "query": "aurora beacon", "primary_only": false }),
            ClearanceLevel::Internal,
        )
        .await;
    let (_, hl_po) = fx
        .call_headless_memory_search(
            json!({ "text": "aurora beacon", "primary_only": false }),
            ClearanceLevel::Internal,
        )
        .await;
    let mcp_po = fx
        .call_mcp_mem_search(
            json!({ "query": "aurora beacon", "primary_only": false }),
            ClearanceLevel::Internal,
        )
        .await
        .expect("mcp primary_only=false");

    let po_ids = extract_ids(&http_po);
    assert!(
        po_ids.contains(&ids.derived_chunk),
        "primary_only=false must include derived_chunk: {po_ids:?}"
    );
    assert_eq!(extract_ids(&v1_po), po_ids);
    assert_eq!(extract_ids(&hl_po), po_ids);
    assert_eq!(extract_ids(&mcp_po), po_ids);

    // 3. include_activity = true includes activity_trace consistently across all surfaces.
    let (_, http_act) = fx
        .call_http_memory_search(
            json!({ "query": "aurora beacon", "include_activity": true }),
            ClearanceLevel::Internal,
        )
        .await;
    let (_, v1_act) = fx
        .call_v1_memories_search(
            json!({ "query": "aurora beacon", "include_activity": true }),
            ClearanceLevel::Internal,
        )
        .await;
    let (_, hl_act) = fx
        .call_headless_memory_search(
            json!({ "text": "aurora beacon", "include_activity": true }),
            ClearanceLevel::Internal,
        )
        .await;
    let mcp_act = fx
        .call_mcp_mem_search(
            json!({ "query": "aurora beacon", "include_activity": true }),
            ClearanceLevel::Internal,
        )
        .await
        .expect("mcp include_activity=true");

    let act_ids = extract_ids(&http_act);
    assert!(
        act_ids.contains(&ids.activity_trace),
        "include_activity=true must include activity_trace: {act_ids:?}"
    );
    assert_eq!(extract_ids(&v1_act), act_ids);
    assert_eq!(extract_ids(&hl_act), act_ids);
    assert_eq!(extract_ids(&mcp_act), act_ids);

    // 4. Zone inference & explicit disable:
    //    Prompt containing "global" infers [ContextZone::Global] -> returns primary_alpha_global only.
    let (_, http_gz) = fx
        .call_http_memory_search(
            json!({ "query": "aurora beacon global" }),
            ClearanceLevel::Internal,
        )
        .await;
    let (_, v1_gz) = fx
        .call_v1_memories_search(
            json!({ "query": "aurora beacon global" }),
            ClearanceLevel::Internal,
        )
        .await;
    let (_, hl_gz) = fx
        .call_headless_memory_search(
            json!({ "text": "aurora beacon global" }),
            ClearanceLevel::Internal,
        )
        .await;
    let mcp_gz = fx
        .call_mcp_mem_search(
            json!({ "query": "aurora beacon global" }),
            ClearanceLevel::Internal,
        )
        .await
        .expect("mcp global zone inference");

    assert_eq!(
        extract_ids(&http_gz),
        vec![ids.primary_alpha_global.clone()]
    );
    assert_eq!(extract_ids(&v1_gz), vec![ids.primary_alpha_global.clone()]);
    assert_eq!(extract_ids(&hl_gz), vec![ids.primary_alpha_global.clone()]);
    assert_eq!(extract_ids(&mcp_gz), vec![ids.primary_alpha_global.clone()]);

    //    Explicitly disabling zone inference via infer_zones: false OR active_zones: []
    //    returns both Atomic and Global docs consistently across all surfaces.
    let (_, http_noz) = fx
        .call_http_memory_search(
            json!({ "query": "aurora beacon", "infer_zones": false }),
            ClearanceLevel::Internal,
        )
        .await;
    let (_, v1_noz) = fx
        .call_v1_memories_search(
            json!({ "query": "aurora beacon", "active_zones": [] }),
            ClearanceLevel::Internal,
        )
        .await;
    let (_, hl_noz) = fx
        .call_headless_memory_search(
            json!({ "text": "aurora beacon", "infer_zones": false }),
            ClearanceLevel::Internal,
        )
        .await;
    let mcp_noz = fx
        .call_mcp_mem_search(
            json!({ "query": "aurora beacon", "active_zones": [] }),
            ClearanceLevel::Internal,
        )
        .await
        .expect("mcp active_zones=[]");

    let noz_ids = extract_ids(&http_noz);
    assert!(noz_ids.contains(&ids.primary_alpha_decision));
    assert!(noz_ids.contains(&ids.primary_alpha_global));
    assert_eq!(extract_ids(&v1_noz), noz_ids);
    assert_eq!(extract_ids(&hl_noz), noz_ids);
    assert_eq!(extract_ids(&mcp_noz), noz_ids);

    // 5. Rich filter parity via CliSearchOptions -> /memory/search, /v1/memories/search,
    //    /headless/memory/search, and MCP mem_search.
    let cli_opts = CliSearchOptions {
        project: Some("alpha".to_string()),
        agent_id: Some("agent-1".to_string()),
        scope: Some("project".to_string()),
        kinds: vec!["decision".to_string()],
        path_prefix: Some("decisions/alpha".to_string()),
        include_activity: false,
        active_zones: vec!["atomic".to_string()],
        ..Default::default()
    };
    let mut cli_body = cli_opts
        .to_http_search_body("aurora beacon", 10, true)
        .expect("build cli http search body");
    cli_body["primary_only"] = json!(true);
    cli_body["search_mode"] = json!("bm25");
    let (_, http_flt) = fx
        .call_http_memory_search(cli_body, ClearanceLevel::Internal)
        .await;
    let (filters, zones) = cli_opts
        .to_filters_and_zones()
        .expect("parse cli filters and zones");
    let (_, v1_flt) = fx
        .call_v1_memories_search(
            json!({
                "query": "aurora beacon",
                "limit": 10,
                "filters": filters,
                "active_zones": zones,
                "primary_only": true,
                "search_mode": "bm25"
            }),
            ClearanceLevel::Internal,
        )
        .await;
    let (_, hl_flt) = fx
        .call_headless_memory_search(
            json!({
                "text": "aurora beacon",
                "limit": 10,
                "filters": filters,
                "active_zones": zones,
                "primary_only": true,
                "search_mode": "bm25"
            }),
            ClearanceLevel::Internal,
        )
        .await;
    let mcp_flt = fx
        .call_mcp_mem_search(
            json!({
                "query": "aurora beacon",
                "limit": 10,
                "filters": filters,
                "active_zones": zones,
                "primary_only": true,
                "search_mode": "bm25"
            }),
            ClearanceLevel::Internal,
        )
        .await
        .expect("mcp filtered bm25");

    let expected_filtered = vec![ids.primary_alpha_decision.clone()];
    assert_eq!(extract_ids(&http_flt), expected_filtered);
    assert_eq!(extract_ids(&v1_flt), expected_filtered);
    assert_eq!(extract_ids(&hl_flt), expected_filtered);
    assert_eq!(extract_ids(&mcp_flt), expected_filtered);

    // 6. Search mode parity: bm25 -> lexical + degraded=false; semantic (no embedder) -> lexical + degraded=true.
    for (name, body) in [
        ("/memory/search", &http_flt),
        ("/v1/memories/search", &v1_flt),
        ("/headless/memory/search", &hl_flt),
        ("mcp:mem_search", &mcp_flt),
    ] {
        assert_eq!(body["search_mode"], "lexical", "{name} bm25 search_mode");
        assert_eq!(body["degraded"], false, "{name} bm25 degraded");
    }

    let (_, http_sem) = fx
        .call_http_memory_search(
            json!({ "query": "aurora beacon", "search_mode": "semantic" }),
            ClearanceLevel::Internal,
        )
        .await;
    let (_, v1_sem) = fx
        .call_v1_memories_search(
            json!({ "query": "aurora beacon", "search_mode": "semantic" }),
            ClearanceLevel::Internal,
        )
        .await;
    let (_, hl_sem) = fx
        .call_headless_memory_search(
            json!({ "text": "aurora beacon", "search_mode": "semantic" }),
            ClearanceLevel::Internal,
        )
        .await;
    let mcp_sem = fx
        .call_mcp_mem_search(
            json!({ "query": "aurora beacon", "search_mode": "semantic" }),
            ClearanceLevel::Internal,
        )
        .await
        .expect("mcp semantic degraded");

    for (name, body) in [
        ("/memory/search", &http_sem),
        ("/v1/memories/search", &v1_sem),
        ("/headless/memory/search", &hl_sem),
        ("mcp:mem_search", &mcp_sem),
    ] {
        assert_eq!(body["search_mode"], "lexical", "{name} semantic fallback");
        assert_eq!(body["degraded"], true, "{name} semantic degraded");
    }

    // Invalid search_mode returns 400 on HTTP surfaces and Err on MCP.
    let (st_bad_http, _) = fx
        .call_http_memory_search(
            json!({ "query": "aurora", "search_mode": "bogus" }),
            ClearanceLevel::Internal,
        )
        .await;
    let (st_bad_v1, _) = fx
        .call_v1_memories_search(
            json!({ "query": "aurora", "search_mode": "bogus" }),
            ClearanceLevel::Internal,
        )
        .await;
    let (st_bad_hl, _) = fx
        .call_headless_memory_search(
            json!({ "text": "aurora", "search_mode": "bogus" }),
            ClearanceLevel::Internal,
        )
        .await;
    let bad_mcp = fx
        .call_mcp_mem_search(
            json!({ "query": "aurora", "search_mode": "bogus" }),
            ClearanceLevel::Internal,
        )
        .await;
    assert_eq!(st_bad_http, StatusCode::BAD_REQUEST);
    assert_eq!(st_bad_v1, StatusCode::BAD_REQUEST);
    assert_eq!(st_bad_hl, StatusCode::BAD_REQUEST);
    assert!(bad_mcp.is_err());

    // 7. Limit clamping (1..=100, default 10): limit=0 clamps to 1 on HTTP & coordinator.
    assert_eq!(clamp_search_limit(None), 10);
    assert_eq!(clamp_search_limit(Some(0)), 1);
    assert_eq!(clamp_search_limit(Some(500)), 100);

    let (_, http_l0) = fx
        .call_http_memory_search(
            json!({ "query": "aurora beacon", "limit": 0 }),
            ClearanceLevel::Internal,
        )
        .await;
    let (_, v1_l0) = fx
        .call_v1_memories_search(
            json!({ "query": "aurora beacon", "limit": 0 }),
            ClearanceLevel::Internal,
        )
        .await;
    let (_, hl_l0) = fx
        .call_headless_memory_search(
            json!({ "text": "aurora beacon", "limit": 0 }),
            ClearanceLevel::Internal,
        )
        .await;
    assert_eq!(extract_ids(&http_l0).len(), 1);
    assert_eq!(extract_ids(&v1_l0).len(), 1);
    assert_eq!(extract_ids(&hl_l0).len(), 1);
    assert_eq!(extract_ids(&http_l0), extract_ids(&v1_l0));
    assert_eq!(extract_ids(&http_l0), extract_ids(&hl_l0));

    // 8. Clearance enforcement: Secret caller sees secret_decision on every surface.
    let (_, http_sec) = fx
        .call_http_memory_search(json!({ "query": "aurora beacon" }), ClearanceLevel::Secret)
        .await;
    let (_, v1_sec) = fx
        .call_v1_memories_search(json!({ "query": "aurora beacon" }), ClearanceLevel::Secret)
        .await;
    let (_, hl_sec) = fx
        .call_headless_memory_search(json!({ "text": "aurora beacon" }), ClearanceLevel::Secret)
        .await;
    let mcp_sec = fx
        .call_mcp_mem_search(json!({ "query": "aurora beacon" }), ClearanceLevel::Secret)
        .await
        .expect("mcp secret clearance");

    let sec_ids = extract_ids(&http_sec);
    assert!(
        sec_ids.contains(&ids.secret_decision),
        "Secret clearance must include secret_decision: {sec_ids:?}"
    );
    assert_eq!(extract_ids(&v1_sec), sec_ids);
    assert_eq!(extract_ids(&hl_sec), sec_ids);
    assert_eq!(extract_ids(&mcp_sec), sec_ids);

    // 9. v1 response_mode (snippet & ids) + configurable max_bytes guardrail.
    let (st_ids, body_ids) = fx
        .call_v1_memories_search(
            json!({ "query": "aurora beacon", "response_mode": "ids" }),
            ClearanceLevel::Internal,
        )
        .await;
    assert_eq!(st_ids, StatusCode::OK);
    assert_eq!(body_ids["search_mode"].as_str(), Some("lexical"));
    assert_eq!(extract_ids(&body_ids), expected_default_ids);

    let (st_cap, body_cap) = fx
        .call_v1_memories_search(
            json!({
                "query": "aurora beacon",
                "infer_zones": false,
                "primary_only": false,
                "max_bytes": 512
            }),
            ClearanceLevel::Internal,
        )
        .await;
    assert_eq!(st_cap, StatusCode::OK);
    assert_eq!(
        body_cap["truncated"], true,
        "expected truncation: {body_cap}"
    );
    let serialized_len = serde_json::to_vec(&body_cap).unwrap().len();
    assert!(
        serialized_len <= 512,
        "v1 max_bytes guardrail exceeded: {serialized_len} > 512"
    );

    // Verify coordinator explicit filter & mode path directly as well.
    let direct = MemorySearchCoordinator::search(
        fx.memory(),
        None,
        CoordinatedSearchRequest {
            query: "aurora beacon".to_string(),
            limit: Some(500),
            filters: Some(MemoryQueryFilters {
                project: Some("alpha".to_string()),
                ..Default::default()
            }),
            active_zones: Some(vec![]),
            infer_zones: true,
            primary_only: Some(true),
            include_activity: Some(false),
            search_mode: RequestedSearchMode::Bm25,
            requester_clearance: ClearanceLevel::Internal,
            ..Default::default()
        },
    )
    .await
    .expect("direct coordinator search");
    assert_eq!(direct.effective_limit, 100);
    assert!(!direct.degraded);
    assert!(direct
        .docs
        .iter()
        .any(|d| d.id.as_deref() == Some(ids.primary_alpha_decision.as_str())));
    assert!(direct
        .docs
        .iter()
        .any(|d| d.id.as_deref() == Some(ids.primary_alpha_global.as_str())));
}

struct ChildGuard {
    child: Child,
    _temp_dir: TempDir,
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_headless_and_memory_search_endpoints_return_matching_results() {
    let port = TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral port")
        .local_addr()
        .expect("local addr")
        .port();

    let base_url = format!("http://127.0.0.1:{port}");
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let home_dir = temp_dir.path().join("home");
    let config_dir = temp_dir.path().join("config");
    let data_dir = temp_dir.path().join("data");
    std::fs::create_dir_all(&home_dir).unwrap();
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&data_dir).unwrap();

    let code_db = data_dir
        .join(format!("parity-code-{port}.db"))
        .to_string_lossy()
        .into_owned();
    let mem_db = data_dir
        .join(format!("parity-mem-{port}.db"))
        .to_string_lossy()
        .into_owned();

    let _child = ChildGuard {
        child: std::process::Command::new(env!("CARGO_BIN_EXE_xavier"))
            .env("HOME", &home_dir)
            .env("XAVIER_CONFIG_PATH", config_dir.join("config.json"))
            .env("XAVIER_RUNTIME_STATE_PATH", config_dir.join("state.json"))
            .env("XAVIER_DATA_DIR", &data_dir)
            .current_dir(temp_dir.path())
            .env("XAVIER_HOST", "127.0.0.1")
            .env("XAVIER_PORT", port.to_string())
            .env("XAVIER_TOKEN", "live-parity-token")
            .env("XAVIER_HEADLESS", "true")
            .env("XAVIER_EMBEDDING_PROVIDER_MODE", "disabled")
            .env("XAVIER_CODE_GRAPH_DB_PATH", &code_db)
            .env("XAVIER_MEMORY_VEC_PATH", &mem_db)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn xavier binary"),
        _temp_dir: temp_dir,
    };

    let client = reqwest::Client::new();
    let mut started = false;
    for _ in 0..40 {
        if let Ok(resp) = client
            .get(format!("{base_url}/headless/health"))
            .send()
            .await
        {
            if resp.status().is_success() {
                started = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(started, "headless xavier server failed to start");

    // Seed a primary memory via POST /v1/memories
    let add_resp = client
        .post(format!("{base_url}/v1/memories"))
        .header("X-Xavier-Token", "live-parity-token")
        .json(&json!({
            "path": "notes/live-parity",
            "content": "cobalt compass live parity architecture decision",
            "metadata": { "kind": "decision", "namespace": { "project": "live-parity" } }
        }))
        .send()
        .await
        .expect("POST /v1/memories");
    assert_eq!(add_resp.status(), StatusCode::OK);

    // Query POST /memory/search
    let mem_resp = client
        .post(format!("{base_url}/memory/search"))
        .header("X-Xavier-Token", "live-parity-token")
        .json(&json!({
            "query": "cobalt compass",
            "search_mode": "bm25",
            "filters": { "project": "live-parity" }
        }))
        .send()
        .await
        .expect("POST /memory/search");
    assert_eq!(mem_resp.status(), StatusCode::OK);
    let mem_body: Value = mem_resp.json().await.expect("parse /memory/search");

    // Query POST /headless/memory/search (must return 200 OK, not 501, and match /memory/search)
    let hl_resp = client
        .post(format!("{base_url}/headless/memory/search"))
        .header("Authorization", "Bearer live-parity-token")
        .json(&json!({
            "text": "cobalt compass",
            "search_mode": "bm25",
            "filters": { "project": "live-parity" }
        }))
        .send()
        .await
        .expect("POST /headless/memory/search");
    assert_eq!(
        hl_resp.status(),
        StatusCode::OK,
        "/headless/memory/search must return 200 OK"
    );
    let hl_body: Value = hl_resp.json().await.expect("parse /headless/memory/search");

    assert_normalized_fields("live:/memory/search", &mem_body);
    assert_normalized_fields("live:/headless/memory/search", &hl_body);
    assert_eq!(mem_body["search_mode"], "lexical");
    assert_eq!(hl_body["search_mode"], "lexical");
    assert_eq!(mem_body["degraded"], false);
    assert_eq!(hl_body["degraded"], false);
    assert!(!extract_ids(&mem_body).is_empty());
    assert_eq!(extract_ids(&mem_body), extract_ids(&hl_body));
}
