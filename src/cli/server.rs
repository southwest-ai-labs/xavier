//! HTTP server and WebSocket handlers

use anyhow::{anyhow, Result};
use axum::{
    extract::DefaultBodyLimit,
    handler::Handler,
    middleware::{self},
    routing::{delete, get, post, put},
    Router,
};
use axum_server::tls_rustls::RustlsConfig;

use axum::http::{header, HeaderName, HeaderValue, Method, StatusCode};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tracing::{debug, info};

use crate::cli::config::{
    code_graph_db_path, resolve_base_url_for_port, resolve_http_bind_host, resolve_http_token,
    state_panel_root,
};
use crate::cli::state::CliState;
use xavier::api::graph::{
    memory_graph_entity, memory_graph_list_entities, memory_graph_relations, memory_graph_view,
};
use xavier::middleware::require_permission;
use xavier::security::auth::{Permission, UserRole};
use xavier::security::auth_store::AuthStore;

use crate::settings::XavierSettings;
use xavier::adapters::inbound::http::routes::{
    sync_check_handler, time_metric_handler, verify_save_handler,
};
use xavier::adapters::outbound::http_health_adapter::HttpHealthAdapter;
use xavier::agents::rate_limit::RateLimitManager;
use xavier::app::proxy_use_case::ProxyUseCase;
use xavier::app::qmd_memory_adapter::QmdMemoryAdapter;
use xavier::app::security_service::SecurityService as AppSecurityService;
use xavier::codebase::connection_manager::ConnectionManager;
use xavier::codebase::conversations_db::ConversationsDb;
use xavier::coordination::SimpleAgentRegistry;
use xavier::coordination::{KeyLendingEngine, XavierEventBus};
use xavier::embedding::build_embedder_from_env;
use xavier::memory::qmd_memory::{MemoryDocument, QmdMemory};
use xavier::memory::sqlite_vec_store::{VecSqliteMemoryStore, VecSqliteStoreConfig};
use xavier::memory::store::{MemoryRecord, MemoryStore};
use xavier::ports::inbound::{
    AgentLifecyclePort, InputSecurityPort, MemoryQueryPort, SecurityScanPort, TimeMetricsPort,
};
use xavier::security::sessions::SessionManager;
use xavier::security::threat_store::SecurityThreatStore;
use xavier::server::panel::{
    get_graph, list_bookmarks, list_widgets, save_bookmark, save_graph, save_widget,
};
#[cfg(feature = "panel-ui")]
use xavier::server::panel::{panel_asset, panel_index, panel_ui_root};
use xavier::tasks::session_sync_task::SessionSyncTask;
use xavier::tasks::store::{InMemoryTaskStore, TaskService};
use xavier::time::TimeMetricsStore;

pub use crate::cli::handlers::*;
pub use crate::cli::http_setup::*;
pub use crate::cli::types::*;
pub use crate::cli::websocket::*;
pub use xavier::auth2::auth_routes;

pub static START_TIME: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);

pub(crate) fn skill_api_routes() -> Router<CliState> {
    xavier::api::skills::skill_api_routes()
}

/// Handler for Prometheus metrics endpoint
pub async fn metrics_handler() -> axum::response::Response {
    use axum::response::IntoResponse;
    autometrics::prometheus_exporter::encode_http_response().into_response()
}

/// Resolve the allowed CORS origins.
///
/// Reads allowed origins from `XAVIER_ALLOWED_ORIGINS` (comma-separated). If unset or empty,
/// defaults strictly to `["http://localhost:5173", "http://127.0.0.1:5173", "http://localhost:8006", "http://127.0.0.1:8006", "tauri://localhost"]`.
pub fn resolve_allowed_origins() -> Vec<HeaderValue> {
    const DEFAULT_ORIGINS: &[&str] = &[
        "http://localhost:5173",
        "http://127.0.0.1:5173",
        "http://localhost:8006",
        "http://127.0.0.1:8006",
        "tauri://localhost",
    ];

    if let Ok(val) = std::env::var("XAVIER_ALLOWED_ORIGINS") {
        let parsed: Vec<HeaderValue> = val
            .split(',')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .filter_map(|s| HeaderValue::try_from(s).ok())
            .collect();
        if !parsed.is_empty() {
            return parsed;
        }
    }

    DEFAULT_ORIGINS
        .iter()
        .map(|&s| HeaderValue::from_static(s))
        .collect()
}

/// Build secure CORS policy layer (SEC-01).
pub fn build_cors_layer() -> CorsLayer {
    let origins = resolve_allowed_origins();

    let allowed_headers = [
        header::AUTHORIZATION,
        header::CONTENT_TYPE,
        HeaderName::from_static("x-xavier-token"),
        HeaderName::from_static("x-workspace-id"),
        HeaderName::from_static("x-session-id"),
        HeaderName::from_static("x-clearance"),
    ];

    let allowed_methods = [
        Method::GET,
        Method::POST,
        Method::PUT,
        Method::DELETE,
        Method::OPTIONS,
    ];

    CorsLayer::new()
        .allow_origin(AllowOrigin::list(origins))
        .allow_headers(allowed_headers)
        .allow_methods(allowed_methods)
        .allow_credentials(true)
}

/// Security headers middleware (SEC-06).
pub async fn security_headers_middleware(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("SAMEORIGIN"),
    );
    headers.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    let is_html = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/html"));
    if is_html {
        headers.insert(
            HeaderName::from_static("content-security-policy"),
            HeaderValue::from_static(PANEL_CONTENT_SECURITY_POLICY),
        );
        headers.insert(
            HeaderName::from_static("permissions-policy"),
            HeaderValue::from_static(PANEL_PERMISSIONS_POLICY),
        );
    }
    response
}

/// CSP for the panel HTML. Scripts are limited to the panel's own bundle (the
/// same policy the desktop shell enforces); outbound connections stay open to
/// https/wss and loopback because the panel talks to user-configured nodes.
const PANEL_CONTENT_SECURITY_POLICY: &str = "default-src 'self'; \
script-src 'self' 'wasm-unsafe-eval' https://challenges.cloudflare.com; style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; \
img-src 'self' data: blob: https:; font-src 'self' data: https://fonts.gstatic.com; \
connect-src 'self' https: wss: http://127.0.0.1:* ws://127.0.0.1:* http://localhost:* ws://localhost:*; \
object-src 'none'; base-uri 'none'; frame-src https://challenges.cloudflare.com; frame-ancestors 'none'; form-action 'self'";

/// Browser features the panel may use: microphone/camera for mesh voice
/// calls and WebAuthn; nothing else.
const PANEL_PERMISSIONS_POLICY: &str = "camera=(self), microphone=(self), \
geolocation=(), usb=(), serial=(), payment=(), \
publickey-credentials-get=(self), publickey-credentials-create=(self)";

/// Handler to list lab segments with clearance levels (WAVE-22.02)
pub async fn list_segments_handler() -> axum::response::Response {
    use axum::response::IntoResponse;
    let segments: Vec<serde_json::Value> = xavier::security::groups::LAB_SEGMENTS
        .iter()
        .map(|(id, name, level)| {
            serde_json::json!({
                "id": id,
                "name": name,
                "clearance": level.as_str(),
            })
        })
        .collect();
    (
        axum::http::StatusCode::OK,
        axum::Json(serde_json::json!({ "segments": segments })),
    )
        .into_response()
}

/// Handler to list documents under a segment space (WAVE-22.02)
pub async fn get_segment_documents_handler(
    axum::extract::State(state): axum::extract::State<CliState>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let space = xavier::memory::segments::SegmentSpace::new(state.memory.as_ref());
    match space.list(&id, 100).await {
        Ok(docs) => (
            axum::http::StatusCode::OK,
            axum::Json(serde_json::json!({
                "segment_id": id,
                "documents": docs,
            })),
        )
            .into_response(),
        Err(_) => (
            axum::http::StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({
                "error": format!("Segment '{}' not found", id)
            })),
        )
            .into_response(),
    }
}

/// Memory and MCP routes of the node, shared with the isolation tests so the
/// test composition cannot drift from production. Layers (auth, clearance,
/// rate limit, body limit) are applied by the caller.
pub fn clavis_routes() -> Router<CliState> {
    Router::new()
        .route(
            "/v1/clavis/keys/{key_name}",
            get(xavier::adapters::inbound::http::handlers::clavis::get_clavis_key_handler)
                .put(xavier::adapters::inbound::http::handlers::clavis::put_clavis_key_handler)
                .layer(middleware::from_fn(require_permission(|r| {
                    r.can_manage_secrets()
                }))),
        )
        .route(
            "/v1/clavis/proxy",
            post(xavier::adapters::inbound::http::handlers::clavis::clavis_proxy_handler).layer(
                middleware::from_fn(require_permission(|r| r.can_manage_secrets())),
            ),
        )
}

pub fn memory_routes() -> Router<CliState> {
    Router::new()
        .route("/memory/search", post(search_handler))
        .route(
            "/memory/get",
            get(crate::cli::handlers::memory::get_handler),
        )
        .route(
            "/memory/update",
            post(update_handler).layer(middleware::from_fn(require_permission(|r| {
                r.can_add_memory()
            }))),
        )
        .route(
            "/memory/delete",
            post(delete_handler).layer(middleware::from_fn(require_permission(|r| {
                r.can_delete_memory()
            }))),
        )
        .route(
            "/memory/reindex",
            post(reindex_handler).layer(middleware::from_fn(require_permission(|r| {
                r.can_add_memory()
            }))),
        )
        .route(
            "/v1/maintenance/reindex-embeddings",
            post(xavier::adapters::inbound::http::routes::maintenance_reindex_handler).layer(
                middleware::from_fn(xavier::middleware::require_permission(|r| {
                    r.can_edit_config()
                })),
            ),
        )
        .route("/memory/stats", get(stats_handler))
        .route("/v1/stats", get(stats_handler))
        .route("/memory/export", get(export_handler))
        .route("/memory/export-markdown", get(export_markdown_handler))
        .route("/v1/memory/export-markdown", get(export_markdown_handler))
        .route(
            "/memory/decay",
            post(decay_handler).layer(middleware::from_fn(require_permission(|r| {
                r.can_delete_memory()
            }))),
        )
        .route(
            "/memory/consolidate",
            post(consolidate_handler).layer(middleware::from_fn(require_permission(|r| {
                r.can_delete_memory()
            }))),
        )
        .route(
            "/memory/prune",
            post(memory_prune_handler).layer(middleware::from_fn(require_permission(|r| {
                r.can_delete_memory()
            }))),
        )
        .route("/memory/index-self", post(memory_index_self_handler))
        .route(
            "/memory/evict",
            axum::routing::delete(evict_handler).layer(middleware::from_fn(require_permission(
                |r| r.can_delete_memory(),
            ))),
        )
        .route("/memory/manage", post(manage_handler))
        .route("/memory/timeline/query", post(timeline_query_handler))
        .route("/v1/segments", get(list_segments_handler))
        .route(
            "/v1/segments/{id}/documents",
            get(get_segment_documents_handler),
        )
        .route(
            "/v1/memories",
            post(
                add_handler.layer(middleware::from_fn(require_permission(|r| {
                    r.can_add_memory()
                }))),
            )
            .get(stats_handler),
        )
        // Sync write path: it persists client-supplied records, so it carries
        // the same write permission gate as the single-record add route.
        .route(
            "/v1/memory/push",
            post(crate::cli::handlers::memory::memory_push_handler).layer(middleware::from_fn(
                require_permission(|r| r.can_add_memory()),
            )),
        )
        .route(
            "/v1/memories/search",
            post(xavier::server::v1_api::v1_memories_search),
        )
        .route(
            "/v1/memories/prune",
            post(xavier::server::v1_api::v1_memories_prune).layer(middleware::from_fn(
                require_permission(|r| r.can_edit_config()),
            )),
        )
        .route(
            "/v1/memories/consolidate",
            post(xavier::server::v1_api::v1_memories_consolidate).layer(middleware::from_fn(
                require_permission(|r| r.can_delete_memory()),
            )),
        )
        .route(
            "/v1/events",
            post(xavier::server::v1_api::v1_events_add).get(xavier::server::v1_api::v1_events_list),
        )
        .route(
            "/v1/context/assemble",
            post(xavier::server::v1_api::v1_context_assemble),
        )
        .route(
            "/v1/context/package",
            post(xavier::server::v1_api::v1_context_package),
        )
        .route(
            "/v1/memory/recall-eval",
            post(xavier::server::v1_api::v1_memory_recall_eval),
        )
        .route(
            "/v1/memory/recall/stats",
            get(xavier::server::v1_api::v1_memory_recall_stats),
        )
        .route(
            "/v1/memories/{id}",
            get(xavier::server::v1_api::v1_memories_get)
                .put(
                    xavier::server::v1_api::v1_memories_update.layer(middleware::from_fn(
                        require_permission(|r| r.can_add_memory()),
                    )),
                )
                .delete(
                    xavier::server::v1_api::v1_memories_delete.layer(middleware::from_fn(
                        require_permission(|r| r.can_delete_memory()),
                    )),
                ),
        )
        .route(
            "/v1/memories/{id}/outline",
            get(xavier::server::v1_api::v1_memories_outline),
        )
        .route(
            "/v1/memories/graph",
            get(xavier::server::v1_api::v1_memories_graph),
        )
        .route(
            "/v1/graph/export",
            get(xavier::server::v1_api::v1_graph_export),
        )
        .route("/mcp/tools", get(mcp_tools_handler))
        .route("/mcp/tools/call", post(mcp_tools_call_handler))
}

/// Memory routes that accept large bodies (the caller adds the body limit).
pub fn memory_large_body_routes() -> Router<CliState> {
    Router::new()
        .route(
            "/memory/add",
            post(add_handler).layer(middleware::from_fn(require_permission(|r| {
                r.can_add_memory()
            }))),
        )
        .route(
            "/v1/memories/import",
            post(xavier::server::v1_import::v1_memories_import).layer(middleware::from_fn(
                require_permission(|r| r.can_add_memory()),
            )),
        )
        .route("/memory/export-pack", post(export_pack_handler))
}

/// Initialize the node master key (OS keyring first, then the encrypted
/// fallback file `~/.xavier/master.key`, minting only when neither exists).
///
/// MUST run before anything creates a file under the node data dir: the
/// keystore guard refuses to mint a key once that directory holds node
/// material (`node/record.key`, or a `vec-store.sqlite3*` /
/// `memory-store.sqlite3*` store), because a freshly minted key could not read
/// whatever is already sealed there. That check is what makes a reinstall or a
/// lost keyring fail closed instead of silently re-encrypting a live node, and
/// it stays exactly as strict as before: only the *order* changes.
pub(crate) fn init_node_master_key() -> Result<xavier::keystore::MasterKeyManager> {
    xavier::keystore::MasterKeyManager::load_or_init()
}

/// Open the node's memory store, with the node master key already in place.
///
/// This is the daemon's store-opening ORDER as one function, because the order
/// is load-bearing. `VecSqliteMemoryStore::new` creates
/// `<data>/vec-store.sqlite3` while opening its pool, so initializing the key
/// afterwards made a fresh install with no keyring available (headless CI, a
/// scrubbed temp `HOME`) see the store file this very process had just created
/// and conclude the node already existed: the key was never minted and boot
/// died with "existing node data found in <data dir>" before `/health` ever
/// answered.
///
/// Key first is what fixes it: an empty data dir mints normally, and a data dir
/// that was already populated still fails closed (now before a single byte is
/// written into it). Later callers — `AuthDb::new` through the secrets vault,
/// and espacio's `MasterNodeKek` — re-enter `load_or_init` and adopt the key
/// that is now on disk, so the key is initialized once and reused, never minted
/// twice.
pub(crate) async fn open_node_memory_store(
    config: VecSqliteStoreConfig,
) -> Result<(VecSqliteMemoryStore, xavier::keystore::MasterKeyManager)> {
    let master_key = init_node_master_key()?;
    let store = VecSqliteMemoryStore::new(config).await?;
    Ok((store, master_key))
}

/// Refuse to serve HTTP without a configured token.
fn ensure_http_token_configured(token: &str) -> Result<()> {
    if token.trim().is_empty() {
        return Err(anyhow!(
            "XAVIER_TOKEN is not configured; refusing to start the HTTP server without a token"
        ));
    }
    Ok(())
}

/// Importers owned by one process of the periodic ingestion loop.
///
/// Built once, outside the cycle loop. Each cursor file is
/// `{data_dir}/ingest-cursors/<source>.json`, so a later process skips sources
/// that have not changed. Without those files a new process full-scans.
struct SessionImporters {
    antigravity: xavier::memory::antigravity_importer::AntigravityImporter,
    opencode: xavier::memory::opencode_importer::OpenCodeImporter,
    hermes: xavier::memory::hermes_importer::HermesImporter,
    codex: xavier::memory::codex_importer::CodexImporter,
}

fn build_session_importers(
    data_dir: &std::path::Path,
    embedder: Arc<dyn xavier::embedding::Embedder>,
) -> SessionImporters {
    let cursors = data_dir.join("ingest-cursors");
    SessionImporters {
        antigravity: xavier::memory::antigravity_importer::AntigravityImporter::new()
            .with_embedder(embedder.clone())
            .with_cursor_path(cursors.join("antigravity.json")),
        opencode: xavier::memory::opencode_importer::OpenCodeImporter::new()
            .with_embedder(embedder.clone())
            .with_cursor_path(cursors.join("opencode.json")),
        hermes: xavier::memory::hermes_importer::HermesImporter::new()
            .with_embedder(embedder.clone())
            .with_cursor_path(cursors.join("hermes.json")),
        codex: xavier::memory::codex_importer::CodexImporter::with_embedder(embedder)
            .with_cursor_path(cursors.join("codex.json")),
    }
}

/// Values `start_http_server` builds with side effects and passes to `build_app`.
#[derive(Clone)]
pub struct AppDeps {
    pub workspace_ctx: xavier::workspace::WorkspaceContext,
    pub space_manager: Option<std::sync::Arc<xavier::espacio::SpaceManager>>,
    pub maloca_router: axum::Router<()>,
    pub event_bus_for_ws: xavier::coordination::XavierEventBus,
    pub no_ui: bool,
}

/// `POST /v1/explain` over the live workspace: git history, code graph, memory and
/// the configured LLM. Merged into `protected_routes`, so the same auth layer applies.
fn explain_routes(state: &CliState) -> Router {
    use tokio::runtime::Handle;
    use xavier::explain::{
        CodeGraphSource, EvidenceSource, GitHistorySource, MemorySource, ProviderExplanationModel,
        QmdMemorySearch,
    };
    use xavier::server::explain_route::{router, ExplainDeps};

    let code_graph = Arc::clone(&state.code_graph);
    let memory = Arc::new(QmdMemorySearch::new(Arc::clone(&state.qmd_memory)));
    // Runs on a blocking thread per request; the read guard is dropped before any await.
    let sources: Arc<dyn Fn() -> Vec<Box<dyn EvidenceSource + Send>> + Send + Sync> =
        Arc::new(move || -> Vec<Box<dyn EvidenceSource + Send>> {
            let engine = code_graph.blocking_read().query.clone();
            let list: Vec<Box<dyn EvidenceSource + Send>> = vec![
                Box::new(GitHistorySource),
                Box::new(CodeGraphSource::new(engine)),
                Box::new(MemorySource::new(memory.clone(), Handle::current())),
            ];
            list
        });
    router(ExplainDeps {
        repo_root: state.workspace_dir.clone(),
        sources,
        model: Arc::new(ProviderExplanationModel::from_explain_env()),
    })
}

/// Assemble the production router (routes and layers only, no boot side effects).
/// Route groups whose features are deferred to V1.1 in `.gitcore/features.json`
/// (marketplace, identity verification network). Mounted only with the
/// `v1-deferred-routes` feature (ADR-052).
#[cfg(all(feature = "v1-deferred-routes", feature = "data-commons"))]
fn deferred_marketplace_identity_routes() -> Router<CliState> {
    Router::new()
        .route(
            "/v1/marketplace/datasets",
            post(xavier::adapters::inbound::http::handlers::list_dataset_handler).layer(
                axum::middleware::from_fn(require_permission(|r| r.can_add_memory())),
            ),
        )
        .route(
            "/v1/marketplace/datasets",
            get(xavier::adapters::inbound::http::handlers::list_active_datasets_handler),
        )
        .route(
            "/v1/marketplace/datasets/{id}/query",
            post(xavier::adapters::inbound::http::handlers::query_dataset_handler),
        )
        .route(
            "/v1/marketplace/datasets/{id}",
            delete(xavier::adapters::inbound::http::handlers::revoke_dataset_handler).layer(
                axum::middleware::from_fn(require_permission(|r| r.can_delete_memory())),
            ),
        )
        .route(
            "/v1/marketplace/pricing",
            get(xavier::adapters::inbound::http::handlers::get_pricing_preview_handler),
        )
        // ── Identity Verification Network (IVN) API ─────────────────────────
        .route(
            "/v1/identity/request",
            post(xavier::adapters::inbound::http::handlers::create_identity_request_handler).layer(
                axum::middleware::from_fn(require_permission(|r| r.can_add_memory())),
            ),
        )
        .route(
            "/v1/identity/request/{id}",
            get(xavier::adapters::inbound::http::handlers::get_identity_request_handler),
        )
        .route(
            "/v1/identity/{id}/vote",
            post(xavier::adapters::inbound::http::handlers::vote_identity_request_handler).layer(
                axum::middleware::from_fn(require_permission(|r| r.can_add_memory())),
            ),
        )
        .route(
            "/v1/identity/requests",
            get(xavier::adapters::inbound::http::handlers::list_identity_requests_handler),
        )
        .route(
            "/v1/identity/verified",
            get(xavier::adapters::inbound::http::handlers::list_verified_nodes_handler),
        )
        .route(
            "/v1/ivn/karma/{agent}",
            get(xavier::adapters::inbound::http::handlers::ivn::get_ivn_karma_handler),
        )
}

#[cfg(not(all(feature = "v1-deferred-routes", feature = "data-commons")))]
fn deferred_marketplace_identity_routes() -> Router<CliState> {
    Router::new()
}

/// Workspace federation, consent and bridges (deferred mesh features, ADR-052).
#[cfg(feature = "v1-deferred-routes")]
fn deferred_mesh_federation_routes() -> Router<CliState> {
    Router::new()
        .route(
            "/v1/mesh/workspaces/share",
            post(
                crate::cli::handlers::mesh::share_workspace_handler.layer(middleware::from_fn(
                    require_permission(|r| r.can_edit_config()),
                )),
            ),
        )
        .route(
            "/v1/mesh/workspaces/join",
            post(
                crate::cli::handlers::mesh::join_workspace_handler.layer(middleware::from_fn(
                    require_permission(|r| r.can_edit_config()),
                )),
            ),
        )
        .route(
            "/v1/mesh/workspaces/query",
            post(crate::cli::handlers::mesh::query_workspace_handler),
        )
        .route(
            "/v1/mesh/consent/revoke",
            post(
                crate::cli::handlers::mesh::revoke_consent_handler.layer(middleware::from_fn(
                    require_permission(|r| r.can_edit_config()),
                )),
            ),
        )
        .route(
            "/v1/mesh/consent/list",
            get(crate::cli::handlers::mesh::list_consents_handler),
        )
        .route(
            "/v1/mesh/bridges",
            post(
                crate::cli::handlers::mesh::create_bridge_handler.layer(middleware::from_fn(
                    require_permission(|r| r.can_edit_config()),
                )),
            )
            .get(crate::cli::handlers::mesh::list_bridges_handler),
        )
        .route(
            "/v1/mesh/bridges/{id}",
            delete(
                crate::cli::handlers::mesh::delete_bridge_handler.layer(middleware::from_fn(
                    require_permission(|r| r.can_edit_config()),
                )),
            ),
        )
}

#[cfg(not(feature = "v1-deferred-routes"))]
fn deferred_mesh_federation_routes() -> Router<CliState> {
    Router::new()
}

#[cfg(feature = "experimental-training")]
#[path = "training_studio.rs"]
mod training_studio;

pub fn build_app(state: CliState, deps: AppDeps) -> axum::Router {
    use axum::Extension;

    let AppDeps {
        workspace_ctx,
        space_manager,
        maloca_router,
        event_bus_for_ws,
        #[cfg_attr(not(feature = "panel-ui"), allow(unused_variables))]
        no_ui,
    } = deps;

    let protected_routes = Router::new().route(
        "/admin/recovery/key",
        get(crate::cli::commands::recovery::record_key_identity_handler),
    );

    #[cfg(feature = "experimental-training")]
    let protected_routes = protected_routes
        .merge(
            // Permission layer (`can_edit_config`) is attached inside `routes()`.
            training_studio::routes(),
        )
        .merge({
            let data_dir = state.workspace_dir.clone().join("data");
            let cfg = xavier::training::routes::TrainingJobsConfig::from_env(
                data_dir.join("training"),
                data_dir.join("datasets"),
            );
            xavier::training::routes::router(cfg)
                .unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "training jobs API disabled");
                    Router::new()
                })
                .with_state(())
        });
    #[cfg(all(feature = "experimental-training", feature = "data-commons"))]
    let protected_routes = protected_routes.merge(
        xavier::server::training_routes::router(xavier::server::training_routes::TrainingState {
            db_path: std::path::PathBuf::from(
                std::env::var("XAVIER_TELEMETRY_DB_PATH")
                    .unwrap_or_else(|_| ".xavier/telemetry.db".to_string()),
            ),
            data_dir: state.workspace_dir.clone().join("data/datasets"),
        })
        .with_state(()),
    );

    let protected_routes = protected_routes
        .nest(
            "/auth/google",
            xavier::server::auth_routes::router(
                xavier::server::auth_routes::GoogleOAuthState::default(),
            )
            .with_state(()),
        )
        .merge(
            xavier::server::f12_routes::router(xavier::server::f12_routes::F12State::for_server(
                // The mounted root follows the CLI state this router was built
                // with: resolving ambient settings here made every test that
                // builds the production router write into the registry a
                // packaged daemon reads (#4237 review M3).
                xavier::mesh::pairing_registry::f12_data_dir_for(&state.workspace_dir),
                xavier::mesh::node::NodeIdentity::load_or_create()
                    .map(Arc::new)
                    .map_err(|e| tracing::warn!(error = %e, "private mesh sync disabled"))
                    .ok(),
                state.store.clone(),
            ))
            .with_state(()),
        )
        .merge(
            xavier::server::mesh_governance_routes::router(
                xavier::server::mesh_governance_routes::MeshGovernanceState::new(),
            )
            .with_state(()),
        )
        .merge(
            xavier::server::mesh_network_routes::router(
                xavier::server::mesh_network_routes::MeshNetworkState::new(
                    state.workspace_dir.clone().join("data"),
                ),
            )
            .with_state(()),
        )
        // ── DocBot & Document Management API ────────────────────────────────
        .nest(
            "/api/docbot/v1",
            {
                let docbot_db_path = state
                    .workspace_dir
                    .clone()
                    .join("data/docbot_collections.db");
                if let Some(parent) = docbot_db_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let docbot_store = Arc::new(
                    xavier::collections::store::CollectionStore::open(&docbot_db_path)
                        .unwrap_or_else(|_| {
                            let mem_path =
                                std::env::temp_dir().join("docbot_collections_fallback.db");
                            xavier::collections::store::CollectionStore::open(&mem_path)
                                .expect("fallback docbot store")
                        }),
                );
                let docbot_pipeline = Arc::new(xavier::rag::pipeline::DocBotPipeline::new(
                    docbot_store.clone(),
                    xavier::rag::llm_adapter::LlmConfig {
                        backend: xavier::rag::llm_adapter::LlmBackend::RetrievalOnly,
                        ..Default::default()
                    },
                    xavier::rag::pipeline::PipelineConfig::default(),
                ));
                let docbot_state = xavier::server::docbot_routes::DocBotState {
                    store: docbot_store,
                    pipeline: docbot_pipeline,
                    chunk_config: xavier::collections::indexer::ChunkConfig::default(),
                };
                xavier::server::docbot_routes::docbot_router(docbot_state)
            }
            .with_state(()),
        )
        // ── PageIndex tree retrieval API (same auth as the rest) ────────────
        .merge({
            #[cfg(feature = "pageindex")]
            let pageindex = Router::new().nest(
                "/v1/pageindex",
                xavier::server::pageindex_routes::router(
                    xavier::pageindex_glue::state::shared_state(),
                ),
            );
            #[cfg(not(feature = "pageindex"))]
            let pageindex = Router::new();
            pageindex.with_state(())
        })
        // ── Memory Sync endpoints ──────────────────────────────────────────
        .route(
            "/v1/memory/manifest",
            get(crate::cli::handlers::memory::memory_manifest_handler),
        )
        .route(
            "/v1/memory/pull",
            post(crate::cli::handlers::memory::memory_pull_handler).layer(middleware::from_fn(
                require_permission(|r| r.can_add_memory()),
            )),
        )
        .route(
            "/v1/memory/pull-since/{workspace_id}/{since}",
            get(crate::cli::handlers::memory::memory_pull_since_handler),
        )
        .route(
            "/api/v1/memory/sync/push",
            post(xavier::adapters::inbound::http::handlers::sync::sync_push_handler).layer(
                middleware::from_fn(require_permission(|r| r.can_add_memory())),
            ),
        )
        .route(
            "/api/v1/memory/sync/pull",
            post(xavier::adapters::inbound::http::handlers::sync::sync_pull_handler).layer(
                middleware::from_fn(require_permission(|r| r.can_add_memory())),
            ),
        )
        .route(
            "/api/v1/memory/sync/status",
            get(xavier::adapters::inbound::http::handlers::sync::sync_status_handler),
        )
        .route(
            "/api/v1/memory/sync/resolve/{conflict_id}",
            post(xavier::adapters::inbound::http::handlers::sync::sync_resolve_handler),
        )
        .merge(memory_routes())
        .route("/agents", get(agent_list_handler))
        .route("/workspace/default", get(workspace_info_handler))
        // ── Clavis Key Vault API ─────────────────────────────────────────
        // Mounted here as well as in `routes::create_router()`: the live
        // `xavier http` server builds its router in this module, so routing
        // the endpoints only in `routes.rs` left them 404 in production while
        // the handler tests (which call `create_router()`) stayed green.
        .merge(clavis_routes())
        // ── Data Marketplace API ──────────────────────────────────────────
        .merge({
            #[cfg(feature = "market-v2")]
            {
                xavier::market_v2::mount(Router::new())
            }
            #[cfg(not(feature = "market-v2"))]
            {
                Router::new()
            }
        })
        .merge(deferred_marketplace_identity_routes())
        .route(
            "/v1/workspaces/db",
            post(create_workspace_db_handler)
                .layer(middleware::from_fn(require_permission(|r| {
                    r.can_manage_users()
                })))
                .get(list_workspace_dbs_handler),
        )
        .route(
            "/v1/workspaces/db/{id}",
            delete(delete_workspace_db_handler).layer(middleware::from_fn(require_permission(
                |r| r.can_manage_users(),
            ))),
        )
        .route(
            "/v1/onboarding/suggestions",
            get(onboarding_suggestions_handler),
        )
        .route("/v1/auth/sessions", get(list_sessions_handler))
        .route(
            "/v1/auth/sessions/{id}",
            delete(revoke_session_handler).layer(middleware::from_fn(require_permission(|r| {
                r.can_manage_users()
            }))),
        )
        .route(
            "/v1/admin/stores",
            get(crate::cli::handlers::stores_admin::admin_stores_handler),
        )
        // Memory Knowledge Graph (EntityGraph)
        .route("/memory/graph/entities", get(memory_graph_list_entities))
        .route(
            "/memory/graph/entities/{entity_id}",
            get(memory_graph_entity),
        )
        .route("/memory/graph/relations", get(memory_graph_relations))
        .route("/memory/graph/view", get(memory_graph_view))
        .route("/code/find", post(code_find_handler))
        // #2580: index, dump and load read and write the filesystem, so each
        // sits behind the Admin role gate. The routes and their gate live in
        // `code_fs_routes` so the router tests cover this very wiring (#2793).
        .merge(crate::cli::handlers::code::code_fs_routes())
        .route("/code/search", post(code_search_handler))
        .route("/code/memories", post(code_memories_handler))
        .route("/code/context", post(code_context_handler))
        .route("/code/stats", get(code_stats_handler))
        .route("/code/sidecar/status", get(code_sidecar_status_handler))
        .route(
            "/code/sync",
            post(code_sync_handler).layer(middleware::from_fn(require_permission(|r| {
                r.can_edit_config()
            }))),
        )
        .route("/code/dependencies", post(code_dependencies_handler))
        .route(
            "/code/reverse-dependencies",
            post(code_reverse_dependencies_handler),
        )
        .route("/code/call-chain", post(code_call_chain_handler))
        .route("/code/blast-radius", post(code_blast_radius_handler))
        .route("/code/situ", post(code_situ_handler))
        // Code graph canvas projection
        .route("/code/graph/view", get(code_graph_view_handler))
        .route("/code/hubs", get(code_hubs_handler))
        .route("/code/hotspots", get(code_hotspots_handler))
        .route("/v1/account/usage", get(account_usage_handler))
        .route("/v1/embeddings", post(embed_handler))
        .route("/v1/embeddings/stats", get(embedding_stats_handler))
        .route("/v1/auth/session", post(session_create_handler))
        // Deprecated legacy user-auth API (GH #2545): these paths used to be documented as
        // canonical but were backed by a user store nothing ever populated. They now answer
        // 308 (equivalent contract at /auth/*) or 410 (no direct successor) instead of a
        // silent 401/404 — see `src/cli/handlers/auth.rs` module docs for the full rationale.
        // `/v1/auth/sessions*` (root-token sessions, routed above) is unrelated and unaffected.
        .nest(
            "/v1/auth",
            Router::new()
                .route("/login", post(deprecated_v1_login_handler))
                .route("/register", post(deprecated_v1_register_handler))
                .route("/refresh", post(deprecated_v1_refresh_handler))
                .route("/logout", post(deprecated_v1_logout_handler))
                .route("/recover", post(deprecated_v1_recover_handler))
                .route("/totp/verify", post(deprecated_v1_totp_verify_handler))
                .route("/totp/setup", post(deprecated_v1_totp_setup_handler)),
        )
        .route("/security/scan", post(security_scan_handler))
        .route("/memory/query", post(memory_query_handler))
        .route("/session/compact", post(session_compact_handler))
        .merge(skill_api_routes())
        .route(
            "/api/memory/health",
            get(xavier::api::skills::memory_health),
        )
        .route(
            "/api/timeline/slice",
            post(xavier::api::timeline::get_time_slice),
        )
        .route("/timeline", get(xavier::api::timeline::timeline_summary))
        .merge(crate::cli::maloca_wiring::maloca_static_routes())
        .route(
            "/api/settings/cloud-node",
            get(xavier::api::settings::get_cloud_node).post(
                xavier::api::settings::update_cloud_node.layer(middleware::from_fn(
                    require_permission(|r| r.can_edit_config()),
                )),
            ),
        )
        .route(
            "/api/settings/discord",
            get(xavier::api::settings::get_discord_settings).post(
                xavier::api::settings::update_discord_settings.layer(middleware::from_fn(
                    require_permission(|r| r.can_edit_config()),
                )),
            ),
        )
        .route(
            "/api/settings/discord/test",
            post(
                xavier::api::settings::test_discord_connection.layer(middleware::from_fn(
                    require_permission(|r| r.can_edit_config()),
                )),
            ),
        )
        .route(
            "/api/settings/telegram",
            get(xavier::api::settings::get_telegram_settings).post(
                xavier::api::settings::update_telegram_settings.layer(middleware::from_fn(
                    require_permission(|r| r.can_edit_config()),
                )),
            ),
        )
        .route(
            "/api/settings/telegram/test",
            post(
                xavier::api::settings::test_telegram_connection.layer(middleware::from_fn(
                    require_permission(|r| r.can_edit_config()),
                )),
            ),
        )
        .route("/xavier/events/session", post(session_event_handler))
        .route(
            "/xavier/events",
            get(xavier::adapters::inbound::http::routes::events_replay_handler),
        )
        .route("/xavier/time/metric", post(time_metric_handler))
        .route("/xavier/agents/register", post(agent_register_handler))
        .route("/xavier/agents/active", get(agent_active_handler))
        .route("/xavier/agents/scan", get(agent_scan_handler))
        .route("/xavier/agents/index", post(agent_index_handler))
        .route("/xavier/openclaw/scan", get(openclaw_scan_handler))
        .route("/xavier/openclaw/index", post(openclaw_index_handler))
        .route(
            "/xavier/codex/index",
            post(crate::cli::handlers::agent::codex_index_handler),
        )
        .route(
            "/xavier/jules/index",
            post(crate::cli::handlers::agent::jules_index_handler),
        )
        .route(
            "/xavier/antigravity/index",
            post(crate::cli::handlers::agent::antigravity_index_handler),
        )
        .route(
            "/xavier/opencode/index",
            post(crate::cli::handlers::agent::opencode_index_handler),
        )
        .route("/xavier/agents/sync", post(agent_sync_handler))
        .route(
            "/xavier/agents/{id}/heartbeat",
            post(agent_heartbeat_handler),
        )
        .route("/xavier/agents/{id}/push", post(agent_push_context_handler))
        .route(
            "/xavier/agents/{id}/unregister",
            post(agent_unregister_handler),
        )
        .route(
            "/xavier/agents/{id}/task/complete",
            post(agent_task_complete_handler),
        )
        .route(
            "/xavier/agents/{id}/task/failed",
            post(agent_task_failed_handler),
        )
        .route("/xavier/sync/check", post(sync_check_handler))
        .route("/xavier/sync/check", get(sync_check_handler))
        .route("/xavier/verify/save", post(verify_save_handler))
        .merge(xavier::server::http::context::context_regenerate_routes())
        .route(
            "/v1/context/deepen",
            post(xavier::server::http::context::v1_context_deepen),
        )
        .route(
            "/v1/context/stats",
            get(xavier::server::http::context::v1_context_stats),
        )
        .route(
            "/panel/api/threads",
            get(panel_list_threads).post(panel_create_thread),
        )
        .route(
            "/panel/api/threads/{thread_id}",
            get(panel_get_thread).delete(panel_delete_thread),
        )
        .route(
            "/panel/api/bookmarks",
            get(list_bookmarks).post(save_bookmark),
        )
        .route("/panel/api/widgets", get(list_widgets).post(save_widget))
        .route("/panel/api/graph", get(get_graph).post(save_graph))
        .merge(crate::cli::handlers::secrets::secrets_routes())
        .route(
            "/v1/proxy/chat/completions",
            post(crate::cli::proxy::chat_proxy),
        )
        .route(
            "/v1/proxy/chat/completions/batch",
            post(crate::cli::proxy::chat_batch_proxy),
        )
        .route("/v1/proxy/request", post(crate::cli::proxy::generic_proxy))
        .route("/v1/security/approve", post(security_approve_handler))
        .route(
            "/security/tokens",
            get(list_tokens_handler).post(create_token_handler.layer(middleware::from_fn(
                require_permission(|r| r.can_manage_users()),
            ))),
        )
        .route(
            "/security/tokens/{id}",
            delete(revoke_token_handler)
                .patch(set_token_paused_handler)
                .layer(middleware::from_fn(require_permission(|r| {
                    r.can_manage_users()
                }))),
        )
        .route(
            "/security/tokens/{id}/rotate",
            post(rotate_token_handler).layer(middleware::from_fn(require_permission(|r| {
                r.can_manage_users()
            }))),
        )
        .route("/auth/recovery/seed/show", post(seed_show_handler))
        .route("/auth/recovery/seed/verify", post(seed_verify_handler))
        .route(
            "/auth/recovery/backup-codes",
            post(backup_codes_generate_handler),
        )
        .route("/auth/recovery/reset", post(password_reset_handler))
        .route("/auth/recovery/master-key", post(master_key_handler))
        .route("/v1/usage/status/{provider}", get(usage_status_handler))
        .route("/v1/usage/update", post(usage_update_handler))
        .route("/v1/usage/cooldown", post(usage_cooldown_handler))
        .route("/v1/tasks", get(tasks_list_handler))
        .route("/v1/tasks/sync", post(tasks_sync_handler))
        .route("/v1/tasks/{id}/run", post(tasks_run_handler))
        .route("/v1/usage/track", post(usage_track_handler))
        .route("/v1/usage/summary/{provider}", get(usage_summary_handler))
        .route(
            "/v1/providers/quota",
            get(crate::cli::handlers::quota::v1_providers_quota),
        )
        // ── Headless API (issue #624) ─────────────────────────────────────
        .route(
            "/v1/system/health",
            get(crate::cli::handlers::headless_api::headless_health),
        )
        .route(
            "/v1/system/scan",
            get(crate::cli::handlers::headless_api::headless_system_scan),
        )
        .route(
            "/v1/system/info",
            get(crate::cli::handlers::headless_api::headless_system_info),
        )
        .route(
            "/v1/system/update/check",
            get(crate::cli::handlers::headless_api::headless_system_update_check),
        )
        .route(
            "/v1/system/update/apply",
            post(
                crate::cli::handlers::headless_api::headless_system_update_apply.layer(
                    middleware::from_fn(require_permission(|r| r.can_edit_config())),
                ),
            ),
        )
        .route(
            "/v1/chat/completions",
            post(crate::cli::handlers::headless_api::headless_chat),
        )
        // ── Ollama API (Model pull/list/set-active) ─────────────────────
        .route(
            "/v1/ollama/models",
            get(crate::cli::handlers::ollama_models::list_models_handler),
        )
        .route(
            "/v1/ollama/pull",
            post(crate::cli::handlers::ollama_models::pull_model_handler).layer(
                middleware::from_fn(require_permission(|r| r.can_edit_config())),
            ),
        )
        .route(
            "/v1/ollama/active",
            get(crate::cli::handlers::ollama_models::get_active_handler).post(
                crate::cli::handlers::ollama_models::set_active_handler.layer(middleware::from_fn(
                    require_permission(|r| r.can_edit_config()),
                )),
            ),
        )
        // ── Offline Models API ──────────────────────────────────────────
        .route(
            "/v1/offline/config",
            get(crate::cli::handlers::offline_models::get_offline_config_handler).post(
                crate::cli::handlers::offline_models::update_offline_config_handler.layer(
                    middleware::from_fn(require_permission(|r| r.can_edit_config())),
                ),
            ),
        )
        .route(
            "/v1/offline/models",
            get(crate::cli::handlers::offline_models::list_offline_models_handler),
        )
        .route(
            "/v1/offline/status",
            get(crate::cli::handlers::offline_models::get_offline_status_handler),
        )
        .route(
            "/v1/offline/download",
            post(crate::cli::handlers::offline_models::download_offline_model_handler).layer(
                middleware::from_fn(require_permission(|r| r.can_edit_config())),
            ),
        )
        .route(
            "/v1/config/providers",
            get(crate::cli::handlers::config::get_providers_config_handler).post(
                crate::cli::handlers::config::update_providers_config_handler.layer(
                    middleware::from_fn(require_permission(|r| r.can_edit_config())),
                ),
            ),
        )
        .route(
            "/v1/providers",
            get(crate::cli::handlers::headless_api::headless_providers),
        )
        .route(
            "/v1/providers/status",
            get(crate::cli::handlers::headless_api::headless_provider_status),
        )
        .route(
            "/v1/providers/switch",
            post(
                crate::cli::handlers::headless_api::headless_switch_provider.layer(
                    middleware::from_fn(require_permission(|r| r.can_edit_config())),
                ),
            ),
        )
        .route(
            "/v1/quota",
            get(crate::cli::handlers::headless_api::headless_quota),
        )
        .route(
            "/v1/usage",
            get(crate::cli::handlers::headless_api::headless_usage),
        )
        .route(
            "/v1/agents",
            get(crate::cli::handlers::headless_api::headless_agents),
        )
        .route(
            "/v1/agents/spawn",
            post(
                crate::cli::handlers::headless_api::headless_spawn.layer(middleware::from_fn(
                    require_permission(|r| r.can_edit_config()),
                )),
            ),
        )
        .route(
            "/v1/agents/mini-experts",
            get(crate::cli::handlers::mini_experts::list_experts_handler),
        )
        .route(
            "/v1/agents/mini-experts/invoke",
            post(crate::cli::handlers::mini_experts::invoke_expert_handler).layer(
                middleware::from_fn(require_permission(|r| r.can_add_memory())),
            ),
        )
        .route(
            "/v1/agents/mini-experts/{name}",
            get(crate::cli::handlers::mini_experts::get_expert_handler),
        )
        .route(
            "/v1/memory/search",
            post(crate::cli::handlers::memory::search_handler),
        )
        .route(
            "/v1/memory/add",
            post(
                add_handler.layer(middleware::from_fn(require_permission(|r| {
                    r.can_add_memory()
                }))),
            ),
        )
        .route(
            "/v1/memory/export",
            get(xavier::server::v1_api::v1_memories_export),
        )
        // ── Mesh API ──────────────────────────────────────────────────────
        .route(
            "/v1/mesh/identity",
            get(xavier::server::v1_api::v1_mesh_identity),
        )
        .route(
            "/v1/mesh/health",
            get(xavier::server::v1_api::v1_mesh_health),
        )
        .route(
            "/v1/mesh/handshake",
            post(xavier::server::v1_api::v1_mesh_handshake),
        )
        .route(
            "/v1/mesh/cloud",
            get(xavier::server::v1_api::v1_mesh_cloud_get).put(
                xavier::server::v1_api::v1_mesh_cloud_update.layer(middleware::from_fn(
                    require_permission(|r| r.can_edit_config()),
                )),
            ),
        )
        .route(
            "/v1/mesh/data_commons/opt_in",
            get(xavier::server::v1_api::v1_mesh_data_commons_get).post(
                xavier::server::v1_api::v1_mesh_data_commons_opt_in.layer(middleware::from_fn(
                    require_permission(|r| r.can_edit_config()),
                )),
            ),
        )
        .route(
            "/v1/mesh/manifest",
            get(xavier::server::v1_api::v1_mesh_manifest),
        )
        .route(
            "/v1/mesh/chunks/request",
            post(xavier::server::v1_api::v1_mesh_chunks_request),
        )
        .route(
            "/v1/mesh/chunks/push",
            post(xavier::server::v1_api::v1_mesh_chunks_push),
        );

    #[cfg(feature = "espacio-mesh")]
    let protected_routes = protected_routes.route(
        "/v1/mesh/espacio/sync",
        post(xavier::server::v1_api::v1_mesh_espacio_sync),
    );

    let protected_routes = protected_routes
        .route(
            "/v1/sessions/{session_id}/export",
            get(xavier::server::v1_api::v1_session_export),
        )
        .route(
            "/v1/sessions/import",
            post(xavier::server::v1_api::v1_session_import),
        )
        .route(
            "/v1/mesh/session/{session_id}/share",
            post(xavier::server::v1_api::v1_mesh_session_share),
        )
        .route(
            "/v1/mesh/status",
            get(crate::cli::handlers::mesh::v1_mesh_status_handler),
        );

    #[cfg(feature = "experimental-telecom")]
    let protected_routes = protected_routes
        .route(
            "/v1/mesh/chat/send",
            post(xavier::server::mesh_chat_routes::v1_mesh_chat_send),
        )
        .route(
            "/v1/mesh/chat/history/{room_or_peer}",
            get(xavier::server::mesh_chat_routes::v1_mesh_chat_history),
        )
        .route(
            "/v1/mesh/chat/signal",
            post(xavier::server::mesh_chat_routes::v1_mesh_chat_signal),
        );

    let protected_routes = protected_routes
        .route(
            "/mesh/public/nodes",
            get(crate::cli::handlers::nodes::list_public_nodes_handler),
        )
        .route(
            "/v1/mesh/public/nodes",
            get(crate::cli::handlers::nodes::list_public_nodes_handler),
        )
        .route(
            "/v1/mesh/peers",
            get(list_peers_handler).post(crate::cli::handlers::mesh::add_peer_handler.layer(
                middleware::from_fn(require_permission(|r| r.can_edit_config())),
            )),
        )
        .route(
            "/v1/mesh/peers/pair",
            post(
                pair_peer_handler.layer(middleware::from_fn(require_permission(|r| {
                    r.can_edit_config()
                }))),
            ),
        )
        .route("/v1/mesh/peers/decode", post(decode_pairing_code_handler))
        .route(
            "/v1/mesh/peers/generate-code",
            post(generate_pairing_code_handler),
        )
        .route(
            "/v1/mesh/peers/{node_id}/acl",
            put(
                update_peer_acl_handler.layer(middleware::from_fn(require_permission(|r| {
                    r.can_edit_config()
                }))),
            ),
        )
        .route(
            "/v1/mesh/peers/{node_id}",
            delete(
                remove_peer_handler.layer(middleware::from_fn(require_permission(|r| {
                    r.can_edit_config()
                }))),
            ),
        )
        .merge(deferred_mesh_federation_routes())
        // ── Headless E2E API (New Structure) ──────────────────────────────
        .route(
            "/headless/health",
            get(crate::cli::handlers::headless_e2e::health),
        )
        .route(
            "/headless/context",
            get(crate::cli::handlers::headless_e2e::context),
        )
        .route(
            "/headless/memory/search",
            post(crate::cli::handlers::headless_e2e::memory_search),
        )
        .route(
            "/headless/tools",
            get(crate::cli::handlers::headless_e2e::tools),
        )
        .route(
            "/headless/tools/{name}",
            post(
                crate::cli::handlers::headless_e2e::execute_tool.layer(middleware::from_fn(
                    require_permission(|r| r.can_edit_config()),
                )),
            ),
        )
        .route(
            "/headless/provider/status",
            get(crate::cli::handlers::headless_e2e::provider_status),
        )
        // ── Navigation API ────────────────────────────────────────────────
        .route(
            "/v1/nav/ls",
            get(crate::cli::handlers::navigation::ls_handler),
        )
        .route(
            "/v1/nav/cd",
            post(crate::cli::handlers::navigation::cd_handler),
        )
        .route(
            "/v1/nav/pwd",
            get(crate::cli::handlers::navigation::pwd_handler),
        )
        .route(
            "/v1/nav/affected",
            get(crate::cli::handlers::navigation::affected_handler),
        )
        .route(
            "/v1/nav/visualize",
            get(crate::cli::handlers::navigation::visualize_handler),
        )
        .route(
            "/v1/nav/telemetry",
            get(crate::cli::handlers::navigation::telemetry_handler),
        )
        .route(
            "/notifications",
            get(crate::cli::handlers::notifications::list_notifications_handler),
        )
        .route(
            "/notifications/stream",
            get(crate::cli::handlers::notifications::stream_notifications_handler),
        )
        .route(
            "/notifications/{id}/read",
            axum::routing::patch(
                crate::cli::handlers::notifications::mark_notification_read_handler,
            ),
        )
        .route(
            "/notifications/read-all",
            axum::routing::patch(
                crate::cli::handlers::notifications::mark_all_notifications_read_handler,
            ),
        )
        .route(
            "/notifications/all",
            axum::routing::delete(
                crate::cli::handlers::notifications::delete_all_notifications_handler,
            ),
        )
        .route(
            "/notifications/subscriptions",
            get(crate::cli::handlers::notifications::list_subscriptions_handler)
                .post(crate::cli::handlers::notifications::create_subscription_handler),
        )
        .route(
            "/notifications/subscriptions/{id}",
            axum::routing::delete(crate::cli::handlers::notifications::delete_subscription_handler),
        )
        .merge(explain_routes(&state).with_state(()))
        .route(
            "/system/alerts",
            get(crate::cli::handlers::system::system_alerts_handler),
        )
        .route("/health/history", get(health_history_handler))
        .route(
            "/v1/messaging/status",
            get(crate::cli::handlers::config::get_messaging_status_handler),
        )
        .route("/health/cloud", get(cloud_health_handler));

    let metrics_auth_disabled = std::env::var("XAVIER_METRICS_AUTH_DISABLED")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false);

    let protected_routes = if !metrics_auth_disabled {
        protected_routes.route("/metrics", get(metrics_handler))
    } else {
        protected_routes
    };

    #[cfg(feature = "enterprise")]
    let protected_routes = {
        use xavier::adapters::inbound::http::routes::{
            plugins_health_handler, plugins_sync_handler,
        };
        protected_routes
            .route("/plugins/health", get(plugins_health_handler))
            .route("/plugins/sync", post(plugins_sync_handler))
    };

    let protected_routes = protected_routes
        .layer(DefaultBodyLimit::max(10 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            rate_limit_middleware,
        ))
        .layer(middleware::from_fn(write_permission_middleware))
        // Clearance derivado de la identidad autenticada (corre DESPUÉS de auth).
        .layer(middleware::from_fn(
            xavier::adapters::inbound::http::middleware::clearance::clearance_session_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ));

    let large_body_routes = Router::new()
        .merge(memory_large_body_routes())
        .route("/panel/api/chat", post(panel_process_chat))
        .route(
            "/code/scan",
            post(code_scan_handler).layer(middleware::from_fn(require_permission(|r| {
                r.can_edit_config()
            }))),
        )
        .route(
            "/code/reindex",
            post(code_reindex_handler).layer(middleware::from_fn(require_permission(|r| {
                r.can_edit_config()
            }))),
        )
        .route(
            "/code/index-self",
            post(code_index_self_handler).layer(middleware::from_fn(require_permission(|r| {
                r.can_edit_config()
            }))),
        )
        .layer(DefaultBodyLimit::max(10 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            rate_limit_middleware,
        ))
        .layer(middleware::from_fn(write_permission_middleware))
        // Clearance derivado de la identidad autenticada (corre DESPUÉS de auth).
        .layer(middleware::from_fn(
            xavier::adapters::inbound::http::middleware::clearance::clearance_session_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ));

    let app = Router::new()
        .nest(
            "/auth",
            // Limite de tasa tambien aqui: /auth/register, /auth/login y el arranque de OAuth son
            // publicos y sin esto se pueden martillear sin freno (medido: 60 intentos de login
            // seguidos, todos 401, en 0.1 s => ~600 req/s de fuerza bruta). El resto del router ya
            // lo tenia; este nest se habia quedado fuera.
            // Middleware DEDICADO y sin estado: dentro del nest el path ya viene sin el prefijo
            // (`/login`, no `/auth/login`), asi que este no puede decidir por la ruta.
            auth_routes::<CliState>(&state.state_dir.to_string_lossy())
                .layer(middleware::from_fn(auth_rate_limit_middleware)),
        )
        .route("/health", get(health_handler))
        .route(
            "/node/founder/status",
            get(xavier::node_identity::founder_status_handler),
        )
        .route(
            "/v1/node/founder/status",
            get(xavier::node_identity::founder_status_handler),
        )
        .route(
            "/healthz",
            get(crate::cli::handlers::system::healthz_handler),
        )
        .route("/v1/version", get(version_handler))
        .route("/build", get(build_handler))
        .route(
            "/api/mcp/setup",
            get(|| async { axum::Json(crate::cli::mcp_installer::build_mcp_setup_payload()) }),
        )
        .route("/ready", get(readiness_handler))
        .route("/readiness", get(readiness_handler))
        .route("/v1/health/ready", get(readiness_handler));

    let app = if metrics_auth_disabled {
        app.route("/metrics", get(metrics_handler))
    } else {
        app
    };

    #[cfg(feature = "panel-ui")]
    let app = if !no_ui {
        // Serve index + assets at both `/` and `/panel` so portable installs and
        // bookmarked `/panel` URLs both work.
        app.route("/", get(panel_index))
            .route("/panel", get(panel_index))
            .route("/assets/{*path}", get(panel_asset))
            .route("/panel/assets/{*path}", get(panel_asset))
    } else {
        app
    };

    let app = app
        .merge(protected_routes)
        .merge(crate::cli::state::guarded_espacio_router(&state))
        .merge(large_body_routes)
        .layer(Extension(workspace_ctx.clone()))
        .layer(Extension(event_bus_for_ws));

    // Outside every auth layer (see `install_space_manager`).
    let app = crate::cli::state::install_space_manager(app, space_manager.clone());

    let app = app.with_state(state.clone());

    let mesh_peer_state = xavier::server::mesh_peer_routes::MeshPeerState::new(
        xavier::settings::XavierSettings::current()
            .memory
            .data_dir
            .clone()
            .into(),
    );
    let mesh_health_state = xavier::server::mesh_health_routes::MeshHealthState::new();
    let extra_mesh_routes = xavier::server::mesh_peer_routes::router(mesh_peer_state)
        .merge(xavier::server::mesh_health_routes::router(
            mesh_health_state,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            rate_limit_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ));

    let app = app.merge(maloca_router).merge(extra_mesh_routes);

    #[cfg(feature = "enterprise")]
    let app = {
        use std::sync::{Arc, Mutex};
        use xavier::enterprise::http::{enterprise_router, EnterpriseState};
        let enterprise_state = Arc::new(Mutex::new(EnterpriseState::init_default()));
        app.merge(
            enterprise_router(enterprise_state).layer(middleware::from_fn_with_state(
                state.clone(),
                auth_middleware,
            )),
        )
    };

    app.layer(build_cors_layer())
        .layer(middleware::from_fn(security_headers_middleware))
        .layer(middleware::from_fn(
            xavier::adapters::inbound::http::middleware::timeout::timeout_middleware,
        ))
        .layer(catch_panic_layer())
}

/// Counted by autometrics as `function_calls_total{function="record_http_panic"}`.
#[autometrics::autometrics]
fn record_http_panic() {}

fn panic_response(_panic: Box<dyn std::any::Any + Send + 'static>) -> axum::response::Response {
    record_http_panic();
    tracing::error!("HTTP handler panicked");
    crate::cli::handlers::json_response(
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        serde_json::json!({"status": "error", "message": "Internal server error"}),
    )
}

/// Outermost layer: a panicking handler becomes a generic 500 response.
pub(crate) fn catch_panic_layer() -> tower_http::catch_panic::CatchPanicLayer<
    fn(Box<dyn std::any::Any + Send + 'static>) -> axum::response::Response,
> {
    tower_http::catch_panic::CatchPanicLayer::custom(
        panic_response as fn(Box<dyn std::any::Any + Send + 'static>) -> axum::response::Response,
    )
}

/// Start http server.
pub async fn start_http_server(
    port: u16,
    mcp_port: Option<u16>,
    #[cfg_attr(not(feature = "panel-ui"), allow(unused_variables))] no_ui: bool,
) -> Result<()> {
    // Install listeners before any initialization can install its own signal handler.
    let signal = shutdown_signal();
    let shutdown = CancellationToken::new();
    let signal_shutdown = shutdown.clone();
    let watchdog_guard: Arc<std::sync::Mutex<Option<ShutdownWatchdogGuard>>> =
        Arc::new(std::sync::Mutex::new(None));
    let signal_watchdog = Arc::clone(&watchdog_guard);
    let signal_task = tokio::spawn(async move {
        signal.await;
        // This deadline covers HTTP drain, task draining, buffer flushes, and runtime teardown.
        let grace = shutdown_grace(std::env::var("XAVIER_SHUTDOWN_GRACE_SECS").ok().as_deref());
        let guard = start_shutdown_watchdog(grace, xavier::memory::access::SHUTDOWN_FLUSH_TIMEOUT);
        if let Ok(mut slot) = signal_watchdog.lock() {
            *slot = Some(guard);
        }
        signal_shutdown.cancel();
    });
    let (serving, mut ready) = tokio::sync::oneshot::channel();
    let server = start_http_server_inner(port, mcp_port, no_ui, shutdown.clone(), serving);
    tokio::pin!(server);
    let result = tokio::select! {
        biased;
        _ = &mut ready => server.await,
        _ = shutdown.cancelled() => {
            info!("HTTP startup cancelled before serving");
            Ok(())
        }
        result = &mut server => result,
    };
    signal_task.abort();
    if let Ok(mut slot) = watchdog_guard.lock() {
        if let Some(guard) = slot.take() {
            guard.disarm();
        }
    }
    result
}

async fn start_http_server_inner(
    port: u16,
    mcp_port: Option<u16>,
    #[cfg_attr(not(feature = "panel-ui"), allow(unused_variables))] no_ui: bool,
    shutdown: CancellationToken,
    serving: tokio::sync::oneshot::Sender<()>,
) -> Result<()> {
    // Initialize Prometheus exporter
    let _ = autometrics::prometheus_exporter::try_init();

    // Initial health check run to populate the static HEALTH instance
    tokio::spawn(async {
        let _ = xavier::observability::health::HEALTH.run_checks().await;
    });
    Arc::clone(&*xavier::observability::health::HEALTH).spawn();

    let settings = XavierSettings::current();
    settings.apply_to_env();

    // Load the embedder in the background so the first /memory/search is not cold.
    xavier::embedding::spawn_embedder_warmup();

    // Validate opencode CLI if active
    if settings
        .models
        .provider
        .trim()
        .eq_ignore_ascii_case("opencode")
    {
        use std::process::Command;
        let opencode_exists = if cfg!(windows) {
            Command::new("where")
                .arg("opencode")
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        } else {
            Command::new("which")
                .arg("opencode")
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        };

        if !opencode_exists {
            return Err(anyhow!("'opencode' binary not found in PATH. It is required when XAVIER_MODEL_PROVIDER=opencode.\nInstallation: npm install -g @opencode/cli"));
        }
    }

    std::env::set_var("XAVIER_PORT", port.to_string());

    let bind_host = resolve_http_bind_host();
    let bind_addr = format!("{}:{}", bind_host, port);
    info!("Starting Xavier HTTP server on {}", bind_addr);
    let token = resolve_http_token()?;
    ensure_http_token_configured(&token)?;
    std::env::set_var("XAVIER_TOKEN", &token);

    let cm = ConnectionManager::global();

    // Register the sqlite-vec extension (vec_f32, vec_distance_cosine, ...) via
    // `sqlite3_auto_extension` *before* any pool below opens its first
    // connection. `sqlite3_auto_extension` only affects connections opened
    // *after* this call — it does not retroactively patch a connection that
    // was already established. `cm.connect("memory"/"metrics"/"security", ...)`
    // just below used to run first, so those pools' connections could
    // permanently lack `vec_f32` for the lifetime of the process (surfaced as
    // `no such function: vec_f32` on memory writes through those pools; see
    // issue #2544). Registration is idempotent, so calling it again later
    // (e.g. inside `VecSqliteMemoryStore::new`) is harmless.
    xavier::memory::sqlite_vec_store::VecSqliteMemoryStore::register_sqlite_vec_extension()?;

    let config = VecSqliteStoreConfig::from_env();
    // ── Startup guard: detect store fragmentation ────────────────────────────
    // Warn if multiple vec-store*.sqlite3 files exist outside the canonical data/
    // directory. This prevents silent data split across locations.
    {
        let mut fragment_count: u32 = 0;
        let mut fragment_paths: Vec<String> = Vec::new();
        // Scan workspace root for vec-store*.sqlite3 outside data/
        if let Ok(entries) = std::fs::read_dir(".") {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file() {
                    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    if name.starts_with("vec-store") && name.ends_with(".sqlite3") {
                        // Skip the canonical store
                        if let Ok(canonical) = std::fs::canonicalize(&p)
                            .and_then(|c| std::fs::canonicalize(&config.path).map(|k| (c, k)))
                        {
                            if canonical.0 == canonical.1 {
                                continue;
                            }
                        }
                        fragment_count += 1;
                        fragment_paths.push(p.display().to_string());
                    }
                }
            }
        }
        if fragment_count > 0 {
            tracing::warn!(
                fragment_count,
                canonical = %config.path.display(),
                ?fragment_paths,
                "Store fragmentation detected — multiple vec-store files found outside canonical data/ dir. \
                 Run scripts/consolidate-stores.py to merge."
            );
            xavier::server::alerts::SYSTEM_ALERTS.push_alert(
                "WARN",
                &format!(
                    "Store fragmentation: {} legacy vec-store files detected outside data/. \
                     Run scripts/consolidate-stores.py to merge.",
                    fragment_count
                ),
                "storage",
            );
        }
    }

    if let Some(parent) = config.path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    cm.connect("memory", ".")?;
    cm.connect("metrics", ".")?;
    cm.connect("security", ".")?;
    cm.set_active("default", ".").await?;

    // VecSqliteMemoryStore::new registers sqlite-vec (vec_f32) via sqlite3_auto_extension
    // *before* opening its hashed pool. Do not open the vec pool earlier or connections
    // will lack vec_f32 and memory/add will 500.
    //
    // Opened through [`open_node_memory_store`], not directly, because the node
    // master key has to exist before the store file it is going to sit next to;
    // that function keeps the vec pool exactly where it is.
    let (mut store_inner, node_master_key) = open_node_memory_store(config.clone()).await?;
    info!(
        kcv = %node_master_key.kcv_hex(),
        "node master key ready before opening the memory store"
    );
    let (event_tx, _) = tokio::sync::broadcast::channel(100);
    store_inner.set_event_tx(event_tx);
    let store = Arc::new(store_inner);
    let vec_project_id_for_vacuum = store.connection_project_id().to_string();

    // Encrypted Xavier Cloud backup: runs only with PGHEART_URL/PGHEART_TOKEN AND a
    // backup passphrase; XAVIER_CLOUD_BACKUP_INTERVAL_MINS=0 disables it.
    if let Some(cloud_cfg) = xavier::sync::xavier_cloud::CloudBackupConfig::from_env() {
        match (
            xavier::sync::xavier_cloud::passphrase_from_env(),
            xavier::sync::xavier_cloud::interval_from_env(),
        ) {
            (Ok(Some(pass)), Some(interval)) => {
                tracing::info!(
                    instance = %cloud_cfg.instance_id,
                    interval_mins = interval.as_secs() / 60,
                    "cloud_backup: periodic encrypted backup enabled"
                );
                let backup_store: Arc<dyn xavier::memory::store::MemoryStore> = store.clone();
                tokio::spawn(xavier::sync::xavier_cloud::periodic_backup_loop(
                    backup_store,
                    cloud_cfg,
                    pass,
                    interval,
                ));
            }
            (Ok(None), _) => tracing::warn!(
                "cloud_backup: PGHEART_* is set but {} is not: periodic cloud backup disabled, nothing is uploaded",
                xavier::sync::xavier_cloud::PASSPHRASE_ENV
            ),
            (Err(e), _) => tracing::warn!("cloud_backup: disabled: {e:#}"),
            (Ok(Some(_)), None) => {
                tracing::info!("cloud_backup: periodic backup disabled by interval 0")
            }
        }
    }

    let time_store = Arc::new(TimeMetricsStore::new());
    let audit_logger = Arc::new(xavier::secrets::audit::QmdAuditLogger::new());
    let rate_manager = Arc::new(RateLimitManager::new());
    let threat_store = Arc::new(SecurityThreatStore::new());

    let state_dir_str = std::env::var("XAVIER_STATE_DIR")
        .or_else(|_| std::env::var("HOME"))
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    let state_dir = PathBuf::from(&state_dir_str);
    let xavier_dir = state_dir.join(".xavier");
    std::fs::create_dir_all(&xavier_dir)?;

    let auth_store_file_path = xavier_dir.join("auth_store.db");
    let auth_db_path = auth_store_file_path.to_string_lossy().to_string();
    let auth_store = Arc::new(AuthStore::open(&auth_db_path)?);

    let auth_db_file_path = xavier_dir.join("auth.db");

    let auth2_db = Arc::new(parking_lot::Mutex::new(xavier::auth2::db::AuthDb::new(
        &auth_db_file_path,
    )?));

    time_store.init_schema_async().await?;
    audit_logger.init_schema_async().await?;
    rate_manager.init_schema_async().await?;
    threat_store.init_schema_async().await?;
    xavier::security::tokens::TokenStore::new()
        .init_schema_async()
        .await?;

    let vacuum_shutdown = shutdown.clone();
    tokio::spawn(async move {
        loop {
            if !cancellable_sleep(&vacuum_shutdown, Duration::from_secs(3600)).await {
                break;
            }
            let _ = ConnectionManager::global()
                .with_conn(&vec_project_id_for_vacuum, |conn| {
                    conn.execute("PRAGMA incremental_vacuum(100)", ())?;
                    Ok(())
                })
                .await;
        }
    });

    let workspace_id = crate::cli::utils::resolve_active_workspace();

    // LAZY LOADING: Skip loading all 30K+ documents into RAM at startup.
    // The pool is loaded on first access (search, get, ls, etc.) instead.
    // Env var XAVIER_MEMORY_EAGER_LOAD=1 restores the old behavior.
    let eager_load = std::env::var("XAVIER_MEMORY_EAGER_LOAD")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);

    let memory = if eager_load {
        tracing::info!("Memory pool: EAGER mode (XAVIER_MEMORY_EAGER_LOAD=1)");
        let durable_state = store.load_workspace_state(&workspace_id).await?;
        let docs = Arc::new(RwLock::new(
            durable_state
                .memories
                .iter()
                .map(MemoryRecord::to_document)
                .collect::<Vec<MemoryDocument>>(),
        ));
        Arc::new(QmdMemory::new_with_workspace(docs, workspace_id.clone()))
    } else {
        tracing::info!("Memory pool: LAZY mode (docs load on first access)");
        Arc::new(QmdMemory::new_lazy(workspace_id.clone()))
    };

    let dyn_store: Arc<dyn MemoryStore> = store.clone();
    memory.set_store(dyn_store.clone()).await;
    memory.init().await?;
    let memory_port =
        Arc::new(QmdMemoryAdapter::new(Arc::clone(&memory))) as Arc<dyn MemoryQueryPort>;

    let http_client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent(concat!("xavier-server/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| anyhow!("Failed to build HTTP client: {}", e))?;

    let embedder = build_embedder_from_env()
        .await
        .map_err(|e| anyhow!("Failed to build embedder: {}", e))?;

    use xavier::adapters::inbound::http::routes::{init_health_port, init_time_store};
    use xavier::adapters::inbound::http::time_metrics_adapter::TimeMetricsAdapter;
    use xavier::domain::cycle_breaks::w30_02::TimeMetricSink;
    let health_adapter = Arc::new(HttpHealthAdapter::new(
        resolve_base_url_for_port(port),
        http_client.clone(),
    ));
    let time_adapter = Arc::new(TimeMetricsAdapter::new(
        Arc::clone(&time_store) as Arc<dyn TimeMetricSink>
    )) as Arc<dyn TimeMetricsPort>;
    init_time_store(time_adapter);
    init_health_port(health_adapter.clone());

    // Update the global health monitor with the embedder
    xavier::observability::health::HEALTH
        .set_embedder(embedder.clone())
        .await;
    // BYO remote-store capability chain: local durable outbox is always the
    // final degraded tier; registering it makes its FallbackChain state visible
    // under `/health` `capabilities` when the `byo-remote` feature is built.
    #[cfg(feature = "byo-remote")]
    {
        use xavier_adapter_remote::{LocalOfflineQueueStore, MultiBackendByoStore};
        use xavier_ports::{CircuitBreakerConfig, RemoteStorePort};
        let queue_dir = std::env::var_os("XAVIER_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                dirs::home_dir()
                    .map(|home| home.join(".xavier/data"))
                    .unwrap_or_else(|| PathBuf::from("."))
            })
            .join("byo-offline-queue");
        match LocalOfflineQueueStore::new("local-offline-queue", queue_dir) {
            Ok(queue) => {
                let store = Arc::new(MultiBackendByoStore::new(
                    CircuitBreakerConfig::default(),
                    vec![Arc::new(queue) as Arc<dyn RemoteStorePort>],
                ));
                let _ = xavier::observability::health::HEALTH.byo_store.set(store);
            }
            Err(err) => {
                tracing::warn!(error = %err, "BYO offline queue unavailable for /health capabilities");
            }
        }
    }
    if let Ok(peers) = xavier::mesh::PeerRegistry::load() {
        xavier::observability::health::HEALTH
            .set_peer_registry(Arc::new(peers))
            .await;
    }

    // ── Keepalive del mesh ────────────────────────────────────────────────────
    // El health marca un peer como "degraded" si lleva mas de 60 s sin contacto
    // (observability/health.rs). Sin este latido, un emparejamiento recien verificado
    // pasaba a "degraded" al minuto aunque el peer estuviera vivo y accesible, que es
    // justo lo que no puede pasar en una demo. Se refresca last_seen_at de los peers
    // con endpoint conocido haciendo el handshake firmado normal.
    let mesh_shutdown = shutdown.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                _ = mesh_shutdown.cancelled() => break,
                _ = tick.tick() => {},
            }

            let Ok(identity) = xavier::mesh::NodeIdentity::load_or_create() else {
                continue;
            };
            let Ok(mut registry) = xavier::mesh::PeerRegistry::load() else {
                continue;
            };
            let peers: Vec<xavier::mesh::PeerInfo> =
                registry.list_peers().into_iter().cloned().collect();
            if peers.is_empty() {
                continue;
            }

            let transport = xavier::mesh::MeshTransport::new(Arc::new(identity));
            let token = xavier::security::auth::resolve_xavier_token();
            let mut refreshed = 0usize;

            for peer in peers {
                // Sin endpoint no hay a quien saludar (los peers emparejados por handshake
                // entrante quedan asi hasta que se les registra el endpoint).
                if peer.endpoint_url.trim().is_empty() {
                    continue;
                }
                if transport
                    .handshake_with_secret(&peer.endpoint_url, &token, None)
                    .await
                    .is_ok()
                {
                    if let Some(entry) = registry.get_peer_mut(&peer.node_id) {
                        entry.last_seen_at = Some(jiff::Timestamp::now().as_second());
                    }
                    refreshed += 1;
                }
            }

            if refreshed > 0 {
                // Persistir para que /health (que lee el disco) vea el latido.
                let _ = registry.save();
                tracing::debug!(refreshed, "mesh keepalive: last_seen_at actualizado");
            }
        }
    });

    let code_db_path = code_graph_db_path();
    if let Some(parent) = code_db_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let code_db = Arc::new(::code_graph::db::CodeGraphDB::new(&code_db_path)?);
    // Skip symbol embeddings for bulk indexing when XAVIER_CODE_GRAPH_SKIP_EMBED=1
    // (embeddings per symbol at ~1.5/s CPU make bulk index of 1k+ files take hours;
    //  populate later via maintenance reindex or GPU-enabled embedding)
    let skip_symbol_embed = std::env::var("XAVIER_CODE_GRAPH_SKIP_EMBED")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);
    let mut code_indexer_obj = ::code_graph::indexer::Indexer::new(Arc::clone(&code_db));
    if !skip_symbol_embed {
        let symbol_embedder = Arc::new(crate::cli::handlers::code::XavierSymbolEmbedder::new(
            embedder.clone(),
        ));
        code_indexer_obj.set_embedder(symbol_embedder);
    } else {
        tracing::info!("code-graph: symbol embeddings SKIPPED (XAVIER_CODE_GRAPH_SKIP_EMBED=1) — bulk index mode");
    }
    let code_indexer = Arc::new(code_indexer_obj);
    let code_query = Arc::new(::code_graph::query::QueryEngine::new(Arc::clone(&code_db)));
    let code_graph_state = Arc::new(tokio::sync::RwLock::new(
        crate::cli::state::CodeGraphState {
            db: code_db.clone(),
            indexer: code_indexer.clone(),
            query: code_query.clone(),
        },
    ));

    let workspace_dir = PathBuf::from(XavierSettings::current().memory.workspace_dir);
    info!(
        "Workspace root for path security: {}",
        workspace_dir.display()
    );

    // Consent-first Colby sidecar (usually non-TTY on boot → skip/honour env). Soft-fail.
    let sidecar =
        xavier::codebase::codegraph_sidecar::ensure_codegraph_sidecar_soft(&workspace_dir);
    info!("codegraph sidecar: {}", sidecar.message);

    // Opt-in: keep the workspace repo's own graph fresh on file changes. The
    // handle lives until the server returns; dropping it stops the watcher.
    let _codegraph_watcher = crate::cli::codegraph_watch::start_workspace_codegraph_watcher(
        crate::cli::codegraph_watch::codegraph_watch_enabled(
            std::env::var(crate::cli::codegraph_watch::CODEGRAPH_WATCH_ENV)
                .ok()
                .as_deref(),
        ),
        &workspace_dir,
    );

    let panel_root = state_panel_root(&workspace_dir, &workspace_id);
    let panel_store = Arc::new(ConversationsDb::open("default").await?);
    panel_store.create_schema().await?;
    panel_store.migrate_legacy_sessions(&panel_root).await?;

    let prompt_cache = Arc::new(parking_lot::Mutex::new(HashMap::new()));
    let security_service = Arc::new(AppSecurityService::new());
    let event_bus = XavierEventBus::new(100);
    // Durable mirror of the in-memory bus; a failure here must not stop boot.
    match xavier::coordination::event_log::EventLog::open(
        &crate::settings::paths::state_dir(),
        xavier::coordination::event_log::RetentionConfig::from_env(),
    ) {
        Ok(log) => {
            xavier::coordination::event_log::spawn_subscriber(&event_bus, Arc::clone(&log));
            xavier::coordination::event_log::install_global(log);
        }
        Err(e) => tracing::error!(error = %e, "event log unavailable; bus events are RAM-only"),
    }
    let secrets_engine = Arc::new(KeyLendingEngine::new(
        Box::new(xavier::secrets::audit::QmdAuditLogger::new()),
        Some(event_bus.clone()),
    ));
    let tasks = Arc::new(
        TaskService::new(Arc::new(InMemoryTaskStore::new())).with_event_bus(event_bus.clone()),
    );

    let secrets_engine_for_bus = secrets_engine.clone();
    let events_shutdown = shutdown.clone();
    let mut receiver = event_bus.subscribe();
    tokio::spawn(async move {
        info!("Secrets engine listening for task events...");
        loop {
            let event = tokio::select! {
                biased;
                _ = events_shutdown.cancelled() => break,
                event = receiver.recv() => match event {
                    Ok(event) => event,
                    Err(_) => break,
                },
            };
            match event {
                xavier::coordination::events::XavierEvent::TaskCompleted { task } => {
                    let _ = xavier::notifications::NOTIFICATIONS
                        .notify(
                            xavier::notifications::IslandId::Agents,
                            "Agent Task Complete",
                            &format!(
                                "Task {} completed by agent {}.",
                                task.id,
                                task.assignee.as_deref().unwrap_or("unknown")
                            ),
                            "success",
                        )
                        .await;

                    if let Some(agent_id) = &task.assignee {
                        info!(
                            "Task {} completed by agent {}. Revoking ephemeral keys...",
                            task.id, agent_id
                        );
                        secrets_engine_for_bus
                            .revoke_for_agent(agent_id, "Task Completed")
                            .await;
                    }
                }
                xavier::coordination::events::XavierEvent::TaskFailed { task, reason } => {
                    let _ = xavier::notifications::NOTIFICATIONS
                        .notify(
                            xavier::notifications::IslandId::Errors,
                            "Agent Task Failed",
                            &format!("Task {} failed: {}.", task.id, reason),
                            "error",
                        )
                        .await;

                    if let Some(agent_id) = &task.assignee {
                        info!(
                            "Task {} failed for agent {}. Revoking ephemeral keys...",
                            task.id, agent_id
                        );
                        secrets_engine_for_bus
                            .revoke_for_agent(agent_id, "Task Failed")
                            .await;
                    }
                }
                xavier::coordination::events::XavierEvent::AgentTaskCompleted {
                    agent_id, ..
                } => {
                    info!(
                        "Agent {} task completed. Revoking ephemeral keys...",
                        agent_id
                    );
                    secrets_engine_for_bus
                        .revoke_for_agent(&agent_id, "Agent Task Completed")
                        .await;
                }
                xavier::coordination::events::XavierEvent::AgentTaskFailed {
                    agent_id,
                    reason,
                    ..
                } => {
                    info!(
                        "Agent {} task failed ({}). Revoking ephemeral keys...",
                        agent_id, reason
                    );
                    secrets_engine_for_bus
                        .revoke_for_agent(&agent_id, &format!("Agent Task Failed: {}", reason))
                        .await;
                }
                _ => {}
            }
        }
    });

    let pools_shutdown = shutdown.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            tokio::select! {
                biased;
                _ = pools_shutdown.cancelled() => break,
                _ = interval.tick() => {},
            }
            if let Err(error) = tokio::task::spawn_blocking(|| {
                ConnectionManager::global().evict_idle_at(std::time::Instant::now());
            })
            .await
            {
                tracing::warn!(%error, "Idle pool sweep failed");
            }
        }
    });

    let secrets_engine_for_cleanup = secrets_engine.clone();
    let leases_shutdown = shutdown.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            tokio::select! {
                biased;
                _ = leases_shutdown.cancelled() => break,
                _ = interval.tick() => {},
            }
            let removed = secrets_engine_for_cleanup.cleanup_expired().await;
            if removed > 0 {
                info!("Cleaned up {} expired secret leases", removed);
            }
        }
    });

    let configured_providers =
        xavier::agents::provider::config::ModelProviderConfig::get_all_configured()
            .iter()
            .filter_map(|c| {
                xavier::agents::provider::router::ProviderKind::from_str(&c.provider_label)
            })
            .collect::<Vec<_>>();

    let fallback_chain = xavier::agents::provider::router::ProviderRouter::build_default_chain(
        &configured_providers,
    )
    .await;
    let initial_provider = fallback_chain
        .first()
        .cloned()
        .unwrap_or(xavier::agents::provider::router::ProviderKind::OpenAI);

    let provider_router = xavier::agents::provider::router::ProviderRouter::new(initial_provider);
    let mut provider_router = provider_router;
    provider_router.set_fallback_chain(fallback_chain);
    // Log the chain BEFORE moving `provider_router` into the Arc below.
    let chain_str = provider_router
        .fallback_chain()
        .iter()
        .map(|k| k.as_str())
        .collect::<Vec<_>>()
        .join(" → ");
    info!("Provider fallback chain: [{}]", chain_str);
    println!("Provider fallback chain: [{}]", chain_str);
    let provider_router_shared = Arc::new(tokio::sync::RwLock::new(provider_router));

    let usage_counters = Arc::new(xavier::observability::UsageCounters::new());
    let proxy_use_case = Arc::new(
        ProxyUseCase::new(rate_manager.clone(), prompt_cache.clone())
            .with_usage_counters(usage_counters.clone())
            .with_threat_detector(security_service.clone())
            .with_provider_router(provider_router_shared.clone()),
    );

    let multi_db = xavier::storage::multi_db::MultiDbManager::open_default().unwrap_or_else(|e| {
        tracing::warn!("multi_db registry unavailable ({e}); using RAM-only registry");
        xavier::storage::multi_db::MultiDbManager::new()
    });

    // Clone the bus for the WebSocket layer before it moves into CliState.
    let event_bus_for_ws = event_bus.clone();

    let state = CliState {
        memory: memory_port,
        qmd_memory: Arc::clone(&memory),
        session_manager: Arc::new(SessionManager::new(60)),
        store,
        workspace_id,
        workspace_dir,
        state_dir: state_dir.clone(),
        auth_db: Some(auth2_db),
        code_graph: code_graph_state,
        security: security_service.clone() as Arc<dyn InputSecurityPort>,
        security_scan: security_service.clone() as Arc<dyn SecurityScanPort>,
        _time_store: Some(time_store),
        agent_registry: SimpleAgentRegistry::new_with_engines(
            Some(secrets_engine.clone()),
            Some(event_bus.clone()),
        ) as Arc<dyn AgentLifecyclePort>,
        panel_store,
        secrets_engine,
        event_bus,
        tasks,
        rate_manager: rate_manager.clone(),
        prompt_cache,
        proxy_use_case,
        usage_counters,
        http_client,
        provider_router: provider_router_shared,
        embedder: embedder.clone(),
        agent_indexer: Arc::new(crate::memory::agent_indexer::AgentIndexer::new(
            crate::memory::file_indexer::FileIndexer::new(
                crate::memory::file_indexer::FileIndexerConfig::default(),
                Some(code_indexer.clone()),
            ),
        )),
        auth_store: Some(auth_store),
        // #4147: capture the root token resolved once at startup (line ~1793);
        // `auth_middleware` never calls `resolve_xavier_token()` per request.
        xavier_token: xavier_auth_guard::CachedXavierToken::from_startup_value(Some(token.clone())),
        openclaw_indexer: Arc::new(crate::memory::openclaw_indexer::OpenClawAgentIndexer::new(
            embedder.clone(),
        )),
        system_scan_cache: Arc::new(tokio::sync::RwLock::new(None)),
        multi_db,
        #[cfg(feature = "maloca")]
        maloca: xavier::maloca::MalocaStore::open_default(),
    };

    info!(
        "Memory store initialized for workspace: {}",
        state.workspace_id
    );

    // Espacio: one long-lived SpaceManager under the daemon data dir. Key
    // init failure or XAVIER_SPACES=off leaves espacio disabled, never a crash.
    let space_manager = crate::cli::state::open_space_manager(&crate::settings::paths::state_dir());
    if let Some(m) = &space_manager {
        xavier::adapters::inbound::http::routes::init_space_manager(m.clone());
        // Start background retention sweep task if configured
        let raw_sweep = std::env::var("XAVIER_RETENTION_SWEEP_SECS").ok();
        if let Some(interval) = retention_interval(raw_sweep.as_deref()) {
            let manager = m.clone();
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(interval);
                // Do not tick immediately on startup
                ticker.tick().await;
                loop {
                    ticker.tick().await;
                    let days_str = std::env::var("XAVIER_SPACE_RETENTION_DAYS")
                        .unwrap_or_else(|_| "0".to_string());
                    let days = days_str.trim().parse::<u64>().unwrap_or(0);

                    {
                        let mut spaces: Vec<(String, Option<u64>)> = Vec::new();
                        for info in manager.list().await {
                            let days = manager.protocol(&info.id).await.retention_days;
                            spaces.push((info.id, days));
                        }
                        let results = xavier::espacio::retention::sweep_spaces_per_space(
                            &manager.stores(),
                            &spaces,
                            jiff::Timestamp::now(),
                            days,
                        );
                        for (id, deleted) in results {
                            if deleted > 0 {
                                tracing::info!(
                                    "Space retention sweep: deleted {} messages in space {}",
                                    deleted,
                                    id
                                );
                            }
                        }
                    }
                }
            });
        }
    }

    // Rate-limit usage retention (#4148 review B1): aggregated per-minute
    // rows older than XAVIER_RATE_LIMIT_RETENTION_DAYS (default 7, 0
    // disables) are pruned by an always-on loop that is independent of
    // espacio (XAVIER_SPACES / KEK availability) and of the espacio sweep
    // env: the interval honours a valid XAVIER_RETENTION_SWEEP_SECS and
    // falls back to 600 s when it is unset, empty, unparsable or below the
    // 60 s floor (see `rate_limit_retention_interval`). The prune is *not*
    // also run on the espacio sweep tick above, so each tick prunes once.
    // A failure is logged at error level, never swallowed.
    {
        let raw_sweep = std::env::var("XAVIER_RETENTION_SWEEP_SECS").ok();
        let interval = rate_limit_retention_interval(raw_sweep.as_deref());
        let rate_manager = rate_manager.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            // Do not tick immediately on startup
            ticker.tick().await;
            loop {
                ticker.tick().await;
                match rate_manager.prune_expired_usage().await {
                    Ok(deleted) if deleted > 0 => {
                        tracing::info!("Rate-limit retention sweep: deleted {deleted} usage rows");
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::error!("Rate-limit retention sweep failed: {e}");
                    }
                }
            }
        });
    }

    // Initialize and wire up the Memory Sync singleton
    let node_id = if let Ok(identity) = xavier::mesh::NodeIdentity::load_or_create() {
        identity.node_id.0
    } else {
        "local".to_string()
    };
    // Shared mesh token: peers in the same SWAL mesh authenticate with the
    // same XAVIER_TOKEN (fallback: XAVIER_MESH_TOKEN, then none).
    let mesh_token = std::env::var("XAVIER_TOKEN")
        .ok()
        .or_else(|| std::env::var("XAVIER_MESH_TOKEN").ok());
    // Received records are mirrored into the QMD index that /memory/search reads.
    let sync_service = Arc::new(
        xavier::memory::sync::PeerMemorySync::with_peer_token(
            state.store.clone(),
            node_id.clone(),
            mesh_token,
        )
        .with_search_index(Arc::clone(&state.qmd_memory)),
    );
    xavier::adapters::inbound::http::handlers::sync::init_memory_sync(Arc::clone(&sync_service));

    // ── Background sync loop ──────────────────────────────────────────────
    // Spawns a periodic background task that syncs memory with all configured
    // peers. Reads peer URLs from the XAVIER_PEERS env var (comma-separated)
    // or from an explicit list. If neither is configured, the loop idles.
    let (_sync_handle, _sync_stop) = sync_service.spawn_background_sync(vec![]);
    tracing::info!("Background memory sync loop spawned");

    // ── Universal Agent Session Ingestion Background Loop ────────────────
    // Periodically ingests transcripts from Antigravity, OpenCode, Hermes, and Codex.
    // Interval via XAVIER_INGESTION_INTERVAL_SECS (default 600); 0 disables
    // the loop (emergency brake for embedding storms).
    let ingestion_interval_secs = ingestion_interval_secs();
    let ingestion_store = state.store.clone();
    let ingestion_embedder = state.embedder.clone();
    let ingestion_in_flight = Arc::new(AtomicBool::new(false));
    if ingestion_interval_secs == 0 {
        tracing::warn!(
            "Universal agent session ingestion DISABLED (XAVIER_INGESTION_INTERVAL_SECS=0)"
        );
    } else {
        tracing::info!(
            interval_secs = ingestion_interval_secs,
            "Universal agent session ingestion loop spawned"
        );
        let in_flight = Arc::clone(&ingestion_in_flight);
        // The importers are built ONCE, here, and not inside the cycle loop.
        // Each one carries a cursor (fingerprint / watermark of what it already
        // ingested), loaded from and saved to `ingest-cursors/` under the daemon
        // data dir, and `sync` consults it to skip work. A constructor inside
        // the loop discards that state every cycle, which silently degrades
        // every `sync` back into a full scan — the exact regression this wiring
        // fixes. The structural tests in `ingestion_wiring_tests` guard the
        // position of these constructors. This stays inside the enabled branch:
        // `XAVIER_INGESTION_INTERVAL_SECS=0` does not build importers or cursor
        // files.
        let ingestion_data_dir = crate::settings::paths::state_dir();
        let SessionImporters {
            antigravity: ag_importer,
            opencode: oc_importer,
            hermes: hermes_importer,
            codex: codex_importer,
        } = build_session_importers(&ingestion_data_dir, ingestion_embedder);
        let ingestion_shutdown = shutdown.clone();
        tokio::spawn(async move {
            // Initial grace period to allow server start
            if !cancellable_sleep(&ingestion_shutdown, Duration::from_secs(15)).await {
                return;
            }
            loop {
                if !should_run_next_pass(&ingestion_shutdown) {
                    break;
                }
                if !try_begin_cycle(&in_flight) {
                    tracing::warn!("skipping ingestion cycle: previous still running");
                    if !cancellable_sleep(
                        &ingestion_shutdown,
                        Duration::from_secs(ingestion_interval_secs),
                    )
                    .await
                    {
                        break;
                    }
                    continue;
                }

                tracing::info!("🔄 Running universal agent session ingestion cycle...");

                // All three importers use `sync`, not `import_all`: the periodic
                // pass skips sources whose fingerprint is unchanged.
                // `import_all` is the explicit re-index path used by the /index
                // handlers, which report a count and so must read everything.
                //
                // Stats go to `info`, not `debug`: an idle node must be able to
                // show `read=0 skipped=N` in the journal or /health to prove the
                // cursor is working. At debug level the fix is unobservable in
                // production, which is how the previous full-scan regression ran
                // for days unnoticed.
                if !should_run_next_pass(&ingestion_shutdown) {
                    break;
                }
                match ag_importer.sync(ingestion_store.as_ref()).await {
                    Ok(stats) => tracing::info!(
                        source = "antigravity",
                        candidates = stats.candidates,
                        read = stats.read,
                        skipped = stats.skipped,
                        records = stats.records,
                        store_reads = stats.store_reads,
                        "session ingestion cursor pass"
                    ),
                    Err(e) => {
                        tracing::warn!(source = "antigravity", error = %e, "ingestion pass failed")
                    }
                }

                if !should_run_next_pass(&ingestion_shutdown) {
                    break;
                }
                match oc_importer.sync(ingestion_store.as_ref()).await {
                    Ok(stats) => tracing::info!(
                        source = "opencode",
                        candidates = stats.candidates,
                        read = stats.read,
                        skipped = stats.skipped,
                        hot_deferred = stats.hot_deferred,
                        message_rows = stats.message_rows,
                        records = stats.records,
                        store_reads = stats.store_reads,
                        "session ingestion cursor pass"
                    ),
                    Err(e) => {
                        tracing::warn!(source = "opencode", error = %e, "ingestion pass failed")
                    }
                }

                if !should_run_next_pass(&ingestion_shutdown) {
                    break;
                }
                match hermes_importer.sync(ingestion_store.as_ref()).await {
                    Ok(stats) => tracing::info!(
                        source = "hermes",
                        read = stats.read,
                        skipped = stats.skipped,
                        records = stats.records,
                        store_reads = stats.store_reads,
                        "session ingestion cursor pass"
                    ),
                    Err(e) => {
                        tracing::warn!(source = "hermes", error = %e, "ingestion pass failed")
                    }
                }

                if !should_run_next_pass(&ingestion_shutdown) {
                    break;
                }
                match codex_importer.sync(ingestion_store.as_ref()).await {
                    Ok(stats) => tracing::info!(
                        source = "codex",
                        candidates = stats.candidates,
                        read = stats.read,
                        skipped = stats.skipped,
                        errors = stats.errors,
                        records = stats.records,
                        "session ingestion cursor pass"
                    ),
                    Err(e) => {
                        tracing::warn!(source = "codex", error = %e, "ingestion pass failed")
                    }
                }

                end_cycle(&in_flight);

                // Ingestion cadence is operator-tunable without a rebuild.
                if !cancellable_sleep(
                    &ingestion_shutdown,
                    Duration::from_secs(ingestion_interval_secs),
                )
                .await
                {
                    break;
                }
            }
        });
    }

    use axum::Extension;
    use xavier::agents::RuntimeConfig;
    use xavier::workspace::{WorkspaceConfig, WorkspaceContext, WorkspaceState};

    let workspace_config = WorkspaceConfig::from_env();
    let runtime_config = RuntimeConfig::from_env();
    let workspace_state = Arc::new(
        WorkspaceState::new(
            workspace_config,
            runtime_config,
            state.workspace_dir.clone(),
        )
        .await?,
    );
    let workspace_ctx = WorkspaceContext {
        workspace_id: state.workspace_id.clone(),
        workspace: workspace_state.clone(),
    };
    let working_snapshot_path =
        xavier::memory::working::snapshot_path(&crate::settings::paths::state_dir());
    xavier::memory::working::spawn_persistence(
        Arc::clone(&workspace_state.working_memory),
        working_snapshot_path.clone(),
        xavier::memory::working::snapshot_interval_from_env(),
    );
    let working_memory_for_shutdown = Arc::clone(&workspace_state.working_memory);
    let durable_store_for_shutdown = workspace_state.durable_store();
    let shutdown_task_tracker = tokio_util::task::TaskTracker::new();
    let workspace_for_shutdown = Arc::clone(&workspace_state);

    let maloca_wiring = crate::cli::maloca_wiring::build_maloca_router(&state, shutdown.clone());
    let maloca_router = maloca_wiring.router;
    let hc_harvester = maloca_wiring.harvester_handle;

    let deps = AppDeps {
        workspace_ctx: workspace_ctx.clone(),
        space_manager,
        maloca_router,
        event_bus_for_ws,
        no_ui,
    };
    let app = build_app(state.clone(), deps);
    let agent_indexer_cron = state.agent_indexer.clone();
    let memory_port_cron = state.memory.clone();

    let tls_config = if let (Ok(cert), Ok(key)) = (
        std::env::var("XAVIER_TLS_CERT"),
        std::env::var("XAVIER_TLS_KEY"),
    ) {
        info!("TLS 1.3 encryption enabled");
        Some(RustlsConfig::from_pem_file(cert, key).await?)
    } else {
        None
    };
    let drain = shutdown_grace(std::env::var("XAVIER_SHUTDOWN_GRACE_SECS").ok().as_deref());
    let tls_handle = tls_config
        .as_ref()
        .map(|_| axum_server::Handle::<std::net::SocketAddr>::new());
    let shutdown_handle = tls_handle.clone();
    let (stop_server, server_shutdown) = tokio::sync::oneshot::channel();
    let (server_done, mut server_finished) = tokio::sync::oneshot::channel();

    let listener = TcpListener::bind(&bind_addr).await?;
    let bound_addr = listener.local_addr()?;

    info!("Xavier HTTP server listening on http://{}", bound_addr);
    println!("Xavier HTTP server listening on http://{}", bound_addr);

    // Serve from the bind onward. Until init completes, the gate answers every request.
    use std::net::SocketAddr;
    let gate = xavier::server::http::ready_gate::ReadyGate::new();
    let serve_gate = gate.clone();
    let served = if let Some(rustls_config) = tls_config {
        drop(listener);
        let handle = tls_handle.expect("TLS shutdown handle");
        tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
            axum_server::bind_rustls(bound_addr, rustls_config)
                .handle(handle)
                .serve(
                    xavier::server::http::ready_gate::gated_router(serve_gate)
                        .into_make_service_with_connect_info::<SocketAddr>(),
                )
                .await
        }))
    } else {
        tokio_util::task::AbortOnDropHandle::new(tokio::spawn(
            xavier::server::http::ready_gate::serve_gated(listener, serve_gate, async move {
                let _ = server_shutdown.await;
            }),
        ))
    };

    // Load the memory pool now, so the first search does not pay for it.
    {
        let pool = Arc::clone(&state.qmd_memory);
        tokio::spawn(async move {
            if let Err(error) = pool.ensure_loaded().await {
                tracing::warn!(%error, "memory pool preload failed; the next search retries it");
            }
        });
    }

    let general_cfg = xavier::agents::provider::ModelProviderConfig::from_env();
    if let Some(r) = general_cfg.unconfigured_reason() {
        tracing::warn!(
            "No general LLM configured: {r}. ask_expert's general fallback will return an error until a model is set. Xavier no longer ships a default model."
        );
    }
    {
        // Keys are read from the config file only for backward compatibility.
        let models = &XavierSettings::current().models;
        let from_file = |v: &Option<String>, env: &str| {
            v.as_deref().is_some_and(|k| !k.trim().is_empty())
                && std::env::var(env).map_or(true, |e| e.trim().is_empty())
        };
        if from_file(&models.llm_api_key, "XAVIER_LLM_API_KEY")
            || from_file(&models.local_llm_api_key, "XAVIER_LOCAL_LLM_API_KEY")
        {
            tracing::warn!(
                "an API key is set in the config file; move it to the environment (config-file keys are deprecated)"
            );
        }
    }

    tracing::info!(
        target: "xavier::boot",
        event = "server_ready",
        version = env!("CARGO_PKG_VERSION"),
        provider = %std::env::var("XAVIER_MODEL_PROVIDER").unwrap_or_default(),
        llm_model = %general_cfg.model,
        embedding_model = %std::env::var("XAVIER_EMBEDDING_MODEL").unwrap_or_default(),
        port = %port,
        "Xavier server ready"
    );

    // Operational mode summary (Issue #1-12)
    let mut final_status = xavier::observability::health::HEALTH.run_checks().await;

    // Real reachability check against Ollama
    let is_ollama_reachable =
        xavier::agents::provider::router::ProviderRouter::is_ollama_reachable().await;
    let local_config = xavier::agents::provider::ModelProviderConfig::for_provider("local");
    let is_local_reachable = local_config.is_reachable().await
        == xavier::agents::provider::types::ProviderReachability::ConfiguredAndReachable;

    // Check discrepancy. With no LLM configured there is nothing to reconcile:
    // an Ollama that happens to be up (e.g. for embeddings) is not "the LLM",
    // and a missing LLM is information, not an "unreachable" error.
    match llm_reconcile_step(
        final_status.llm.configured,
        is_ollama_reachable || is_local_reachable,
    ) {
        LlmReconcileStep::Nothing => {}
        LlmReconcileStep::CheckDiscrepancy => {
            if !final_status.llm.reachable {
                tracing::warn!("Discrepancy detected: final_status says LLM is unreachable, but direct reachability checks are successful.");
                xavier::server::alerts::SYSTEM_ALERTS.push_alert(
                    "WARN",
                    "Ollama is reachable despite health check report",
                    "llm",
                );
                // Sync final_status with the actual reality for printing
                final_status.llm.reachable = true;
            }
        }
        LlmReconcileStep::CheckUnreachable => {
            // If Ollama/local provider should be up but doesn't respond
            let provider_setting =
                xavier::agents::provider::ModelProviderConfig::resolve_provider_label();
            if (provider_setting == "local" || provider_setting == "ollama")
                && local_config.is_configured()
            {
                xavier::server::alerts::SYSTEM_ALERTS.push_alert(
                    "ERROR",
                    "Local provider (Ollama) is configured but unreachable",
                    "llm",
                );
                final_status.llm.reachable = false;
            }
        }
    }

    // Refresh mode based on potentially updated system alerts
    final_status.mode = xavier::server::alerts::SYSTEM_ALERTS.get_mode();

    let mode_icon = match final_status.mode {
        xavier::server::alerts::OperationalMode::LocalHealthy => "🟢",
        xavier::server::alerts::OperationalMode::LocalDegraded => "🟡",
        xavier::server::alerts::OperationalMode::CloudFallback => "🔵",
        xavier::server::alerts::OperationalMode::Disabled => "🔴",
    };
    let mode_str = match final_status.mode {
        xavier::server::alerts::OperationalMode::LocalHealthy => "LOCAL",
        xavier::server::alerts::OperationalMode::LocalDegraded => "LOCAL (DEGRADED)",
        xavier::server::alerts::OperationalMode::CloudFallback => "CLOUD",
        xavier::server::alerts::OperationalMode::Disabled => "DISABLED",
    };
    let llm_reach_str = if !final_status.llm.configured {
        "not configured"
    } else if final_status.llm.reachable {
        "reachable"
    } else {
        "unreachable"
    };
    let emb_reach_str =
        if final_status.embedding.status == xavier::observability::health::HealthLevel::Healthy {
            "reachable"
        } else {
            "unreachable"
        };

    println!("{} Xavier started — mode: {}", mode_icon, mode_str);
    println!(
        "   LLM:        {}/{} @ {} [{}]",
        final_status.llm.provider, final_status.llm.model, final_status.llm.endpoint, llm_reach_str
    );
    println!(
        "   Embeddings: {}/{} @ {} [{}]",
        final_status.embedding.provider,
        final_status.embedding.model,
        if final_status.embedding.provider.to_lowercase() == "openai" {
            "api.openai.com"
        } else {
            "localhost:11434"
        },
        emb_reach_str
    );
    println!(
        "   Vector DB:  {} ({})",
        final_status.vector_db.backend, final_status.vector_db.path
    );
    #[cfg(feature = "panel-ui")]
    if !no_ui {
        let panel_status = if panel_ui_root().is_some() {
            "ready"
        } else {
            "assets missing — run: cd panel-ui && pnpm install && pnpm run build"
        };
        println!(
            "   Panel UI:   http://{}/panel [{}]",
            bound_addr, panel_status
        );
    }

    println!("Press Ctrl+C to stop");

    // Spawn the MCP HTTP+SSE (Streamable HTTP) server alongside the main API.
    // It shares the same memory store as stdio `xavier mcp` and exposes the
    // identical JSON-RPC tool surface for remote agents. Non-fatal: a bind
    // failure (e.g. port in use) is logged without taking down the main server.
    let mcp_port = crate::cli::config::resolve_mcp_port(mcp_port);
    let expected_token = xavier::security::auth::resolve_xavier_token();
    if expected_token.is_empty() {
        tracing::warn!(
            "MCP HTTP+SSE server startup skipped: resolve_xavier_token() returned empty"
        );
    } else if mcp_port > 0 {
        let workspace_registry = Arc::new(xavier::workspace::WorkspaceRegistry::new());
        let _ = workspace_registry.insert_arc(workspace_state.clone()).await;

        let mcp_app_state = xavier::AppState {
            workspace_registry,
            code_indexer: Arc::clone(&code_indexer),
            code_query: Arc::clone(&code_query),
            code_db: Arc::clone(&code_db),
            indexer: xavier::memory::file_indexer::FileIndexer::new(
                xavier::memory::file_indexer::FileIndexerConfig::default(),
                Some(code_indexer.clone()),
            ),
            agent_indexer: xavier::memory::agent_indexer::AgentIndexer::new(
                xavier::memory::file_indexer::FileIndexer::new(
                    xavier::memory::file_indexer::FileIndexerConfig::default(),
                    Some(code_indexer.clone()),
                ),
            ),
            security_service: Arc::clone(&security_service),
            code_graph_dump_path: Some(xavier::codebase::codegraph_paths::codegraph_dump_path_for(
                &state.workspace_dir,
            )),
            telecom: None,
        };
        #[cfg(feature = "experimental-telecom")]
        let telecom_data_dir = state.workspace_dir.clone().join("data");
        #[cfg(feature = "experimental-telecom")]
        let telecom_node_id = node_id.clone();

        let bind_host = resolve_http_bind_host();
        let mcp_bind_addr = format!("{}:{}", bind_host, mcp_port);
        info!("Starting MCP HTTP+SSE server on {}", mcp_bind_addr);
        let mcp_workspace_ctx = workspace_ctx.clone();
        tokio::spawn(async move {
            // SQLite open/schema work runs on the blocking pool inside this
            // independent MCP task, so it never delays the main API loop.
            #[allow(unused_mut)]
            let mut mcp_app_state = mcp_app_state;
            #[cfg(feature = "experimental-telecom")]
            {
                mcp_app_state.telecom = match tokio::task::spawn_blocking(move || {
                    xavier::telecom::mcp_tools::build_telecom_registry(
                        &telecom_data_dir,
                        &telecom_node_id,
                    )
                })
                .await
                {
                    Ok(Ok(registry)) => Some(Arc::new(RwLock::new(registry))),
                    Ok(Err(error)) => {
                        tracing::error!("telecom MCP backend unavailable: {error:#}");
                        None
                    }
                    Err(error) => {
                        tracing::error!("telecom MCP backend init task failed: {error}");
                        None
                    }
                };
            }
            if let Err(error) = xavier::server::mcp::transport::start_mcp_http_server(
                mcp_app_state,
                mcp_workspace_ctx,
                mcp_bind_addr.clone(),
            )
            .await
            {
                tracing::error!("MCP HTTP+SSE server on {} failed: {}", mcp_bind_addr, error);
            }
        });
    } else {
        info!("MCP HTTP+SSE server disabled (resolved port 0)");
    }

    let _ = xavier::notifications::NOTIFICATIONS
        .notify(
            xavier::notifications::IslandId::System,
            "Xavier Started",
            &format!(
                "Xavier backend v{} started on port {}.",
                env!("CARGO_PKG_VERSION"),
                port
            ),
            "info",
        )
        .await;

    // Background System Scan (Ollama detection)
    let scan_cache = state.system_scan_cache.clone();
    let scan_shutdown = shutdown.clone();
    tokio::spawn(async move {
        let interval_secs = std::env::var("XAVIER_SCAN_INTERVAL_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(300);
        let mut interval = tokio::time::interval(Duration::from_secs(interval_secs));

        loop {
            tokio::select! {
                biased;
                _ = scan_shutdown.cancelled() => break,
                _ = interval.tick() => {},
            }
            debug!("Running background system scan...");
            let result = crate::cli::handlers::system_scan::scan_system(true).await;

            if result.ollama.running {
                info!(
                    "🦙 Ollama detected: {} models ({})",
                    result.ollama.models.len(),
                    result.ollama.models.join(", ")
                );

                let default_model =
                    xavier::agents::provider::ModelProviderConfig::for_provider("local").model;
                if !default_model.trim().is_empty()
                    && !result
                        .ollama
                        .models
                        .iter()
                        .any(|m| m.to_lowercase().contains(&default_model.to_lowercase()))
                {
                    tracing::warn!(
                        "⚠️ Configured local LLM '{}' not found in Ollama. Run: ollama pull {}",
                        default_model,
                        default_model
                    );
                }
            } else if result.ollama.installed {
                debug!("Ollama is installed but not running.");
            }

            let mut cache = scan_cache.write().await;
            *cache = Some(result);
            drop(cache);
        }
    });

    #[cfg(feature = "enterprise")]
    {
        use xavier::adapters::inbound::http::routes::init_plugin_registry;
        init_plugin_registry();
        info!("Enterprise plugin system initialized");
    }

    let sync_task = SessionSyncTask::with_storage(health_adapter, Some(dyn_store));
    let sync_shutdown = sync_task.spawn_cron_once();
    if sync_shutdown.is_some() {
        info!("SessionSyncTask cron started");
    } else {
        info!("SessionSyncTask cron already running; skipped duplicate start");
    }

    // TGD Consolidation Scheduler (Nightly). Opt-in: the cycle deletes and rewrites memories.
    let tgd_scheduler_env = std::env::var(xavier::tgd::TGD_SCHEDULER_ENV).ok();
    if settings.tgd.enabled && !xavier::tgd::tgd_scheduler_enabled(tgd_scheduler_env.as_deref()) {
        info!(
            "Scheduled TGD consolidation is disabled (enable with {}=1)",
            xavier::tgd::TGD_SCHEDULER_ENV
        );
    } else if settings.tgd.enabled {
        let tgd_engine = state.tgd_engine().await;
        let tgd_state_path = state
            .workspace_dir
            .join(".xavier")
            .join("tgd_consolidation_state.json");
        let tgd_scheduler = Arc::new(xavier::tgd::TgdConsolidationScheduler::new(
            workspace_ctx.clone(),
            tgd_engine,
            tgd_state_path,
        ));
        let cron_expr = settings.tgd.schedule.clone();
        tgd_scheduler.clone().spawn(cron_expr).await;

        // Register TGD progress with health monitor
        xavier::observability::health::HEALTH
            .set_tgd_progress(tgd_scheduler.progress())
            .await;
    }

    #[cfg(feature = "telegram")]
    {
        if settings.telegram.enabled {
            let memory_bot = state.memory.clone();
            let agents_bot = state.agent_registry.clone();
            let security_bot = state.security_scan.clone();
            tokio::spawn(async move {
                xavier::telegram::run_bot(memory_bot, agents_bot, security_bot).await;
            });
        } else {
            tracing::info!("Telegram bot is disabled in settings; skipping initialization to preserve idle memory");
        }
    }

    let scanner_shutdown = shutdown.clone();
    shutdown_task_tracker.spawn(async move {
        // Env-gated agentic scanner (2026-08-24): XAVIER_AGENT_SCANNER_INTERVAL
        // en segundos; 0 deshabilita el scanner por completo.
        let scan_interval = std::env::var("XAVIER_AGENT_SCANNER_INTERVAL")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(6 * 3600);
        if scan_interval == 0 {
            info!("Agentic Scanner DISABLED (XAVIER_AGENT_SCANNER_INTERVAL=0)");
            return;
        }
        let mut interval = tokio::time::interval(Duration::from_secs(scan_interval));
        loop {
            tokio::select! {
                biased;
                _ = scanner_shutdown.cancelled() => break,
                _ = interval.tick() => {},
            }
            info!("Running scheduled Agentic Scanner pass...");
            if let Ok(indexed_files) = agent_indexer_cron.index_agents().await {
                for file in indexed_files {
                    let record = xavier::memory::store::MemoryRecord {
                        id: uuid::Uuid::new_v4().to_string(),
                        workspace_id: "default".to_string(),
                        path: file.path,
                        content: file.content,
                        metadata: serde_json::json!({
                            "source": "agent_scanner",
                            "last_modified": file.last_modified,
                            "size": file.size,
                        }),
                        embedding: vec![],
                        created_at: jiff::Timestamp::now(),
                        updated_at: jiff::Timestamp::now(),
                        revision: 1,
                        primary: true,
                        score: 0.0,
                        deleted_at: None,
                        parent_id: None,
                        cluster_id: None,
                        level: Default::default(),
                        relation: None,
                        clearance: Default::default(),
                        revisions: vec![],
                        encrypted_dek: None,
                        content_iv: None,
                        metadata_iv: None,
                        ..Default::default()
                    };
                    let _ = memory_port_cron.add(record).await;
                }
            }
        }
    });

    if shutdown.is_cancelled() {
        info!("HTTP startup cancelled before serving");
        return Ok(());
    }
    // Init is complete: from here on the gate forwards requests to the application router.
    let opened = gate.open(app);
    debug_assert!(opened, "readiness gate opened twice");
    let _ = serving.send(());
    let shutdown_task = tokio::spawn(async move {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => {},
            _ = &mut server_finished => return,
        }
        if let Some(handle) = shutdown_handle {
            handle.graceful_shutdown(Some(drain));
        }
        let _ = stop_server.send(());
        // Wait for in-flight HTTP handlers to finish before draining tracked tasks and flushing.
        let _ = tokio::time::timeout(drain, &mut server_finished).await;
        if let Some(harvester) = hc_harvester {
            harvester.abort();
        }
        if let Some(shutdown) = sync_shutdown {
            shutdown.shutdown();
            shutdown.wait_for_shutdown(Duration::from_secs(5)).await;
        }
        workspace_for_shutdown.flush_entity_graph().await;
        run_graceful_shutdown_cleanup(
            &shutdown_task_tracker,
            xavier::memory::access::SHUTDOWN_FLUSH_TIMEOUT,
            durable_store_for_shutdown.as_ref(),
            &working_memory_for_shutdown,
            &working_snapshot_path,
        )
        .await;
    });

    let server_result = match served.await {
        Ok(result) => result,
        Err(join_error) => Err(std::io::Error::other(join_error)),
    };
    let _ = server_done.send(());
    shutdown_task.await?;
    server_result?;

    Ok(())
}

/// Drains tracked tasks, flushes buffered access deltas, persists dirty working
/// memory, and closes SQLite connection pools cleanly.
async fn run_graceful_shutdown_cleanup(
    task_tracker: &tokio_util::task::TaskTracker,
    task_drain_timeout: Duration,
    durable_store: &dyn xavier::memory::store::MemoryStore,
    working_memory: &Arc<tokio::sync::RwLock<xavier::memory::working::WorkingMemory>>,
    working_snapshot_path: &std::path::Path,
) -> usize {
    task_tracker.close();
    if tokio::time::timeout(task_drain_timeout, task_tracker.wait())
        .await
        .is_err()
    {
        tracing::warn!(
            timeout_secs = task_drain_timeout.as_secs(),
            "shutdown: tracked background tasks did not finish before timeout"
        );
    }
    let flushed_accesses = xavier::memory::access::flush_on_shutdown(
        durable_store,
        xavier::memory::access::SHUTDOWN_FLUSH_TIMEOUT,
    )
    .await;
    xavier::memory::working::save_if_dirty(working_memory, working_snapshot_path).await;
    xavier::codebase::connection_manager::ConnectionManager::global().shutdown();
    flushed_accesses
}

/// Extra time for cleanup and runtime teardown beyond the HTTP drain period.
const SHUTDOWN_WATCHDOG_MARGIN_SECS: u64 = 5;

fn shutdown_grace(env_value: Option<&str>) -> Duration {
    Duration::from_secs(
        env_value
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(10),
    )
}

fn shutdown_watchdog_delay(grace: Duration) -> Duration {
    grace.saturating_add(Duration::from_secs(SHUTDOWN_WATCHDOG_MARGIN_SECS))
}

fn shutdown_watchdog_budget(grace: Duration, flush_budget: Duration) -> Duration {
    shutdown_watchdog_delay(grace).saturating_add(flush_budget)
}

struct ShutdownWatchdogGuard {
    disarm_tx: Option<std::sync::mpsc::Sender<()>>,
}

impl ShutdownWatchdogGuard {
    fn disarm(mut self) {
        if let Some(tx) = self.disarm_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for ShutdownWatchdogGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.disarm_tx.take() {
            let _ = tx.send(());
        }
    }
}

fn start_shutdown_watchdog(grace: Duration, flush_budget: Duration) -> ShutdownWatchdogGuard {
    let delay = shutdown_watchdog_budget(grace, flush_budget);
    let (disarm_tx, disarm_rx) = std::sync::mpsc::channel();
    // Deliberately detached: Tokio cancellation and blocked runtime teardown cannot stop it,
    // while disarming cancels the watchdog when normal cleanup finishes in time.
    std::thread::spawn(move || match disarm_rx.recv_timeout(delay) {
        Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {}
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            eprintln!("HTTP shutdown deadline expired after {delay:?}; forcing exit");
            std::process::exit(0);
        }
    });
    ShutdownWatchdogGuard {
        disarm_tx: Some(disarm_tx),
    }
}

fn should_run_next_pass(shutdown: &CancellationToken) -> bool {
    !shutdown.is_cancelled()
}

/// Returns false on shutdown, including when cancellation and the timer are both ready.
async fn cancellable_sleep(shutdown: &CancellationToken, delay: Duration) -> bool {
    tokio::select! {
        biased;
        _ = shutdown.cancelled() => false,
        _ = tokio::time::sleep(delay) => should_run_next_pass(shutdown),
    }
}

#[cfg(test)]
mod shutdown_cancellation_tests {
    use super::*;

    #[test]
    fn watchdog_deadline_uses_default_or_environment_override() {
        // Inject the environment value so parallel tests never mutate process configuration.
        for (value, expected) in [
            (None, 15),
            (Some("2"), 7),
            (Some("0"), 5),
            (Some("invalid"), 15),
        ] {
            assert_eq!(
                shutdown_watchdog_delay(shutdown_grace(value)),
                Duration::from_secs(expected)
            );
        }
    }

    #[tokio::test]
    async fn cancellation_prevents_the_next_pass_and_cycle() {
        let shutdown = CancellationToken::new();
        assert!(should_run_next_pass(&shutdown));
        shutdown.cancel();
        assert!(!should_run_next_pass(&shutdown));
        assert!(!cancellable_sleep(&shutdown, Duration::ZERO).await);
    }

    #[tokio::test]
    async fn cancellation_interrupts_sleep() {
        let shutdown = CancellationToken::new();
        let cancel = shutdown.clone();
        let cancel_task = tokio::spawn(async move {
            tokio::task::yield_now().await;
            cancel.cancel();
        });
        assert!(!tokio::time::timeout(
            Duration::from_millis(250),
            cancellable_sleep(&shutdown, Duration::from_secs(1)),
        )
        .await
        .expect("cancellation should interrupt the timer"));
        cancel_task.await.unwrap();
    }

    #[tokio::test]
    async fn elapsed_sleep_allows_another_pass() {
        assert!(cancellable_sleep(&CancellationToken::new(), Duration::ZERO).await);
    }

    #[test]
    fn listener_is_registered_before_startup_and_background_spawns() {
        let source = include_str!("server.rs");
        let start = source.find("pub async fn start_http_server(").unwrap();
        let end = source[start..].find("/// Extra time for cleanup").unwrap() + start;
        let body = &source[start..end];
        let listener = body.find("let signal = shutdown_signal();").unwrap();
        assert!(listener < body.find("tokio::spawn(").unwrap());
        assert!(listener < body.find("let server = start_http_server_inner(").unwrap());
        assert!(listener < body.find("build_session_importers(").unwrap());
        assert_eq!(body.matches("shutdown_signal()").count(), 1);
        assert!(body.contains("_ = shutdown.cancelled() =>"));
    }

    #[test]
    fn watchdog_budget_includes_flush_and_disarm_cancels_exit() {
        assert_eq!(
            shutdown_watchdog_budget(
                Duration::from_secs(10),
                xavier::memory::access::SHUTDOWN_FLUSH_TIMEOUT
            ),
            Duration::from_secs(20)
        );
        let guard = start_shutdown_watchdog(Duration::from_millis(50), Duration::ZERO);
        guard.disarm();
        std::thread::sleep(Duration::from_millis(120));
    }

    #[tokio::test]
    async fn graceful_shutdown_drains_tasks_flushes_access_saves_working_and_closes_pools() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use xavier::memory::sqlite_vec_store::{VecSqliteMemoryStore, VecSqliteStoreConfig};
        use xavier::memory::store::{MemoryRecord, MemoryStore};

        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("shutdown_test.sqlite3");
        let store = VecSqliteMemoryStore::new(VecSqliteStoreConfig {
            path: db_path.clone(),
            ..Default::default()
        })
        .await
        .expect("sqlite vec store");
        store
            .put_without_embedding(MemoryRecord {
                id: "shutdown-rec-1".to_string(),
                workspace_id: "shutdown-ws".to_string(),
                path: "notes/shutdown".to_string(),
                content: "graceful shutdown persistence test".to_string(),
                metadata: serde_json::json!({}),
                ..Default::default()
            })
            .await
            .expect("put record");
        xavier::memory::access::RECORDER.record(
            "shutdown-ws",
            &["shutdown-rec-1".to_string()],
            jiff::Timestamp::now(),
        );

        let snapshot_path = xavier::memory::working::snapshot_path(dir.path());
        let mut wm = xavier::memory::working::WorkingMemory::new();
        wm.push(xavier::memory::working::MemoryItem::new(
            "wm-shutdown",
            "working item",
        ));
        wm.save_snapshot(&snapshot_path).expect("initial snapshot");
        assert!(wm.access("wm-shutdown").is_some() && wm.is_dirty());
        let shared_wm = Arc::new(tokio::sync::RwLock::new(wm));

        let tracker = tokio_util::task::TaskTracker::new();
        let drained = Arc::new(AtomicBool::new(false));
        let drained_c = Arc::clone(&drained);
        tracker.spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            drained_c.store(true, Ordering::SeqCst);
        });
        let _ = xavier::codebase::connection_manager::ConnectionManager::global()
            .connect("shutdown-test-pool", &dir.path().to_string_lossy());

        let flushed = run_graceful_shutdown_cleanup(
            &tracker,
            Duration::from_secs(2),
            &store,
            &shared_wm,
            &snapshot_path,
        )
        .await;

        assert!(drained.load(Ordering::SeqCst));
        assert!(flushed >= 1);
        assert!(
            xavier::codebase::connection_manager::ConnectionManager::global()
                .pool_class("shutdown-test-pool")
                .is_none()
        );
        let reopened = VecSqliteMemoryStore::new(VecSqliteStoreConfig {
            path: db_path,
            ..Default::default()
        })
        .await
        .expect("reopen vec store");
        let stats = reopened.load_access_stats("shutdown-ws").await.unwrap();
        assert!(
            stats
                .iter()
                .any(|(id, s)| id == "shutdown-rec-1" && s.access_count >= 1),
            "flushed AccessRecorder count must be persisted in store"
        );
        let mut reloaded_wm = xavier::memory::working::WorkingMemory::new();
        assert_eq!(reloaded_wm.restore_snapshot(&snapshot_path), 1);
        assert_eq!(reloaded_wm.get("wm-shutdown").unwrap().access_count, 1);
    }
}

/// Registers shutdown listeners eagerly and waits for either termination signal.
pub(crate) fn shutdown_signal() -> impl std::future::Future<Output = &'static str> + Send {
    #[cfg(unix)]
    let (mut terminate, mut interrupt) = {
        use tokio::signal::unix::{signal, SignalKind};
        (
            signal(SignalKind::terminate()).expect("install SIGTERM listener"),
            signal(SignalKind::interrupt()).expect("install SIGINT listener"),
        )
    };

    async move {
        #[cfg(unix)]
        let signal = tokio::select! {
            _ = terminate.recv() => "SIGTERM",
            _ = interrupt.recv() => "SIGINT",
        };
        #[cfg(not(unix))]
        let signal = {
            tokio::signal::ctrl_c()
                .await
                .expect("install Ctrl+C listener");
            "SIGINT"
        };
        info!(signal, "HTTP server shutdown requested");
        signal
    }
}

#[cfg(all(test, unix))]
mod shutdown_tests {
    #[tokio::test]
    #[serial_test::serial]
    async fn shutdown_signal_receives_sigterm() {
        let signal = super::shutdown_signal();
        // The eager listener above replaces SIGTERM's default disposition.
        // `kill(1)` keeps the crate free of `unsafe` (lib.rs: deny(unsafe_code)).
        let status = std::process::Command::new("kill")
            .args(["-TERM", &std::process::id().to_string()])
            .status()
            .expect("run kill -TERM");
        assert!(status.success(), "kill -TERM failed: {status}");
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(5), signal)
                .await
                .expect("SIGTERM should resolve shutdown within five seconds"),
            "SIGTERM"
        );
    }
}

/// Cadence of the universal agent session ingestion loop, in seconds.
///
/// Reads `XAVIER_INGESTION_INTERVAL_SECS` so operators can tune it without a
/// rebuild (default 600). `0` disables the loop (emergency brake for
/// embedding storms); surrounding whitespace and a trailing `s` are tolerated; unparsable values
/// fall back to the default.
pub fn ingestion_interval_secs() -> u64 {
    std::env::var("XAVIER_INGESTION_INTERVAL_SECS")
        .ok()
        .and_then(|v| parse_interval_secs(&v))
        .unwrap_or(600)
}

pub(crate) fn retention_interval(raw: Option<&str>) -> Option<std::time::Duration> {
    let secs = raw?.trim().parse::<u64>().ok()?;
    if secs >= 60 {
        Some(std::time::Duration::from_secs(secs))
    } else {
        None
    }
}

/// Cadence of the always-on rate-limit retention loop (#4148 review B1):
/// a valid `XAVIER_RETENTION_SWEEP_SECS` (>= 60) is honoured, and anything
/// else — unset, empty, unparsable, or below the floor — falls back to
/// 600 s rather than disabling the loop. Unlike the espacio sweep, this
/// loop must run in default production; the disable switch for pruning
/// itself is `XAVIER_RATE_LIMIT_RETENTION_DAYS=0`, which
/// `prune_expired_usage` already honours.
pub(crate) fn rate_limit_retention_interval(raw: Option<&str>) -> std::time::Duration {
    retention_interval(raw).unwrap_or_else(|| std::time::Duration::from_secs(600))
}

/// Parses an interval in seconds, tolerating surrounding whitespace and a
/// trailing `s` unit (`"0 "`, `"0s"`, `" 300s "`). A near-miss of `0` must
/// still read as `0`: falling back to the default would silently re-enable the
/// loop an operator just tried to brake.
fn parse_interval_secs(raw: &str) -> Option<u64> {
    let t = raw.trim();
    let t = t
        .strip_suffix('s')
        .or_else(|| t.strip_suffix('S'))
        .unwrap_or(t)
        .trim();
    t.parse::<u64>().ok()
}

/// Attempts to mark an ingestion cycle as in-flight.
/// Returns `true` if the cycle was successfully started (flag changed false -> true),
/// or `false` if another cycle is already running.
pub fn try_begin_cycle(flag: &AtomicBool) -> bool {
    flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

/// Marks the current ingestion cycle as complete, resetting the in-flight flag.
pub fn end_cycle(flag: &AtomicBool) {
    flag.store(false, Ordering::Release);
}

#[cfg(test)]
mod ingestion_interval_tests {
    use super::ingestion_interval_secs;

    #[test]
    fn defaults_to_600_without_env() {
        std::env::remove_var("XAVIER_INGESTION_INTERVAL_SECS");
        assert_eq!(ingestion_interval_secs(), 600);
    }

    #[test]
    fn honors_env_and_zero_disables() {
        std::env::set_var("XAVIER_INGESTION_INTERVAL_SECS", "1800");
        assert_eq!(ingestion_interval_secs(), 1800);
        std::env::set_var("XAVIER_INGESTION_INTERVAL_SECS", "0");
        assert_eq!(ingestion_interval_secs(), 0);
        std::env::remove_var("XAVIER_INGESTION_INTERVAL_SECS");
    }

    #[test]
    fn zero_with_whitespace_or_unit_still_disables() {
        for raw in ["0 ", " 0", "0s", "0 s", "0S", "\t0s\n"] {
            std::env::set_var("XAVIER_INGESTION_INTERVAL_SECS", raw);
            assert_eq!(
                ingestion_interval_secs(),
                0,
                "{raw:?} must disable the loop"
            );
        }
        std::env::set_var("XAVIER_INGESTION_INTERVAL_SECS", " 300s ");
        assert_eq!(ingestion_interval_secs(), 300);
        std::env::remove_var("XAVIER_INGESTION_INTERVAL_SECS");
    }

    #[test]
    fn unparsable_falls_back_to_default() {
        std::env::set_var("XAVIER_INGESTION_INTERVAL_SECS", "not-a-number");
        assert_eq!(ingestion_interval_secs(), 600);
        std::env::remove_var("XAVIER_INGESTION_INTERVAL_SECS");
    }
}

#[cfg(test)]
mod ingestion_guard_tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn cycle_guard_serializes() {
        let flag = AtomicBool::new(false);

        // First attempt succeeds
        assert!(try_begin_cycle(&flag));

        // Second overlapping attempt fails
        assert!(!try_begin_cycle(&flag));

        // End the first cycle
        end_cycle(&flag);

        // Subsequent attempt succeeds again
        assert!(try_begin_cycle(&flag));
    }

    #[test]
    fn end_cycle_resets() {
        let flag = AtomicBool::new(true);

        // Double-ending is harmless
        end_cycle(&flag);
        end_cycle(&flag);

        // Flag is false, so try_begin_cycle succeeds
        assert!(try_begin_cycle(&flag));
    }
}

#[cfg(test)]
mod ingestion_wiring_tests {
    //! Guards the production wiring of the periodic ingestion loop.
    //!
    //! The importers hold an in-memory cursor. The loop must therefore build
    //! them ONCE, outside `loop {`. These are structural tests on this file's
    //! own source because the wiring itself is a runtime shape inside a spawned
    //! task that no unit test can observe; the cursor behaviour itself is
    //! covered in the importer modules (`cursor_survives_across_cycles`).

    fn server_source() -> &'static str {
        include_str!("server.rs")
    }

    /// Byte offset of the ingestion cycle `loop {`.
    fn cycle_loop_offset(src: &str) -> usize {
        src.find("loop {\n                if !should_run_next_pass(&ingestion_shutdown)")
            .expect("ingestion cycle loop not found in server.rs")
    }

    #[test]
    fn importers_are_built_before_the_cycle_loop() {
        let src = server_source();
        let loop_at = cycle_loop_offset(src);

        for (name, ctor) in [
            ("Antigravity", "AntigravityImporter::new()"),
            ("OpenCode", "OpenCodeImporter::new()"),
            ("Hermes", "HermesImporter::new()"),
            ("Codex", "CodexImporter::with_embedder("),
        ] {
            let at = src
                .find(ctor)
                .unwrap_or_else(|| panic!("{} constructor not found in server.rs", name));
            assert!(
                at < loop_at,
                "{} is constructed INSIDE the ingestion cycle loop (offset {} >= loop {}). \
                 Its cursor is discarded every cycle and sync degrades to a full scan.",
                name,
                at,
                loop_at
            );
        }
    }

    /// No importer constructor may appear inside the cycle body (D8: the Codex
    /// importer used to be rebuilt every cycle; `find` above only sees the
    /// first match, so this checks the loop body itself).
    #[test]
    fn no_importer_is_constructed_inside_the_cycle_body() {
        let src = server_source();
        let loop_at = cycle_loop_offset(src);
        let body_end = loop_at
            + src[loop_at..]
                .find("end_cycle(&in_flight);")
                .expect("cycle body end not found");
        let body = &src[loop_at..body_end];
        for needle in ["Importer::new(", "Importer::with_"] {
            assert!(
                !body.contains(needle),
                "an importer is constructed inside the cycle loop ({needle}): its cursor is lost every cycle"
            );
        }
    }

    /// The periodic pass must use `sync` for every importer. `import_all` in
    /// the cycle loop is a full scan: on the live node that was 1723 OpenCode
    /// sessions and 40 593 messages re-read every 600 s at 78-94 % CPU.
    #[test]
    fn cycle_loop_uses_sync_and_never_import_all() {
        let src = server_source();
        let loop_at = cycle_loop_offset(src);
        let spawn_end = loop_at
            + src[loop_at..]
                .find("end_cycle(&in_flight);")
                .expect("cycle body end not found");

        let body = &src[loop_at..spawn_end];

        for importer in [
            "ag_importer",
            "oc_importer",
            "hermes_importer",
            "codex_importer",
        ] {
            assert!(
                body.contains(&format!("{}.sync(", importer)),
                "{} is not driven by sync() in the cycle loop",
                importer
            );
            assert!(
                !body.contains(&format!("{}.import_all(", importer)),
                "{} still calls import_all() in the cycle loop: that is a full scan",
                importer
            );
        }
    }

    /// Cursor stats must reach `info`, not `debug`: at debug level an idle node
    /// cannot demonstrate `read=0 skipped=N` in the journal or /health, so the
    /// fix would be unobservable in production.
    #[test]
    fn cursor_stats_are_logged_at_info() {
        let src = server_source();
        let loop_at = cycle_loop_offset(src);
        let body_end = loop_at
            + src[loop_at..]
                .find("end_cycle(&in_flight);")
                .expect("cycle body end not found");
        let body = &src[loop_at..body_end];

        let info_logs = body.matches("tracing::info!").count();
        assert!(
            info_logs >= 3,
            "expected one info! cursor log per source (antigravity, opencode, hermes), found {}",
            info_logs
        );
        assert!(
            !body.contains("tracing::debug!(\n                        read = stats.read"),
            "cursor stats are still logged at debug level, where production cannot observe them"
        );
        for field in ["read = stats.read", "skipped = stats.skipped"] {
            assert!(
                body.contains(field),
                "cursor log does not expose `{}`",
                field
            );
        }
    }

    /// The in-flight guard must survive the wiring change: overlapping cycles
    /// would fold two snapshots of the cursor into one lost update.
    #[test]
    fn in_flight_guard_still_wraps_the_cycle() {
        let src = server_source();
        let loop_at = cycle_loop_offset(src);
        let body = &src[loop_at..];
        let guard = body
            .find("if !try_begin_cycle(&in_flight)")
            .expect("guard missing");
        let first_sync = body.find("ag_importer.sync(").expect("first sync missing");
        let release = body
            .find("end_cycle(&in_flight);")
            .expect("release missing");

        assert!(
            guard < first_sync && first_sync < release,
            "cycle guard must bracket the sync passes: guard={} sync={} release={}",
            guard,
            first_sync,
            release
        );
    }
}

#[cfg(test)]
mod startup_order_tests {
    //! The daemon's startup order, exercised as the real sequence instead of the
    //! real daemon: a fresh install (temp `HOME` and empty data dir, so no OS
    //! keyring entry is reachable) must mint the node master key and open the
    //! memory store. Regression guard for the boot loop where the store file
    //! was created before the key, so the keystore guard read this process's own
    //! `vec-store.sqlite3` as prior node data and refused to mint.

    use super::{init_node_master_key, open_node_memory_store};
    use std::path::{Path, PathBuf};
    use xavier::memory::sqlite_vec_store::VecSqliteMemoryStore;
    use xavier::memory::sqlite_vec_store::VecSqliteStoreConfig;
    use xavier::memory::store::MemoryStore;

    /// Puts back every variable a test here overwrote, so the sandbox cannot
    /// leak into the rest of the suite.
    struct EnvGuard {
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl EnvGuard {
        fn capture(vars: &[&'static str]) -> Self {
            Self {
                saved: vars
                    .iter()
                    .map(|var| (*var, std::env::var_os(var)))
                    .collect(),
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (var, value) in &self.saved {
                match value {
                    Some(value) => std::env::set_var(var, value),
                    None => std::env::remove_var(var),
                }
            }
        }
    }

    /// A fresh install: a temp `HOME` (nothing of the developer's `~/.xavier`)
    /// with the session bus pointed at a socket that does not exist, so the OS
    /// keyring is unreachable exactly as in the scrubbed child environment the
    /// espacio e2e spawns, over an empty data dir. Returns the data dir, the
    /// store path and the env guard.
    fn fresh_install(root: &Path) -> (PathBuf, PathBuf, EnvGuard) {
        let guard = EnvGuard::capture(&[
            "HOME",
            "XAVIER_DATA_DIR",
            "XAVIER_MEMORY_VEC_PATH",
            "DBUS_SESSION_BUS_ADDRESS",
        ]);
        let data = root.join("data");
        std::fs::create_dir_all(&data).expect("create the data dir");
        let store_path = data.join("vec-store.sqlite3");
        std::env::set_var("HOME", root);
        std::env::set_var("XAVIER_DATA_DIR", &data);
        std::env::set_var("XAVIER_MEMORY_VEC_PATH", &store_path);
        // No keyring: an address with no socket behind it cannot be connected to.
        std::env::set_var(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/nonexistent/xavier-test-no-session-bus",
        );
        (data, store_path, guard)
    }

    /// Whether the OS keyring holds an entry for this node's master key. When it
    /// does, `load_or_init` returns it before the guard is ever consulted, so
    /// the ordering is unobservable and there is nothing to assert.
    fn keyring_holds_the_master_key() -> bool {
        matches!(
            xavier::keystore::MasterKeyManager::load_existing(),
            Ok(Some(_))
        )
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn a_fresh_install_mints_the_key_before_the_store_file_exists() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (data, store_path, _guard) = fresh_install(tmp.path());
        assert!(
            std::fs::read_dir(&data)
                .expect("read the data dir")
                .next()
                .is_none(),
            "precondition: the data dir must start empty"
        );
        if keyring_holds_the_master_key() {
            eprintln!(
                "skipping: the OS keyring holds this node's master key, so the \
                 keystore guard is bypassed by design and the order is unobservable"
            );
            return;
        }

        let (store, master_key) = open_node_memory_store(VecSqliteStoreConfig::from_env())
            .await
            .expect("a fresh install must mint the master key and open the store");

        assert!(store_path.exists(), "the memory store file must exist");
        let key_file = tmp.path().join(".xavier").join("master.key");
        assert!(
            key_file.exists(),
            "a fresh install with no keyring must mint ~/.xavier/master.key"
        );
        // Every later key consumer (AuthDb's secrets vault, espacio's
        // MasterNodeKek) re-enters load_or_init: it must adopt the key that is
        // now on disk instead of minting a second one or tripping the guard.
        let reloaded = init_node_master_key().expect("the minted key must reload");
        assert_eq!(reloaded.kcv_hex(), master_key.kcv_hex());
        assert!(
            !store
                .health()
                .await
                .expect("the store must answer")
                .is_empty(),
            "the store must be usable after the key is in place"
        );
    }

    /// The bug itself, reproduced without the daemon: with the store opened
    /// first, the guard must still refuse — a store that predates the key is
    /// exactly the case fail-closed exists for, and this test is what keeps the
    /// ordering above from being "fixed" by weakening that guard.
    #[tokio::test]
    #[serial_test::serial]
    async fn a_store_file_that_predates_the_key_still_fails_closed() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (_data, store_path, _guard) = fresh_install(tmp.path());
        if keyring_holds_the_master_key() {
            eprintln!("skipping: the OS keyring bypasses the guard by design");
            return;
        }

        VecSqliteMemoryStore::new(VecSqliteStoreConfig::from_env())
            .await
            .expect("the store opens on its own");
        assert!(store_path.exists());
        assert!(
            std::fs::metadata(&store_path)
                .expect("stat the store")
                .len()
                > 0,
            "the store file is not empty, so an empty-file exemption could not hide this"
        );

        let err = match init_node_master_key() {
            Ok(_) => panic!("the guard must refuse to mint a key next to an existing store"),
            Err(e) => e,
        };
        let msg = err.to_string();
        assert!(
            msg.contains("existing node data found"),
            "unexpected error: {msg}"
        );
        assert!(
            !tmp.path().join(".xavier").join("master.key").exists(),
            "no master key may be minted next to a store that already exists"
        );
    }
}

#[cfg(test)]
mod ensure_http_token_tests {
    use super::ensure_http_token_configured;

    #[test]
    fn ensure_http_token_rejects_empty_and_whitespace() {
        xavier::isolate_test_process!();
        assert!(ensure_http_token_configured("").is_err());
        assert!(ensure_http_token_configured("  \t\n").is_err());
    }

    #[test]
    fn ensure_http_token_accepts_present() {
        xavier::isolate_test_process!();
        assert!(ensure_http_token_configured("a-token").is_ok());
    }
}

#[cfg(test)]
mod ingestion_persisted_cursor_tests {
    use super::build_session_importers;
    use std::path::{Path, PathBuf};
    use xavier::embedding::NoopEmbedder;
    use xavier::memory::store::{InMemoryMemoryStore, MemoryStore};

    /// Puts env vars back when the test ends, including on assertion failure.
    struct RestoreEnv {
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl RestoreEnv {
        fn set(pairs: &[(&'static str, &Path)]) -> Self {
            let saved = pairs
                .iter()
                .map(|(key, value)| {
                    let prev = std::env::var_os(key);
                    std::env::set_var(key, value);
                    (*key, prev)
                })
                .collect();
            Self { saved }
        }
    }

    impl Drop for RestoreEnv {
        fn drop(&mut self) {
            for (key, prev) in self.saved.drain(..) {
                match prev {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    fn write_opencode_db(path: &Path) -> std::io::Result<()> {
        let conn =
            rusqlite::Connection::open(path).map_err(|e| std::io::Error::other(e.to_string()))?;
        conn.execute_batch(
            "CREATE TABLE session (
                id TEXT PRIMARY KEY,
                title TEXT,
                agent TEXT,
                model TEXT,
                time_created INTEGER,
                time_updated INTEGER
            );
            CREATE TABLE message (
                id TEXT PRIMARY KEY,
                session_id TEXT,
                time_created INTEGER,
                data TEXT
            );
            CREATE TABLE part (
                id TEXT PRIMARY KEY,
                message_id TEXT,
                session_id TEXT,
                time_created INTEGER,
                data TEXT
            );
            INSERT INTO session VALUES (
                'ses_a', 'title', 'coder', 'model', 1600000000000, 1600000000000
            );
            INSERT INTO message VALUES (
                'm1', 'ses_a', 1600000000001, '{\"role\":\"user\"}'
            );
            INSERT INTO part VALUES (
                'p1', 'm1', 'ses_a', 1600000000001,
                '{\"type\":\"text\",\"text\":\"hello opencode\"}'
            );",
        )
        .map_err(|e| std::io::Error::other(e.to_string()))?;
        Ok(())
    }

    fn write_sources(root: &Path) -> std::io::Result<(PathBuf, PathBuf, PathBuf, PathBuf)> {
        let ag = root.join("ag");
        let logs = ag.join("sess_a").join(".system_generated").join("logs");
        std::fs::create_dir_all(&logs)?;
        std::fs::write(
            logs.join("transcript.jsonl"),
            "{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"hello antigravity\"}\n",
        )?;

        let oc = root.join("opencode.db");
        write_opencode_db(&oc)?;

        let hermes = root.join("hermes");
        std::fs::create_dir_all(&hermes)?;
        std::fs::write(
            hermes.join("s1.json"),
            r#"{"session_id":"s1","request":{"body":{"model":"m","messages":[{"role":"user","content":"hello hermes"},{"role":"assistant","content":"ack"}]}}}"#,
        )?;

        let codex = root.join("codex");
        std::fs::create_dir_all(&codex)?;
        std::fs::write(
            codex.join("a.json"),
            r#"{"session_id":"a","messages":[{"role":"user","content":"hello codex"}]}"#,
        )?;
        Ok((ag, oc, hermes, codex))
    }

    async fn stored(store: &InMemoryMemoryStore) -> [usize; 4] {
        [
            store.list("agent:antigravity").await.expect("ag").len(),
            store.list("agent:opencode").await.expect("oc").len(),
            store.list("agent:hermes").await.expect("hermes").len(),
            store.list("agent:codex").await.expect("codex").len(),
        ]
    }

    /// A second process over unchanged sources reads and imports nothing.
    /// The first set is dropped: an in-memory cursor would skip on its own,
    /// and only the files under `ingest-cursors/` make the new set a no-op.
    #[tokio::test]
    async fn second_ingestion_pass_over_unchanged_sources_reads_nothing_new() {
        let src = include_str!("server.rs");
        let after_disabled = src
            .split_once("Universal agent session ingestion DISABLED")
            .expect("disabled branch")
            .1;
        let call_at = after_disabled
            .find("build_session_importers(")
            .expect("the enabled loop must build importers through build_session_importers");
        assert!(
            after_disabled[..call_at].contains("} else {"),
            "persisted cursors must be built only when the ingestion loop is enabled"
        );
        let dir_needle = format!("{}{}", "data_dir.join(\"", "ingest-cursors\")");
        assert!(
            src.contains(&dir_needle),
            "cursor files must live in an ingest-cursors/ directory"
        );
        for name in [
            "antigravity.json",
            "opencode.json",
            "hermes.json",
            "codex.json",
        ] {
            let needle = format!("cursors.join(\"{name}\")");
            assert!(
                src.contains(&needle),
                "cursor file {name} is not under ingest-cursors/"
            );
        }

        let root = tempfile::tempdir().expect("tempdir");
        let data_dir = root.path().join("daemon-data");
        let (ag, oc, hermes, codex) = write_sources(root.path()).expect("fixtures");
        let _env = RestoreEnv::set(&[
            ("ANTIGRAVITY_BRAIN_DIR", ag.as_path()),
            ("OPENCODE_DB_PATH", oc.as_path()),
            ("HERMES_SESSIONS_DIR", hermes.as_path()),
            ("CODEX_SESSIONS_DIR", codex.as_path()),
        ]);

        let embedder = std::sync::Arc::new(NoopEmbedder);
        let store = InMemoryMemoryStore::new();
        let first = build_session_importers(&data_dir, embedder.clone());
        let ag1 = first.antigravity.sync(&store).await.expect("ag pass 1");
        let oc1 = first.opencode.sync(&store).await.expect("oc pass 1");
        let he1 = first.hermes.sync(&store).await.expect("hermes pass 1");
        let cx1 = first.codex.sync(&store).await.expect("codex pass 1");
        assert!(ag1.read >= 1 && oc1.read >= 1 && he1.read >= 1 && cx1.read >= 1);
        assert!(
            oc1.message_rows >= 1,
            "the first pass must read message parts"
        );
        let cursor_dir = data_dir.join("ingest-cursors");
        for name in [
            "antigravity.json",
            "opencode.json",
            "hermes.json",
            "codex.json",
        ] {
            let path = cursor_dir.join(name);
            assert!(
                path.is_file() && path.starts_with(root.path()),
                "cursor {} must be a file inside the tempdir",
                path.display()
            );
        }
        let before = stored(&store).await;
        assert!(
            before.iter().all(|n| *n > 0),
            "first pass imported nothing: {before:?}"
        );
        drop(first);

        let second = build_session_importers(&data_dir, embedder);
        let ag2 = second.antigravity.sync(&store).await.expect("ag pass 2");
        let oc2 = second.opencode.sync(&store).await.expect("oc pass 2");
        let he2 = second.hermes.sync(&store).await.expect("hermes pass 2");
        let cx2 = second.codex.sync(&store).await.expect("codex pass 2");
        assert_eq!(
            (
                ag2.read,
                ag2.records,
                oc2.read,
                oc2.records,
                oc2.message_rows
            ),
            (0, 0, 0, 0, 0),
            "antigravity/opencode second pass read new data"
        );
        assert_eq!(
            (he2.read, he2.records, cx2.read, cx2.records),
            (0, 0, 0, 0),
            "hermes/codex second pass read new data"
        );
        assert!(ag2.skipped >= 1 && oc2.skipped >= 1 && he2.skipped >= 1 && cx2.skipped >= 1);
        assert_eq!(
            stored(&store).await,
            before,
            "second pass imported new rows"
        );
    }
}

#[cfg(test)]
mod feature_route_parity_tests {
    /// #4237 review M3: the production router must mount F12 on the CLI state's
    /// workspace root through the guard helper. Resolving ambient settings
    /// (`f12_data_dir()`) or joining `"data"` without the guard both make a test
    /// or dev instance read a registry the operator's daemon owns.
    #[test]
    fn production_app_mounts_f12_through_the_workspace_guard() {
        let source = include_str!("server.rs");
        let app = source
            .split_once("pub fn build_app(")
            .expect("production app builder")
            .1
            .split_once("/// Start http server.")
            .expect("end of production app builder")
            .0;
        let compact = app
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect::<String>();
        assert!(
            compact.contains("f12_data_dir_for(&state.workspace_dir)"),
            "build_app must mount F12 through f12_data_dir_for(&state.workspace_dir)"
        );
        assert!(
            !compact.contains("F12State::for_serve("),
            "build_app must not resolve ambient settings for the F12 root"
        );
    }

    #[test]
    fn identity_marketplace_and_situ_routes_are_mounted_in_live_server() {
        // Restrict the check to production wiring, excluding these test literals.
        let source = include_str!("server.rs");
        let app = source
            .split_once("pub fn build_app(")
            .expect("production app builder")
            .1
            .split_once("/// Start http server.")
            .expect("end of production app builder")
            .0;
        let protected = app
            .split_once("let protected_routes = Router::new()")
            .expect("protected routes")
            .1
            .split_once("let large_body_routes = Router::new()")
            .expect("end of protected routes")
            .0;
        assert!(protected.contains("auth_middleware,"));
        assert!(app.contains(".merge(protected_routes)"));

        let compact = |text: &str| {
            text.chars()
                .filter(|ch| !ch.is_whitespace())
                .collect::<String>()
                .replace("crate::", "xavier::")
        };
        // The deferred V1.1 groups live in a helper merged into the
        // protected chain (ADR-052).
        assert!(compact(protected).contains(".merge(deferred_marketplace_identity_routes())"));
        let deferred = source
            .split_once("fn deferred_marketplace_identity_routes() -> Router<CliState> {")
            .expect("deferred marketplace/identity routes")
            .1
            .split_once("#[cfg(not(feature")
            .expect("end of deferred routes")
            .0;
        let live = compact(protected) + &compact(deferred);
        let reference = include_str!("../adapters/inbound/http/routes.rs");
        let mut checked = 0;
        for registration in reference.split(".route(").skip(1) {
            // Only literal-path registrations; skip dynamic calls such as
            // `router.route(&name)`.
            if !registration.trim_start().starts_with('"') {
                continue;
            }
            let path = registration.split('"').nth(1).expect("route path");
            if !["/v1/identity/", "/v1/ivn/karma/", "/v1/marketplace/"]
                .iter()
                .any(|prefix| path.starts_with(prefix))
            {
                continue;
            }
            // Include the complete registration: path, method, handler and any
            // route-local layers. New reference routes are checked automatically.
            let mut depth = 1;
            let end = registration
                .char_indices()
                .find_map(|(index, ch)| {
                    match ch {
                        '(' => depth += 1,
                        ')' => depth -= 1,
                        _ => {}
                    }
                    (depth == 0).then_some(index)
                })
                .expect("balanced route registration");
            let expected = format!(".route({}", compact(&registration[..=end]));
            assert!(
                live.contains(&expected),
                "live route differs or is missing: {path}"
            );
            checked += 1;
        }
        assert!(
            checked >= 11,
            "identity/marketplace reference routes missing"
        );
        // This CLI-state handler is not part of the library create_router().
        assert!(live.contains(".route(\"/code/situ\",post(code_situ_handler))"));
    }
}

/// What the startup banner should reconcile about the LLM.
#[derive(Debug, PartialEq, Eq)]
enum LlmReconcileStep {
    /// No LLM configured: nothing to reconcile, raise no alert.
    Nothing,
    /// Configured and something answered: check for a stale "unreachable".
    CheckDiscrepancy,
    /// Configured and nothing answered: may raise "configured but unreachable".
    CheckUnreachable,
}

fn llm_reconcile_step(llm_configured: bool, any_local_reachable: bool) -> LlmReconcileStep {
    if !llm_configured {
        LlmReconcileStep::Nothing
    } else if any_local_reachable {
        LlmReconcileStep::CheckDiscrepancy
    } else {
        LlmReconcileStep::CheckUnreachable
    }
}

#[cfg(test)]
mod llm_reconcile_tests {
    use super::*;

    #[test]
    fn unconfigured_llm_never_reconciles_even_with_ollama_up() {
        assert_eq!(llm_reconcile_step(false, true), LlmReconcileStep::Nothing);
        assert_eq!(llm_reconcile_step(false, false), LlmReconcileStep::Nothing);
    }

    #[test]
    fn configured_llm_still_reconciles() {
        assert_eq!(
            llm_reconcile_step(true, true),
            LlmReconcileStep::CheckDiscrepancy
        );
        assert_eq!(
            llm_reconcile_step(true, false),
            LlmReconcileStep::CheckUnreachable
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn test_retention_interval_off_when_unset_or_below_60() {
        assert_eq!(retention_interval(None), None);
        assert_eq!(retention_interval(Some("")), None);
        assert_eq!(retention_interval(Some("abc")), None);
        assert_eq!(retention_interval(Some("0")), None);
        assert_eq!(retention_interval(Some("59")), None);
        assert_eq!(
            retention_interval(Some("60")),
            Some(Duration::from_secs(60))
        );
        assert_eq!(
            retention_interval(Some(" 3600 ")),
            Some(Duration::from_secs(3600))
        );
    }

    /// #4148 review B1: the rate-limit retention loop is always on — its
    /// interval falls back to 600 s instead of the espacio sweep's `None`
    /// (off) when the sweep env is unset, empty, unparsable or below 60 s.
    #[test]
    fn test_rate_limit_retention_interval_always_on_with_600s_default() {
        assert_eq!(
            rate_limit_retention_interval(None),
            Duration::from_secs(600)
        );
        assert_eq!(
            rate_limit_retention_interval(Some("")),
            Duration::from_secs(600)
        );
        assert_eq!(
            rate_limit_retention_interval(Some("abc")),
            Duration::from_secs(600)
        );
        assert_eq!(
            rate_limit_retention_interval(Some("0")),
            Duration::from_secs(600)
        );
        assert_eq!(
            rate_limit_retention_interval(Some("59")),
            Duration::from_secs(600)
        );
        assert_eq!(
            rate_limit_retention_interval(Some("60")),
            Duration::from_secs(60)
        );
        assert_eq!(
            rate_limit_retention_interval(Some(" 3600 ")),
            Duration::from_secs(3600)
        );
    }
}

#[cfg(test)]
mod security_hardening_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{header, Request, StatusCode};
    use tower::ServiceExt;

    #[test]
    fn test_cors_resolve_allowed_origins_default_when_unset() {
        let prev = std::env::var("XAVIER_ALLOWED_ORIGINS").ok();
        std::env::remove_var("XAVIER_ALLOWED_ORIGINS");

        let origins = resolve_allowed_origins();
        let origin_strs: Vec<&str> = origins.iter().map(|h| h.to_str().unwrap()).collect();

        assert_eq!(
            origin_strs,
            vec![
                "http://localhost:5173",
                "http://127.0.0.1:5173",
                "http://localhost:8006",
                "http://127.0.0.1:8006",
                "tauri://localhost"
            ]
        );

        if let Some(val) = prev {
            std::env::set_var("XAVIER_ALLOWED_ORIGINS", val);
        }
    }

    #[test]
    fn test_cors_resolve_allowed_origins_default_when_empty() {
        let prev = std::env::var("XAVIER_ALLOWED_ORIGINS").ok();
        std::env::set_var("XAVIER_ALLOWED_ORIGINS", "   ,  ");

        let origins = resolve_allowed_origins();
        let origin_strs: Vec<&str> = origins.iter().map(|h| h.to_str().unwrap()).collect();

        assert_eq!(
            origin_strs,
            vec![
                "http://localhost:5173",
                "http://127.0.0.1:5173",
                "http://localhost:8006",
                "http://127.0.0.1:8006",
                "tauri://localhost"
            ]
        );

        if let Some(val) = prev {
            std::env::set_var("XAVIER_ALLOWED_ORIGINS", val);
        } else {
            std::env::remove_var("XAVIER_ALLOWED_ORIGINS");
        }
    }

    #[test]
    fn test_cors_resolve_allowed_origins_custom() {
        let prev = std::env::var("XAVIER_ALLOWED_ORIGINS").ok();
        std::env::set_var(
            "XAVIER_ALLOWED_ORIGINS",
            "https://app.swal.dev, http://custom.origin:3000",
        );

        let origins = resolve_allowed_origins();
        let origin_strs: Vec<&str> = origins.iter().map(|h| h.to_str().unwrap()).collect();

        assert_eq!(
            origin_strs,
            vec!["https://app.swal.dev", "http://custom.origin:3000"]
        );

        if let Some(val) = prev {
            std::env::set_var("XAVIER_ALLOWED_ORIGINS", val);
        } else {
            std::env::remove_var("XAVIER_ALLOWED_ORIGINS");
        }
    }

    #[tokio::test]
    async fn test_cors_preflight_allowed_origin_succeeds_without_auth() {
        let app = Router::new()
            .route("/test", get(|| async { "ok" }))
            .layer(build_cors_layer());

        let req = Request::builder()
            .uri("/test")
            .method(Method::OPTIONS)
            .header(header::ORIGIN, "http://localhost:5173")
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
            .header(
                header::ACCESS_CONTROL_REQUEST_HEADERS,
                "Authorization, Content-Type, X-Xavier-Token, X-Workspace-Id, X-Session-Id, X-Clearance",
            )
            .body(Body::empty())
            .unwrap();

        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .unwrap(),
            "http://localhost:5173"
        );
        assert_eq!(
            resp.headers()
                .get(header::ACCESS_CONTROL_ALLOW_CREDENTIALS)
                .unwrap(),
            "true"
        );
        let methods = resp
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_METHODS)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(methods.contains("GET"));
        assert!(methods.contains("POST"));
        assert!(methods.contains("PUT"));
        assert!(methods.contains("DELETE"));
        assert!(methods.contains("OPTIONS"));

        let headers_allowed = resp
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_HEADERS)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(headers_allowed.to_lowercase().contains("authorization"));
        assert!(headers_allowed.to_lowercase().contains("content-type"));
        assert!(headers_allowed.to_lowercase().contains("x-xavier-token"));
        assert!(headers_allowed.to_lowercase().contains("x-workspace-id"));
        assert!(headers_allowed.to_lowercase().contains("x-session-id"));
        assert!(headers_allowed.to_lowercase().contains("x-clearance"));
    }

    #[tokio::test]
    async fn test_cors_disallowed_origin_does_not_get_allow_header() {
        let app = Router::new()
            .route("/test", get(|| async { "ok" }))
            .layer(build_cors_layer());

        let req = Request::builder()
            .uri("/test")
            .method(Method::OPTIONS)
            .header(header::ORIGIN, "http://untrusted-hacker.com")
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
            .body(Body::empty())
            .unwrap();

        let resp = app.oneshot(req).await.unwrap();
        assert!(resp
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none());
    }

    #[tokio::test]
    async fn test_security_headers_middleware_applied() {
        let app = Router::new()
            .route("/test", get(|| async { "ok" }))
            .layer(middleware::from_fn(security_headers_middleware));

        let req = Request::builder()
            .uri("/test")
            .method(Method::GET)
            .body(Body::empty())
            .unwrap();

        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(HeaderName::from_static("x-content-type-options"))
                .unwrap(),
            "nosniff"
        );
        assert_eq!(
            resp.headers()
                .get(HeaderName::from_static("x-frame-options"))
                .unwrap(),
            "SAMEORIGIN"
        );
        assert_eq!(
            resp.headers()
                .get(HeaderName::from_static("referrer-policy"))
                .unwrap(),
            "strict-origin-when-cross-origin"
        );
    }

    #[test]
    fn test_metrics_auth_disabled_environment_flag() {
        let prev = std::env::var("XAVIER_METRICS_AUTH_DISABLED").ok();

        std::env::set_var("XAVIER_METRICS_AUTH_DISABLED", "true");
        assert!(std::env::var("XAVIER_METRICS_AUTH_DISABLED")
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false));

        std::env::set_var("XAVIER_METRICS_AUTH_DISABLED", "1");
        assert!(std::env::var("XAVIER_METRICS_AUTH_DISABLED")
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false));

        std::env::set_var("XAVIER_METRICS_AUTH_DISABLED", "false");
        assert!(!std::env::var("XAVIER_METRICS_AUTH_DISABLED")
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false));

        std::env::remove_var("XAVIER_METRICS_AUTH_DISABLED");
        assert!(!std::env::var("XAVIER_METRICS_AUTH_DISABLED")
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false));

        if let Some(val) = prev {
            std::env::set_var("XAVIER_METRICS_AUTH_DISABLED", val);
        }
    }
}

#[cfg(test)]
mod v1_route_scope_tests {
    use super::*;

    /// With the deferred feature on (ci-safe), the groups are mounted; the
    /// default build compiles the empty variants instead.
    #[test]
    fn deferred_route_groups_follow_the_feature() {
        let mounted = |router: Router<CliState>| router.has_routes();
        assert_eq!(
            mounted(deferred_marketplace_identity_routes()),
            cfg!(all(
                feature = "v1-deferred-routes",
                feature = "data-commons"
            ))
        );
        assert_eq!(
            mounted(deferred_mesh_federation_routes()),
            cfg!(feature = "v1-deferred-routes")
        );
    }
}

#[cfg(test)]
mod security_headers_tests {
    use axum::{body::Body, http::Request, routing::get, Router};
    use tower::ServiceExt;

    async fn headers_for(app: Router) -> axum::http::HeaderMap {
        app.layer(axum::middleware::from_fn(
            super::security_headers_middleware,
        ))
        .oneshot(Request::get("/").body(Body::empty()).unwrap())
        .await
        .unwrap()
        .headers()
        .clone()
    }

    #[tokio::test]
    async fn security_headers_add_csp_to_html_only() {
        let html = headers_for(
            Router::new().route("/", get(|| async { axum::response::Html("<html></html>") })),
        )
        .await;
        let csp = html
            .get("content-security-policy")
            .expect("CSP on HTML")
            .to_str()
            .unwrap();
        assert!(csp.contains("script-src 'self'"));
        assert!(csp.contains("frame-ancestors 'none'"));
        assert!(html.get("permissions-policy").is_some());

        let json = headers_for(Router::new().route(
            "/",
            get(|| async { axum::Json(serde_json::json!({"ok": true})) }),
        ))
        .await;
        assert!(json.get("content-security-policy").is_none());
        assert!(json.get("x-content-type-options").is_some());
    }
}

#[cfg(test)]
mod catch_panic_tests {
    use axum::{body::Body, http::Request, routing::get, Router};
    use tower::ServiceExt;

    #[tokio::test]
    async fn panicking_handler_returns_500() {
        async fn boom() -> &'static str {
            panic!("handler failure")
        }
        let app = Router::new()
            .route("/boom", get(boom))
            .layer(super::catch_panic_layer());
        let response = app
            .oneshot(Request::get("/boom").body(Body::empty()).unwrap())
            .await
            .expect("a panic must become a response");
        assert_eq!(
            response.status(),
            axum::http::StatusCode::INTERNAL_SERVER_ERROR
        );
    }
}
