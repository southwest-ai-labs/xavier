//! HTTP route definitions for the Xavier API
//!
//! Provides the implementation and data structures for this module's
//! responsibilities within the Xavier cognitive memory system.
use axum::{
    extract::Json,
    response::IntoResponse,
    routing::{delete, get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Instant;

use crate::adapters::inbound::http::dto::TimeMetricDto;
use crate::adapters::inbound::http::middleware::rate_limit::rate_limit_middleware;
use crate::adapters::inbound::http::middleware::rbac::require_permission;
use crate::adapters::outbound::http_health_adapter::HttpHealthAdapter;
use crate::agents::unregister_agent_handler;
use crate::coordination::SimpleAgentRegistry;
use crate::domain::cycle_breaks::w30_02::get_last_sync_result;
use crate::ports::inbound::{AgentLifecyclePort, TimeMetricsPort};
use crate::security::auth::Permission;
use crate::security::SecurityService;
use crate::session::event_mapper::PanelThreadEntry;
use crate::session::types::SessionEvent;
use crate::settings::XavierSettings;
use crate::verification::auto_verifier::AutoVerifier;
use std::sync::LazyLock;
use std::time::Duration;

pub static LIB_HTTP_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent(concat!("xavier-lib/", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("failed to build library HTTP client")
});

// ─── Module-level TimeMetricsPort (initialized by CLI) ────────────────────────
static TIME_STORE: std::sync::OnceLock<Arc<dyn TimeMetricsPort>> = std::sync::OnceLock::new();

/// Module-level HttpHealthAdapter (initialized by CLI)
static HEALTH_PORT: std::sync::OnceLock<Arc<HttpHealthAdapter>> = std::sync::OnceLock::new();

/// Module-level SpaceManager: the ONE authoritative manager of the node. The
/// HTTP routes and the MCP tools both read it through [`get_space_manager`].
static SPACE_MANAGER: std::sync::Mutex<Option<Arc<crate::espacio::SpaceManager>>> =
    std::sync::Mutex::new(None);

/// Module-level MemoryStore shared with the daemon so maintenance handlers
/// reuse the live store instance and broadcast mutations to QmdMemory.
static MEMORY_STORE: std::sync::Mutex<Option<Arc<dyn crate::memory::store::MemoryStore>>> =
    std::sync::Mutex::new(None);

/// Module-level MalocaStore (initialized lazily)
#[cfg(feature = "maloca")]
static MALOCA_STORE: std::sync::OnceLock<Arc<crate::maloca::MalocaStore>> =
    std::sync::OnceLock::new();

/// Get the global maloca store, initializing with default path if needed
#[cfg(feature = "maloca")]
pub fn get_maloca_store() -> Arc<crate::maloca::MalocaStore> {
    MALOCA_STORE
        .get_or_init(crate::maloca::MalocaStore::open_default)
        .clone()
}

/// Initialize the global time metrics port (call once at startup)
pub fn init_time_store(port: Arc<dyn TimeMetricsPort>) {
    if TIME_STORE.set(port).is_err() {
        tracing::error!("TIME_STORE global already initialized (called init_time_store twice)");
    }
}

/// Initialize the global health check port (call once at startup)
pub fn init_health_port(port: Arc<HttpHealthAdapter>) {
    if HEALTH_PORT.set(port).is_err() {
        tracing::error!("HEALTH_PORT global already initialized (called init_health_port twice)");
    }
}

/// Install the node's space manager. A second call REPLACES the first (there
/// is never more than one authoritative manager) and logs it.
pub fn init_space_manager(manager: Arc<crate::espacio::SpaceManager>) {
    let mut guard = SPACE_MANAGER.lock().unwrap_or_else(|e| e.into_inner());
    if guard
        .as_ref()
        .is_some_and(|old| !Arc::ptr_eq(old, &manager))
    {
        tracing::warn!("space manager re-initialized; the previous instance was replaced");
    }
    *guard = Some(manager);
}

/// Drop the global manager (espacio disabled on this node).
pub fn clear_space_manager() {
    *SPACE_MANAGER.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Get the global space manager, if the daemon opened one. There is no
/// default: a relative `data/spaces` fallback would write under the CWD.
pub fn get_space_manager() -> Option<Arc<crate::espacio::SpaceManager>> {
    SPACE_MANAGER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Install the node's shared memory store for HTTP maintenance handlers.
pub fn init_memory_store(store: Arc<dyn crate::memory::store::MemoryStore>) {
    *MEMORY_STORE.lock().unwrap_or_else(|e| e.into_inner()) = Some(store);
}

/// Clear the shared memory store (used in tests).
pub fn clear_memory_store() {
    *MEMORY_STORE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Get the shared memory store if initialized by the daemon.
pub fn get_memory_store() -> Option<Arc<dyn crate::memory::store::MemoryStore>> {
    MEMORY_STORE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

// ─── Router ─────────────────────────────────────────────────────────────────

/// Create router.
pub fn create_router() -> Router {
    create_router_with_agent_registry(SimpleAgentRegistry::new(None))
}

/// Create router with agent registry.
pub fn create_router_with_agent_registry(agent_registry: Arc<dyn AgentLifecyclePort>) -> Router {
    let router = Router::new()
        .route("/health", get(health_handler))
        .route("/health/history", get(health_history_handler))
        .route("/health/cloud", get(cloud_health_handler))
        .route("/readiness", get(readiness_handler))
        .route("/build", get(build_handler))
        .route(
            "/xavier/agents/{id}/unregister",
            post(unregister_agent_handler),
        )
        .route("/xavier/verify/save", post(verify_save_handler))
        .route("/xavier/time/metric", post(time_metric_handler))
        .route("/xavier/events/session", post(session_event_handler))
        .route("/xavier/sync/check", post(sync_check_handler))
        // ── Memory Sync (peer-to-peer memory synchronisation) ─────────────────
        .route(
            "/api/v1/memory/sync/push",
            post(crate::adapters::inbound::http::handlers::sync::sync_push_handler),
        )
        .route(
            "/api/v1/memory/sync/pull",
            post(crate::adapters::inbound::http::handlers::sync::sync_pull_handler),
        )
        .route(
            "/api/v1/memory/sync/status",
            get(crate::adapters::inbound::http::handlers::sync::sync_status_handler),
        )
        .route(
            "/api/v1/memory/sync/resolve/{conflict_id}",
            post(crate::adapters::inbound::http::handlers::sync::sync_resolve_handler),
        )
        // ── Legacy data-plane compatibility (backward-compatible aliases) ───
        // Old `/v1/memory/*` endpoints kept for backward compatibility with
        // existing PeerMemorySync clients. New code should use `/api/v1/memory/sync/*`.
        .route(
            "/v1/memory/manifest",
            get(crate::adapters::inbound::http::handlers::sync::legacy_manifest_handler),
        )
        .route(
            "/v1/memory/push",
            post(crate::adapters::inbound::http::handlers::sync::legacy_push_handler),
        )
        .route(
            "/v1/memory/pull",
            post(crate::adapters::inbound::http::handlers::sync::legacy_pull_handler),
        )
        .route(
            "/v1/memory/pull-since/{workspace_id}/{since}",
            get(crate::adapters::inbound::http::handlers::sync::legacy_pull_since_handler),
        )
        // ── Founder Node Attestation (SWAL Genesis Status) ─────────────────
        .route(
            "/node/founder/status",
            get(crate::node_identity::founder_status_handler),
        )
        .route(
            "/v1/node/founder/status",
            get(crate::node_identity::founder_status_handler),
        )
        // ── Public Node Directory (SWAL Node Discovery) ──────────────────
        .route(
            "/mesh/public/nodes",
            get(crate::adapters::inbound::http::handlers::nodes::list_public_nodes_handler),
        )
        .route(
            "/v1/mesh/public/nodes",
            get(crate::adapters::inbound::http::handlers::nodes::list_public_nodes_handler),
        )
        // ── Maintenance API ──────────────────────────────────────────────
        .route(
            "/v1/maintenance/reindex-embeddings",
            post(maintenance_reindex_handler)
                .get(maintenance_reindex_status_handler)
                .layer(axum::middleware::from_fn(require_permission(|r| {
                    r.can_edit_config()
                }))),
        )
        // ── Clavis Key Vault API ─────────────────────────────────────────
        // Provider keys are secrets, so every route requires
        // `can_manage_secrets()` (admin only) via the same middleware as
        // `/v1/maintenance/*`.
        .route(
            "/v1/clavis/keys/{key_name}",
            get(crate::adapters::inbound::http::handlers::clavis::get_clavis_key_handler)
                .put(crate::adapters::inbound::http::handlers::clavis::put_clavis_key_handler)
                .layer(axum::middleware::from_fn(require_permission(|r| {
                    r.can_manage_secrets()
                }))),
        )
        .route(
            "/v1/clavis/proxy",
            post(crate::adapters::inbound::http::handlers::clavis::clavis_proxy_handler).layer(
                axum::middleware::from_fn(require_permission(|r| r.can_manage_secrets())),
            ),
        )
        // ── Content Redaction API ─────────────────────────────────────────
        .route("/v1/memories/redact", post(memories_redact_handler))
        // ── Mini-Experts API ──────────────────────────────────────────────
        .route("/v1/agents/mini-experts", get(mini_experts_list_handler))
        .route(
            "/v1/agents/mini-experts/invoke",
            post(mini_expert_invoke_handler),
        )
        // ── Espacio Runtime API ───────────────────────────────────────────
        .nest("/api/v1/espacio", espacio_routes());

    // ── Maloca API (opt-in feature) ───────────────────────────────────────
    #[cfg(feature = "maloca")]
    let router = router.nest(
        "/api/v1/maloca",
        crate::maloca::nested_router(get_maloca_store()),
    );

    #[cfg(feature = "data-commons")]
    let router = router
        // ── Training Datasets API ─────────────────────────────────────────
        .route(
            "/v1/training/datasets",
            get(crate::adapters::inbound::http::handlers::training::list_datasets_handler),
        )
        .route(
            "/v1/training/datasets/{id}",
            get(crate::adapters::inbound::http::handlers::training::get_manifest_handler),
        )
        .route(
            "/v1/training/datasets/{id}/train",
            get(crate::adapters::inbound::http::handlers::training::get_train_split_handler),
        )
        .route(
            "/v1/training/datasets/{id}/eval",
            get(crate::adapters::inbound::http::handlers::training::get_eval_split_handler),
        )
        .route(
            "/v1/training/bundles",
            post(crate::adapters::inbound::http::handlers::training::create_bundle_handler),
        )
        .route("/v1/training/export", post(training_export_handler))
        // ── Data Marketplace API ──────────────────────────────────────────
        .route(
            "/v1/marketplace/datasets",
            post(crate::adapters::inbound::http::handlers::list_dataset_handler).layer(
                axum::middleware::from_fn(require_permission(|r| r.can_add_memory())),
            ),
        )
        .route(
            "/v1/marketplace/datasets",
            get(crate::adapters::inbound::http::handlers::list_active_datasets_handler),
        )
        .route(
            "/v1/marketplace/datasets/{id}/query",
            post(crate::adapters::inbound::http::handlers::query_dataset_handler),
        )
        .route(
            "/v1/marketplace/datasets/{id}",
            delete(crate::adapters::inbound::http::handlers::revoke_dataset_handler).layer(
                axum::middleware::from_fn(require_permission(|r| r.can_delete_memory())),
            ),
        )
        .route(
            "/v1/marketplace/pricing",
            get(crate::adapters::inbound::http::handlers::get_pricing_preview_handler),
        )
        // ── Identity Verification Network (IVN) API ─────────────────────────
        .route(
            "/v1/identity/request",
            post(crate::adapters::inbound::http::handlers::create_identity_request_handler).layer(
                axum::middleware::from_fn(require_permission(|r| r.can_add_memory())),
            ),
        )
        .route(
            "/v1/identity/request/{id}",
            get(crate::adapters::inbound::http::handlers::get_identity_request_handler),
        )
        .route(
            "/v1/identity/{id}/vote",
            post(crate::adapters::inbound::http::handlers::vote_identity_request_handler).layer(
                axum::middleware::from_fn(require_permission(|r| r.can_add_memory())),
            ),
        )
        .route(
            "/v1/identity/requests",
            get(crate::adapters::inbound::http::handlers::list_identity_requests_handler),
        )
        .route(
            "/v1/identity/verified",
            get(crate::adapters::inbound::http::handlers::list_verified_nodes_handler),
        )
        .route(
            "/v1/ivn/karma/{agent}",
            get(crate::adapters::inbound::http::handlers::ivn::get_ivn_karma_handler),
        );

    // Add enterprise plugin routes if feature is enabled
    #[cfg(feature = "enterprise")]
    let router = router
        .route("/plugins/health", get(plugins_health_handler))
        .route("/plugins/sync", post(plugins_sync_handler));

    // Global request timeout middleware (configurable via XAVIER_HTTP_TIMEOUT_SECS, default 10s).
    let router = router.layer(axum::middleware::from_fn(
        crate::adapters::inbound::http::middleware::timeout::timeout_middleware,
    ));

    // Global rate limiting middleware (token_bucket per IP: 100 capacity, 60 req/min refill rate).
    let router = router.layer(axum::middleware::from_fn(rate_limit_middleware));

    router.with_state(agent_registry)
}

#[derive(Debug, Serialize)]
pub struct RouteHealthSystem {
    pub cpu_usage_pct: f64,
    pub memory_used_mb: u64,
    pub memory_total_mb: u64,
    pub disk_usage_pct: f64,
}

#[derive(Debug, Serialize)]
pub struct RouteHealthDatabase {
    pub size_mb: f64,
    pub needs_vacuum: bool,
}

#[derive(Debug, Serialize)]
pub struct RouteHealthCheck {
    pub name: String,
    pub status: String,
    pub detail: String,
}

#[derive(Debug, Serialize)]
pub struct RouteHealthResponse {
    pub status: String,
    pub service: &'static str,
    pub version: String,
    pub uptime_secs: u64,
    pub system: RouteHealthSystem,
    pub database: RouteHealthDatabase,
    pub mesh: String,
    pub telegram: crate::health::TelegramHealth,
    pub dependency_graph: crate::health::ComponentDependencyGraph,
    pub checks: Vec<RouteHealthCheck>,
    pub embedding_coverage: crate::health::EmbeddingCoverage,
    pub degraded_reasons: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct RouteReadinessResponse {
    pub status: &'static str,
    pub service: &'static str,
}

#[derive(Debug, Serialize)]
pub struct RouteBuildResponse {
    pub service: &'static str,
    pub version: &'static str,
}

#[derive(Debug, Serialize)]
pub struct SessionEventDetection {
    pub is_injection: bool,
    pub confidence: f32,
    pub attack_type: String,
}

#[derive(Debug, Serialize)]
pub struct SessionEventResponse {
    pub status: &'static str,
    pub session_id: String,
    pub mapped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detection: Option<SessionEventDetection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_sanitized: Option<bool>,
}

async fn cloud_health_handler() -> impl axum::response::IntoResponse {
    let settings = XavierSettings::current();
    let health = crate::health::check_cloud_health(&settings).await;
    Json(health)
}

async fn health_history_handler() -> impl axum::response::IntoResponse {
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let history = crate::health::history::fetch_health_history(now_secs);
    Json(history)
}

async fn health_handler() -> impl axum::response::IntoResponse {
    let health = crate::health::collect_health_sync();
    Json(RouteHealthResponse {
        status: health.status,
        service: "xavier",
        version: health.version,
        uptime_secs: health.uptime_secs,
        system: RouteHealthSystem {
            cpu_usage_pct: health.system.cpu_usage_pct,
            memory_used_mb: health.system.memory_used_mb,
            memory_total_mb: health.system.memory_total_mb,
            disk_usage_pct: health.system.disk_usage_pct,
        },
        database: RouteHealthDatabase {
            size_mb: health.database.size_mb,
            needs_vacuum: health.database.needs_vacuum,
        },
        mesh: health.mesh.connectivity,
        telegram: health.telegram,
        dependency_graph: health.dependency_graph,
        checks: health
            .checks
            .iter()
            .map(|c| RouteHealthCheck {
                name: c.name.clone(),
                status: format!("{:?}", c.status),
                detail: c.detail.clone(),
            })
            .collect(),
        embedding_coverage: health.embedding_coverage,
        degraded_reasons: health.degraded_reasons,
    })
}

async fn readiness_handler() -> impl axum::response::IntoResponse {
    Json(RouteReadinessResponse {
        status: "ok",
        service: "xavier",
    })
}

async fn build_handler() -> impl axum::response::IntoResponse {
    Json(RouteBuildResponse {
        service: "xavier",
        version: env!("CARGO_PKG_VERSION"),
    })
}

/// Persist a received session event in the durable event log (best effort).
fn record_session_event(event: &SessionEvent) {
    let Some(log) = crate::coordination::event_log::global() else {
        return;
    };
    let kind = serde_json::to_value(&event.event_type)
        .ok()
        .and_then(|v| v.as_str().map(|s| format!("session.{s}")))
        .unwrap_or_else(|| "session.event".to_string());
    let payload = serde_json::json!({
        "timestamp": event.timestamp,
        "content_preview": event.content_preview(),
        "metadata": event.metadata,
    });
    if let Err(e) = log.append(&kind, Some(&event.session_id), &payload) {
        tracing::warn!(error = %e, "session event log append failed");
    }
}

/// Query for `GET /xavier/events`.
#[derive(Debug, Deserialize)]
pub struct EventsReplayQuery {
    pub since: Option<String>,
    pub limit: Option<usize>,
}

/// Replay durable bus events after `since` (event id or RFC 3339 timestamp).
pub async fn events_replay_handler(
    axum::extract::Query(q): axum::extract::Query<EventsReplayQuery>,
) -> axum::response::Response {
    use crate::coordination::event_log;
    let Some(log) = event_log::global() else {
        return (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error": "event log unavailable"})),
        )
            .into_response();
    };
    let limit = q.limit.unwrap_or(event_log::DEFAULT_REPLAY_LIMIT);
    let result =
        tokio::task::spawn_blocking(move || event_log::replay(&log, q.since.as_deref(), limit))
            .await;
    match result {
        Ok(Ok(events)) => {
            let next = events.last().map(|e| e.id);
            Json(serde_json::json!({"count": events.len(), "next_since": next, "events": events}))
                .into_response()
        }
        Ok(Err(msg)) => (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": msg})),
        )
            .into_response(),
        Err(_) => axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Session event handler.
pub async fn session_event_handler(
    Json(event): Json<SessionEvent>,
) -> impl axum::response::IntoResponse {
    record_session_event(&event);
    let Some(entry) = PanelThreadEntry::from_session_event(&event) else {
        return Json(SessionEventResponse {
            status: "ok",
            session_id: event.session_id,
            mapped: false,
            blocked: None,
            reason: None,
            detection: None,
            content_sanitized: None,
        })
        .into_response();
    };

    let security = SecurityService::new();
    let result = security.process_input(&entry.content);

    if !result.allowed {
        return Json(SessionEventResponse {
            status: "blocked",
            session_id: event.session_id,
            mapped: false,
            blocked: Some(true),
            reason: Some("security_policy_violation"),
            detection: Some(SessionEventDetection {
                is_injection: result.detection.is_injection,
                confidence: result.detection.confidence,
                attack_type: format!("{:?}", result.detection.attack_type),
            }),
            content_sanitized: None,
        })
        .into_response();
    }

    Json(SessionEventResponse {
        status: "ok",
        session_id: event.session_id,
        mapped: true,
        blocked: None,
        reason: None,
        detection: None,
        content_sanitized: Some(result.sanitized_input.is_some()),
    })
    .into_response()
}

// ─── Verification Endpoints ─────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct VerifySaveRequest {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Serialize)]
pub struct VerifySaveResponse {
    pub save_ok: bool,
    pub latency_ms: u64,
    pub match_score: f32,
    pub retrieve_ok: bool,
    /// Set when the round-trip did not run or failed. Unavailable reasons start with
    /// `verification_unavailable`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Internal token for the verification round-trip, read only from the daemon's own environment.
/// `None` means verification cannot run; the handler reports that as unavailable, not as a failed save.
fn resolve_internal_token() -> Option<String> {
    ["XAVIER_TOKEN", "XAVIER_AUTH_TOKEN"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|t| !t.trim().is_empty()))
}

/// Verify save handler.
pub async fn verify_save_handler(
    Json(payload): Json<VerifySaveRequest>,
) -> Json<VerifySaveResponse> {
    let start = Instant::now();

    let xavier_url =
        std::env::var("XAVIER_URL").unwrap_or_else(|_| XavierSettings::current().client_base_url());

    // Validate internal URL to prevent SSRF
    if let Err(e) = crate::security::url_validator::validate_internal_url(&xavier_url) {
        tracing::error!("Internal URL validation failed: {}", e);
        return Json(VerifySaveResponse {
            save_ok: false,
            latency_ms: start.elapsed().as_millis() as u64,
            match_score: 0.0,
            retrieve_ok: false,
            error: Some("verification_unavailable: internal URL rejected".to_string()),
        });
    }

    let Some(auth_token) = resolve_internal_token() else {
        tracing::error!("no internal token configured; verification skipped");
        return Json(VerifySaveResponse {
            save_ok: false,
            latency_ms: start.elapsed().as_millis() as u64,
            match_score: 0.0,
            retrieve_ok: false,
            error: Some(
                "verification_unavailable: no internal token configured in the daemon environment (set XAVIER_TOKEN or XAVIER_AUTH_TOKEN and restart)"
                    .to_string(),
            ),
        });
    };

    let client = LIB_HTTP_CLIENT.clone();

    let result = AutoVerifier::verify_save(
        &client,
        &xavier_url,
        &auth_token,
        &payload.path,
        &payload.content,
    )
    .await;

    let elapsed = start.elapsed().as_millis() as u64;

    match result {
        Ok(vr) => Json(VerifySaveResponse {
            save_ok: vr.save_ok,
            latency_ms: elapsed,
            match_score: vr.match_score,
            retrieve_ok: vr.retrieve_ok,
            error: None,
        }),
        Err(e) => Json(VerifySaveResponse {
            save_ok: false,
            latency_ms: elapsed,
            match_score: 0.0,
            retrieve_ok: false,
            error: Some(format!("verify round-trip failed: {e}")),
        }),
    }
}

// ─── Time Metrics Endpoint ──────────────────────────────────────────────────

#[derive(Debug, Serialize)]
pub struct TimeMetricResponse {
    pub status: String,
    pub metric_type: String,
    pub agent_id: String,
}

/// Time metric handler.
pub async fn time_metric_handler(Json(payload): Json<TimeMetricDto>) -> Json<TimeMetricResponse> {
    let workspace_id = crate::cli::utils::resolve_active_workspace();

    // Try to save via TimeMetricsStore if available
    if let Some(time_store) = TIME_STORE.get() {
        let domain_metric: crate::domain::memory::TimeMetric = payload.clone().into();
        let result = time_store
            .save_time_metric(&domain_metric, &workspace_id)
            .await;
        match result {
            Ok(()) => {
                return Json(TimeMetricResponse {
                    status: "saved".to_string(),
                    metric_type: payload.metric_type,
                    agent_id: payload.agent_id,
                });
            }
            Err(e) => {
                tracing::warn!("TimeMetricsStore save error: {}", e);
            }
        }
    }

    Json(TimeMetricResponse {
        status: "ok".to_string(),
        metric_type: payload.metric_type,
        agent_id: payload.agent_id,
    })
}

// ─── Session Sync Check Endpoint ────────────────────────────────────────────

#[derive(Debug, Serialize)]
pub struct SyncCheckResponse {
    pub status: String,
    pub lag_ms: u64,
    pub save_ok_rate: f64,
    pub match_score: f64,
    pub active_agents: u64,
    pub timestamp_ms: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub alerts: Vec<String>,
}

/// Sync check handler.
pub async fn sync_check_handler() -> Json<SyncCheckResponse> {
    // Return cached sync check results from the SessionSyncTask cron.
    let result = get_last_sync_result();

    Json(SyncCheckResponse {
        status: result.status,
        lag_ms: result.lag_ms,
        save_ok_rate: result.save_ok_rate,
        match_score: result.match_score,
        active_agents: result.active_agents,
        timestamp_ms: result.timestamp_ms,
        alerts: result.alerts,
    })
}

// ─── Enterprise Plugin Endpoints ────────────────────────────────────────────
// These endpoints are only available when the "enterprise" feature is enabled

#[cfg(feature = "enterprise")]
#[derive(Debug, Serialize)]
pub struct PluginsHealthResponse {
    pub status: String,
    pub plugins: Vec<PluginHealthStatus>,
}

#[cfg(feature = "enterprise")]
#[derive(Debug, Serialize)]
pub struct PluginHealthStatus {
    pub name: String,
    pub version: String,
    pub healthy: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[cfg(feature = "enterprise")]
#[derive(Debug, Deserialize)]
pub struct PluginSyncRequest {
    pub direction: String, // "push", "pull", or "both"
}

#[cfg(feature = "enterprise")]
#[derive(Debug, Serialize)]
pub struct PluginSyncResponse {
    pub status: String,
    pub results: Vec<PluginSyncResult>,
}

#[cfg(feature = "enterprise")]
#[derive(Debug, Serialize)]
pub struct PluginSyncResult {
    pub plugin_name: String,
    pub success: bool,
    pub items_synced: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Plugin registry singleton (lazy-initialized)
#[cfg(feature = "enterprise")]
static PLUGIN_REGISTRY: std::sync::OnceLock<
    std::sync::Arc<tokio::sync::RwLock<crate::adapters::inbound::http::plugins::PluginRegistry>>,
> = std::sync::OnceLock::new();

/// Initialize the plugin registry (currently no plugins auto-registered)
#[cfg(feature = "enterprise")]
pub fn init_plugin_registry() {
    use crate::adapters::inbound::http::plugins::PluginRegistry;

    let registry = PluginRegistry::new();

    tracing::debug!("Plugin registry initialized (no auto-registered plugins)");

    let registry_arc = std::sync::Arc::new(tokio::sync::RwLock::new(registry));
    if PLUGIN_REGISTRY.set(registry_arc).is_err() {
        tracing::error!("Plugin registry already initialized");
    }
}

// ─── Maintenance API ──────────────────────────────────────────────────────

use crate::codebase::connection_manager::ConnectionManager;
use crate::memory::sqlite_vec_store::{VecSqliteMemoryStore, VecSqliteStoreConfig};

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ReindexMaintenanceRequest {
    #[serde(default = "default_dry_run")]
    pub dry_run: bool,
    pub limit: Option<usize>,
}

fn default_dry_run() -> bool {
    true
}

#[derive(Debug, Serialize)]
pub struct ReindexMaintenanceResponse {
    pub status: String,
    pub dry_run: bool,
    pub null_embeddings_count: usize,
    pub processed_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_applied: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct ReindexStatusResponse {
    pub status: String,
    pub is_running: bool,
    pub total_records: usize,
    pub processed_count: usize,
    pub success_count: usize,
    pub failed_count: usize,
}

/// GET /v1/maintenance/reindex-embeddings — query reindexing status and progress.
pub async fn maintenance_reindex_status_handler() -> impl axum::response::IntoResponse {
    use crate::memory::sqlite_vec_store::schema_impl::*;
    use std::sync::atomic::Ordering;

    Json(ReindexStatusResponse {
        status: "ok".to_string(),
        is_running: REINDEX_RUNNING.load(Ordering::SeqCst),
        total_records: REINDEX_TOTAL.load(Ordering::SeqCst),
        processed_count: REINDEX_PROCESSED.load(Ordering::SeqCst),
        success_count: REINDEX_SUCCESS.load(Ordering::SeqCst),
        failed_count: REINDEX_FAILED.load(Ordering::SeqCst),
    })
}

/// POST /v1/maintenance/reindex-embeddings — trigger reindexing of memories lacking embeddings.
pub async fn maintenance_reindex_handler(
    Json(payload): Json<ReindexMaintenanceRequest>,
) -> impl axum::response::IntoResponse {
    use crate::memory::sqlite_vec_store::schema_impl::REINDEX_RUNNING;
    use std::sync::atomic::Ordering;

    let (effective_limit, limit_applied) = match payload.limit {
        Some(lim) => (Some(lim), None),
        None => (Some(500), Some(500)),
    };

    if !payload.dry_run && REINDEX_RUNNING.swap(true, Ordering::SeqCst) {
        return (
            axum::http::StatusCode::CONFLICT,
            Json(serde_json::json!({ "status": "already_running" })),
        )
            .into_response();
    }

    let shared_vec_store =
        get_memory_store().and_then(|s| s.as_any().downcast_ref::<VecSqliteMemoryStore>().cloned());
    let store_res = match shared_vec_store {
        Some(store) => Ok(store),
        None => VecSqliteMemoryStore::new(VecSqliteStoreConfig::from_env()).await,
    };

    match store_res {
        Ok(store) => {
            let project_id_c = store.connection_project_id().to_string();
            let count_res: anyhow::Result<usize> = ConnectionManager::global()
                .with_conn(&project_id_c, move |conn| {
                    let count: usize = conn.query_row(
                        "SELECT COUNT(*) FROM memory_records WHERE embedding IS NULL",
                        [],
                        |row| row.get(0),
                    )?;
                    Ok(count)
                })
                .await;

            let null_count = count_res.unwrap_or(0);

            if payload.dry_run {
                Json(ReindexMaintenanceResponse {
                    status: "ok".to_string(),
                    dry_run: true,
                    null_embeddings_count: null_count,
                    processed_count: 0,
                    limit_applied,
                })
                .into_response()
            } else {
                // Spawn the background reindexing task!
                tokio::spawn(async move {
                    tracing::info!(
                        "Starting triggered background reindexing (limit: {:?})...",
                        effective_limit
                    );
                    match store
                        .reindex_null_embeddings_background_with_limit(effective_limit)
                        .await
                    {
                        Ok(success_count) => {
                            tracing::info!(
                                "Triggered background reindexing completed. Success count: {}",
                                success_count
                            );
                        }
                        Err(e) => {
                            tracing::error!("Triggered background reindexing failed: {}", e);
                        }
                    }
                });

                let processed_expected = effective_limit.unwrap_or(null_count).min(null_count);

                Json(ReindexMaintenanceResponse {
                    status: "reindexing_started".to_string(),
                    dry_run: false,
                    null_embeddings_count: null_count,
                    processed_count: processed_expected,
                    limit_applied,
                })
                .into_response()
            }
        }
        Err(e) => {
            if payload.dry_run {
                Json(ReindexMaintenanceResponse {
                    status: "ok".to_string(),
                    dry_run: true,
                    null_embeddings_count: 0,
                    processed_count: 0,
                    limit_applied,
                })
                .into_response()
            } else {
                REINDEX_RUNNING.store(false, Ordering::SeqCst);
                (
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Failed to initialize memory store for reindexing: {}", e),
                )
                    .into_response()
            }
        }
    }
}

// ─── Training Datasets API ─────────────────────────────────────────────────

#[cfg(feature = "data-commons")]
#[derive(Debug, Deserialize, Serialize, Clone, Default)]
pub struct TrainingExportRequest {
    /// Deterministic seed for reproducible splits.
    #[serde(default)]
    pub seed: u64,
    /// Fraction of records for the eval split (0.0..1.0).
    #[serde(default)]
    pub eval_ratio: f32,
    #[serde(default)]
    pub curated_only: Option<bool>,
    pub limit: Option<usize>,
}

#[cfg(feature = "data-commons")]
#[derive(Debug, Serialize)]
pub struct TrainingExportResponse {
    pub manifest: serde_json::Value,
    pub train_count: usize,
    pub eval_count: usize,
    pub audit: TrainingAuditDto,
}

#[cfg(feature = "data-commons")]
#[derive(Debug, Serialize)]
pub struct TrainingAuditDto {
    pub total_records_found: usize,
    pub included_records: usize,
    pub excluded_no_consent: usize,
    pub excluded_revoked: usize,
}

/// POST /v1/training/export — generate a training bundle from telemetry data or curated items.
#[cfg(feature = "data-commons")]
pub async fn training_export_handler(
    Json(payload): Json<TrainingExportRequest>,
) -> impl axum::response::IntoResponse {
    if payload.curated_only.unwrap_or(false) {
        let queue = crate::curation::CurationQueue::load().unwrap_or_default();
        let mut approved_items = queue.curated_dataset();

        if payload.seed > 0 || payload.eval_ratio > 0.0 {
            use rand::seq::SliceRandom;
            use rand::SeedableRng;
            let mut rng = rand_chacha::ChaCha8Rng::seed_from_u64(payload.seed);
            approved_items.shuffle(&mut rng);
        }

        if let Some(limit) = payload.limit {
            approved_items.truncate(limit);
        }

        // Local-training policy, the same exclusion the training router applies: revoked
        // and private items never leave the node.
        let policy = crate::data_commons::egress::EgressGrant::local_training(
            crate::data_commons::privacy::PrivacyLevel::P2,
        )
        .policy();
        let redactor = crate::security::redaction::RedactionEngine::default();
        let mut lines = Vec::new();

        for item in approved_items {
            let metadata = serde_json::from_str::<serde_json::Value>(&item.content_ref)
                .ok()
                .and_then(|v| v.get("metadata").cloned())
                .unwrap_or(serde_json::Value::Null);
            if crate::data_commons::egress::exclusion_for(policy, &metadata, None).is_some() {
                continue;
            }
            let redacted = redactor.redact(&item.content_ref);
            let obj = if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&redacted) {
                parsed
            } else {
                serde_json::json!({
                    "text": redacted,
                    "id": item.id,
                    "clearance": item.proposed_clearance
                })
            };
            if let Ok(line_str) = serde_json::to_string(&obj) {
                lines.push(line_str);
            }
        }

        let body_str = if lines.is_empty() {
            String::new()
        } else {
            lines.join("\n") + "\n"
        };

        return axum::response::Response::builder()
            .header("content-type", "application/x-ndjson")
            .body(axum::body::Body::from(body_str))
            .unwrap_or_else(|e| {
                (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
            });
    }

    let db_path = std::path::PathBuf::from(
        std::env::var("XAVIER_TELEMETRY_DB_PATH")
            .unwrap_or_else(|_| ".xavier/telemetry.db".to_string()),
    );

    if !db_path.exists() {
        return (
            axum::http::StatusCode::NOT_FOUND,
            format!("Telemetry DB not found at {}", db_path.display()),
        )
            .into_response();
    }

    let exporter = crate::data_commons::training::TrainingExporter::new(&db_path);
    let grant = crate::data_commons::egress::EgressGrant::local_training(exporter.privacy_level);
    let bundle =
        match exporter.generate_bundle_with_grant(&grant, payload.seed, payload.eval_ratio, None) {
            Ok(b) => b,
            Err(e) => return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
        };

    let manifest = match serde_json::to_value(&bundle.manifest) {
        Ok(m) => m,
        Err(e) => {
            return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
        }
    };

    Json(TrainingExportResponse {
        manifest,
        train_count: bundle.train_split.len(),
        eval_count: bundle.eval_split.len(),
        audit: TrainingAuditDto {
            total_records_found: bundle.audit_summary.total_records_found,
            included_records: bundle.audit_summary.included_records,
            excluded_no_consent: bundle.audit_summary.excluded_records_no_consent,
            excluded_revoked: bundle.audit_summary.excluded_records_revoked,
        },
    })
    .into_response()
}

// ─── Espacio Runtime Endpoints ──────────────────────────────────────────────

/// Sub-router for Espacio runtime space operations (/api/v1/espacio/*)
pub fn espacio_routes<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route(
            "/spaces",
            post(espacio_create_handler).get(espacio_list_handler),
        )
        .route(
            "/spaces/{id}",
            get(espacio_get_handler).delete(espacio_delete_handler),
        )
        .route("/spaces/{id}/unlock", post(espacio_unlock_handler))
        .route(
            "/spaces/{id}/isolation/{other}",
            get(espacio_isolation_handler),
        )
}

/// 503 returned by every espacio route when the node runs without a
/// `SpaceManager` (`XAVIER_SPACES=off` or key init failed).
fn espacio_disabled() -> axum::response::Response {
    (
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({"status":"error","message":"espacio is disabled on this node"})),
    )
        .into_response()
}

/// Routes mounted in the PRODUCTION router under `/api/v1/espacio`.
///
/// `/admin/*` is root-only (see `ROOT_ONLY_PREFIXES`). `/spaces/{id}` serves
/// only the space's own `xsp_` token: the handler itself requires the
/// `SpaceAuth` the token middleware attaches (no other credential, scoped
/// `xav_` tokens included, can address a space through it).
pub fn espacio_production_routes<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    // The admin plane needs the ROOT credential marker (inserted only by the
    // root-token branch of `auth_middleware`), whatever role other
    // credentials (JWT, ephemeral session, xav_ token) claim.
    let admin = Router::new()
        .route(
            "/admin/spaces",
            post(espacio_admin_create_handler).get(espacio_admin_list_handler),
        )
        .route(
            "/admin/spaces/{id}",
            get(espacio_get_handler).delete(espacio_delete_handler),
        )
        .route("/spaces/{id}/unlock", post(espacio_unlock_handler))
        .route_layer(axum::middleware::from_fn(require_root_credential));
    Router::new()
        .merge(admin)
        .route(
            "/spaces/{id}",
            get(espacio_own_get_handler).delete(espacio_own_delete_handler),
        )
        .route(
            "/spaces/{id}/members",
            get(espacio_members_list_handler).post(espacio_members_add_handler),
        )
        .route(
            "/spaces/{id}/members/{node_id}",
            axum::routing::delete(espacio_members_remove_handler),
        )
        .route(
            "/spaces/{id}/members/{node_id}/token",
            post(espacio_members_token_handler),
        )
        .route(
            "/spaces/{id}/links",
            post(espacio_link_create_handler).get(espacio_link_list_handler),
        )
        .route(
            "/spaces/{id}/links/{link_id}",
            axum::routing::delete(espacio_link_revoke_handler),
        )
}

/// Who may manage the links of space `id` (the grantor): the node ROOT
/// credential, or the space's own `xsp_` token with the Admin role. Every
/// other credential, including a space token of another space, is refused.
fn may_manage_links(
    root: &Option<axum::extract::Extension<RootCredential>>,
    auth: &Option<axum::extract::Extension<crate::espacio::SpaceAuth>>,
    id: &str,
) -> bool {
    match auth {
        Some(a) => {
            a.0.space_id == id
                && crate::espacio::permissions::can(
                    a.0.role,
                    crate::espacio::permissions::SpaceAction::Admin,
                )
        }
        None => root.is_some(),
    }
}

fn may_manage_members(
    root: &Option<axum::extract::Extension<RootCredential>>,
    auth: &Option<axum::extract::Extension<crate::espacio::SpaceAuth>>,
    id: &str,
) -> bool {
    match auth {
        Some(a) => {
            a.0.space_id == id
                && crate::espacio::permissions::can(
                    a.0.role,
                    crate::espacio::permissions::SpaceAction::ManageMembers,
                )
        }
        None => root.is_some(),
    }
}

/// Body of `POST /spaces/{id}/members`.
#[derive(serde::Deserialize)]
pub struct AddMemberBody {
    pub node_id: String,
    pub role: crate::espacio::SpaceRole,
}

/// Body of `POST /spaces/{id}/links`: `{id}` grants `target_space` read access
/// to its memory (one way).
#[derive(serde::Deserialize)]
pub struct CreateLinkRequest {
    pub target_space: String,
    #[serde(default)]
    pub namespace: Option<String>,
    #[serde(default)]
    pub path_prefix: Option<String>,
    #[serde(default)]
    pub expires_at: Option<jiff::Timestamp>,
}

/// GET /api/v1/espacio/spaces/{id}/members
pub async fn espacio_members_list_handler(
    extension: Option<axum::extract::Extension<Arc<crate::espacio::SpaceManager>>>,
    root: Option<axum::extract::Extension<RootCredential>>,
    auth: Option<axum::extract::Extension<crate::espacio::SpaceAuth>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> axum::response::Response {
    let can_read = match &auth {
        Some(a) => {
            a.0.space_id == id
                && crate::espacio::permissions::can(
                    a.0.role,
                    crate::espacio::permissions::SpaceAction::Read,
                )
        }
        None => root.is_some(),
    };
    if !can_read {
        return espacio_forbidden();
    }
    let Some(manager) = extension.map(|e| e.0).or_else(get_space_manager) else {
        return espacio_disabled();
    };
    match run_blocking(async move { manager.members(&id).await }).await {
        Some(Ok(members)) => {
            Json(serde_json::json!({ "status": "ok", "members": members })).into_response()
        }
        Some(Err(err)) => espacio_error_response(err),
        None => espacio_join_error(),
    }
}

/// POST /api/v1/espacio/spaces/{id}/members
pub async fn espacio_members_add_handler(
    extension: Option<axum::extract::Extension<Arc<crate::espacio::SpaceManager>>>,
    root: Option<axum::extract::Extension<RootCredential>>,
    auth: Option<axum::extract::Extension<crate::espacio::SpaceAuth>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<AddMemberBody>,
) -> axum::response::Response {
    if !may_manage_members(&root, &auth, &id) {
        return espacio_forbidden();
    }
    let is_admin = root.is_some()
        || auth
            .as_ref()
            .is_some_and(|a| a.0.role == crate::espacio::SpaceRole::Admin);
    // Only Admin can grant Admin role
    if req.role == crate::espacio::SpaceRole::Admin && !is_admin {
        return espacio_forbidden();
    }
    let Some(manager) = extension.map(|e| e.0).or_else(get_space_manager) else {
        return espacio_disabled();
    };
    if !is_admin {
        let sid = id.clone();
        let target_node = req.node_id.clone();
        let mgr = manager.clone();
        let existing = run_blocking(async move {
            mgr.members(&sid)
                .await
                .map(|m| m.into_iter().find(|x| x.node_id == target_node))
        })
        .await;
        if let Some(Ok(Some(m))) = existing {
            if m.role == crate::espacio::SpaceRole::Admin {
                return espacio_forbidden();
            }
        }
    }
    match run_blocking(async move { manager.add_member(&id, &req.node_id, req.role).await }).await {
        Some(Ok(membership)) => (
            axum::http::StatusCode::CREATED,
            Json(serde_json::json!({ "status": "ok", "member": membership })),
        )
            .into_response(),
        Some(Err(err)) => espacio_error_response(err),
        None => espacio_join_error(),
    }
}

/// DELETE /api/v1/espacio/spaces/{id}/members/{node_id}
pub async fn espacio_members_remove_handler(
    extension: Option<axum::extract::Extension<Arc<crate::espacio::SpaceManager>>>,
    root: Option<axum::extract::Extension<RootCredential>>,
    auth: Option<axum::extract::Extension<crate::espacio::SpaceAuth>>,
    axum::extract::Path((id, node_id)): axum::extract::Path<(String, String)>,
) -> axum::response::Response {
    if !may_manage_members(&root, &auth, &id) {
        return espacio_forbidden();
    }
    let Some(manager) = extension.map(|e| e.0).or_else(get_space_manager) else {
        return espacio_disabled();
    };
    let is_admin = root.is_some()
        || auth
            .as_ref()
            .is_some_and(|a| a.0.role == crate::espacio::SpaceRole::Admin);
    if !is_admin {
        let sid = id.clone();
        let target_node = node_id.clone();
        let mgr = manager.clone();
        let existing = run_blocking(async move {
            mgr.members(&sid)
                .await
                .map(|m| m.into_iter().find(|x| x.node_id == target_node))
        })
        .await;
        if let Some(Ok(Some(m))) = existing {
            if m.role == crate::espacio::SpaceRole::Admin {
                return espacio_forbidden();
            }
        }
    }
    match run_blocking(async move { manager.remove_member(&id, &node_id).await }).await {
        Some(Ok(true)) => Json(serde_json::json!({"status":"ok"})).into_response(),
        Some(Ok(false)) => (
            axum::http::StatusCode::NOT_FOUND,
            Json(serde_json::json!({"status":"error","message":"member not found"})),
        )
            .into_response(),
        Some(Err(err)) => espacio_error_response(err),
        None => espacio_join_error(),
    }
}

/// POST /api/v1/espacio/spaces/{id}/members/{node_id}/token
pub async fn espacio_members_token_handler(
    extension: Option<axum::extract::Extension<Arc<crate::espacio::SpaceManager>>>,
    root: Option<axum::extract::Extension<RootCredential>>,
    auth: Option<axum::extract::Extension<crate::espacio::SpaceAuth>>,
    axum::extract::Path((id, node_id)): axum::extract::Path<(String, String)>,
) -> axum::response::Response {
    let is_admin = match &auth {
        Some(a) => a.0.space_id == id && a.0.role == crate::espacio::SpaceRole::Admin,
        None => root.is_some(),
    };
    if !is_admin {
        return espacio_forbidden();
    }
    let Some(manager) = extension.map(|e| e.0).or_else(get_space_manager) else {
        return espacio_disabled();
    };

    let sid = id.clone();
    let nid = node_id.clone();
    let mgr = manager.clone();
    let member_role = match run_blocking(async move {
        mgr.members(&sid)
            .await
            .map(|m| m.into_iter().find(|x| x.node_id == nid).map(|m| m.role))
    })
    .await
    {
        Some(Ok(Some(r))) => r,
        Some(Ok(None)) => {
            return (
                axum::http::StatusCode::NOT_FOUND,
                Json(serde_json::json!({"status":"error","message":"member not found"})),
            )
                .into_response();
        }
        Some(Err(err)) => return espacio_error_response(err),
        None => return espacio_join_error(),
    };

    match run_blocking(async move {
        let store = manager.stores().get(&id)?;
        store.issue_token(&id, &node_id, member_role, None)
    })
    .await
    {
        Some(Ok(issued)) => (
            axum::http::StatusCode::CREATED,
            Json(serde_json::json!({
                "status": "ok",
                "token": issued.raw,
                "note": "token is shown once; store it now."
            })),
        )
            .into_response(),
        Some(Err(err)) => espacio_error_response(err),
        None => espacio_join_error(),
    }
}

/// POST /api/v1/espacio/spaces/{id}/links
pub async fn espacio_link_create_handler(
    extension: Option<axum::extract::Extension<Arc<crate::espacio::SpaceManager>>>,
    root: Option<axum::extract::Extension<RootCredential>>,
    auth: Option<axum::extract::Extension<crate::espacio::SpaceAuth>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<CreateLinkRequest>,
) -> axum::response::Response {
    if !may_manage_links(&root, &auth, &id) {
        return espacio_forbidden();
    }
    let Some(manager) = extension.map(|e| e.0).or_else(get_space_manager) else {
        return espacio_disabled();
    };
    if req.target_space == id {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"status":"error","message":"a space cannot link to itself"})),
        )
            .into_response();
    }
    match run_blocking(async move {
        crate::espacio::create_link(
            &manager,
            &id,
            &req.target_space,
            req.namespace,
            req.path_prefix,
            req.expires_at,
        )
        .await
    })
    .await
    {
        Some(Ok(link)) => (
            axum::http::StatusCode::CREATED,
            Json(serde_json::json!({"status":"ok","link":link})),
        )
            .into_response(),
        Some(Err(err)) => espacio_error_response(err),
        None => espacio_join_error(),
    }
}

/// GET /api/v1/espacio/spaces/{id}/links
pub async fn espacio_link_list_handler(
    extension: Option<axum::extract::Extension<Arc<crate::espacio::SpaceManager>>>,
    root: Option<axum::extract::Extension<RootCredential>>,
    auth: Option<axum::extract::Extension<crate::espacio::SpaceAuth>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> axum::response::Response {
    if !may_manage_links(&root, &auth, &id) {
        return espacio_forbidden();
    }
    let Some(manager) = extension.map(|e| e.0).or_else(get_space_manager) else {
        return espacio_disabled();
    };
    match run_blocking(async move {
        manager.get(&id).await?;
        manager.stores().get(&id)?.list_links()
    })
    .await
    {
        Some(Ok(links)) => Json(serde_json::json!({"status":"ok","links":links})).into_response(),
        Some(Err(err)) => espacio_error_response(err),
        None => espacio_join_error(),
    }
}

/// DELETE /api/v1/espacio/spaces/{id}/links/{link_id} - revoke (the row is
/// kept, marked revoked).
pub async fn espacio_link_revoke_handler(
    extension: Option<axum::extract::Extension<Arc<crate::espacio::SpaceManager>>>,
    root: Option<axum::extract::Extension<RootCredential>>,
    auth: Option<axum::extract::Extension<crate::espacio::SpaceAuth>>,
    axum::extract::Path((id, link_id)): axum::extract::Path<(String, String)>,
) -> axum::response::Response {
    if !may_manage_links(&root, &auth, &id) {
        return espacio_forbidden();
    }
    let Some(manager) = extension.map(|e| e.0).or_else(get_space_manager) else {
        return espacio_disabled();
    };
    match run_blocking(async move {
        manager.get(&id).await?;
        manager.stores().get(&id)?.revoke_link(&link_id)
    })
    .await
    {
        Some(Ok(true)) => Json(serde_json::json!({"status":"ok"})).into_response(),
        Some(Ok(false)) => (
            axum::http::StatusCode::NOT_FOUND,
            Json(serde_json::json!({"status":"error","message":"link not found"})),
        )
            .into_response(),
        Some(Err(err)) => espacio_error_response(err),
        None => espacio_join_error(),
    }
}

/// Marker request extension: the request authenticated with the node's ROOT
/// token. Inserted by `auth_middleware` in the root branch and nowhere else.
#[derive(Clone, Copy, Debug)]
pub struct RootCredential;

async fn require_root_credential(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if req.extensions().get::<RootCredential>().is_none() {
        return espacio_forbidden();
    }
    next.run(req).await
}

/// Run async manager work that does blocking store/keys/fs calls on the
/// blocking pool, not on an async worker.
async fn run_blocking<T, F>(fut: F) -> Option<T>
where
    T: Send + 'static,
    F: std::future::Future<Output = T> + Send + 'static,
{
    let handle = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || handle.block_on(fut))
        .await
        .ok()
}

fn espacio_join_error() -> axum::response::Response {
    (
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({"status":"error","message":"internal error"})),
    )
        .into_response()
}

/// `?confirm={space_id}` guard for deletes.
#[derive(serde::Deserialize, Default)]
pub struct DeleteSpaceQuery {
    confirm: Option<String>,
}

/// True when the request carries a space token for exactly `id`.
fn is_own_space(
    auth: &Option<axum::extract::Extension<crate::espacio::SpaceAuth>>,
    id: &str,
) -> bool {
    auth.as_ref().is_some_and(|a| a.0.space_id == id)
}

fn espacio_forbidden() -> axum::response::Response {
    (
        axum::http::StatusCode::FORBIDDEN,
        Json(serde_json::json!({"status":"error","message":"Forbidden"})),
    )
        .into_response()
}

/// GET /api/v1/espacio/spaces/{id} for the space's own token.
pub async fn espacio_own_get_handler(
    extension: Option<axum::extract::Extension<Arc<crate::espacio::SpaceManager>>>,
    auth: Option<axum::extract::Extension<crate::espacio::SpaceAuth>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> axum::response::Response {
    if !is_own_space(&auth, &id) {
        return espacio_forbidden();
    }
    espacio_get_handler(extension, axum::extract::Path(id)).await
}

/// DELETE /api/v1/espacio/spaces/{id} for the space's own admin token.
pub async fn espacio_own_delete_handler(
    extension: Option<axum::extract::Extension<Arc<crate::espacio::SpaceManager>>>,
    auth: Option<axum::extract::Extension<crate::espacio::SpaceAuth>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    query: axum::extract::Query<DeleteSpaceQuery>,
) -> axum::response::Response {
    let allowed = auth.as_ref().is_some_and(|a| {
        a.0.space_id == id && crate::espacio::can(a.0.role, crate::espacio::SpaceAction::Admin)
    });
    if !allowed {
        return espacio_forbidden();
    }
    espacio_delete_handler(extension, axum::extract::Path(id), query).await
}

/// POST /api/v1/espacio/admin/spaces - root creates a space. The response
/// carries the one-time owner `xsp_` token and the one-time recovery code;
/// neither is stored in clear nor logged.
pub async fn espacio_admin_create_handler(
    extension: Option<axum::extract::Extension<Arc<crate::espacio::SpaceManager>>>,
    Json(payload): Json<crate::espacio::CreateSpaceRequest>,
) -> axum::response::Response {
    use axum::http::StatusCode;
    let Some(manager) = extension.map(|e| e.0).or_else(get_space_manager) else {
        return espacio_disabled();
    };
    let id = payload.id.clone();
    let owner = payload.owner_node.clone();
    let opts = crate::espacio::KeyOptions {
        mode: payload
            .unlock_mode
            .unwrap_or(crate::espacio::UnlockMode::NodeUnlock),
        password: payload.password,
        encrypt_records: payload.encrypt_records.unwrap_or(true),
        protocol: payload.protocol,
    };
    let work = {
        let manager = manager.clone();
        async move {
            let (info, recovery) = manager
                .create_with_keys(
                    payload.id,
                    payload.name,
                    payload.description,
                    payload.owner_node,
                    payload.is_public,
                    opts,
                )
                .await?;
            let issued = manager
                .stores()
                .get(&id)
                .and_then(|s| s.issue_token(&id, &owner, crate::espacio::SpaceRole::Admin, None));
            match issued {
                Ok(t) => Ok((info, recovery, t.raw)),
                Err(err) => {
                    let _ = manager.delete(&id).await;
                    Err(err)
                }
            }
        }
    };
    let (info, recovery, token) = match run_blocking(work).await {
        Some(Ok(v)) => v,
        Some(Err(err)) => return espacio_error_response(err),
        None => return espacio_join_error(),
    };
    let mut body = serde_json::to_value(&info).unwrap_or_default();
    if let Some(obj) = body.as_object_mut() {
        obj.insert("owner_token".into(), token.into());
        obj.insert(
            "recovery_code".into(),
            recovery
                .map(|c| serde_json::Value::String(c.expose().to_string()))
                .unwrap_or(serde_json::Value::Null),
        );
        obj.insert(
            "note".into(),
            "owner_token and recovery_code are shown once; store them now. The recovery \
             code also unlocks a node_unlock space whose node key is lost (for example \
             when a backup is restored on another node)"
                .into(),
        );
    }
    (
        StatusCode::CREATED,
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(body),
    )
        .into_response()
}

fn espacio_error_response(err: anyhow::Error) -> axum::response::Response {
    use crate::espacio::SpaceError;
    use axum::http::StatusCode;
    let status = match err.downcast_ref::<SpaceError>() {
        Some(SpaceError::AlreadyExists(_)) => StatusCode::CONFLICT,
        Some(SpaceError::InvalidId(_) | SpaceError::InvalidProtocol(_)) => StatusCode::BAD_REQUEST,
        Some(SpaceError::NotFound(_)) => StatusCode::NOT_FOUND,
        _ => match err.downcast_ref::<crate::espacio::manager::MembersCapReached>() {
            Some(_) => StatusCode::CONFLICT,
            _ => match err.downcast_ref::<crate::espacio::KeysError>() {
                Some(crate::espacio::KeysError::WeakPassword(_)) => StatusCode::BAD_REQUEST,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            },
        },
    };
    (
        status,
        crate::adapters::inbound::http::handlers::error_json(err),
    )
        .into_response()
}

/// POST /api/v1/espacio/spaces - create a new space
pub async fn espacio_create_handler(
    extension: Option<axum::extract::Extension<Arc<crate::espacio::SpaceManager>>>,
    Json(payload): Json<crate::espacio::CreateSpaceRequest>,
) -> axum::response::Response {
    use axum::http::StatusCode;
    let Some(manager) = extension.map(|e| e.0).or_else(get_space_manager) else {
        return espacio_disabled();
    };
    match manager
        .create(
            payload.id,
            payload.name,
            payload.description,
            payload.owner_node,
            payload.is_public,
        )
        .await
    {
        Ok(info) => (
            StatusCode::CREATED,
            Json(serde_json::to_value(info).unwrap_or_default()),
        )
            .into_response(),
        Err(err) => {
            if let Some(space_err) = err.downcast_ref::<crate::espacio::SpaceError>() {
                match space_err {
                    crate::espacio::SpaceError::AlreadyExists(_) => (
                        StatusCode::CONFLICT,
                        crate::adapters::inbound::http::handlers::error_json(space_err),
                    )
                        .into_response(),
                    crate::espacio::SpaceError::InvalidId(_)
                    | crate::espacio::SpaceError::InvalidProtocol(_) => (
                        StatusCode::BAD_REQUEST,
                        crate::adapters::inbound::http::handlers::error_json(space_err),
                    )
                        .into_response(),
                    crate::espacio::SpaceError::NotFound(_) => (
                        StatusCode::NOT_FOUND,
                        crate::adapters::inbound::http::handlers::error_json(space_err),
                    )
                        .into_response(),
                    crate::espacio::SpaceError::Storage(_) => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        crate::adapters::inbound::http::handlers::error_json(space_err),
                    )
                        .into_response(),
                }
            } else {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    crate::adapters::inbound::http::handlers::error_json(err),
                )
                    .into_response()
            }
        }
    }
}

/// GET /api/v1/espacio/spaces - list all spaces
pub async fn espacio_list_handler(
    extension: Option<axum::extract::Extension<Arc<crate::espacio::SpaceManager>>>,
) -> axum::response::Response {
    let Some(manager) = extension.map(|e| e.0).or_else(get_space_manager) else {
        return espacio_disabled();
    };
    match run_blocking(async move { manager.list().await }).await {
        Some(spaces) => Json(spaces).into_response(),
        None => espacio_join_error(),
    }
}

/// `?adoptable=true` on the admin list.
#[derive(serde::Deserialize, Default)]
pub struct AdminListQuery {
    #[serde(default)]
    adoptable: bool,
}

/// GET /api/v1/espacio/admin/spaces - root lists every space. The body is the
/// plain array of spaces (unchanged). With `?adoptable=true` it is an object
/// `{"spaces": [...], "default": {...}|null, "adoptable": [...]}`: `default`
/// is the legacy workspace recorded by reference, `adoptable` the legacy
/// `*.sqlite` files that could become spaces later (listing only; there is no
/// adopt action and nothing is moved).
pub async fn espacio_admin_list_handler(
    extension: Option<axum::extract::Extension<Arc<crate::espacio::SpaceManager>>>,
    axum::extract::Query(query): axum::extract::Query<AdminListQuery>,
) -> axum::response::Response {
    let Some(manager) = extension.map(|e| e.0).or_else(get_space_manager) else {
        return espacio_disabled();
    };
    let adoptable = query.adoptable;
    let out = run_blocking(async move {
        let spaces = manager.list().await;
        if !adoptable {
            return serde_json::to_value(spaces).unwrap_or_default();
        }
        serde_json::json!({
            "spaces": spaces,
            "default": manager.legacy(),
            "adoptable": manager.adoptable(),
        })
    })
    .await;
    match out {
        Some(body) => Json(body).into_response(),
        None => espacio_join_error(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnlockSpaceMode {
    Node,
    Password,
    Recovery,
}

#[derive(Deserialize)]
pub struct UnlockSpaceRequest {
    pub mode: UnlockSpaceMode,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub recovery_code: Option<String>,
}

impl std::fmt::Debug for UnlockSpaceRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UnlockSpaceRequest")
            .field("mode", &self.mode)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field(
                "recovery_code",
                &self.recovery_code.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// POST /api/v1/espacio/spaces/{id}/unlock - unlock a space in the daemon space manager key ring
pub async fn espacio_unlock_handler(
    extension: Option<axum::extract::Extension<Arc<crate::espacio::SpaceManager>>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(payload): Json<UnlockSpaceRequest>,
) -> axum::response::Response {
    use axum::http::StatusCode;
    let Some(manager) = extension.map(|e| e.0).or_else(get_space_manager) else {
        return espacio_disabled();
    };

    if manager.get(&id).await.is_err() {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({
                "status": "error",
                "message": format!("Space '{}' not found", id)
            })),
        )
            .into_response();
    }

    let Some(ring) = manager.key_ring() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "status": "error",
                "message": "Key ring is not available"
            })),
        )
            .into_response();
    };

    if !ring.has_keys(&id) {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({
                "status": "error",
                "message": format!("Space '{}' has no keystore", id)
            })),
        )
            .into_response();
    }

    let res = match payload.mode {
        UnlockSpaceMode::Node => {
            let ring_clone = ring.clone();
            let id_clone = id.clone();
            let outcome = run_blocking(async move { ring_clone.unlock_with_node(&id_clone) }).await;
            match outcome {
                Some(Ok(_)) => Ok(()),
                Some(Err(e)) => {
                    if let Some(crate::espacio::KeysError::AuthFailed) =
                        e.downcast_ref::<crate::espacio::KeysError>()
                    {
                        Err((
                            StatusCode::UNAUTHORIZED,
                            "Unlock failed: node key mismatch".to_string(),
                        ))
                    } else if let Some(crate::espacio::KeysError::NoWrapper(_)) =
                        e.downcast_ref::<crate::espacio::KeysError>()
                    {
                        Err((
                            StatusCode::BAD_REQUEST,
                            "Space does not support node unlock mode".to_string(),
                        ))
                    } else {
                        Err((StatusCode::BAD_REQUEST, format!("Unlock failed: {e}")))
                    }
                }
                None => Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Blocking task failure".to_string(),
                )),
            }
        }
        UnlockSpaceMode::Password => {
            let Some(pw) = payload.password else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "status": "error",
                        "message": "Password is required for password unlock mode"
                    })),
                )
                    .into_response();
            };
            let ring_clone = ring.clone();
            let id_clone = id.clone();
            let outcome =
                run_blocking(async move { ring_clone.unlock_with_password(&id_clone, &pw) }).await;
            match outcome {
                Some(Ok(_)) => Ok(()),
                Some(Err(e)) => {
                    if let Some(crate::espacio::KeysError::AuthFailed) =
                        e.downcast_ref::<crate::espacio::KeysError>()
                    {
                        Err((StatusCode::UNAUTHORIZED, "wrong password".to_string()))
                    } else if let Some(crate::espacio::KeysError::NoWrapper(_)) =
                        e.downcast_ref::<crate::espacio::KeysError>()
                    {
                        Err((
                            StatusCode::BAD_REQUEST,
                            "Space has no password unlock wrapper".to_string(),
                        ))
                    } else {
                        Err((StatusCode::BAD_REQUEST, format!("Unlock failed: {e}")))
                    }
                }
                None => Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Blocking task failure".to_string(),
                )),
            }
        }
        UnlockSpaceMode::Recovery => {
            let Some(code) = payload.recovery_code else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "status": "error",
                        "message": "Recovery code is required for recovery unlock mode"
                    })),
                )
                    .into_response();
            };
            let ring_clone = ring.clone();
            let id_clone = id.clone();
            let outcome =
                run_blocking(async move { ring_clone.unlock_with_recovery(&id_clone, &code) })
                    .await;
            match outcome {
                Some(Ok(_)) => Ok(()),
                Some(Err(e)) => {
                    if let Some(
                        crate::espacio::KeysError::AuthFailed
                        | crate::espacio::KeysError::BadRecoveryCode,
                    ) = e.downcast_ref::<crate::espacio::KeysError>()
                    {
                        Err((
                            StatusCode::UNAUTHORIZED,
                            "invalid recovery code".to_string(),
                        ))
                    } else {
                        Err((StatusCode::BAD_REQUEST, format!("Unlock failed: {e}")))
                    }
                }
                None => Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Blocking task failure".to_string(),
                )),
            }
        }
    };

    match res {
        Ok(()) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "ok",
                "message": format!("Unlocked space {}", id)
            })),
        )
            .into_response(),
        Err((code, msg)) => (
            code,
            Json(serde_json::json!({
                "status": "error",
                "message": msg
            })),
        )
            .into_response(),
    }
}

/// GET /api/v1/espacio/spaces/{id} - get space details by ID
pub async fn espacio_get_handler(
    extension: Option<axum::extract::Extension<Arc<crate::espacio::SpaceManager>>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> axum::response::Response {
    use axum::http::StatusCode;
    let Some(manager) = extension.map(|e| e.0).or_else(get_space_manager) else {
        return espacio_disabled();
    };
    match manager.get(&id).await {
        Ok(info) => {
            let mut val = serde_json::to_value(info).unwrap_or_default();
            let is_locked = manager
                .key_ring()
                .map(|r| r.is_locked(&id))
                .unwrap_or(false);
            let member_count = manager.members(&id).await.ok().map(|m| m.len());
            let protocol = manager.protocol(&id).await;
            let retention_days = protocol.retention_days;
            if let Some(obj) = val.as_object_mut() {
                obj.insert("locked".to_string(), serde_json::json!(is_locked));
                obj.insert(
                    "status".to_string(),
                    serde_json::json!(if is_locked { "locked" } else { "unlocked" }),
                );
                obj.insert(
                    "member_count".to_string(),
                    serde_json::to_value(member_count).unwrap_or(serde_json::Value::Null),
                );
                obj.insert(
                    "retention_days".to_string(),
                    serde_json::to_value(retention_days).unwrap_or(serde_json::Value::Null),
                );
            }
            Json(val).into_response()
        }
        Err(err) => {
            if let Some(space_err) = err.downcast_ref::<crate::espacio::SpaceError>() {
                match space_err {
                    crate::espacio::SpaceError::NotFound(_) => (
                        StatusCode::NOT_FOUND,
                        crate::adapters::inbound::http::handlers::error_json(space_err),
                    )
                        .into_response(),
                    _ => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        crate::adapters::inbound::http::handlers::error_json(space_err),
                    )
                        .into_response(),
                }
            } else {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    crate::adapters::inbound::http::handlers::error_json(err),
                )
                    .into_response()
            }
        }
    }
}

/// DELETE /api/v1/espacio/spaces/{id}?confirm={id} - move a space to the
/// trash (`{spaces}/.trash/{id}-{unix_ts}`); nothing is removed from disk.
pub async fn espacio_delete_handler(
    extension: Option<axum::extract::Extension<Arc<crate::espacio::SpaceManager>>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    axum::extract::Query(query): axum::extract::Query<DeleteSpaceQuery>,
) -> axum::response::Response {
    use axum::http::StatusCode;
    let Some(manager) = extension.map(|e| e.0).or_else(get_space_manager) else {
        return espacio_disabled();
    };
    if query.confirm.as_deref() != Some(id.as_str()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "status": "error",
                "message": "deleting a space requires ?confirm={space_id}",
            })),
        )
            .into_response();
    }
    let target = id.clone();
    match run_blocking(async move { manager.delete(&target).await }).await {
        Some(Ok(())) => {
            // Drop the space's cached memory workspace (and its pooled
            // connections) so a re-created space never inherits it.
            crate::workspace::invalidate_space_workspace(&id).await;
            Json(serde_json::json!({
                "status": "ok",
                "message": format!("Space {} moved to trash", id),
                "id": id,
            }))
            .into_response()
        }
        Some(Err(err)) => espacio_error_response(err),
        None => espacio_join_error(),
    }
}

/// GET /api/v1/espacio/spaces/{id}/isolation/{other} - check if two spaces are isolated
pub async fn espacio_isolation_handler(
    extension: Option<axum::extract::Extension<Arc<crate::espacio::SpaceManager>>>,
    axum::extract::Path((id, other)): axum::extract::Path<(String, String)>,
) -> axum::response::Response {
    let Some(manager) = extension.map(|e| e.0).or_else(get_space_manager) else {
        return espacio_disabled();
    };
    let isolated = manager.are_isolated(&id, &other).await;
    Json(serde_json::json!({
        "space_a": id,
        "space_b": other,
        "isolated": isolated,
    }))
    .into_response()
}

// ─── Content Redaction API ─────────────────────────────────────────────────

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct RedactRequest {
    pub text: String,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct RedactResponse {
    pub redacted_text: String,
}

/// POST /v1/memories/redact - Redact PII / sensitive data from a text payload.
pub async fn memories_redact_handler(
    Json(payload): Json<RedactRequest>,
) -> impl axum::response::IntoResponse {
    let engine = crate::security::redaction::RedactionEngine::default();
    let redacted = engine.redact(&payload.text);
    Json(RedactResponse {
        redacted_text: redacted,
    })
}

/// Get the plugin registry (panics if not initialized)
#[cfg(feature = "enterprise")]
pub fn get_plugin_registry(
) -> std::sync::Arc<tokio::sync::RwLock<crate::adapters::inbound::http::plugins::PluginRegistry>> {
    PLUGIN_REGISTRY
        .get()
        .expect("Plugin registry not initialized. Call init_plugin_registry() at startup.")
        .clone()
}

#[cfg(feature = "enterprise")]
/// Plugins health handler.
pub async fn plugins_health_handler() -> Json<PluginsHealthResponse> {
    #[allow(unused_imports)]
    use crate::adapters::inbound::http::plugins::Plugin;

    let registry = get_plugin_registry();
    let registry = registry.read().await;

    let mut plugins = Vec::new();

    for plugin in registry.plugins() {
        let name = plugin.name().to_string();
        let version = plugin.version().to_string();

        // Run health check
        let health_result = plugin.health_check().await;
        let (healthy, error) = match health_result {
            Ok(()) => (true, None),
            Err(e) => (false, Some(e)),
        };

        plugins.push(PluginHealthStatus {
            name,
            version,
            healthy,
            error,
        });
    }

    let status = if plugins.iter().all(|p| p.healthy) {
        "healthy"
    } else if plugins.iter().any(|p| p.healthy) {
        "degraded"
    } else {
        "unhealthy"
    };

    Json(PluginsHealthResponse {
        status: status.to_string(),
        plugins,
    })
}

#[cfg(feature = "enterprise")]
/// Plugins sync handler.
pub async fn plugins_sync_handler(
    Json(payload): Json<PluginSyncRequest>,
) -> Json<PluginSyncResponse> {
    #[allow(unused_imports)]
    use crate::adapters::inbound::http::plugins::{Plugin, SyncDirection};

    let direction = match payload.direction.to_lowercase().as_str() {
        "push" => SyncDirection::Push,
        "pull" => SyncDirection::Pull,
        "both" => SyncDirection::Both,
        _ => {
            return Json(PluginSyncResponse {
                status: "error".to_string(),
                results: vec![],
            });
        }
    };

    let registry = get_plugin_registry();
    let registry = registry.read().await;

    let mut results = Vec::new();
    let mut any_success = false;
    let mut any_failure = false;

    for plugin in registry.plugins() {
        let plugin_name = plugin.name().to_string();

        match plugin.sync(direction).await {
            Ok(sync_result) => {
                if sync_result.success {
                    any_success = true;
                } else {
                    any_failure = true;
                }

                results.push(PluginSyncResult {
                    plugin_name,
                    success: sync_result.success,
                    items_synced: sync_result.items_synced,
                    error: sync_result.error,
                });
            }
            Err(e) => {
                any_failure = true;
                results.push(PluginSyncResult {
                    plugin_name,
                    success: false,
                    items_synced: 0,
                    error: Some(e),
                });
            }
        }
    }

    let status = if any_failure && !any_success {
        "error"
    } else if any_failure {
        "partial"
    } else {
        "success"
    };

    Json(PluginSyncResponse {
        status: status.to_string(),
        results,
    })
}

// ─── Mini-Experts Endpoints ─────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct MiniExpertInvokeRequest {
    pub name: String,
    pub prompt: String,
}

#[derive(Debug, Serialize)]
pub struct MiniExpertInvokeResponse {
    pub status: String,
    pub provider: String,
    pub endpoint: String,
    pub response: String,
}

/// Settings-driven configs (defaults when none configured).
fn settings_mini_experts() -> Vec<crate::settings::types::MiniExpertConfig> {
    let configs = XavierSettings::current().workspace.mini_experts;
    if configs.is_empty() {
        XavierSettings::default().workspace.mini_experts
    } else {
        configs
    }
}

/// Router over the SQLite registry (which imports the legacy JSON) plus settings.
fn mini_expert_provider_router(
    store: &crate::agents::mini_experts::ExpertStore,
    settings_configs: Vec<crate::settings::types::MiniExpertConfig>,
) -> crate::agents::provider_router::ProviderRouter {
    let legacy = crate::agents::mini_experts::MiniExpertRegistry::load_default();
    crate::agents::provider_router::ProviderRouter::from_expert_store(
        store,
        &legacy,
        settings_configs,
    )
}

/// GET /v1/agents/mini-experts — list configured mini-experts.
pub async fn mini_experts_list_handler() -> impl axum::response::IntoResponse {
    let store = crate::agents::mini_experts::ExpertStore::open_default();
    let router = match store {
        Ok(store) => mini_expert_provider_router(&store, settings_mini_experts()),
        Err(e) => {
            tracing::warn!("mini-expert store unavailable: {e}");
            crate::agents::provider_router::ProviderRouter::new(settings_mini_experts())
        }
    };
    Json(router.mini_experts().to_vec())
}

/// POST /v1/agents/mini-experts/invoke — invoke a mini-expert by name.
pub async fn mini_expert_invoke_handler(
    Json(payload): Json<MiniExpertInvokeRequest>,
) -> Result<Json<MiniExpertInvokeResponse>, (axum::http::StatusCode, String)> {
    let store = crate::agents::mini_experts::ExpertStore::open_default().map_err(|e| {
        (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("mini-expert store unavailable: {e}"),
        )
    })?;
    let router = mini_expert_provider_router(&store, settings_mini_experts());
    mini_expert_invoke_with(router, payload).await
}

async fn mini_expert_invoke_with(
    router: crate::agents::provider_router::ProviderRouter,
    payload: MiniExpertInvokeRequest,
) -> Result<Json<MiniExpertInvokeResponse>, (axum::http::StatusCode, String)> {
    let expert_config = router.route(&payload.name).ok_or_else(|| {
        (
            axum::http::StatusCode::NOT_FOUND,
            format!("Mini-expert '{}' not found", payload.name),
        )
    })?;

    let provider = expert_config.provider.clone();
    let endpoint = expert_config.endpoint.clone();

    let response = router
        .invoke(&payload.name, &payload.prompt)
        .await
        .map_err(|e| match e {
            crate::agents::provider_router::MiniExpertInvokeError::NotFound(name) => (
                axum::http::StatusCode::NOT_FOUND,
                format!("Mini-expert '{}' not found", name),
            ),
            crate::agents::provider_router::MiniExpertInvokeError::ModelNotInstalled { model } => (
                axum::http::StatusCode::NOT_FOUND,
                format!(
                    "Model '{}' not found in local provider. Please run: ollama pull {}",
                    model, model
                ),
            ),
            crate::agents::provider_router::MiniExpertInvokeError::ProviderError {
                name,
                status,
                details,
            } => (
                axum::http::StatusCode::BAD_GATEWAY,
                format!(
                    "Failed to invoke mini-expert '{}' (HTTP {}): {}",
                    name, status, details
                ),
            ),
            crate::agents::provider_router::MiniExpertInvokeError::NetworkError(err) => (
                axum::http::StatusCode::BAD_GATEWAY,
                format!("Network error invoking mini-expert: {}", err),
            ),
        })?;

    Ok(Json(MiniExpertInvokeResponse {
        status: "success".to_string(),
        provider,
        endpoint,
        response,
    }))
}

#[cfg(test)]
mod route_tests {
    use axum::{
        body::Body,
        http::{Method, Request, StatusCode},
    };
    use http_body_util::BodyExt;
    use tower::util::ServiceExt;

    use super::{create_router, create_router_with_agent_registry};
    use crate::coordination::SimpleAgentRegistry;

    /// Points `XAVIER_DATA_DIR` at a tempdir so registry-backed routes never touch
    /// the real node data; restores the previous value on drop.
    struct TempDataDir {
        _dir: tempfile::TempDir,
        prev: Option<std::ffi::OsString>,
    }

    impl TempDataDir {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let prev = std::env::var_os("XAVIER_DATA_DIR");
            std::env::set_var("XAVIER_DATA_DIR", dir.path());
            Self { _dir: dir, prev }
        }
    }

    impl Drop for TempDataDir {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => std::env::set_var("XAVIER_DATA_DIR", v),
                None => std::env::remove_var("XAVIER_DATA_DIR"),
            }
        }
    }

    fn post_request(uri: &str) -> Request<Body> {
        Request::builder()
            .uri(uri)
            .method(Method::POST)
            .body(Body::empty())
            .expect("build POST request")
    }

    #[tokio::test]
    async fn test_route_mini_expert_invoke_missing_expert_404() {
        let _data = TempDataDir::new();
        use axum::response::Response;
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        let req_body = serde_json::json!({
            "name": "nonexistent-expert",
            "prompt": "hello"
        });
        let response: Response = create_router()
            .oneshot(
                Request::builder()
                    .uri("/v1/agents/mini-experts/invoke")
                    .method(Method::POST)
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&req_body).unwrap()))
                    .unwrap(),
            )
            .await
            .expect("request should complete");

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let body = response
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        let err_msg = String::from_utf8_lossy(&body);
        assert!(err_msg.contains("not found"));
    }

    #[tokio::test]
    async fn test_route_mini_expert_invoke_missing_model_404() {
        let mut server = mockito::Server::new_async().await;
        let _mock = server
            .mock("POST", "/v1/chat/completions")
            .with_status(404)
            .with_body(r#"{"error":"model 'qwen3-4b' not found"}"#)
            .create_async()
            .await;

        let temp_dir =
            std::env::temp_dir().join(format!("xavier_test_route_mexp_{}", ulid::Ulid::new()));
        let db_file = temp_dir.join("mini_experts.json");
        let registry = crate::agents::mini_experts::MiniExpertRegistry::new(&db_file);
        registry
            .register(crate::agents::mini_experts::MiniExpertEntry {
                name: "test-qwen3-4b".to_string(),
                segment: "codebase/test".to_string(),
                language: "es".to_string(),
                clearance: 1,
                source_dataset: "ds1".to_string(),
                model_gguf_path: "/models/qwen3.gguf".to_string(),
                provider: "local".to_string(),
                endpoint: format!("{}/v1", server.url()),
                api_key: None,
            })
            .unwrap();

        let router = crate::agents::provider_router::ProviderRouter::from_registry_and_configs(
            &registry,
            vec![],
        );
        let err = router
            .invoke("test-qwen3-4b", "write rust code")
            .await
            .unwrap_err();
        match err {
            crate::agents::provider_router::MiniExpertInvokeError::ModelNotInstalled { model } => {
                assert_eq!(model, "test-qwen3-4b");
            }
            other => panic!("expected ModelNotInstalled, got {:?}", other),
        }

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[tokio::test]
    async fn unregister_route_removes_existing_agent() {
        let registry = SimpleAgentRegistry::new(None);
        registry
            .register(
                "agent-delete-1".to_string(),
                "session-delete-1".to_string(),
                Default::default(),
            )
            .await;

        let response = create_router_with_agent_registry(registry.clone())
            .oneshot(post_request("/xavier/agents/agent-delete-1/unregister"))
            .await
            .expect("request should complete");

        assert_eq!(response.status(), StatusCode::OK);
        let body = response
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        let parsed: serde_json::Value =
            serde_json::from_slice(&body).expect("parse unregister response");

        assert_eq!(parsed["status"], "ok");
        assert_eq!(parsed["agent_id"], "agent-delete-1");
        assert_eq!(parsed["message"], "Agent unregistered");
        assert!(registry.get("agent-delete-1").await.is_none());
    }

    #[tokio::test]
    async fn unregister_route_returns_error_for_missing_agent() {
        let response = create_router_with_agent_registry(SimpleAgentRegistry::new(None))
            .oneshot(post_request("/xavier/agents/missing-agent/unregister"))
            .await
            .expect("request should complete");

        assert_eq!(response.status(), StatusCode::OK);
        let body = response
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        let parsed: serde_json::Value =
            serde_json::from_slice(&body).expect("parse unregister response");

        assert_eq!(parsed["status"], "error");
        assert_eq!(parsed["agent_id"], "missing-agent");
        assert_eq!(parsed["message"], "Agent not found or already unregistered");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn health_route_returns_json_ok() {
        use axum::response::Response;
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        let response: Response = create_router()
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .method(Method::GET)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request should complete");

        assert_eq!(response.status(), StatusCode::OK);
        let body = response
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        let parsed: serde_json::Value =
            serde_json::from_slice(&body).expect("parse health response");

        // Status can be "healthy", "warn", "degraded", or "unhealthy" in test environments
        let status = parsed["status"].as_str().unwrap_or("");
        assert!(
            status == "healthy"
                || status == "warn"
                || status == "degraded"
                || status == "unhealthy",
            "expected status to be one of healthy/warn/degraded/unhealthy, got: {}",
            status
        );
        assert_eq!(parsed["service"], "xavier");
        assert!(parsed.get("version").is_some());
    }

    #[tokio::test]
    async fn readiness_route_returns_json_ok() {
        use axum::response::Response;
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        let response: Response = create_router()
            .oneshot(
                Request::builder()
                    .uri("/readiness")
                    .method(Method::GET)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request should complete");

        assert_eq!(response.status(), StatusCode::OK);
        let body = response
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        let parsed: serde_json::Value =
            serde_json::from_slice(&body).expect("parse readiness response");

        assert_eq!(parsed["status"], "ok");
        assert_eq!(parsed["service"], "xavier");
    }

    #[tokio::test]
    async fn build_route_returns_json_info() {
        use axum::response::Response;
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        let response: Response = create_router()
            .oneshot(
                Request::builder()
                    .uri("/build")
                    .method(Method::GET)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request should complete");

        assert_eq!(response.status(), StatusCode::OK);
        let body = response
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        let parsed: serde_json::Value =
            serde_json::from_slice(&body).expect("parse build response");

        assert_eq!(parsed["service"], "xavier");
        assert!(parsed.get("version").is_some());
    }

    #[tokio::test]
    #[cfg(feature = "data-commons")]
    async fn test_route_training_datasets_list() {
        use axum::response::Response;
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        let response: Response = create_router()
            .oneshot(
                Request::builder()
                    .uri("/v1/training/datasets")
                    .method(Method::GET)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request should complete");

        assert_eq!(response.status(), StatusCode::OK);
        let body = response
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        let parsed: serde_json::Value = serde_json::from_slice(&body).expect("parse list response");
        assert!(parsed.is_array());
    }

    /// Curated export over the top-level router: revoked and private items never leave.
    /// The curated branch reads `data/curation/queue.json` relative to the working
    /// directory, so the test runs inside a tempdir (restored on drop).
    #[tokio::test]
    #[cfg(feature = "data-commons")]
    async fn curated_export_excludes_revoked_and_private_items() {
        use crate::curation::CurationQueue;

        struct RestoreCwd(std::path::PathBuf);
        impl Drop for RestoreCwd {
            fn drop(&mut self) {
                let _ = std::env::set_current_dir(&self.0);
            }
        }
        let work = tempfile::tempdir().unwrap();
        let _restore = RestoreCwd(std::env::current_dir().unwrap());
        std::env::set_current_dir(work.path()).unwrap();
        let curation_dir = work.path().join("data/curation");
        std::fs::create_dir_all(&curation_dir).unwrap();
        let mut queue = CurationQueue::new_with_path(curation_dir.join("queue.json"));

        let contents = [
            "Clean approved text about shipping routes.".to_string(),
            serde_json::json!({
                "instruction": "question",
                "response": "revoked answer",
                "metadata": {"revoked": true}
            })
            .to_string(),
            serde_json::json!({
                "instruction": "question",
                "response": "private answer",
                "metadata": {"is_private": true}
            })
            .to_string(),
            serde_json::json!({
                "instruction": "question",
                "response": "scoped answer",
                "metadata": {"visibility": "private"}
            })
            .to_string(),
        ];
        for content in contents {
            let item = queue.submit_for_curation(content, "INTERNAL".to_string(), None);
            queue
                .approve(&item.id, "curator_alice".to_string(), None, None)
                .unwrap();
        }
        queue.save().unwrap();

        let resp = create_router()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/training/export")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({"curated_only": true, "limit": 10}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .expect("request should complete");
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        let body_str = String::from_utf8(body.to_vec()).unwrap();
        let lines: Vec<&str> = body_str.lines().filter(|l| !l.is_empty()).collect();

        assert_eq!(lines.len(), 1, "only the clean item may leave: {body_str}");
        assert!(lines[0].contains("shipping routes"));
        assert!(!body_str.contains("revoked answer"));
        assert!(!body_str.contains("private answer"));
        assert!(!body_str.contains("scoped answer"));
    }

    #[tokio::test]
    async fn test_route_training_dataset_manifest_not_found() {
        use axum::response::Response;
        use tower::ServiceExt;
        let response: Response = create_router()
            .oneshot(
                Request::builder()
                    .uri("/v1/training/datasets/nonexistent_dataset_id")
                    .method(Method::GET)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request should complete");

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_route_mini_experts_list() {
        let _data = TempDataDir::new();
        use axum::response::Response;
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        let response: Response = create_router()
            .oneshot(
                Request::builder()
                    .uri("/v1/agents/mini-experts")
                    .method(Method::GET)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request should complete");

        assert_eq!(response.status(), StatusCode::OK);
        let body = response
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        let parsed: serde_json::Value = serde_json::from_slice(&body).expect("parse list response");

        assert!(parsed.is_array());
        let arr = parsed.as_array().unwrap();
        assert!(!arr.is_empty());
        assert_eq!(arr[0]["provider"], "agy");
    }

    fn agy_config(endpoint: String) -> crate::settings::types::MiniExpertConfig {
        crate::settings::types::MiniExpertConfig {
            name: "agy-expert".to_string(),
            provider: "agy".to_string(),
            endpoint,
            api_key: Some("test-key".to_string()),
        }
    }

    /// Hermetic: the expert endpoint is a local mock server, never a real host.
    #[tokio::test]
    async fn test_route_mini_expert_invoke_mock() {
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("POST", "/v1/experts/google")
            .match_header("authorization", "Bearer test-key")
            .with_status(200)
            .with_body(r#"{"response":"hello from local mock"}"#)
            .create_async()
            .await;
        let store_dir = tempfile::tempdir().unwrap();
        let store = crate::agents::mini_experts::ExpertStore::open(
            store_dir
                .path()
                .join(crate::agents::mini_experts::ExpertStore::DB_FILE),
        )
        .unwrap();
        let legacy = crate::agents::mini_experts::MiniExpertRegistry::new(
            store_dir.path().join("legacy.json"),
        );
        let router = crate::agents::provider_router::ProviderRouter::from_expert_store(
            &store,
            &legacy,
            vec![agy_config(format!("{}/v1/experts/google", server.url()))],
        );
        let resp = super::mini_expert_invoke_with(
            router,
            super::MiniExpertInvokeRequest {
                name: "agy-expert".to_string(),
                prompt: "test prompt".to_string(),
            },
        )
        .await
        .expect("invoke succeeds against the local mock");
        assert_eq!(resp.0.status, "success");
        assert_eq!(resp.0.provider, "agy");
        assert_eq!(resp.0.response, "hello from local mock");
        mock.assert_async().await;
    }

    /// An expert registered through the CLI (SQLite store, endpoint persisted) is
    /// reachable by the legacy invoke route instead of 404/falling back.
    #[tokio::test]
    async fn test_route_mini_expert_invoke_reads_sqlite_store() {
        use crate::agents::mini_experts::{ExpertStore, MiniExpertRegistry, NewExpert};
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("POST", "/v1/chat/completions")
            .with_status(200)
            .with_body(r#"{"choices":[{"message":{"content":"from cli expert"}}]}"#)
            .create_async()
            .await;
        let dir = tempfile::tempdir().unwrap();
        let store = ExpertStore::open(dir.path().join(ExpertStore::DB_FILE)).unwrap();
        store
            .add_version(
                NewExpert {
                    name: "cli-expert".into(),
                    domain: "rust".into(),
                    provider: "local".into(),
                    endpoint: format!("{}/v1", server.url()),
                    ..Default::default()
                },
                true,
            )
            .unwrap();
        let legacy = MiniExpertRegistry::new(dir.path().join("legacy.json"));
        let router = crate::agents::provider_router::ProviderRouter::from_expert_store(
            &store,
            &legacy,
            vec![],
        );
        let resp = super::mini_expert_invoke_with(
            router,
            super::MiniExpertInvokeRequest {
                name: "cli-expert".to_string(),
                prompt: "hi".to_string(),
            },
        )
        .await
        .expect("CLI-registered expert must be found");
        assert_eq!(resp.0.response, "from cli expert");
        assert_eq!(resp.0.endpoint, format!("{}/v1", server.url()));
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn test_route_maintenance_reindex_dry_run() {
        use axum::response::Response;
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        let req_body = serde_json::json!({
            "dry_run": true,
            "limit": 5
        });
        let mut req = Request::builder()
            .uri("/v1/maintenance/reindex-embeddings")
            .method(Method::POST)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&req_body).unwrap()))
            .unwrap();
        req.extensions_mut()
            .insert(crate::security::auth::Claims::new(
                "admin".to_string(),
                "admin@example.com".to_string(),
                crate::security::auth::UserRole::Admin,
                jiff::Span::new().hours(1),
            ));
        let response: Response = create_router()
            .oneshot(req)
            .await
            .expect("request should complete");

        assert_eq!(response.status(), StatusCode::OK);
        let body = response
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        let parsed: serde_json::Value =
            serde_json::from_slice(&body).expect("parse reindex response");

        assert_eq!(parsed["status"], "ok");
        assert_eq!(parsed["dry_run"], true);
        assert!(parsed.get("null_embeddings_count").is_some());
        assert_eq!(parsed["processed_count"], 0);
    }

    #[tokio::test]
    async fn test_route_maintenance_reindex_null_limit_applies_default_500() {
        use axum::response::Response;
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        let req_body = serde_json::json!({
            "dry_run": true,
            "limit": null
        });
        let mut req = Request::builder()
            .uri("/v1/maintenance/reindex-embeddings")
            .method(Method::POST)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&req_body).unwrap()))
            .unwrap();
        req.extensions_mut()
            .insert(crate::security::auth::Claims::new(
                "admin".to_string(),
                "admin@example.com".to_string(),
                crate::security::auth::UserRole::Admin,
                jiff::Span::new().hours(1),
            ));
        let response: Response = create_router()
            .oneshot(req)
            .await
            .expect("request should complete");

        assert_eq!(response.status(), StatusCode::OK);
        let body = response
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        let parsed: serde_json::Value =
            serde_json::from_slice(&body).expect("parse reindex response");

        assert_eq!(parsed["limit_applied"], 500);
    }

    #[tokio::test]
    async fn test_route_maintenance_reindex_already_running_guard() {
        use crate::memory::sqlite_vec_store::schema_impl::REINDEX_RUNNING;
        use axum::response::Response;
        use http_body_util::BodyExt;
        use std::sync::atomic::Ordering;
        use tower::ServiceExt;

        REINDEX_RUNNING.store(true, Ordering::SeqCst);

        let req_body = serde_json::json!({
            "dry_run": false,
            "limit": 10
        });
        let mut req = Request::builder()
            .uri("/v1/maintenance/reindex-embeddings")
            .method(Method::POST)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&req_body).unwrap()))
            .unwrap();
        req.extensions_mut()
            .insert(crate::security::auth::Claims::new(
                "admin".to_string(),
                "admin@example.com".to_string(),
                crate::security::auth::UserRole::Admin,
                jiff::Span::new().hours(1),
            ));
        let response: Response = create_router()
            .oneshot(req)
            .await
            .expect("request should complete");

        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = response
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        let parsed: serde_json::Value =
            serde_json::from_slice(&body).expect("parse already running response");

        assert_eq!(parsed["status"], "already_running");

        REINDEX_RUNNING.store(false, Ordering::SeqCst);
    }

    #[tokio::test]
    async fn test_route_maintenance_reindex_status_get() {
        use axum::response::Response;
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let mut req = Request::builder()
            .uri("/v1/maintenance/reindex-embeddings")
            .method(Method::GET)
            .body(Body::empty())
            .unwrap();
        req.extensions_mut()
            .insert(crate::security::auth::Claims::new(
                "admin".to_string(),
                "admin@example.com".to_string(),
                crate::security::auth::UserRole::Admin,
                jiff::Span::new().hours(1),
            ));
        let response: Response = create_router()
            .oneshot(req)
            .await
            .expect("request should complete");

        assert_eq!(response.status(), StatusCode::OK);
        let body = response
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        let parsed: serde_json::Value =
            serde_json::from_slice(&body).expect("parse status response");

        assert_eq!(parsed["status"], "ok");
        assert!(parsed.get("is_running").is_some());
        assert!(parsed.get("processed_count").is_some());
    }

    #[tokio::test]
    async fn test_route_espacio_create_get_list() {
        use axum::response::Response;
        use axum::Extension;
        use http_body_util::BodyExt;
        use std::sync::Arc;
        use tower::ServiceExt;

        let temp_dir =
            std::env::temp_dir().join(format!("xavier_spaces_test1_{}", ulid::Ulid::new()));
        let mgr = Arc::new(crate::espacio::SpaceManager::new(&temp_dir));

        let req_body = serde_json::json!({
            "id": "esp_rt_1",
            "name": "Runtime Space 1",
            "description": "Test Desc 1",
            "owner_node": "node_1",
            "is_public": true
        });

        let mut req = Request::builder()
            .uri("/api/v1/espacio/spaces")
            .method(Method::POST)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&req_body).unwrap()))
            .unwrap();
        req.extensions_mut().insert(mgr.clone());

        let response: Response = create_router().oneshot(req).await.unwrap();

        assert_eq!(response.status(), StatusCode::CREATED);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let created: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(created["id"], "esp_rt_1");
        assert_eq!(created["name"], "Runtime Space 1");

        // GET single space
        let mut req_get = Request::builder()
            .uri("/api/v1/espacio/spaces/esp_rt_1")
            .method(Method::GET)
            .body(Body::empty())
            .unwrap();
        req_get.extensions_mut().insert(mgr.clone());

        let response: Response = create_router().oneshot(req_get).await.unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let fetched: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(fetched["id"], "esp_rt_1");

        // GET list spaces
        let mut req_list = Request::builder()
            .uri("/api/v1/espacio/spaces")
            .method(Method::GET)
            .body(Body::empty())
            .unwrap();
        req_list.extensions_mut().insert(mgr.clone());

        let response: Response = create_router().oneshot(req_list).await.unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let list: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert!(list.iter().any(|s| s["id"] == "esp_rt_1"));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[tokio::test]
    async fn test_route_espacio_isolation_delete_not_found() {
        use axum::response::Response;
        use http_body_util::BodyExt;
        use std::sync::Arc;
        use tower::ServiceExt;

        let temp_dir =
            std::env::temp_dir().join(format!("xavier_spaces_test2_{}", ulid::Ulid::new()));
        let mgr = Arc::new(crate::espacio::SpaceManager::new(&temp_dir));

        // Create space A
        let req_a_body = serde_json::json!({
            "id": "esp_rt_2a",
            "name": "Space 2A",
            "description": "Desc 2A",
            "owner_node": "node_1",
            "is_public": false
        });
        let mut req_a = Request::builder()
            .uri("/api/v1/espacio/spaces")
            .method(Method::POST)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&req_a_body).unwrap()))
            .unwrap();
        req_a.extensions_mut().insert(mgr.clone());
        let res_a: Response = create_router().oneshot(req_a).await.unwrap();
        assert_eq!(res_a.status(), StatusCode::CREATED);

        // Create space B
        let req_b_body = serde_json::json!({
            "id": "esp_rt_2b",
            "name": "Space 2B",
            "description": "Desc 2B",
            "owner_node": "node_2",
            "is_public": false
        });
        let mut req_b = Request::builder()
            .uri("/api/v1/espacio/spaces")
            .method(Method::POST)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&req_b_body).unwrap()))
            .unwrap();
        req_b.extensions_mut().insert(mgr.clone());
        let res_b: Response = create_router().oneshot(req_b).await.unwrap();
        assert_eq!(res_b.status(), StatusCode::CREATED);

        // GET isolation check
        let mut req_iso = Request::builder()
            .uri("/api/v1/espacio/spaces/esp_rt_2a/isolation/esp_rt_2b")
            .method(Method::GET)
            .body(Body::empty())
            .unwrap();
        req_iso.extensions_mut().insert(mgr.clone());
        let res_iso: Response = create_router().oneshot(req_iso).await.unwrap();
        assert_eq!(res_iso.status(), StatusCode::OK);
        let body_iso = res_iso.into_body().collect().await.unwrap().to_bytes();
        let parsed_iso: serde_json::Value = serde_json::from_slice(&body_iso).unwrap();
        assert_eq!(parsed_iso["isolated"], true);

        // DELETE space 2a
        let mut req_del = Request::builder()
            .uri("/api/v1/espacio/spaces/esp_rt_2a?confirm=esp_rt_2a")
            .method(Method::DELETE)
            .body(Body::empty())
            .unwrap();
        req_del.extensions_mut().insert(mgr.clone());
        let res_del: Response = create_router().oneshot(req_del).await.unwrap();
        assert_eq!(res_del.status(), StatusCode::OK);

        // GET deleted space 2a -> 404
        let mut req_get_del = Request::builder()
            .uri("/api/v1/espacio/spaces/esp_rt_2a")
            .method(Method::GET)
            .body(Body::empty())
            .unwrap();
        req_get_del.extensions_mut().insert(mgr.clone());
        let res_get_del: Response = create_router().oneshot(req_get_del).await.unwrap();
        assert_eq!(res_get_del.status(), StatusCode::NOT_FOUND);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[tokio::test]
    async fn test_route_espacio_create_invalid_and_duplicate() {
        use axum::response::Response;
        use std::sync::Arc;
        use tower::ServiceExt;

        let temp_dir =
            std::env::temp_dir().join(format!("xavier_spaces_test3_{}", ulid::Ulid::new()));
        let mgr = Arc::new(crate::espacio::SpaceManager::new(&temp_dir));

        // Create initial space
        let req_valid_body = serde_json::json!({
            "id": "esp_rt_dup",
            "name": "Dup Space",
            "description": "Desc",
            "owner_node": "node_1",
            "is_public": false
        });
        let mut req_valid = Request::builder()
            .uri("/api/v1/espacio/spaces")
            .method(Method::POST)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&req_valid_body).unwrap()))
            .unwrap();
        req_valid.extensions_mut().insert(mgr.clone());
        let res_valid: Response = create_router().oneshot(req_valid).await.unwrap();
        assert_eq!(res_valid.status(), StatusCode::CREATED);

        // Duplicate space -> 409 CONFLICT
        let mut req_dup = Request::builder()
            .uri("/api/v1/espacio/spaces")
            .method(Method::POST)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&req_valid_body).unwrap()))
            .unwrap();
        req_dup.extensions_mut().insert(mgr.clone());
        let res_dup: Response = create_router().oneshot(req_dup).await.unwrap();
        assert_eq!(res_dup.status(), StatusCode::CONFLICT);

        // Invalid space ID -> 400 BAD REQUEST
        let req_invalid_body = serde_json::json!({
            "id": "invalid/space/id",
            "name": "Bad Space",
            "description": "Desc",
            "owner_node": "node_1",
            "is_public": false
        });
        let mut req_invalid = Request::builder()
            .uri("/api/v1/espacio/spaces")
            .method(Method::POST)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&req_invalid_body).unwrap()))
            .unwrap();
        req_invalid.extensions_mut().insert(mgr.clone());
        let res_invalid: Response = create_router().oneshot(req_invalid).await.unwrap();
        assert_eq!(res_invalid.status(), StatusCode::BAD_REQUEST);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[tokio::test]
    async fn test_route_founder_status_ok() {
        use axum::response::Response;
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        let response: Response = create_router()
            .oneshot(
                Request::builder()
                    .uri("/node/founder/status")
                    .method(Method::GET)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request should complete");

        assert_eq!(response.status(), StatusCode::OK);
        let body = response
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        let parsed: serde_json::Value =
            serde_json::from_slice(&body).expect("parse status response");

        assert_eq!(parsed["status"], "active");
        assert_eq!(parsed["is_valid"], true);
        assert!(parsed["attestation"]["signature_hex"].is_string());
        assert_eq!(parsed["attestation"]["version"], 1);
        assert_eq!(parsed["genesis_params"]["network_id"], "swal-mainnet-v1");
    }

    #[tokio::test]
    async fn test_rate_limit_middleware_exceeded_returns_429() {
        use crate::middleware::token_bucket::IpRateLimiter;
        use std::time::Duration;

        let test_limiter = IpRateLimiter::new(2.0, 0.1);
        let test_ip = "192.168.1.100";

        let (allowed1, _) = test_limiter.try_consume(test_ip, 1.0);
        assert!(allowed1);

        let (allowed2, _) = test_limiter.try_consume(test_ip, 1.0);
        assert!(allowed2);

        let (allowed3, retry_after) = test_limiter.try_consume(test_ip, 1.0);
        assert!(!allowed3);
        assert!(retry_after > Duration::ZERO);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::session_sync_task::{SyncCheckResult, LAST_CHECK_RESULT};

    #[tokio::test]
    async fn sync_check_handler_uses_cached_sync_result() {
        let test_result = SyncCheckResult {
            status: "alert".to_string(),
            lag_ms: 42_000,
            save_ok_rate: 0.90,
            match_score: 0.88,
            active_agents: 7,
            timestamp_ms: 1_234_567,
            alerts: vec![
                "Index lag 42000ms exceeds threshold 30000ms".to_string(),
                "Save ok rate 90.0% below threshold 95.0%".to_string(),
            ],
        };
        *LAST_CHECK_RESULT.write().expect("test assertion") = test_result;

        let Json(response) = sync_check_handler().await;

        assert_eq!(response.status, "alert");
        assert_eq!(response.lag_ms, 42_000);
        assert_eq!(response.save_ok_rate, 0.90);
        assert_eq!(response.match_score, 0.88);
        assert_eq!(response.active_agents, 7);
        assert_eq!(response.timestamp_ms, 1_234_567);
        assert_eq!(response.alerts.len(), 2);
    }

    #[test]
    fn verify_save_response_serializes_retrieve_ok_and_error() {
        let v = serde_json::to_value(VerifySaveResponse {
            save_ok: true,
            latency_ms: 3,
            match_score: 0.9,
            retrieve_ok: true,
            error: None,
        })
        .expect("serialize verify response");

        assert_eq!(v["retrieve_ok"], true);
        assert!(v.get("error").is_none());
    }

    #[test]
    fn verify_save_response_includes_error_when_set() {
        let v = serde_json::to_value(VerifySaveResponse {
            save_ok: false,
            latency_ms: 0,
            match_score: 0.0,
            retrieve_ok: false,
            error: Some("verification_unavailable: x".to_string()),
        })
        .expect("serialize verify response");

        assert_eq!(v["error"], "verification_unavailable: x");
    }

    #[test]
    fn resolve_internal_token_prefers_token_then_alias() {
        let _env = crate::settings::tests::TempEnv::new();
        std::env::remove_var("XAVIER_TOKEN");
        std::env::remove_var("XAVIER_AUTH_TOKEN");
        assert_eq!(resolve_internal_token(), None);

        std::env::set_var("XAVIER_AUTH_TOKEN", "alias-test-value");
        assert_eq!(
            resolve_internal_token().as_deref(),
            Some("alias-test-value")
        );

        std::env::set_var("XAVIER_TOKEN", "   ");
        assert_eq!(
            resolve_internal_token().as_deref(),
            Some("alias-test-value")
        );

        std::env::set_var("XAVIER_TOKEN", "primary-test-value");
        assert_eq!(
            resolve_internal_token().as_deref(),
            Some("primary-test-value")
        );
    }
}

/// Verify save driven through the production router (`create_router`), with a loopback
/// stand-in for the daemon's memory endpoints. No files are touched.
#[cfg(test)]
mod verify_save_route_tests {
    use super::create_router;
    use axum::{
        body::Body,
        http::{HeaderMap, Method, Request, StatusCode},
        response::Response,
        routing::post,
        Json, Router,
    };
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    /// Test fixture, not a real credential.
    const TEST_TOKEN: &str = "verify-test-internal-token";

    fn verify_request(content: &str) -> Request<Body> {
        Request::builder()
            .method(Method::POST)
            .uri("/xavier/verify/save")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({ "path": "/_verify/test", "content": content }).to_string(),
            ))
            .expect("build verify request")
    }

    async fn read_json(resp: Response) -> serde_json::Value {
        let bytes = resp
            .into_body()
            .collect()
            .await
            .expect("read response body")
            .to_bytes();
        serde_json::from_slice(&bytes).expect("response body is JSON")
    }

    /// Loopback stand-in for `/memory/add` and `/memory/search`. Add accepts only the expected
    /// bearer token; search echoes the query back as the stored content.
    async fn spawn_upstream() -> String {
        let app = Router::new()
            .route(
                "/memory/add",
                post(|headers: HeaderMap| async move {
                    let expected = format!("Bearer {TEST_TOKEN}");
                    let authorized = headers.get("authorization").and_then(|v| v.to_str().ok())
                        == Some(expected.as_str());
                    if authorized {
                        StatusCode::OK
                    } else {
                        StatusCode::UNAUTHORIZED
                    }
                }),
            )
            .route(
                "/memory/search",
                post(|Json(body): Json<serde_json::Value>| async move {
                    Json(serde_json::json!({ "results": [{ "content": body["query"] }] }))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback upstream");
        let addr = listener.local_addr().expect("upstream address");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn verify_save_route_reports_unavailable_without_internal_token() {
        let _env = crate::settings::tests::TempEnv::new();
        // Set XAVIER_URL so the handler never falls back to reading the settings file.
        std::env::set_var("XAVIER_URL", "http://127.0.0.1:9");
        std::env::remove_var("XAVIER_TOKEN");
        std::env::remove_var("XAVIER_AUTH_TOKEN");

        let resp = create_router()
            .oneshot(verify_request("prueba"))
            .await
            .expect("route response");
        assert_eq!(resp.status(), StatusCode::OK);
        let body = read_json(resp).await;

        assert_eq!(body["save_ok"], false);
        assert_eq!(body["retrieve_ok"], false);
        assert!(body["error"]
            .as_str()
            .unwrap_or_default()
            .starts_with("verification_unavailable"));
    }

    #[tokio::test]
    async fn verify_save_route_reports_saved_and_retrieved() {
        let upstream = spawn_upstream().await;
        let _env = crate::settings::tests::TempEnv::new();
        std::env::set_var("XAVIER_URL", &upstream);
        std::env::set_var("XAVIER_TOKEN", TEST_TOKEN);
        std::env::remove_var("XAVIER_AUTH_TOKEN");
        std::env::remove_var("XAVIER_ALLOWED_DOMAINS");

        let resp = create_router()
            .oneshot(verify_request("prueba de ida y vuelta"))
            .await
            .expect("route response");
        assert_eq!(resp.status(), StatusCode::OK);
        let body = read_json(resp).await;

        assert_eq!(body["save_ok"], true);
        assert_eq!(body["retrieve_ok"], true);
        assert_eq!(body["match_score"], 1.0);
        assert!(body.get("error").is_none());
        assert!(!body.to_string().contains(TEST_TOKEN));
    }

    #[tokio::test]
    async fn verify_save_route_reports_transport_error_as_not_ok() {
        // Reserve a loopback port, then release it so the connection is refused.
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("reserve loopback port");
        let addr = closed.local_addr().expect("reserved address");
        drop(closed);

        let _env = crate::settings::tests::TempEnv::new();
        std::env::set_var("XAVIER_URL", format!("http://{addr}"));
        std::env::set_var("XAVIER_TOKEN", TEST_TOKEN);
        std::env::remove_var("XAVIER_AUTH_TOKEN");
        std::env::remove_var("XAVIER_ALLOWED_DOMAINS");

        let resp = create_router()
            .oneshot(verify_request("prueba"))
            .await
            .expect("route response");
        let body = read_json(resp).await;

        assert_eq!(body["save_ok"], false);
        assert_eq!(body["retrieve_ok"], false);
        assert!(body["error"]
            .as_str()
            .unwrap_or_default()
            .starts_with("verify round-trip failed"));
        assert!(!body.to_string().contains(TEST_TOKEN));
    }

    #[tokio::test]
    async fn test_espacio_own_delete_refuses_reader_token() {
        let auth = axum::extract::Extension(crate::espacio::SpaceAuth {
            space_id: "space-123".to_string(),
            member_id: "member-1".to_string(),
            role: crate::espacio::SpaceRole::Reader,
        });
        let res = super::espacio_own_delete_handler(
            None,
            Some(auth),
            axum::extract::Path("space-123".to_string()),
            axum::extract::Query(super::DeleteSpaceQuery {
                confirm: Some("space-123".to_string()),
            }),
        )
        .await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
    }

    async fn setup_test_space(
        cap: Option<u32>,
    ) -> (
        tempfile::TempDir,
        std::sync::Arc<crate::espacio::SpaceManager>,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = std::sync::Arc::new(crate::espacio::SpaceManager::open(tmp.path()));
        let mut protocol = crate::workspace::protocol::SpaceProtocol {
            storage: crate::workspace::protocol::StorageProtocol {
                backend: crate::memory::MemoryBackend::Sqlite,
                encrypt_records: false,
            },
            ..Default::default()
        };
        if let Some(c) = cap {
            protocol.members_cap = c;
        }
        mgr.create_with_keys(
            "space-1".to_string(),
            "t".to_string(),
            "".to_string(),
            "n1".to_string(),
            false,
            crate::espacio::KeyOptions {
                mode: crate::espacio::UnlockMode::NodeUnlock,
                password: None,
                encrypt_records: false,
                protocol: Some(protocol),
            },
        )
        .await
        .unwrap();
        (tmp, mgr)
    }

    #[tokio::test]
    async fn members_routes_allow_admin_and_deny_reader() {
        let (_tmp, mgr) = setup_test_space(None).await;
        let ext = Some(axum::extract::Extension(mgr.clone()));
        let auth_reader = Some(axum::extract::Extension(crate::espacio::SpaceAuth {
            space_id: "space-1".to_string(),
            member_id: "reader".to_string(),
            role: crate::espacio::SpaceRole::Reader,
        }));
        let auth_admin = Some(axum::extract::Extension(crate::espacio::SpaceAuth {
            space_id: "space-1".to_string(),
            member_id: "n1".to_string(),
            role: crate::espacio::SpaceRole::Admin,
        }));

        let res_list = super::espacio_members_list_handler(
            ext.clone(),
            None,
            auth_reader.clone(),
            axum::extract::Path("space-1".to_string()),
        )
        .await;
        assert_eq!(res_list.status(), StatusCode::OK);

        let res_add = super::espacio_members_add_handler(
            ext.clone(),
            None,
            auth_reader.clone(),
            axum::extract::Path("space-1".to_string()),
            Json(super::AddMemberBody {
                node_id: "n2".into(),
                role: crate::espacio::SpaceRole::Member,
            }),
        )
        .await;
        assert_eq!(res_add.status(), StatusCode::FORBIDDEN);

        let res_rem = super::espacio_members_remove_handler(
            ext.clone(),
            None,
            auth_reader,
            axum::extract::Path(("space-1".to_string(), "n2".to_string())),
        )
        .await;
        assert_eq!(res_rem.status(), StatusCode::FORBIDDEN);

        let res_add_admin = super::espacio_members_add_handler(
            ext,
            None,
            auth_admin,
            axum::extract::Path("space-1".to_string()),
            Json(super::AddMemberBody {
                node_id: "n2".into(),
                role: crate::espacio::SpaceRole::Member,
            }),
        )
        .await;
        assert_eq!(res_add_admin.status(), StatusCode::CREATED);
    }

    #[tokio::test]
    async fn moderator_cannot_grant_admin() {
        let auth_mod = axum::extract::Extension(crate::espacio::SpaceAuth {
            space_id: "space-123".to_string(),
            member_id: "member-1".to_string(),
            role: crate::espacio::SpaceRole::Moderator,
        });

        let res_add = super::espacio_members_add_handler(
            None,
            None,
            Some(auth_mod),
            axum::extract::Path("space-123".to_string()),
            Json(super::AddMemberBody {
                node_id: "n2".into(),
                role: crate::espacio::SpaceRole::Admin,
            }),
        )
        .await;
        assert_eq!(res_add.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn moderator_cannot_demote_or_remove_admin() {
        let (_tmp, mgr) = setup_test_space(None).await;
        let ext = Some(axum::extract::Extension(mgr.clone()));
        let auth_mod = Some(axum::extract::Extension(crate::espacio::SpaceAuth {
            space_id: "space-1".to_string(),
            member_id: "mod1".to_string(),
            role: crate::espacio::SpaceRole::Moderator,
        }));

        let res_demote = super::espacio_members_add_handler(
            ext.clone(),
            None,
            auth_mod.clone(),
            axum::extract::Path("space-1".to_string()),
            Json(super::AddMemberBody {
                node_id: "n1".into(),
                role: crate::espacio::SpaceRole::Reader,
            }),
        )
        .await;
        assert_eq!(res_demote.status(), StatusCode::FORBIDDEN);

        let res_rem = super::espacio_members_remove_handler(
            ext,
            None,
            auth_mod,
            axum::extract::Path(("space-1".to_string(), "n1".to_string())),
        )
        .await;
        assert_eq!(res_rem.status(), StatusCode::FORBIDDEN);

        let members = mgr.members("space-1").await.unwrap();
        let n1 = members.iter().find(|m| m.node_id == "n1").unwrap();
        assert_eq!(n1.role, crate::espacio::SpaceRole::Admin);
    }

    #[tokio::test]
    async fn member_cap_returns_409() {
        let (_tmp, mgr) = setup_test_space(Some(1)).await;
        let auth_admin = axum::extract::Extension(crate::espacio::SpaceAuth {
            space_id: "space-1".to_string(),
            member_id: "n1".to_string(),
            role: crate::espacio::SpaceRole::Admin,
        });

        let res_add = super::espacio_members_add_handler(
            Some(axum::extract::Extension(mgr)),
            None,
            Some(auth_admin),
            axum::extract::Path("space-1".to_string()),
            Json(super::AddMemberBody {
                node_id: "n2".into(),
                role: crate::espacio::SpaceRole::Member,
            }),
        )
        .await;
        assert_eq!(res_add.status(), StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn member_token_is_shown_once_and_admin_only() {
        let (_tmp, mgr) = setup_test_space(None).await;
        let ext = Some(axum::extract::Extension(mgr.clone()));
        let auth_admin = Some(axum::extract::Extension(crate::espacio::SpaceAuth {
            space_id: "space-1".to_string(),
            member_id: "n1".to_string(),
            role: crate::espacio::SpaceRole::Admin,
        }));
        let auth_mod = Some(axum::extract::Extension(crate::espacio::SpaceAuth {
            space_id: "space-1".to_string(),
            member_id: "mod1".to_string(),
            role: crate::espacio::SpaceRole::Moderator,
        }));

        let res_mod = super::espacio_members_token_handler(
            ext.clone(),
            None,
            auth_mod,
            axum::extract::Path(("space-1".to_string(), "n1".to_string())),
        )
        .await;
        assert_eq!(res_mod.status(), StatusCode::FORBIDDEN);

        let res_admin = super::espacio_members_token_handler(
            ext,
            None,
            auth_admin,
            axum::extract::Path(("space-1".to_string(), "n1".to_string())),
        )
        .await;
        assert_eq!(res_admin.status(), StatusCode::CREATED);
        let body_bytes = axum::body::to_bytes(res_admin.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
        assert_eq!(body["status"], "ok");
        assert!(body["token"].is_string());
        assert_eq!(body["note"], "token is shown once; store it now.");
    }

    #[tokio::test]
    async fn member_token_unknown_member_is_404() {
        let (_tmp, mgr) = setup_test_space(None).await;
        let ext = Some(axum::extract::Extension(mgr.clone()));
        let auth_admin = Some(axum::extract::Extension(crate::espacio::SpaceAuth {
            space_id: "space-1".to_string(),
            member_id: "n1".to_string(),
            role: crate::espacio::SpaceRole::Admin,
        }));

        let res_admin = super::espacio_members_token_handler(
            ext,
            None,
            auth_admin,
            axum::extract::Path(("space-1".to_string(), "unknown-node".to_string())),
        )
        .await;
        assert_eq!(res_admin.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn remove_unknown_member_is_404() {
        let (_tmp, mgr) = setup_test_space(None).await;
        let auth_admin = axum::extract::Extension(crate::espacio::SpaceAuth {
            space_id: "space-1".to_string(),
            member_id: "n1".to_string(),
            role: crate::espacio::SpaceRole::Admin,
        });

        let res_rem = super::espacio_members_remove_handler(
            Some(axum::extract::Extension(mgr)),
            None,
            Some(auth_admin),
            axum::extract::Path(("space-1".to_string(), "n2".to_string())),
        )
        .await;
        assert_eq!(res_rem.status(), StatusCode::NOT_FOUND);
    }
}

/// `may_manage_links` is a defence-in-depth layer behind
/// `space_token_may_access` (which already refuses non-Admins): if the
/// middleware ever stops applying the Admin role, these tests are the ones
/// that keep a Reader from minting or revoking links.
#[cfg(test)]
mod may_manage_links_tests {
    use super::{may_manage_links, RootCredential};
    use crate::espacio::{SpaceAuth, SpaceRole};
    use axum::extract::Extension;

    const SPACE: &str = "space-1";

    fn space_token(space_id: &str, role: SpaceRole) -> Option<Extension<SpaceAuth>> {
        Some(Extension(SpaceAuth {
            space_id: space_id.to_string(),
            member_id: "member-1".to_string(),
            role,
        }))
    }

    fn root_credential() -> Option<Extension<RootCredential>> {
        Some(Extension(RootCredential))
    }

    #[test]
    fn reader_of_the_own_space_is_refused() {
        assert!(!may_manage_links(
            &None,
            &space_token(SPACE, SpaceRole::Reader),
            SPACE
        ));
    }

    #[test]
    fn member_and_moderator_of_the_own_space_are_refused() {
        for role in [SpaceRole::Member, SpaceRole::Moderator] {
            assert!(
                !may_manage_links(&None, &space_token(SPACE, role), SPACE),
                "{role:?} must not manage links: the docstring says Admin only"
            );
        }
    }

    #[test]
    fn admin_of_the_own_space_is_allowed() {
        assert!(may_manage_links(
            &None,
            &space_token(SPACE, SpaceRole::Admin),
            SPACE
        ));
    }

    #[test]
    fn admin_of_another_space_is_refused() {
        assert!(!may_manage_links(
            &None,
            &space_token("space-2", SpaceRole::Admin),
            SPACE
        ));
    }

    #[test]
    fn root_credential_is_allowed_without_a_space_token() {
        assert!(may_manage_links(&root_credential(), &None, SPACE));
    }

    #[test]
    fn no_credential_at_all_is_refused() {
        assert!(!may_manage_links(&None, &None, SPACE));
    }
}
