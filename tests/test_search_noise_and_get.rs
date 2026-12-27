//! Regression tests for two production issues found in the F0 context-quality
//! audit (2026-09-24):
//!
//! 1. General search was dominated by auto-generated telemetry/noise records
//!    (`activity/*`, `gestalt/thinking/*`, `[activity] ...` event-bus lines)
//!    for almost any query, drowning out actually relevant decisions/plans.
//! 2. `GET /memory/get?path=...` 404'd for every path, including paths that
//!    `POST /memory/add` had just confirmed with `status: "ok"` — the route
//!    was never registered.
//!
//! These tests build a small in-process dataset (noise + relevant docs) and
//! drive the real HTTP handlers end to end, the same way the fixes were
//! verified against production.

use axum::{body::Body, http::Request, routing::get, routing::post, Router};
use std::collections::HashMap;
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;

use xavier::agents::provider::router::{ProviderKind, ProviderRouter};
use xavier::agents::rate_limit::RateLimitManager;
use xavier::app::proxy_use_case::ProxyUseCase;
use xavier::app::qmd_memory_adapter::QmdMemoryAdapter;
use xavier::cli::handlers::memory::{add_handler, get_handler, search_handler};
use xavier::cli::state::{CliState, CodeGraphState};
use xavier::codebase::conversations_db::ConversationsDb;
use xavier::coordination::KeyLendingEngine;
use xavier::coordination::SimpleAgentRegistry;
use xavier::embedding::NoopEmbedder;
use xavier::memory::agent_indexer::AgentIndexer;
use xavier::memory::file_indexer::{FileIndexer, FileIndexerConfig};
use xavier::memory::qmd_memory::QmdMemory;
use xavier::memory::sqlite_vec_store::{VecSqliteMemoryStore, VecSqliteStoreConfig};
use xavier::ports::inbound::AgentLifecyclePort;
use xavier::secrets::audit::QmdAuditLogger;
use xavier::tasks::store::{InMemoryTaskStore, TaskService};

/// Builds a standalone `CliState` (same shape as `test_store_path_hierarchy.rs`)
/// backed by a temp dir + in-memory sqlite-vec store, no embedder configured
/// (so search exercises the deterministic lexical/BM25 path).
async fn create_test_cli_state(temp_dir: &TempDir) -> CliState {
    let docs = Arc::new(tokio::sync::RwLock::new(Vec::new()));
    let qmd_memory = Arc::new(QmdMemory::new_with_workspace(docs, "test-ws"));
    let memory_port = Arc::new(QmdMemoryAdapter::new(Arc::clone(&qmd_memory)));

    let db_path = temp_dir.path().join("test_store.db");
    let store_config = VecSqliteStoreConfig {
        path: db_path,
        embedding_dimensions: 1536,
    };
    let store = Arc::new(VecSqliteMemoryStore::new(store_config).await.unwrap());

    let cg_db = Arc::new(code_graph::db::CodeGraphDB::in_memory().unwrap());
    let cg_state = Arc::new(tokio::sync::RwLock::new(CodeGraphState {
        db: cg_db.clone(),
        indexer: Arc::new(code_graph::indexer::Indexer::new(cg_db.clone())),
        query: Arc::new(code_graph::query::QueryEngine::new(cg_db)),
    }));

    CliState {
        xavier_token: xavier_auth_guard::CachedXavierToken::from_startup_value(Some(
            xavier::security::auth::resolve_xavier_token(),
        )),
        memory: memory_port,
        qmd_memory,
        store,
        workspace_id: "test-ws".to_string(),
        workspace_dir: temp_dir.path().to_path_buf(),
        state_dir: temp_dir.path().to_path_buf(),
        auth_db: None,
        code_graph: cg_state,
        security: Arc::new(xavier::app::security_service::SecurityService::new()),
        security_scan: Arc::new(xavier::app::security_service::SecurityService::new()),
        _time_store: None,
        agent_registry: SimpleAgentRegistry::new(None) as Arc<dyn AgentLifecyclePort>,
        panel_store: Arc::new(
            ConversationsDb::open_in_memory("test-project")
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

async fn add_memory(
    app: &Router,
    path: &str,
    content: &str,
    metadata: serde_json::Value,
) -> serde_json::Value {
    let payload = serde_json::json!({
        "content": content,
        "path": path,
        "metadata": metadata,
    });
    let req = Request::builder()
        .method("POST")
        .uri("/memory/add")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_string(&payload).unwrap()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::OK);
    let body_bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(json["status"], "ok", "add failed: {json}");
    json
}

async fn search(app: &Router, body: serde_json::Value) -> serde_json::Value {
    let req = Request::builder()
        .method("POST")
        .uri("/memory/search")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_string(&body).unwrap()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::OK);
    let body_bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&body_bytes).unwrap()
}

struct FailingStore;

#[async_trait::async_trait]
impl xavier::memory::store::MemoryStore for FailingStore {
    fn backend(&self) -> xavier::memory::store::MemoryBackend {
        xavier::memory::store::MemoryBackend::Memory
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    async fn health(&self) -> anyhow::Result<String> {
        anyhow::bail!("store unavailable")
    }
    async fn put(&self, _record: xavier::memory::store::MemoryRecord) -> anyhow::Result<()> {
        anyhow::bail!("store unavailable")
    }
    async fn get(
        &self,
        _workspace_id: &str,
        _id_or_path: &str,
    ) -> anyhow::Result<Option<xavier::memory::store::MemoryRecord>> {
        anyhow::bail!("store unavailable")
    }
    async fn update(&self, _record: xavier::memory::store::MemoryRecord) -> anyhow::Result<()> {
        anyhow::bail!("store unavailable")
    }
    async fn delete(
        &self,
        _workspace_id: &str,
        _id_or_path: &str,
    ) -> anyhow::Result<Option<xavier::memory::store::MemoryRecord>> {
        anyhow::bail!("store unavailable")
    }
    async fn list(
        &self,
        _workspace_id: &str,
    ) -> anyhow::Result<Vec<xavier::memory::store::MemoryRecord>> {
        anyhow::bail!("store unavailable")
    }
    async fn search(
        &self,
        _workspace_id: &str,
        _query: &str,
        _filters: Option<&xavier::memory::schema::MemoryQueryFilters>,
    ) -> anyhow::Result<Vec<xavier::memory::store::MemoryRecord>> {
        anyhow::bail!("store unavailable")
    }
    async fn load_workspace_state(
        &self,
        _workspace_id: &str,
    ) -> anyhow::Result<xavier::memory::store::DurableWorkspaceState> {
        anyhow::bail!("store unavailable")
    }
    async fn save_beliefs(
        &self,
        _workspace_id: &str,
        _beliefs: Vec<xavier::domain::memory::belief::BeliefEdge>,
    ) -> anyhow::Result<()> {
        anyhow::bail!("store unavailable")
    }
    async fn save_session_token(
        &self,
        _workspace_id: &str,
        _token: xavier::memory::store::SessionTokenRecord,
    ) -> anyhow::Result<()> {
        anyhow::bail!("store unavailable")
    }
    async fn is_session_token_valid(
        &self,
        _workspace_id: &str,
        _token: &str,
    ) -> anyhow::Result<bool> {
        anyhow::bail!("store unavailable")
    }
    async fn save_checkpoint(
        &self,
        _workspace_id: &str,
        _checkpoint: xavier::checkpoint::Checkpoint,
    ) -> anyhow::Result<()> {
        anyhow::bail!("store unavailable")
    }
    async fn load_checkpoint(
        &self,
        _workspace_id: &str,
        _task_id: &str,
        _name: &str,
    ) -> anyhow::Result<Option<xavier::checkpoint::Checkpoint>> {
        anyhow::bail!("store unavailable")
    }
    async fn list_checkpoints(
        &self,
        _workspace_id: &str,
        _task_id: &str,
    ) -> anyhow::Result<Vec<xavier::checkpoint::Checkpoint>> {
        anyhow::bail!("store unavailable")
    }
    async fn delete_checkpoint(
        &self,
        _workspace_id: &str,
        _task_id: &str,
        _name: &str,
    ) -> anyhow::Result<()> {
        anyhow::bail!("store unavailable")
    }
}

#[tokio::test]
async fn fasec_http_search_reports_pipeline_reranker_and_degradation() {
    let previous_embedder = std::env::var_os("XAVIER_EMBEDDER");
    std::env::set_var("XAVIER_EMBEDDER", "disabled");
    let temp = tempfile::tempdir().unwrap();
    let state = create_test_cli_state(&temp).await;
    let app = Router::new()
        .route("/memory/add", post(add_handler))
        .route("/memory/search", post(search_handler))
        .layer(axum::Extension(
            xavier::security::clearance::ClearanceLevel::TopSecret,
        ))
        .with_state(state);

    add_memory(
        &app,
        "decisions/fasec-probe",
        "Fase C capability wiring probe: hybrid retrieval pipeline reranker active",
        serde_json::json!({"type": "decision"}),
    )
    .await;

    let res = search(
        &app,
        serde_json::json!({"query": "capability wiring retrieval pipeline reranker", "limit": 5}),
    )
    .await;
    assert_eq!(
        res["reranker_adapter"], "lexical-window-deterministic",
        "LexicalWindowReranker must be always active in the HTTP search path: {res}"
    );
    assert_eq!(res["search_mode"], "lexical", "{res}");
    assert_eq!(
        res["degraded"], false,
        "no embedder configured is not degraded: {res}"
    );
    let results = res["results"].as_array().expect("results array");
    assert!(!results.is_empty(), "search returned no results: {res}");
    assert_eq!(results[0]["path"], "decisions/fasec-probe");
    // Existing response keys stay available (backward compatible shape).
    for key in [
        "results",
        "query",
        "count",
        "hidden_by_clearance",
        "workspace_id",
        "linked_skipped",
    ] {
        assert!(
            res.get(key).is_some(),
            "missing backward-compatible key {key}: {res}"
        );
    }
    match previous_embedder {
        Some(value) => std::env::set_var("XAVIER_EMBEDDER", value),
        None => std::env::remove_var("XAVIER_EMBEDDER"),
    }
}

#[tokio::test]
async fn fasec_http_search_backend_error_never_returns_200_empty() {
    let temp = tempfile::tempdir().unwrap();
    let mut state = create_test_cli_state(&temp).await;
    let failing = Arc::new(QmdMemory::new_lazy("test-ws"));
    failing.set_store(Arc::new(FailingStore)).await;
    state.qmd_memory = failing;
    let app = Router::new()
        .route("/memory/search", post(search_handler))
        .layer(axum::Extension(
            xavier::security::clearance::ClearanceLevel::TopSecret,
        ))
        .with_state(state);

    let req = Request::builder()
        .method("POST")
        .uri("/memory/search")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"query":"anything"}"#))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_ne!(
        resp.status(),
        axum::http::StatusCode::OK,
        "a backend error must never be answered as 200 with empty results"
    );
    assert_eq!(resp.status(), axum::http::StatusCode::SERVICE_UNAVAILABLE);
    let body_bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(body["results"], serde_json::json!([]));
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|e| e.contains("store unavailable")),
        "body: {body}"
    );
}

/// Seeds a small dataset that mirrors the production shape reported in the
/// audit: a handful of "noisy" auto-generated telemetry records that mention
/// the exact same domain vocabulary as the one genuinely relevant document,
/// so a naive search has every incentive to surface the noise instead.
async fn seed_noise_and_relevant_docs(app: &Router) {
    // The one relevant, hand-authored decision a real query should surface.
    add_memory(
        app,
        "decisions/swal-network/2026-09-24-auditoria-gaps",
        "Auditoria SWAL.network 2026-09-24: Maloca y Atlas necesitan tareas \
         de mesh pendientes antes del despliegue de nodos.",
        serde_json::json!({"type": "decision"}),
    )
    .await;

    // Noise 1: path-based exclusion (`gestalt/thinking/*`), long and
    // repeats the query vocabulary many times so raw term-frequency scoring
    // would otherwise rank it above the short relevant doc.
    let verbose_thinking_loop = "Maloca Atlas mesh tareas ".repeat(80);
    add_memory(
        app,
        "gestalt/thinking/2026-09-24_120000",
        &format!("# Xavier Thinking Loop Insight — 2026-09-24\n{verbose_thinking_loop}"),
        serde_json::json!({"kind": "document"}),
    )
    .await;

    // Noise 2: path-based exclusion (`activity/*`).
    add_memory(
        app,
        "activity/2026-09-24/some-event",
        "Maloca Atlas mesh tareas activity event log entry",
        serde_json::json!({}),
    )
    .await;

    // Noise 3: metadata-based exclusion (`event_type: "activity"`), path
    // does not match either noise prefix.
    add_memory(
        app,
        "gestalt/bus/executions/2026-09-24T00-00-00Z-ses_test",
        "[activity] opencode ses_test — opencode session.updated: Maloca Atlas mesh tareas",
        serde_json::json!({"event_type": "activity"}),
    )
    .await;

    // Noise 4: content-prefix-based exclusion (`[activity]`), no matching
    // path prefix and no `event_type`/`type` metadata tag either — this is
    // the defense-in-depth case for producers that didn't tag their record.
    add_memory(
        app,
        "misc/untagged-activity-line",
        "[activity] some producer forgot to set event_type: Maloca Atlas mesh tareas",
        serde_json::json!({}),
    )
    .await;
}

/// Requirement F0.1: a query for real ecosystem content returns the relevant
/// document, not the telemetry/noise namespaces, by default.
#[tokio::test]
async fn search_excludes_noise_namespaces_by_default() {
    let temp = tempfile::tempdir().unwrap();
    let state = create_test_cli_state(&temp).await;
    let app = Router::new()
        .route("/memory/add", post(add_handler))
        .route("/memory/search", post(search_handler))
        // Writes require the caller clearance that production derives from the authenticated session.
        .layer(axum::Extension(
            xavier::security::clearance::ClearanceLevel::TopSecret,
        ))
        .with_state(state.clone());

    seed_noise_and_relevant_docs(&app).await;

    let res = search(
        &app,
        serde_json::json!({"query": "maloca atlas mesh tareas", "limit": 5}),
    )
    .await;

    let results = res["results"].as_array().expect("results array");
    assert!(
        !results.is_empty(),
        "expected at least the relevant decision doc, got none: {res}"
    );

    let paths: Vec<&str> = results
        .iter()
        .map(|r| r["path"].as_str().unwrap_or_default())
        .collect();

    assert_eq!(
        paths[0], "decisions/swal-network/2026-09-24-auditoria-gaps",
        "relevant decision doc should rank first; got order: {paths:?}"
    );

    for path in &paths {
        assert!(
            !path.starts_with("activity/") && !path.starts_with("gestalt/thinking/"),
            "noise namespace leaked into default search results: {path}"
        );
    }
    assert!(
        !paths.contains(&"gestalt/bus/executions/2026-09-24T00-00-00Z-ses_test"),
        "event_type=activity record should be excluded by default: {paths:?}"
    );
    assert!(
        !paths.contains(&"misc/untagged-activity-line"),
        "[activity]-prefixed content should be excluded by default: {paths:?}"
    );
}

/// The `include_activity` opt-in must bring the noise back when explicitly
/// requested (e.g. an activity dashboard), proving this is a filter, not a
/// silent data loss.
#[tokio::test]
async fn search_include_activity_opts_back_in() {
    let temp = tempfile::tempdir().unwrap();
    let state = create_test_cli_state(&temp).await;
    let app = Router::new()
        .route("/memory/add", post(add_handler))
        .route("/memory/search", post(search_handler))
        .layer(axum::Extension(
            xavier::security::clearance::ClearanceLevel::TopSecret,
        ))
        .with_state(state.clone());

    seed_noise_and_relevant_docs(&app).await;

    let res = search(
        &app,
        serde_json::json!({
            "query": "maloca atlas mesh tareas",
            "limit": 10,
            "include_activity": true,
        }),
    )
    .await;

    let results = res["results"].as_array().expect("results array");
    let paths: Vec<&str> = results
        .iter()
        .map(|r| r["path"].as_str().unwrap_or_default())
        .collect();

    assert!(
        paths.iter().any(|p| p.starts_with("gestalt/thinking/")),
        "include_activity=true should surface gestalt/thinking/* again: {paths:?}"
    );
    assert!(
        paths.iter().any(|p| p.starts_with("activity/")),
        "include_activity=true should surface activity/* again: {paths:?}"
    );
}

/// Requirement F0.2: `POST /memory/add` followed by `GET /memory/get?path=`
/// returns 200 with the same content that was just saved (previously 404'd
/// unconditionally — the route was never registered).
#[tokio::test]
async fn add_then_get_by_path_round_trips() {
    let temp = tempfile::tempdir().unwrap();
    let state = create_test_cli_state(&temp).await;
    let app = Router::new()
        .route("/memory/add", post(add_handler))
        .route("/memory/get", get(get_handler))
        .layer(axum::Extension(
            xavier::security::clearance::ClearanceLevel::TopSecret,
        ))
        .with_state(state.clone());

    let path = "decisions/swal-network/2026-09-24-auditoria-gaps-test";
    let content = "Auditoria SWAL.network 2026-09-24 (test fixture).";
    let add_res = add_memory(&app, path, content, serde_json::json!({"type": "decision"})).await;
    let saved_id = add_res["id"].as_str().unwrap().to_string();
    let saved_path = add_res["path"].as_str().unwrap().to_string();

    // Lookup by path.
    let req = Request::builder()
        .method("GET")
        .uri(format!(
            "/memory/get?path={}",
            urlencoding_encode(&saved_path)
        ))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(
        resp.status(),
        axum::http::StatusCode::OK,
        "GET /memory/get?path= must succeed right after a successful POST /memory/add"
    );
    let body_bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let get_json: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(get_json["status"], "ok");
    assert_eq!(get_json["path"], saved_path);
    assert_eq!(get_json["content"], content);

    // Lookup by id is also supported.
    let req = Request::builder()
        .method("GET")
        .uri(format!("/memory/get?id={saved_id}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::OK);

    // A path that was never saved must 404, not silently succeed.
    let req = Request::builder()
        .method("GET")
        .uri("/memory/get?path=never/saved/this/path")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn legacy_http_get_and_delete_enforce_slicing_workspace_clearance_and_entity_cleanup() {
    let temp = tempfile::tempdir().unwrap();
    let state = create_test_cli_state(&temp).await;

    // Build an isolated WorkspaceContext distinct from state.store to verify workspace scoping.
    let ws_dir = tempfile::tempdir().unwrap();
    let mut ws_cfg = xavier::workspace::WorkspaceConfig {
        id: "ws-legacy-parity".to_string(),
        token: "tok-ws-legacy".to_string(),
        plan: xavier::workspace::PlanTier::Personal,
        memory_backend: xavier::memory::store::MemoryBackend::File,
        storage_limit_bytes: Some(10 * 1024 * 1024),
        request_limit: Some(10_000),
        request_unit_limit: Some(20_000),
        embedding_provider_mode: xavier::workspace::EmbeddingProviderMode::BringYourOwn,
        managed_google_embeddings: false,
        sync_policy: xavier::workspace::SyncPolicy::CloudMirror,
        protocol: Default::default(),
        dedup: xavier::settings::types::DedupSettings::default(),
    };
    ws_cfg.protocol.storage.backend = xavier::memory::store::MemoryBackend::File;
    let ws_state = xavier::workspace::WorkspaceState::new_for_space(
        ws_cfg,
        xavier::agents::RuntimeConfig::default(),
        ws_dir.path().join("workspace"),
        ws_dir.path().join("store"),
    )
    .await
    .expect("WorkspaceState::new_for_space");
    let ws_ctx = xavier::workspace::WorkspaceContext {
        workspace_id: "ws-legacy-parity".to_string(),
        workspace: std::sync::Arc::new(ws_state),
    };

    let md = "# Intro\nAlpha section\n# Details\nBravo lifecycle section\n";
    let slash_path = "notes/legacy/parity";
    let doc_id = ws_ctx
        .workspace
        .memory
        .add_document_typed_with_embedding(
            slash_path.to_string(),
            md.to_string(),
            serde_json::json!({ "clearance": "INTERNAL" }),
            None,
            Some(Vec::new()),
        )
        .await
        .expect("seed ws_ctx memory");
    ws_ctx
        .workspace
        .index_memory_entities(
            &doc_id,
            "Alice uses Xavier LegacyParityService.",
            &serde_json::json!({}),
        )
        .await
        .expect("index entities");

    let secret_id = ws_ctx
        .workspace
        .memory
        .add_document_typed_with_embedding(
            "classified/top-item".to_string(),
            "Secret body".to_string(),
            serde_json::json!({ "clearance": "SECRET" }),
            None,
            Some(Vec::new()),
        )
        .await
        .expect("seed secret memory");

    std::env::set_var("XAVIER_TOKEN", "legacy-parity-token");

    let build_router = |clearance: xavier::security::clearance::ClearanceLevel| {
        Router::new()
            .route("/memory/get", get(get_handler))
            .route(
                "/memory/delete",
                post(xavier::cli::handlers::memory::delete_handler),
            )
            .layer(axum::Extension(clearance))
            .layer(axum::Extension(ws_ctx.clone()))
            .with_state(state.clone())
    };

    // 1. GET /memory/get supports sections + range slicing identically to v1.
    let resp = build_router(xavier::security::clearance::ClearanceLevel::Internal)
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/memory/get?path=notes/legacy/parity&sections=2&range=0-16")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["status"], "ok");
    assert_eq!(json["content"], "# Details\nBravo ");
    assert_eq!(json["workspace_id"], "ws-legacy-parity");

    // 2. Traversal is rejected with 400 BAD_REQUEST.
    let resp = build_router(xavier::security::clearance::ClearanceLevel::TopSecret)
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/memory/get?path=notes/../secret")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::BAD_REQUEST);

    // 3. POST /memory/delete enforces clearance and does NOT delete when forbidden.
    let resp = build_router(xavier::security::clearance::ClearanceLevel::Internal)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/memory/delete")
                .header("content-type", "application/json")
                .header("x-xavier-token", "legacy-parity-token")
                .body(Body::from(
                    serde_json::json!({ "id": secret_id }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::FORBIDDEN);
    assert!(
        ws_ctx
            .workspace
            .memory
            .get(&secret_id)
            .await
            .unwrap()
            .is_some(),
        "forbidden POST /memory/delete must leave memory intact"
    );

    // 4. POST /memory/delete with sufficient clearance deletes inside WorkspaceContext,
    //    evicts search index, and removes entity graph entries.
    let resp = build_router(xavier::security::clearance::ClearanceLevel::Internal)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/memory/delete")
                .header("content-type", "application/json")
                .header("x-xavier-token", "legacy-parity-token")
                .body(Body::from(
                    serde_json::json!({ "path": slash_path }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["status"], "ok");
    assert_eq!(json["deleted"], true);
    assert_eq!(json["id"], doc_id);
    assert!(
        ws_ctx
            .workspace
            .memory
            .get(&doc_id)
            .await
            .unwrap()
            .is_none(),
        "deleted memory must be evicted from search index"
    );
    let entities = ws_ctx.workspace.entity_graph.all_entities().await;
    assert!(
        entities.iter().all(|e| e.memory_count == 0),
        "POST /memory/delete must clean up entity graph entries"
    );
}

/// Minimal percent-encoding for query values used by these tests (paths use
/// `/` which must stay literal for axum's `Query` extractor to parse the
/// rest of the query string correctly when combined with other params; here
/// we only need to escape characters that are actually unsafe/ambiguous).
fn urlencoding_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

// Sandbox HOME/XDG/XAVIER_* dirs before main: tests must never touch the real ~/.xavier.
xavier::isolate_test_process!();
