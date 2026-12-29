use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::extract::Extension;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use axum::routing::post;
use axum::Router;
use tower::ServiceExt;

use crate::cli::handlers::secrets::{exec_handler, exec_secret, ExecSecretPayload};
use crate::cli::state::{CliState, CodeGraphState};
use crate::codebase::connection_manager::ConnectionManager;
use crate::coordination::KeyLendingEngine;
use crate::secrets::audit::QmdAuditLogger;
use crate::secrets::vault::HardwareVault;
use xavier::security::auth::{Claims, UserRole};

const CANARY: &str = "canary-51c7ae30-exec-handler";
const CANARY_VAR: &str = "XAVIER_EXEC_HANDLER_CANARY";

struct Fixture {
    engine: Arc<KeyLendingEngine>,
    vault: Arc<HardwareVault>,
    secret_name: String,
    project_id: String,
    _dir: tempfile::TempDir,
}

impl Fixture {
    fn payload(&self) -> ExecSecretPayload {
        ExecSecretPayload {
            secret_name: self.secret_name.clone(),
            agent_id: self.secret_name.clone(),
            ttl_seconds: 30,
            env_var: CANARY_VAR.to_string(),
            command: "true".to_string(),
            args: Vec::new(),
        }
    }

    async fn exec_route(&self, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        let app = Router::new()
            .route("/secrets/exec", post(exec_handler))
            .layer(Extension(Arc::clone(&self.vault)))
            .with_state(test_state(Arc::clone(&self.engine)).await);
        let request = Request::builder()
            .method("POST")
            .uri("/secrets/exec")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_string(&body).expect("json")))
            .expect("build request");
        let response = app.oneshot(request).await.expect("oneshot");
        let status = response.status();
        (status, body_of(response).await)
    }
}

async fn setup() -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let vault = Arc::new(HardwareVault::new("x").isolated(dir.path().join("secrets"), [9u8; 32]));
    let secret_name = format!("K_{}", uuid::Uuid::new_v4());
    vault
        .store_secret(&secret_name, CANARY)
        .expect("store canary");
    let project_id = format!("test_exec_http_secrets_{}", uuid::Uuid::new_v4());
    ConnectionManager::global()
        .connect_with_path(&project_id, dir.path().join("metrics.db"))
        .expect("connect isolated metrics db");
    let audit = Box::new(QmdAuditLogger::for_project(&project_id));
    audit.init_schema_async().await.expect("audit schema");
    let engine =
        Arc::new(KeyLendingEngine::new(audit, None).with_leases_project(project_id.clone()));
    Fixture {
        engine,
        vault,
        secret_name,
        project_id,
        _dir: dir,
    }
}

async fn test_state(engine: Arc<KeyLendingEngine>) -> CliState {
    use parking_lot::Mutex;
    use tokio::sync::RwLock as AsyncRwLock;
    use xavier::agents::provider::router::{ProviderKind, ProviderRouter};
    use xavier::agents::rate_limit::RateLimitManager;
    use xavier::app::proxy_use_case::ProxyUseCase;
    use xavier::app::qmd_memory_adapter::QmdMemoryAdapter;
    use xavier::app::security_service::SecurityService;
    use xavier::codebase::conversations_db::ConversationsDb;
    use xavier::coordination::{SimpleAgentRegistry, XavierEventBus};
    use xavier::embedding::NoopEmbedder;
    use xavier::memory::agent_indexer::AgentIndexer;
    use xavier::memory::file_indexer::{FileIndexer, FileIndexerConfig};
    use xavier::memory::openclaw_indexer::OpenClawAgentIndexer;
    use xavier::memory::qmd_memory::QmdMemory;
    use xavier::memory::sqlite_vec_store::{
        VecSqliteMemoryStore, VecSqliteStoreConfig, DEFAULT_EMBEDDING_DIMENSIONS,
    };
    use xavier::observability::UsageCounters;
    use xavier::security::sessions::SessionManager;
    use xavier::tasks::store::{InMemoryTaskStore, TaskService};

    let docs = Arc::new(AsyncRwLock::new(Vec::new()));
    let qmd_memory = Arc::new(QmdMemory::new_with_workspace(docs, "test-ws"));
    let memory_port = Arc::new(QmdMemoryAdapter::new(Arc::clone(&qmd_memory)));

    let temp_dir = tempfile::tempdir().expect("tempdir");
    let store = Arc::new(
        VecSqliteMemoryStore::new(VecSqliteStoreConfig {
            path: temp_dir.path().join("vec_store.db"),
            embedding_dimensions: DEFAULT_EMBEDDING_DIMENSIONS,
        })
        .await
        .expect("vec store"),
    );

    let cg_db = Arc::new(::code_graph::db::CodeGraphDB::in_memory().expect("code graph db"));
    let cg_state = Arc::new(AsyncRwLock::new(CodeGraphState {
        db: cg_db.clone(),
        indexer: Arc::new(::code_graph::indexer::Indexer::new(cg_db.clone())),
        query: Arc::new(::code_graph::query::QueryEngine::new(cg_db)),
    }));

    CliState {
        xavier_token: xavier_auth_guard::CachedXavierToken::from_startup_value(Some(
            crate::security::auth::resolve_xavier_token(),
        )),
        memory: memory_port,
        qmd_memory,
        store,
        workspace_id: "test-ws".to_string(),
        workspace_dir: std::env::current_dir().expect("cwd"),
        state_dir: std::env::current_dir().expect("cwd"),
        auth_db: None,
        code_graph: cg_state,
        security: Arc::new(SecurityService::new()),
        security_scan: Arc::new(SecurityService::new()),
        _time_store: None,
        agent_registry: SimpleAgentRegistry::new(None),
        panel_store: Arc::new(
            ConversationsDb::open_in_memory("test-project")
                .await
                .expect("panel store"),
        ),
        secrets_engine: engine,
        event_bus: XavierEventBus::new(10),
        tasks: Arc::new(TaskService::new(Arc::new(InMemoryTaskStore::new()))),
        rate_manager: Arc::new(RateLimitManager::new()),
        prompt_cache: Arc::new(Mutex::new(std::collections::HashMap::new())),
        http_client: reqwest::Client::new(),
        proxy_use_case: Arc::new(ProxyUseCase::new(
            Arc::new(RateLimitManager::new()),
            Arc::new(Mutex::new(std::collections::HashMap::new())),
        )),
        usage_counters: Arc::new(UsageCounters::new()),
        session_manager: Arc::new(SessionManager::new(60)),
        provider_router: Arc::new(AsyncRwLock::new(ProviderRouter::new(ProviderKind::OpenAI))),
        embedder: Arc::new(NoopEmbedder),
        agent_indexer: Arc::new(AgentIndexer::new(FileIndexer::new(
            FileIndexerConfig::default(),
            None,
        ))),
        auth_store: None,
        openclaw_indexer: Arc::new(OpenClawAgentIndexer::new(Arc::new(NoopEmbedder))),
        multi_db: xavier::storage::multi_db::MultiDbManager::new(),
        system_scan_cache: Arc::new(AsyncRwLock::new(None)),
        #[cfg(feature = "maloca")]
        maloca: xavier::maloca::MalocaStore::open(&temp_dir.path().join("maloca")),
    }
}

async fn body_of(response: Response) -> serde_json::Value {
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    serde_json::from_slice(&bytes).expect("json body")
}

async fn audit_rows(project_id: &str, agent_id: &str, event: &str) -> i64 {
    let project_id = project_id.to_string();
    let agent = agent_id.to_string();
    let kind = event.to_string();
    ConnectionManager::global()
        .with_conn(&project_id, move |conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM secret_audit_logs WHERE agent_id = ?1 AND event_type = ?2",
                rusqlite::params![agent, kind],
                |row| row.get(0),
            )
            .map_err(Into::into)
        })
        .await
        .expect("metrics audit query")
}

async fn wait_for_audit_pair(project_id: &str, agent_id: &str) -> (i64, i64) {
    let mut counts = (0, 0);
    for _ in 0..100 {
        counts = (
            audit_rows(project_id, agent_id, "LEND").await,
            audit_rows(project_id, agent_id, "REVOKE").await,
        );
        if counts == (1, 1) {
            return counts;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    counts
}

#[tokio::test]
async fn test_exec_handler_response_has_no_secret_value() {
    let f = setup().await;

    let response = exec_secret(&f.engine, f.payload(), &f.vault).await;
    let body = body_of(response).await;
    let rendered = serde_json::to_string(&body).expect("serialise body");

    assert!(
        !rendered.contains(CANARY),
        "exec response must NOT contain the canary value; got: {rendered}"
    );
    assert!(
        !rendered.contains("secret_value"),
        "exec response must NOT carry a secret_value key; got: {rendered}"
    );
    assert_eq!(body["exit_code"], serde_json::json!(0));
    assert_eq!(body["revoked"], serde_json::json!(true));
    assert!(body["lease_token"].is_null());
    assert!(body["duration_ms"].is_number());
    assert!(f.engine.list_leases().await.is_empty());
}

#[tokio::test]
async fn test_exec_handler_records_lend_and_revoke() {
    let f = setup().await;

    let _ = exec_secret(&f.engine, f.payload(), &f.vault).await;

    assert_eq!(
        wait_for_audit_pair(&f.project_id, &f.secret_name).await,
        (1, 1)
    );
    assert!(f.engine.list_leases().await.is_empty());
}

#[tokio::test]
async fn test_exec_route_via_axum_oneshot_with_isolated_vault() {
    let f = setup().await;
    let (status, body) = f
        .exec_route(serde_json::json!({
            "secret_name": f.secret_name,
            "agent_id": f.secret_name,
            "command": "true",
            "args": [],
        }))
        .await;
    assert_eq!(status, StatusCode::OK);

    let rendered = serde_json::to_string(&body).expect("serialise body");
    assert!(
        !rendered.contains(CANARY),
        "exec route response must NOT contain the canary value; got: {rendered}"
    );
    assert_eq!(body["exit_code"], serde_json::json!(0));
    assert_eq!(body["revoked"], serde_json::json!(true));
    assert!(body["lease_token"].is_null());
    assert!(f.engine.list_leases().await.is_empty());
}

#[tokio::test]
async fn test_exec_route_rejects_missing_required_fields() {
    let f = setup().await;
    let (status, body) = f
        .exec_route(serde_json::json!({
            "command": "true",
            "args": [],
        }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let error = body["error"].as_str().expect("error message");
    assert!(
        error.contains("secret_name"),
        "error must name the missing field; got: {error}"
    );
    assert!(f.engine.list_leases().await.is_empty());
}

/// Issue a request against the router the daemon actually merges, with an
/// optional role in the request extensions.
///
/// Built from `secrets_routes()` — the same function `server.rs` merges — so
/// deleting the gate, or the merge itself, fails here rather than shipping
/// (#2793/#2800: a test that copies the route table tests nothing).
async fn gated_status(
    fx: &Fixture,
    method: &str,
    uri: &str,
    body: serde_json::Value,
    role: Option<UserRole>,
) -> StatusCode {
    let app = crate::cli::handlers::secrets::secrets_routes()
        .layer(Extension(Arc::clone(&fx.vault)))
        .with_state(test_state(Arc::clone(&fx.engine)).await);
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(role) = role {
        builder = builder.extension(Claims::new(
            "tester".to_string(),
            "tester@example.com".to_string(),
            role,
            std::time::Duration::from_secs(60),
        ));
    }
    let request = builder.body(Body::from(body.to_string())).expect("request");
    app.oneshot(request).await.expect("oneshot").status()
}

#[tokio::test]
async fn no_non_admin_principal_reaches_any_secrets_route() {
    let fx = setup().await;
    // Canary on disk: a forbidden exec must not even spawn the child.
    let marker = fx._dir.path().join("t1-spawned");
    let exec = serde_json::json!({
        "secret_name": fx.secret_name,
        "agent_id": "t1",
        "env_var": CANARY_VAR,
        "command": "touch",
        "args": [marker.to_string_lossy()],
    });
    let lend = serde_json::json!({
        "secret_name": fx.secret_name, "agent_id": "t1", "ttl_seconds": 30
    });
    let empty = serde_json::json!({});
    let routes = [
        ("POST", "/secrets/exec", exec),
        ("POST", "/secrets/lend", lend),
        ("GET", "/secrets/leases", empty.clone()),
        (
            "POST",
            "/secrets/revoke",
            serde_json::json!({ "token": "x" }),
        ),
        ("GET", "/secrets/history", empty.clone()),
        ("POST", "/secrets/revoke/x", empty.clone()),
        ("GET", "/secrets/status/x", empty),
    ];

    for role in [None, Some(UserRole::Readonly), Some(UserRole::User)] {
        for (method, uri, body) in &routes {
            let status = gated_status(&fx, method, uri, body.clone(), role).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{role:?} reached {method} {uri}"
            );
        }
    }

    assert!(
        !marker.exists(),
        "a forbidden exec must never spawn the child process"
    );
    assert!(
        fx.engine.list_leases().await.is_empty(),
        "a forbidden lend must not create a lease"
    );
}

#[tokio::test]
async fn admin_still_runs_exec_through_the_gated_router() {
    let fx = setup().await;
    let marker = fx._dir.path().join("t1-admin-spawned");
    let exec = serde_json::json!({
        "secret_name": fx.secret_name,
        "agent_id": "t1-admin",
        "env_var": CANARY_VAR,
        "command": "touch",
        "args": [marker.to_string_lossy()],
    });
    let status = gated_status(&fx, "POST", "/secrets/exec", exec, Some(UserRole::Admin)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        marker.exists(),
        "positive control: the gate must not block the owner"
    );
}

/// Admin request through the gated router the daemon merges. Returns the raw
/// body text so leak checks see exactly what went over the wire.
async fn admin_request(
    fx: &Fixture,
    method: &str,
    uri: &str,
    body: serde_json::Value,
) -> (StatusCode, String) {
    let app = crate::cli::handlers::secrets::secrets_routes()
        .layer(Extension(Arc::clone(&fx.vault)))
        .layer(Extension(crate::cli::http_setup::SessionInfo {
            is_ephemeral: false,
            api_token: None,
            user_id: Some("tester".to_string()),
            lease: None,
        }))
        .with_state(test_state(Arc::clone(&fx.engine)).await);
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .extension(Claims::new(
            "tester".to_string(),
            "tester@example.com".to_string(),
            UserRole::Admin,
            std::time::Duration::from_secs(60),
        ))
        .body(Body::from(body.to_string()))
        .expect("request");
    let response = app.oneshot(request).await.expect("oneshot");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn leases_list_contract_exposes_lease_id_and_never_the_token() {
    let fx = setup().await;
    let lease = fx
        .engine
        .lend(&fx.secret_name, Some("v"), "agent-contract", 3600)
        .await
        .expect("lend");

    let (status, raw) = admin_request(&fx, "GET", "/secrets/leases", serde_json::json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!raw.contains(&lease.token), "list leaked a token: {raw}");
    assert!(!raw.contains("secret_value"), "list carried a value: {raw}");

    let rows: Vec<serde_json::Value> = serde_json::from_str(&raw).expect("json list");
    assert_eq!(rows.len(), 1);
    let mut keys: Vec<&str> = rows[0]
        .as_object()
        .expect("row object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "agent_id",
            "created_at",
            "expires_at",
            "lease_id",
            "secret_name"
        ]
    );
    assert_eq!(
        rows[0]["lease_id"],
        crate::coordination::secrets::lease_id_for_token(&lease.token)
    );
}

#[tokio::test]
async fn status_and_revoke_work_by_lease_id_and_reject_tokens() {
    let fx = setup().await;
    let lease = fx
        .engine
        .lend(&fx.secret_name, Some("v"), "agent-ops", 3600)
        .await
        .expect("lend");
    let id = crate::coordination::secrets::lease_id_for_token(&lease.token);

    let (status, raw) = admin_request(
        &fx,
        "GET",
        &format!("/secrets/status/{id}"),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!raw.contains(&lease.token), "status leaked a token: {raw}");

    // The raw token is no longer a handle for status or revoke.
    let (status, _) = admin_request(
        &fx,
        "GET",
        &format!("/secrets/status/{}", lease.token),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = admin_request(
        &fx,
        "POST",
        "/secrets/revoke",
        serde_json::json!({ "token": lease.token }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(fx.engine.get_lease(&lease.token).await.is_some());

    let (status, _) = admin_request(
        &fx,
        "POST",
        "/secrets/revoke",
        serde_json::json!({ "lease_id": id }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(fx.engine.get_lease(&lease.token).await.is_none());

    // A second lease, revoked through the path form.
    let second = fx
        .engine
        .lend(&fx.secret_name, Some("w"), "agent-ops-2", 3600)
        .await
        .expect("second lend");
    let second_id = crate::coordination::secrets::lease_id_for_token(&second.token);
    let (status, _) = admin_request(
        &fx,
        "POST",
        &format!("/secrets/revoke/{second_id}"),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(fx.engine.get_lease(&second.token).await.is_none());

    let (status, _) = admin_request(
        &fx,
        "POST",
        &format!("/secrets/revoke/{second_id}"),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn history_rows_name_leases_by_id_and_never_carry_the_session_token() {
    let fx = setup().await;
    let lease = fx
        .engine
        .lend(&fx.secret_name, Some("v"), "agent-history", 3600)
        .await
        .expect("lend");
    let id = crate::coordination::secrets::lease_id_for_token(&lease.token);

    // Audit rows are written by a spawned task, so poll for the LEND row.
    let mut rows = Vec::new();
    for _ in 0..100 {
        rows = crate::cli::handlers::secrets::history_rows(&fx.project_id)
            .await
            .expect("history rows");
        if rows.iter().any(|r| r["event_type"] == "LEND") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let rendered = serde_json::to_string(&rows).expect("serialise rows");
    assert!(!rendered.contains(&lease.token), "history leaked a token");
    assert!(!rendered.contains("session_token"), "history: {rendered}");
    let lend = rows
        .iter()
        .find(|r| r["event_type"] == "LEND")
        .expect("LEND row");
    assert_eq!(lend["lease_id"], id);
}
