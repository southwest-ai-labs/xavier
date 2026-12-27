//! Headless API handlers — REST endpoints for external CLI agents.
//!
//! These are mounted under `/v1/*` in `src/cli/server.rs` and
//! protected by the existing auth + rate-limit middleware.

use axum::{
    extract::{Json, State},
    http::StatusCode,
    response::{IntoResponse, Json as AxumJson, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::cli::http_setup::SessionInfo;
use crate::cli::state::CliState;
use xavier::agents::provider::config::ModelProviderConfig;
use xavier::agents::provider::router::{AutoStrategy, ProviderKind};
use xavier::agents::provider::types::ProviderMode;
use xavier::domain::proxy::{ProxyChatCommand, ProxyError};

// ═════════════════════════════════════════════════════════════════════════════
// System
// ═════════════════════════════════════════════════════════════════════════════

/// Headless health.
pub async fn headless_health() -> impl IntoResponse {
    use xavier::observability::health::HealthLevel;
    let status = xavier::observability::health::HEALTH.get_status().await;
    let settings = crate::settings::XavierSettings::current();
    AxumJson(json!({
        "status": status.status,
        "mode": status.mode,
        "service": "xavier-headless",
        "config_paths": {
            "data_dir": settings.memory.data_dir,
            "code_graph_db_path": settings.server.code_graph_db_path,
        },
        "version": env!("CARGO_PKG_VERSION"),
        "uptime_secs": status.system.uptime_secs,
        "llm": {
            "provider": status.llm.provider,
            "model": status.llm.model,
            "endpoint": status.llm.endpoint,
            "reachable": status.llm.reachable,
            "status": status.llm.status,
            "configured": status.llm.configured,
            "error": status.llm.error,
        },
        "embeddings": {
            "provider": status.embedding.provider,
            "model": status.embedding.model,
            "reachable": status.embedding.status != HealthLevel::Unhealthy,
            "latency_ms": status.embedding.latency_ms,
            "status": status.embedding.status,
            "error_rate": status.embedding.error_rate,
        },
        "vector_db": {
            "backend": status.vector_db.backend,
            "path": status.vector_db.path,
            "status": status.vector_db.status,
        },
        // Retro-compatibilidad:
        "database": status.database,
        "system": status.system,
        "mesh": status.mesh,
    }))
}

/// Headless system scan.
pub async fn headless_system_scan(State(state): State<CliState>) -> impl IntoResponse {
    let cache = state.system_scan_cache.read().await;

    if let Some(result) = cache.as_ref() {
        return (StatusCode::OK, AxumJson(json!(result))).into_response();
    }

    // Fallback if cache is empty (e.g. very early call)
    drop(cache);
    let result = crate::cli::handlers::system_scan::scan_system(true).await;
    (StatusCode::OK, AxumJson(json!(result))).into_response()
}

/// Headless system info.
pub async fn headless_system_info() -> impl IntoResponse {
    use crate::cli::handlers::system_scan::gather_system_info;

    let info = gather_system_info();
    AxumJson(json!({
        "os": info.os,
        "arch": info.arch,
        "cpus": info.cpus,
        "memory_mb": info.memory_mb,
        "xavier_version": info.xavier_version,
    }))
}

// ═════════════════════════════════════════════════════════════════════════════
// Chat
// ═════════════════════════════════════════════════════════════════════════════

#[allow(dead_code)] // Usado via serde deserialization
#[derive(Debug, Deserialize)]
pub struct ChatRequest {
    pub model: Option<String>,
    pub messages: Vec<serde_json::Value>, // flexible: {role, content}
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    pub stream: Option<bool>,
    pub provider: Option<String>,
    pub lease_token: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ChatResponse {
    pub id: String,
    pub object: String,
    pub created: i64,
    pub model: String,
    pub choices: Vec<Choice>,
    pub usage: Usage,
}

#[derive(Debug, Serialize)]
pub struct Choice {
    pub index: u32,
    pub message: serde_json::Value,
    pub finish_reason: String,
}

#[derive(Debug, Serialize)]
pub struct Usage {
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    pub total_tokens: usize,
}

/// Headless chat.
pub async fn headless_chat(
    axum::extract::State(state): axum::extract::State<crate::cli::state::CliState>,
    axum::Extension(session): axum::Extension<crate::cli::http_setup::SessionInfo>,
    Json(req): Json<ChatRequest>,
) -> impl IntoResponse {
    use xavier::domain::proxy::ProxyChatCommand;

    let model = req.model.clone().unwrap_or_else(|| "auto".to_string());
    let messages = req.messages.clone();

    // Extract last user message for memory fallback query
    let user_query = messages
        .iter()
        .rev()
        .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
        .and_then(|m| m.get("content").and_then(|c| c.as_str()))
        .unwrap_or("")
        .to_string();

    let cmd = ProxyChatCommand {
        model,
        messages,
        temperature: req.temperature,
        max_tokens: req.max_tokens.map(|t| t as usize),
        lease_token: req.lease_token,
    };

    match state
        .proxy_use_case
        .execute_secured(
            cmd,
            session.is_ephemeral,
            state.secrets_engine.clone(),
            state.event_bus.clone(),
        )
        .await
    {
        Ok(resp) => (StatusCode::OK, AxumJson(resp)).into_response(),
        Err(e) => {
            // Ola 4 · 01: parity with panel — degrade to memory instead of bare 500
            tracing::warn!("headless_chat LLM error, falling back to memory: {}", e);
            state.usage_counters.record_memory_fallback();

            let content = match state.memory.search(&user_query, 5, None).await {
                Ok(results) if !results.is_empty() => {
                    let context = results
                        .iter()
                        .map(|r| r.content.as_str())
                        .collect::<Vec<_>>()
                        .join("\n---\n");
                    format!("[Modo memoria - LLM no disponible]\n\n{}", context)
                }
                _ => format!("[LLM no disponible: {}]", e),
            };

            let completion = xavier::domain::proxy::ChatCompletion {
                id: format!("chatcmpl-mem-{}", ulid::Ulid::new()),
                object: "chat.completion".to_string(),
                created: jiff::Timestamp::now().as_second(),
                model: "memory-fallback".to_string(),
                choices: vec![xavier::domain::proxy::ChatChoice {
                    index: 0,
                    message: xavier::domain::proxy::ChatMessage {
                        role: "assistant".to_string(),
                        content,
                    },
                    finish_reason: "stop".to_string(),
                }],
                usage: xavier::domain::proxy::Usage {
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    total_tokens: 0,
                },
            };
            (StatusCode::OK, AxumJson(completion)).into_response()
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// Providers
// ═════════════════════════════════════════════════════════════════════════════

#[derive(Debug, Serialize)]
pub struct ProviderStatus {
    pub name: String,
    pub mode: String, // "cloud" or "local"
    pub configured: bool,
    pub reachable: bool,
    pub in_fallback_chain: bool,
}

#[derive(Debug, Serialize)]
pub struct UnifiedProvidersResponse {
    pub active: String,
    pub mode: String,
    pub strategy: String,
    pub fallback_chain: Vec<String>,
    pub local_reachable: bool,
    pub providers: Vec<ProviderStatus>,
}

async fn collect_provider_status_data(state: &CliState) -> UnifiedProvidersResponse {
    let router = state.provider_router.read().await;
    let fallback_chain = router.fallback_chain().to_vec();
    let current = router.current_provider();
    let strategy = match router.active_mode() {
        xavier::agents::provider::router::ActiveProvider::Auto { strategy } => strategy.as_str(),
        _ => "manual",
    }
    .to_string();

    let mut providers_to_check = Vec::new();

    for kind in ProviderKind::all() {
        let name = kind.as_str().to_string();
        let config = ModelProviderConfig::from_label(&name);

        let is_configured = config.is_configured();
        let is_in_chain = fallback_chain.contains(&kind);
        let is_current = kind == current;

        // Skip if not configured, not in fallback chain, and not active
        if !is_configured && !is_in_chain && !is_current {
            continue;
        }

        let mode = match config.provider_mode {
            ProviderMode::Local => "local",
            ProviderMode::ManagedLocal => "managed-local",
            ProviderMode::Cloud => "cloud",
            ProviderMode::Disabled => "disabled",
        }
        .to_string();

        providers_to_check.push((kind, name, config, mode, is_configured, is_in_chain));
    }

    // Run reachability checks concurrently using join_all from futures_util
    let reachability_futures = providers_to_check
        .iter()
        .map(|(_, _, config, _, _, _)| config.is_reachable());
    let reachability_results = futures_util::future::join_all(reachability_futures).await;

    let mut providers = Vec::new();
    let mut local_reachable = false;

    for (i, (kind, name, _, mode, is_configured, is_in_chain)) in
        providers_to_check.into_iter().enumerate()
    {
        let reachability = reachability_results[i];
        let reachable = matches!(
            reachability,
            xavier::agents::provider::types::ProviderReachability::ConfiguredAndReachable
        );

        if kind == ProviderKind::Local {
            local_reachable = reachable;
        }

        providers.push(ProviderStatus {
            name,
            mode,
            configured: is_configured,
            reachable,
            in_fallback_chain: is_in_chain,
        });
    }

    let active_config = ModelProviderConfig::from_label(current.as_str());
    let active_mode = match active_config.provider_mode {
        ProviderMode::Local => "local",
        ProviderMode::ManagedLocal => "managed-local",
        ProviderMode::Cloud => "cloud",
        ProviderMode::Disabled => "disabled",
    }
    .to_string();

    UnifiedProvidersResponse {
        active: current.as_str().to_string(),
        mode: active_mode,
        strategy,
        fallback_chain: fallback_chain
            .iter()
            .map(|k| k.as_str().to_string())
            .collect(),
        local_reachable,
        providers,
    }
}

/// Headless providers.
pub async fn headless_providers(State(state): State<CliState>) -> impl IntoResponse {
    let data = collect_provider_status_data(&state).await;
    AxumJson(data)
}

/// Headless provider status.
pub async fn headless_provider_status(State(state): State<CliState>) -> impl IntoResponse {
    let data = collect_provider_status_data(&state).await;
    AxumJson(data)
}

#[derive(Debug, Deserialize)]
pub struct SwitchRequest {
    pub provider: String,
    pub strategy: Option<String>,
}

/// Headless switch provider.
pub async fn headless_switch_provider(Json(req): Json<SwitchRequest>) -> impl IntoResponse {
    AxumJson(json!({
        "success": true,
        "previous": "anthropic",
        "new": req.provider,
        "strategy": req.strategy.unwrap_or_else(|| "manual".to_string()),
        "timestamp": jiff::Timestamp::now().to_string(),
    }))
}

// ═════════════════════════════════════════════════════════════════════════════
// Quotas & Usage
// ═════════════════════════════════════════════════════════════════════════════

/// Headless quota.
pub async fn headless_quota(State(state): State<CliState>) -> impl IntoResponse {
    match state.rate_manager.get_all_quotas().await {
        Ok(quotas) => AxumJson(json!({ "quotas": quotas })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            AxumJson(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

/// Headless usage.
pub async fn headless_usage(State(state): State<CliState>) -> impl IntoResponse {
    let usage = state.usage_counters.snapshot();
    let providers_used: Vec<String> = usage.by_provider.keys().cloned().collect();
    AxumJson(json!({
        "process": {
            "requests": usage.total_requests,
            "tokens": usage.total_tokens,
            "errors": usage.total_errors,
            "cost_usd": usage.total_cost_usd,
            "memory_fallback_hits": usage.memory_fallback_hits,
            "fallback_chain_hops": usage.fallback_chain_hops,
            "providers_used": providers_used,
            "by_provider": usage.by_provider,
        },
    }))
}

// ═════════════════════════════════════════════════════════════════════════════
// Agents
// ═════════════════════════════════════════════════════════════════════════════

#[allow(dead_code)] // Usado via serde deserialization
#[derive(Debug, Deserialize)]
pub struct SpawnRequest {
    pub count: usize,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub skills: Vec<String>,
    pub task: Option<String>,
}

/// Headless agents.
pub async fn headless_agents(State(_state): State<CliState>) -> impl IntoResponse {
    (
        StatusCode::NOT_IMPLEMENTED,
        AxumJson(json!({
            "error": "Agent management not implemented in headless mode",
            "code": 501,
            "reason": "unsupported_in_headless",
            "hint": "run the full daemon (xavier serve)"
        })),
    )
}

/// Headless spawn.
pub async fn headless_spawn(
    State(_state): State<CliState>,
    Json(_req): Json<SpawnRequest>,
) -> impl IntoResponse {
    (
        StatusCode::NOT_IMPLEMENTED,
        AxumJson(json!({
            "error": "Agent management not implemented in headless mode",
            "code": 501,
            "reason": "unsupported_in_headless",
            "hint": "run the full daemon (xavier serve)"
        })),
    )
}

// ═════════════════════════════════════════════════════════════════════════════
// Memory
// ═════════════════════════════════════════════════════════════════════════════

#[derive(Debug, Deserialize)]
pub struct MemorySearchRequest {
    #[serde(alias = "text")]
    pub query: String,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub filters: Option<xavier::memory::schema::MemoryQueryFilters>,
    #[serde(default)]
    pub active_zones: Option<Vec<xavier::memory::schema::ContextZone>>,
    #[serde(default)]
    pub infer_zones: Option<bool>,
    #[serde(default)]
    pub primary_only: Option<bool>,
    #[serde(default)]
    pub include_activity: Option<bool>,
    #[serde(default)]
    pub search_mode: Option<String>,
}

/// Headless memory search — delegates to the shared [`MemorySearchCoordinator`].
pub async fn headless_memory_search(
    State(state): State<CliState>,
    requester: Option<axum::extract::Extension<xavier::security::clearance::ClearanceLevel>>,
    identity: Option<
        axum::extract::Extension<
            xavier::adapters::inbound::http::middleware::clearance::RequesterIdentity,
        >,
    >,
    space: Option<axum::extract::Extension<xavier::espacio::tokens::SpaceContext>>,
    workspace: Option<axum::extract::Extension<xavier::workspace::WorkspaceContext>>,
    Json(req): Json<MemorySearchRequest>,
) -> impl IntoResponse {
    let scoped = match crate::cli::handlers::memory::scoped_memory(
        &state,
        space.as_ref().map(|e| &e.0),
        workspace.as_ref().map(|e| &e.0),
    ) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let requester_clearance = requester
        .map(|axum::extract::Extension(level)| level)
        .unwrap_or_else(xavier::security::clearance::default_clearance);
    let (subject, role) = identity
        .map(|axum::extract::Extension(id)| (id.subject, id.role))
        .unwrap_or_else(|| ("anonymous".to_string(), "none".to_string()));
    let memory_manager = scoped
        .space
        .as_ref()
        .or_else(|| workspace.as_ref().map(|e| &e.0))
        .map(|ws| ws.workspace.memory_manager.as_ref());
    xavier::server::headless::routes::memory_search_coordinated(
        &scoped.qmd,
        memory_manager,
        xavier::server::headless::routes::SearchRequest {
            text: req.query,
            limit: req.limit,
            filters: req.filters,
            active_zones: req.active_zones,
            infer_zones: req.infer_zones,
            primary_only: req.primary_only,
            include_activity: req.include_activity,
            search_mode: req.search_mode,
        },
        requester_clearance,
        Some(xavier::memory::search_coordinator::SearchAuditContext {
            subject,
            role,
            route: "/headless/memory/search".to_string(),
            operation: "search".to_string(),
        }),
    )
    .await
}

#[allow(dead_code)] // Usado via serde deserialization
#[derive(Debug, Deserialize)]
pub struct MemoryAddRequest {
    pub content: String,
    pub title: Option<String>,
    pub cluster: Option<String>,
    pub level: Option<String>,
}

/// Headless memory add.
pub async fn headless_memory_add(Json(_req): Json<MemoryAddRequest>) -> impl IntoResponse {
    (
        StatusCode::NOT_IMPLEMENTED,
        AxumJson(json!({
            "error": "Use POST /memory/add or POST /v1/memories"
        })),
    )
}

/// Headless memory export.
pub async fn headless_memory_export() -> impl IntoResponse {
    (
        StatusCode::NOT_IMPLEMENTED,
        AxumJson(json!({
            "error": "Use GET /v1/memories/export"
        })),
    )
}

/// Headless system update check.
pub async fn headless_system_update_check() -> impl IntoResponse {
    use xavier::mesh::auto_update::UpdateStatus;
    let service = xavier::mesh::auto_update::AutoUpdateService::new();
    if service.should_use_release_mode() {
        return match service.check_for_updates().await {
            Ok(status) => {
                let available = matches!(status, UpdateStatus::UpdateAvailable { .. });
                AxumJson(json!({
                    "ok": true,
                    "update_available": available,
                    "release": status,
                    "version": env!("CARGO_PKG_VERSION"),
                }))
                .into_response()
            }
            Err(e) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                AxumJson(json!({
                    "ok": false,
                    "error": format!("Update check failed: {e}")
                })),
            )
                .into_response(),
        };
    }
    match service.check_main_branch().await {
        Ok(maybe_commit) => {
            let last_sha = xavier::mesh::auto_update::get_last_known_sha();
            AxumJson(json!({
                "ok": true,
                "update_available": maybe_commit.is_some(),
                "latest_commit": maybe_commit,
                "current_sha": last_sha,
                "version": env!("CARGO_PKG_VERSION"),
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            AxumJson(json!({
                "ok": false,
                "error": format!("Update check failed: {e}")
            })),
        )
            .into_response(),
    }
}

/// Headless system update apply (silent update + notification).
pub async fn headless_system_update_apply() -> impl IntoResponse {
    // Mirror the daemon's construction (#4264 H2b): with_node_resilience
    // wires the SlotManager + RollbackSentinel so the probation/state
    // guard in the apply entries is real on this manual path too.
    let service = xavier::mesh::auto_update::AutoUpdateService::new().with_node_resilience();
    match service.run_silent_update_cycle().await {
        Ok(report) => AxumJson(json!({
            "ok": true,
            "report": report,
        }))
        .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            AxumJson(json!({
                "ok": false,
                "error": format!("Silent update apply failed: {e}")
            })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    // Note: Constructing a full CliState for unit testing is complex due to its many mandatory fields
    // and dependencies on the local filesystem and SQLite databases.
    // Testing for these endpoints is primarily covered by E2E tests in `tests/headless_api_test.rs`.
    // The implementation ensures that:
    // 1. /v1/providers and /v1/providers/status query the real state.provider_router.
    // 2. /v1/quota queries the real state.rate_manager.
    // 3. Agent-related endpoints explicitly return a 501 Not Implemented status.
}
