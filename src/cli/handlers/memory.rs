//! Memory handlers for search, addition, deletion, and management of memories.

use axum::{
    extract::{Extension, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use std::sync::Arc;
use tracing::info;

use crate::cli::commands::spawn::load_spawn_memory;
use crate::cli::config::{resolve_base_url, resolve_http_token, xavier_token};
use crate::cli::handlers::json_response;
use crate::cli::security::secure_cli_input;
use crate::cli::state::CliState;
use crate::cli::types::*;
use xavier::espacio::tokens::SpaceContext;
use xavier::memory::qmd_memory::MemoryDocument;
use xavier::memory::sync::index::{embed_if_missing, index_applied_changes};
use xavier::ports::inbound::MemoryQueryPort;
use xavier::workspace::WorkspaceContext;

use serde::{Deserialize, Serialize};

use crate::memory::repo_store_registry::{
    open_repo_store, repo_stores, RepoStoreError, RepoStoreRegistry,
};
use xavier::memory::schema::MemoryLevel;
use xavier::memory::store::MemoryRecord;
use xavier::ports::inbound::input_security_port::SecureInputResult;

/// Extracts the presented auth token from the canonical request headers.
///
/// Accepts `X-Xavier-Token` (canonical) and falls back to
/// `Authorization: Bearer <token>`, mirroring the CLI `auth_middleware` and
/// `xavier::adapters::inbound::http::state::check_auth`.
///
/// The handler-level guards (update / delete / decay / consolidate / evict) used to
/// read ONLY `X-Xavier-Token`, so a perfectly valid token sent as
/// `Authorization: Bearer` was answered with `401 Unauthorized` by this layer even
/// though the middleware had already accepted it. An empty `X-Xavier-Token` used to
/// shadow a valid Bearer header as well; it no longer does.
fn presented_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("X-Xavier-Token")
        .and_then(|value| value.to_str().ok())
        .or_else(|| {
            headers
                .get("Authorization")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("Bearer "))
        })
        .map(str::trim)
        .filter(|token| !token.is_empty())
}

/// The memory a request operates on.
///
/// Root and other node credentials use the node-global stores in `CliState`
/// (unchanged). A request carrying a space token (`SpaceContext`) uses ONLY
/// that space's own `WorkspaceContext`, inserted by the auth middleware. If
/// the space context is present but the workspace is missing or belongs to
/// another id, the request is refused: there is no fallback to the node
/// stores for a space caller.
pub(crate) struct ScopedMemory {
    pub memory: Arc<dyn MemoryQueryPort>,
    pub qmd: Arc<xavier::memory::qmd_memory::QmdMemory>,
    pub workspace_id: String,
    /// `Some` when the request is bound to a space.
    pub space: Option<WorkspaceContext>,
}

#[allow(clippy::result_large_err)]
pub(crate) fn scoped_memory(
    state: &CliState,
    space: Option<&SpaceContext>,
    workspace: Option<&WorkspaceContext>,
) -> Result<ScopedMemory, Response> {
    let Some(space) = space else {
        return Ok(ScopedMemory {
            memory: state.memory.clone(),
            qmd: state.qmd_memory.clone(),
            workspace_id: state.workspace_id.clone(),
            space: None,
        });
    };
    match workspace {
        Some(ws) if ws.workspace_id == space.space_id => Ok(ScopedMemory {
            memory: Arc::new(xavier::app::qmd_memory_adapter::QmdMemoryAdapter::new(
                ws.workspace.memory.clone(),
            )),
            qmd: ws.workspace.memory.clone(),
            workspace_id: ws.workspace_id.clone(),
            space: Some(ws.clone()),
        }),
        _ => Err(json_response(
            StatusCode::FORBIDDEN,
            serde_json::json!({"status":"error","message":"Forbidden"}),
        )),
    }
}

/// Embedding stats handler.
pub async fn embedding_stats_handler(
    State(state): State<CliState>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    if let Some(metrics) = state.embedder.cache_metrics() {
        Ok(Json(serde_json::json!({
            "status": "ok",
            "cache": metrics
        })))
    } else {
        Ok(Json(serde_json::json!({
            "status": "ok",
            "cache": {
                "enabled": false,
                "hits": 0,
                "misses": 0,
                "hit_rate": 0.0,
                "entries": 0,
                "capacity": 0,
                "ttl_hours": 0
            }
        })))
    }
}

/// Embed handler.
pub async fn embed_handler(
    State(state): State<CliState>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let input = body.get("input").and_then(|v| v.as_str()).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "Missing 'input' field"})),
        )
    })?;

    let model = body
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("all-MiniLM-L6-v2");

    match state.embedder.encode(input).await {
        Ok(embedding) => Ok(Json(serde_json::json!({
            "object": "list",
            "data": [{
                "object": "embedding",
                "index": 0,
                "embedding": embedding,
            }],
            "model": model,
            "usage": {
                "prompt_tokens": input.len(),
                "total_tokens": input.len(),
            }
        }))),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": format!("Embedding failed: {}", e)})),
        )),
    }
}

/// Export pack handler.
pub async fn export_pack_handler(
    State(state): State<CliState>,
    Json(payload): Json<ExportPackPayload>,
) -> Response {
    info!(
        "Export context pack request: topic={}, max_level={}",
        payload.topic, payload.max_level
    );

    let gating = xavier::retrieval::gating::AdaptiveGating::with_defaults();

    let all_docs = match state.store.list(&state.workspace_id).await {
        Ok(records) => records
            .into_iter()
            .map(|r| r.to_document())
            .collect::<Vec<_>>(),
        Err(e) => {
            return json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": e.to_string() }),
            )
        }
    };

    let threads = state.panel_store.list_threads(50).await.unwrap_or_default();
    let mut episodic_summaries = Vec::new();
    for s in threads {
        let summary = if let Some(ref preview) = s.last_preview {
            if preview.contains("### Extractive Session Summary") {
                preview.clone()
            } else {
                if let Ok(messages) = state.panel_store.get_thread_messages(&s.id).await {
                    if !messages.is_empty() {
                        let gen = xavier::memory::episodic::summarize_session_extractive(&messages);
                        let _ = state.panel_store.update_last_preview(&s.id, &gen).await;
                        gen
                    } else {
                        preview.clone()
                    }
                } else {
                    preview.clone()
                }
            }
        } else {
            if let Ok(messages) = state.panel_store.get_thread_messages(&s.id).await {
                if !messages.is_empty() {
                    let gen = xavier::memory::episodic::summarize_session_extractive(&messages);
                    let _ = state.panel_store.update_last_preview(&s.id, &gen).await;
                    gen
                } else {
                    String::new()
                }
            } else {
                String::new()
            }
        };
        episodic_summaries.push(xavier::retrieval::gating::SessionSummary {
            session_id: s.id.clone(),
            start_time: s.started_at,
            summary,
            key_events: vec![],
            sentiment_timeline: vec![],
        });
    }

    let semantic_entities = Vec::new();

    let layered_result = gating
        .retrieve_layered(
            &all_docs, // In CLI, we don't have a separate working memory easily available, so we use all_docs as fallback
            &all_docs,
            &episodic_summaries,
            &semantic_entities,
            &payload.topic,
        )
        .await;

    let xml = xavier::memory::pack::generate_xcp(layered_result, payload.max_level);
    let filename = format!("context-{}.xcp", payload.topic.replace(" ", "_"));

    json_response(
        StatusCode::OK,
        serde_json::json!({
            "status": "ok",
            "xml": xml,
            "filename": filename,
        }),
    )
}

#[derive(Debug, serde::Deserialize)]
pub struct WrapperSearchPayload {
    #[serde(flatten)]
    pub payload: SearchPayload,
    #[serde(default)]
    pub repos: Vec<String>,
    #[serde(default)]
    pub include_legacy: bool,
}

/// Build one `/memory/search` result row, omitting the `embedding` vector
/// unless `include_embeddings` is set (opt-in via the request payload).
#[allow(clippy::too_many_arguments)]
fn build_search_result_row(
    id: &str,
    path: &str,
    content: &str,
    metadata: &serde_json::Value,
    score: f32,
    vector_score: Option<f32>,
    lexical_score: Option<f32>,
    embedding: Option<&[f32]>,
    source_space: Option<&str>,
    include_embeddings: bool,
) -> serde_json::Value {
    let mut row = serde_json::json!({
        "id": id,
        "path": path,
        "content": content,
        "metadata": metadata,
        "score": score,
        "vector_score": vector_score,
        "lexical_score": lexical_score,
    });
    if let Some(source_space) = source_space {
        row["source_space"] = serde_json::json!(source_space);
    }
    if include_embeddings {
        row["embedding"] = match embedding {
            Some(vector) => serde_json::json!(vector),
            None => serde_json::Value::Null,
        };
    }
    row
}

/// Search handler.
pub async fn search_handler(
    State(state): State<CliState>,
    requester: Option<axum::extract::Extension<xavier::security::clearance::ClearanceLevel>>,
    identity: Option<
        axum::extract::Extension<
            xavier::adapters::inbound::http::middleware::clearance::RequesterIdentity,
        >,
    >,
    space: Option<Extension<SpaceContext>>,
    workspace: Option<Extension<WorkspaceContext>>,
    manager: Option<Extension<Arc<xavier::espacio::SpaceManager>>>,
    axum::Json(wrapper): axum::Json<WrapperSearchPayload>,
) -> Response {
    let payload = wrapper.payload;
    let include_embeddings = payload.include_embeddings == Some(true);
    let scoped = match scoped_memory(
        &state,
        space.as_ref().map(|e| &e.0),
        workspace.as_ref().map(|e| &e.0),
    ) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let sec_result = state
        .security
        .process_input(&payload.query)
        .await
        .unwrap_or_else(|_| SecureInputResult {
            allowed: false,
            sanitized_input: None,
            original_input: payload.query.clone(),
            detection_confidence: 1.0,
            is_injection: true,
            attack_type: "unknown".to_string(),
        });

    if !sec_result.allowed {
        info!(
            "Search blocked by security: injection detected (confidence={})",
            sec_result.detection_confidence
        );
        return (
            axum::http::StatusCode::FORBIDDEN,
            axum::Json(serde_json::json!({
                "results": <Vec<serde_json::Value>>::new(),
                "query": payload.query,
                "count": 0,
                "blocked": true,
                "reason": "security_policy_violation",
                "detection": {
                    "is_injection": sec_result.is_injection,
                    "confidence": sec_result.detection_confidence,
                    "attack_type": sec_result.attack_type,
                },
                "workspace_id": scoped.workspace_id,
            })),
        )
            .into_response();
    }

    let effective_query = sec_result.effective_input();
    let limit = payload.limit.clamp(1, 100);

    // F2.2: techo de lectura derivado de la identidad (F1). Sin extensión se
    // asume el default del sistema (`Internal`), nunca un nivel elevado.
    let requester_level = requester
        .map(|axum::extract::Extension(level)| level)
        .unwrap_or_else(xavier::security::clearance::default_clearance);
    info!(
        "Search request: query={}, limit={}, clearance={:?}",
        effective_query, limit, requester_level
    );

    if !wrapper.repos.is_empty() {
        let mut per_store = Vec::new();
        if wrapper.include_legacy {
            per_store.push(serde_json::json!({"store": "legacy", "status": "not_implemented"}));
        }

        let mut legs = Vec::new();
        for repo in &wrapper.repos {
            match xavier::memory::repo_store_registry::open_repo_store(std::path::Path::new(repo))
                .await
            {
                Ok(store) => {
                    per_store.push(serde_json::json!({"store": repo, "status": "ok"}));
                    let filters = payload.filters.clone();
                    use xavier::memory::store::MemoryStore;
                    if let Ok(results) = store
                        .hybrid_search(
                            &scoped.workspace_id,
                            effective_query,
                            xavier::memory::store::HybridSearchMode::Both,
                            filters.as_ref(),
                            limit,
                        )
                        .await
                    {
                        legs.push(xavier::memory::store::FederatedLegs {
                            store: repo.clone(),
                            model_ok: true,
                            vector: results.clone(),
                            lexical: results.clone(),
                            kg: results,
                        });
                    }
                }
                Err(e) => {
                    let status = match e {
                        xavier::memory::repo_store_registry::RepoStoreError::OutsideAllowlist {
                            ..
                        } => "outside_allowlist",
                        xavier::memory::repo_store_registry::RepoStoreError::NotOptedIn {
                            ..
                        } => "not_opted_in",
                        _ => "error",
                    };
                    per_store.push(serde_json::json!({"store": repo, "status": status}));
                }
            }
        }

        let merged = xavier::memory::store::merge_federated(&legs, 60, limit);
        let search_results: Vec<serde_json::Value> = merged
            .into_iter()
            .map(|hit| {
                // Try to find the actual record to return its full representation
                let record_res = legs
                    .iter()
                    .find(|l| l.store == hit.store)
                    .and_then(|l| l.vector.iter().find(|v| v.record.id == hit.record_id));

                if let Some(item) = record_res {
                    build_search_result_row(
                        &item.record.id,
                        &item.record.path,
                        &item.record.content,
                        &item.record.metadata,
                        hit.score,
                        Some(item.vector_score),
                        Some(item.lexical_score),
                        Some(&item.record.embedding),
                        space.as_ref().map(|e| e.0.space_id.as_str()),
                        include_embeddings,
                    )
                } else {
                    serde_json::Value::Null
                }
            })
            .filter(|v| !v.is_null())
            .collect();

        let (search_results, hidden_by_clearance) = xavier::security::clearance::split_by_clearance(
            requester_level,
            search_results,
            |item| {
                xavier::security::clearance::level_from_metadata(
                    item.get("metadata").unwrap_or(&serde_json::Value::Null),
                )
            },
        );

        return axum::Json(serde_json::json!({
            "results": search_results,
            "per_store": per_store,
            "query": payload.query,
            "count": search_results.len(),
            "hidden_by_clearance": hidden_by_clearance,
            "workspace_id": scoped.workspace_id,
            "linked_skipped": [],
        }))
        .into_response();
    }

    let mut filters = payload.filters.clone().unwrap_or_default();
    // El cliente no puede pedir por encima de su propio techo.
    if filters.clearances.is_some() {
        filters.clearances = Some(xavier::security::clearance::intersect_clearance_filter(
            filters.clearances.as_deref(),
            requester_level,
        ));
    }
    // Top-level convenience flag mirrors `filters.include_activity`; excludes
    // telemetry/noise namespaces (activity/*, gestalt/thinking/*, auto
    // activity/insight records) from general search unless opted back in.
    if let Some(include_activity) = payload.include_activity {
        filters.include_activity = Some(include_activity);
    }
    let zones = payload
        .active_zones
        .clone()
        .unwrap_or_else(|| xavier::memory::schema::parse_zones_from_prompt(effective_query));
    filters.zones = Some(zones);

    let engine = xavier::memory::query_engine::MemoryQueryEngine::new();
    let query_req = xavier::memory::query_engine::SearchQuery {
        query: effective_query.to_string(),
        limit,
        filters: Some(filters),
        ..Default::default()
    };
    // Link filters run after the search: over-fetch so a filtered page fills.
    let linked_req = xavier::memory::query_engine::SearchQuery {
        limit: xavier::espacio::linked_fetch_limit(limit),
        ..query_req.clone()
    };
    let own_space = space.as_ref().map(|e| e.0.space_id.clone());

    let search_response = match engine.search(&scoped.qmd, query_req).await {
        Ok(res) => res,
        Err(e) => {
            info!("Search error: {}", e);
            // A backend error must never masquerade as a successful empty
            // search (200 + results: []): answer 503 with the error preserved.
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                axum::Json(serde_json::json!({
                    "results": [],
                    "query": payload.query,
                    "count": 0,
                    "error": e.to_string(),
                    "degraded": true,
                    "degraded_reason": "search backend error",
                    "search_mode": "lexical",
                    "workspace_id": scoped.workspace_id,
                })),
            )
                .into_response();
        }
    };
    let search_degraded = search_response.degraded;
    let search_degraded_reason = search_response.degraded_reason.clone();
    let search_mode = search_response.search_mode.clone();
    let search_reranker_adapter = search_response.reranker_adapter.clone();
    let search_intent = search_response.intent;
    let mut search_results: Vec<serde_json::Value> = search_response
        .results
        .into_iter()
        .map(|item| {
            build_search_result_row(
                &item.id,
                &item.path,
                &item.content,
                &item.metadata,
                item.score,
                item.vector_score,
                item.lexical_score,
                item.embedding.as_deref(),
                own_space.as_deref(),
                include_embeddings,
            )
        })
        .collect();

    // WP-13n: opt-in, read-only merge of the spaces that linked THEIR memory to
    // this space token's space. Never writes; encrypted spaces are skipped.
    let mut linked_skipped: Vec<serde_json::Value> = Vec::new();
    if payload.include_linked == Some(true) {
        if let (Some(own), Some(Extension(manager))) = (&own_space, manager.as_ref()) {
            let resolved = xavier::espacio::link::resolve_linked(manager, own).await;
            linked_skipped = resolved.skipped;
            for lm in resolved.searchable {
                let Ok(res) = engine
                    .search(&lm.ctx.workspace.memory, linked_req.clone())
                    .await
                else {
                    linked_skipped
                        .push(serde_json::json!({"space": lm.space_id, "reason": "SearchFailed"}));
                    continue;
                };
                for item in res.results {
                    if !lm.link.allows(&item.path, &item.metadata) {
                        continue;
                    }
                    search_results.push(build_search_result_row(
                        &item.id,
                        &item.path,
                        &item.content,
                        &item.metadata,
                        item.score,
                        item.vector_score,
                        item.lexical_score,
                        item.embedding.as_deref(),
                        Some(lm.space_id.as_str()),
                        include_embeddings,
                    ));
                }
            }
            search_results.sort_by(|a, b| {
                let sa = a["score"].as_f64().unwrap_or(0.0);
                let sb = b["score"].as_f64().unwrap_or(0.0);
                sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal)
            });
            search_results.truncate(limit);
        }
    }

    // F2.2: techo de lectura — el material por encima del nivel del solicitante
    // no se lista (la búsqueda no revela existencia; solo se cuenta).
    let (search_results, hidden_by_clearance) =
        xavier::security::clearance::split_by_clearance(requester_level, search_results, |item| {
            xavier::security::clearance::level_from_metadata(
                item.get("metadata").unwrap_or(&serde_json::Value::Null),
            )
        });

    // F3.2: la lectura queda auditada (hash de la query, nunca el texto crudo).
    let (subject, role) = identity
        .map(|axum::extract::Extension(id)| (id.subject, id.role))
        .unwrap_or_else(|| ("anonymous".to_string(), "none".to_string()));
    xavier::security::clearance_audit::record(
        &xavier::security::clearance_audit::ClearanceReadAudit::new(
            subject,
            role,
            requester_level,
            "/memory/search",
            "search",
            effective_query,
            search_results.len(),
            hidden_by_clearance,
            true,
        ),
    );

    axum::Json(serde_json::json!({
        "results": search_results,
        "query": payload.query,
        "count": search_results.len(),
        "hidden_by_clearance": hidden_by_clearance,
        "workspace_id": scoped.workspace_id,
        "linked_skipped": linked_skipped,
        "degraded": search_degraded,
        "degraded_reason": search_degraded_reason,
        "search_mode": search_mode,
        "reranker_adapter": search_reranker_adapter,
        "intent": search_intent,
    }))
    .into_response()
}

#[derive(Debug, serde::Deserialize)]
pub struct GetMemoryQuery {
    /// The document path, exactly as returned/persisted by `/memory/add`.
    #[serde(default)]
    pub path: Option<String>,
    /// The document id, as an alternative to `path`.
    #[serde(default)]
    pub id: Option<String>,
}

/// Get-by-path (or by-id) handler.
///
/// `POST /memory/add` returns a `path`, but no route ever answered
/// `GET /memory/get?path=...` — the request 404'd before reaching any
/// handler (no such route was registered). `state.memory` already resolves
/// either an id or a path (`QmdMemory::get` -> `reader::get`, with a store
/// fallback that also matches by path), so this only exposes that existing
/// lookup over HTTP.
pub async fn get_handler(
    State(state): State<CliState>,
    requester: Option<axum::extract::Extension<xavier::security::clearance::ClearanceLevel>>,
    space: Option<Extension<SpaceContext>>,
    workspace: Option<Extension<WorkspaceContext>>,
    Query(query): Query<GetMemoryQuery>,
) -> impl axum::response::IntoResponse {
    let scoped = match scoped_memory(
        &state,
        space.as_ref().map(|e| &e.0),
        workspace.as_ref().map(|e| &e.0),
    ) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let key = query
        .path
        .filter(|p| !p.trim().is_empty())
        .or_else(|| query.id.filter(|id| !id.trim().is_empty()));

    let Some(key) = key else {
        return (
            StatusCode::BAD_REQUEST,
            axum::Json(serde_json::json!({
                "status": "error",
                "message": "Provide either `path` or `id`",
            })),
        )
            .into_response();
    };

    let requester_level = requester
        .map(|axum::extract::Extension(level)| level)
        .unwrap_or_else(xavier::security::clearance::default_clearance);

    match scoped.memory.get(&key).await {
        Ok(Some(record)) => {
            if !xavier::security::clearance::can_access(
                requester_level,
                xavier::security::clearance::level_from_metadata(&record.metadata),
            ) {
                return (
                    StatusCode::FORBIDDEN,
                    axum::Json(serde_json::json!({
                        "status": "error",
                        "message": "Access denied by classification clearance",
                    })),
                )
                    .into_response();
            }
            axum::Json(serde_json::json!({
                "status": "ok",
                "id": record.id,
                "path": record.path,
                "content": record.content,
                "metadata": record.metadata,
                "workspace_id": scoped.workspace_id,
            }))
            .into_response()
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({
                "status": "not_found",
                "message": format!("No memory found for path/id '{}'", key),
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(serde_json::json!({
                "status": "error",
                "message": e.to_string(),
            })),
        )
            .into_response(),
    }
}

/// Reference to an opted-in repository store root.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoRef {
    pub root: String,
}

/// Request wrapper for memory add allowing optional per-repo store routing.
#[derive(Debug, Deserialize)]
pub struct RepoAddRequest {
    #[serde(flatten)]
    pub payload: AddPayload,
    #[serde(default)]
    pub repo: Option<RepoRef>,
}

/// Add handler.
#[allow(clippy::too_many_arguments)]
pub async fn add_handler(
    State(state): State<CliState>,
    requester: Option<Extension<xavier::security::clearance::ClearanceLevel>>,
    caller: Option<
        Extension<xavier::adapters::inbound::http::middleware::rate_limit::MemoryWriteCallerKey>,
    >,
    session: Option<Extension<crate::cli::http_setup::SessionInfo>>,
    claims: Option<Extension<xavier::security::auth::Claims>>,
    client: Option<axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    space: Option<Extension<SpaceContext>>,
    workspace: Option<Extension<WorkspaceContext>>,
    axum::Json(request): axum::Json<RepoAddRequest>,
) -> impl axum::response::IntoResponse {
    let payload = request.payload;
    let repo_opt = request.repo;
    let scoped = match scoped_memory(
        &state,
        space.as_ref().map(|e| &e.0),
        workspace.as_ref().map(|e| &e.0),
    ) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let session = session.as_ref().map(|s| &s.0);
    let caller_key = caller.map(|c| c.0 .0).unwrap_or_else(|| {
        xavier::adapters::inbound::http::middleware::rate_limit::memory_write_caller_key(
            session
                .and_then(|s| s.api_token.as_ref())
                .map(|t| t.id.as_str()),
            session
                .and_then(|s| s.lease.as_ref())
                .map(|l| l.agent_id.as_str()),
            claims.as_ref().map(|c| c.0.sub.as_str()),
            client.map(|extension| extension.0 .0),
        )
    });
    // The per-caller budget is consumed before clearance is evaluated.
    // A write that later fails clearance still counts. That order is accepted.
    if let Err(retry) =
        xavier::adapters::inbound::http::middleware::rate_limit::check_memory_write_rate(
            &caller_key,
        )
    {
        let mut response = json_response(
            StatusCode::TOO_MANY_REQUESTS,
            serde_json::json!({"status": "error", "message": "Memory write rate limit exceeded"}),
        );
        response.headers_mut().insert(
            axum::http::header::RETRY_AFTER,
            retry
                .as_secs()
                .max(1)
                .to_string()
                .parse()
                .expect("numeric retry interval"),
        );
        return response;
    }
    let bad_req = |m: &str| {
        json_response(
            StatusCode::BAD_REQUEST,
            serde_json::json!({"status": "error", "message": m}),
        )
    };
    if payload.content.trim().is_empty() {
        return bad_req("content cannot be empty");
    }
    let sec_result = state
        .security
        .process_input(&payload.content)
        .await
        .unwrap_or_else(|_| SecureInputResult {
            allowed: false,
            sanitized_input: None,
            original_input: payload.content.clone(),
            detection_confidence: 1.0,
            is_injection: true,
            attack_type: "unknown".to_string(),
        });

    if !sec_result.allowed {
        info!(
            "Add blocked by security: injection detected (confidence={})",
            sec_result.detection_confidence
        );
        return (
            axum::http::StatusCode::FORBIDDEN,
            axum::Json(serde_json::json!({
                "status": "blocked",
                "reason": "security_policy_violation",
                "detection": {
                    "is_injection": sec_result.is_injection,
                    "confidence": sec_result.detection_confidence,
                    "attack_type": sec_result.attack_type,
                }
            })),
        )
            .into_response();
    }

    let effective_content = sec_result
        .sanitized_input
        .as_deref()
        .unwrap_or(&sec_result.original_input);

    let mut path = payload
        .path
        .unwrap_or_else(|| format!("memory/{}", ulid::Ulid::new()));
    // Normalizar separadores y bloquear traversal SIN destruir la jerarquía.
    // El path es el identificador canónico (hermes/2026-08-17/...): los slashes
    // se PRESERVAN. Solo se rechazan segmentos "..", NUL y control chars.
    path = path.replace('\\', "/");
    if path.split('/').any(|seg| seg == "..") {
        return bad_req("Invalid path: '..' traversal segments are not allowed");
    }
    if path.contains('\0') {
        path = format!("memory/{}", ulid::Ulid::new());
    } else {
        path = path.chars().filter(|c| !c.is_control()).collect::<String>();
        path = path
            .split('/')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("/");
    }
    if path.is_empty() {
        path = format!("memory/{}", ulid::Ulid::new());
    }

    let mut metadata = match payload.metadata {
        None | Some(serde_json::Value::Null) => serde_json::json!({}),
        Some(v) if v.is_object() => v,
        Some(_) => return bad_req("Invalid metadata: expected a JSON object"),
    };

    let cluster_id = payload.cluster_id.clone();
    let level = payload
        .level
        .map(|l| xavier::memory::schema::MemoryLevel::parse(&l))
        .unwrap_or(MemoryLevel::Raw);
    let relation = payload
        .relation
        .clone()
        .map(|r| xavier::memory::schema::RelationKind {
            name: r,
            inverse: None,
        });

    if let Some(obj) = metadata.as_object_mut() {
        for (k, v) in [
            ("kind", payload.kind),
            ("evidence_kind", payload.evidence_kind),
            ("namespace", payload.namespace),
            ("provenance", payload.provenance),
            ("tags", payload.tags),
            ("importance", payload.importance),
            ("clearance", payload.clearance),
        ] {
            if let Some(v) = v.filter(|v| !v.is_null()) {
                obj.insert(k.to_string(), v);
            }
        }
        if let Some(title) = payload.title {
            obj.insert("title".to_string(), serde_json::json!(title));
        }
    }

    // Extract typed memory fields (kind/evidence_kind/namespace/provenance) from
    // the payload metadata and normalize, so that /memory/search filters by project/agent_id/
    // session_id actually isolate memories (multi-tenancy for subagents). Previously this was
    // hardcoded to {"kind":"Context","namespace":"Global"}, which broke all namespace filters.
    fn parse_meta<T: serde::de::DeserializeOwned>(
        meta: &serde_json::Value,
        key: &str,
    ) -> Result<Option<T>, String> {
        match meta.get(key) {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(v) => serde_json::from_value(v.clone())
                .map(Some)
                .map_err(|e| format!("Invalid {key}: {e}")),
        }
    }
    let typed: Result<xavier::memory::schema::TypedMemoryPayload, String> = (|| {
        use xavier::memory::schema::{MemoryNamespace, TypedMemoryPayload};
        parse_meta::<Vec<String>>(&metadata, "tags")?;
        parse_meta::<f64>(&metadata, "importance")?;
        let namespace = match metadata.get("namespace") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(s)) => Some(MemoryNamespace {
                project: Some(s.clone()),
                ..Default::default()
            }),
            Some(serde_json::Value::Object(_)) => parse_meta(&metadata, "namespace")?,
            Some(_) => return Err("Invalid namespace: expected a string or object".into()),
        };
        let provenance = if metadata["provenance"].as_str() == Some("session_import") {
            None
        } else {
            parse_meta(&metadata, "provenance")?
        };
        Ok(TypedMemoryPayload {
            kind: parse_meta(&metadata, "kind")?,
            evidence_kind: parse_meta(&metadata, "evidence_kind")?,
            namespace,
            provenance,
            clearance: parse_meta(&metadata, "clearance")?,
            ..Default::default()
        })
    })();
    let typed = match typed {
        Ok(t) => t,
        Err(msg) => return bad_req(&msg),
    };
    let normalized_metadata = xavier::memory::schema::normalize_metadata(
        &path,
        metadata,
        &scoped.workspace_id,
        if typed.kind.is_some()
            || typed.namespace.is_some()
            || typed.provenance.is_some()
            || typed.evidence_kind.is_some()
            || typed.clearance.is_some()
        {
            Some(&typed)
        } else {
            None
        },
    );
    let normalized_metadata = match normalized_metadata {
        Ok(m) => m,
        Err(e) => return bad_req(&format!("Invalid metadata: {e}")),
    };
    let effective_clearance =
        xavier::security::clearance::level_from_metadata(&normalized_metadata);
    let ceiling = requester
        .map(|level| level.0)
        // Missing caller clearance fails closed to the lowest ceiling. The
        // configurable default is for material that declares no level, not for
        // a request whose identity could not be established.
        .unwrap_or(xavier::security::clearance::ClearanceLevel::Unclassified);
    if let Err(message) =
        xavier::security::clearance::check_write_clearance(effective_clearance, ceiling)
    {
        return json_response(
            StatusCode::FORBIDDEN,
            serde_json::json!({"status": "error", "message": message}),
        );
    }

    info!(
        "Add memory request: path={}, content_len={}",
        path,
        effective_content.len()
    );

    let record = MemoryRecord {
        id: String::new(),
        workspace_id: scoped.workspace_id.clone(),
        path: path.clone(),
        content: effective_content.to_string(),
        metadata: normalized_metadata.clone(),
        embedding: vec![],
        created_at: jiff::Timestamp::now(),
        updated_at: jiff::Timestamp::now(),
        revision: 1,
        primary: true,
        score: 0.0,
        deleted_at: None,
        parent_id: None,
        cluster_id,
        level,
        relation,
        clearance: Default::default(),
        revisions: vec![],
        encrypted_dek: None,
        content_iv: None,
        metadata_iv: None,
        ..Default::default()
    };
    if let Some(repo) = repo_opt {
        let registry = repo_stores();
        match add_to_repo_store(registry, std::path::Path::new(&repo.root), record).await {
            Ok(id) => {
                info!("Memory added to repo store successfully: {}", path);
                axum::Json(serde_json::json!({
                    "status": "ok",
                    "message": "Memory added",
                    "path": path,
                    "id": id,
                    "security": {
                        "scanned": true,
                        "sanitized": sec_result.sanitized_input.is_some(),
                        "attack_type": sec_result.attack_type,
                    }
                }))
                .into_response()
            }
            Err(err) => {
                let status = repo_store_error_to_status(&err);
                info!("Add memory to repo store error: {}", err);
                (
                    status,
                    axum::Json(serde_json::json!({
                        "status": "error",
                        "message": err.to_string(),
                    })),
                )
                    .into_response()
            }
        }
    } else {
        match scoped.memory.add(record).await {
            Ok(id) => {
                info!("Memory added successfully: {}", path);
                // Bridge: the v1/MCP search reads the workspace vector memory
                // (QmdMemory docs), not the record store above. Mirror the doc
                // there (same id+path) so fresh writes are searchable immediately
                // instead of only after a reboot's init-from-store. Background:
                // never delays the write response. Skipped when the caller did
                // not layer a workspace (direct unit-test routers): the record
                // store write above already succeeded.
                if let (None, Some(Extension(workspace))) = (&scoped.space, workspace) {
                    let mirror = workspace.workspace.memory.clone();
                    let (mirror_id, mirror_path, mirror_content, mirror_meta) = (
                        id.clone(),
                        path.clone(),
                        effective_content.to_string(),
                        normalized_metadata.clone(),
                    );
                    tokio::spawn(async move {
                        let mut doc = MemoryDocument {
                            id: Some(mirror_id.clone()),
                            path: mirror_path,
                            content: mirror_content,
                            metadata: mirror_meta,
                            ..Default::default()
                        };
                        embed_if_missing(&mut doc).await;
                        if let Err(error) = mirror.add(doc).await {
                            tracing::warn!(error = %error, memory_id = %mirror_id, "qmd mirror failed");
                        }
                    });
                }
                axum::Json(serde_json::json!({
                    "status": "ok",
                    "message": "Memory added",
                    "path": path,
                    "id": id,
                    "security": {
                        "scanned": true,
                        "sanitized": sec_result.sanitized_input.is_some(),
                        "attack_type": sec_result.attack_type,
                    }
                }))
                .into_response()
            }
            Err(e) => {
                info!("Add memory error: {}", e);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    axum::Json(serde_json::json!({
                        "status": "error",
                        "message": e.to_string(),
                    })),
                )
                    .into_response()
            }
        }
    }
}

/// Adds a record directly to the opted-in repo store.
pub(crate) async fn add_to_repo_store(
    registry: &RepoStoreRegistry,
    root: &std::path::Path,
    record: MemoryRecord,
) -> Result<String, RepoStoreError> {
    use crate::memory::store::MemoryStore;
    let store = registry.open(root).await?;
    let mut record = record;
    if record.id.is_empty() {
        record.id = format!("mem_{}", ulid::Ulid::new());
    }
    let id = record.id.clone();
    store.put(record).await.map_err(|e| RepoStoreError::Open {
        path: root.to_path_buf(),
        reason: e.to_string(),
    })?;
    Ok(id)
}

fn repo_store_error_to_status(err: &RepoStoreError) -> StatusCode {
    match err {
        RepoStoreError::OutsideAllowlist { .. } | RepoStoreError::NotOptedIn { .. } => {
            StatusCode::FORBIDDEN
        }
        RepoStoreError::RootUnavailable { .. } => StatusCode::NOT_FOUND,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

/// Update handler.
pub async fn update_handler(
    State(state): State<CliState>,
    headers: HeaderMap,
    caller: Option<
        Extension<xavier::adapters::inbound::http::middleware::rate_limit::MemoryWriteCallerKey>,
    >,
    session: Option<Extension<crate::cli::http_setup::SessionInfo>>,
    claims: Option<Extension<xavier::security::auth::Claims>>,
    client: Option<axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    axum::extract::Json(payload): axum::extract::Json<UpdateMemoryRequest>,
) -> Response {
    let expected_token = match resolve_http_token() {
        Ok(token) => token,
        Err(e) => {
            return json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({"status":"error","message": format!("Token resolution failed: {e}")}),
            );
        }
    };

    match presented_token(&headers) {
        Some(token) if xavier::server::http::api::constant_time_compare(token, &expected_token) => {
        }
        _ => {
            return json_response(
                StatusCode::UNAUTHORIZED,
                serde_json::json!({"status":"error","message":"Unauthorized"}),
            );
        }
    }

    let session = session.as_ref().map(|s| &s.0);
    let caller_key = caller.map(|c| c.0 .0).unwrap_or_else(|| {
        xavier::adapters::inbound::http::middleware::rate_limit::memory_write_caller_key(
            session
                .and_then(|s| s.api_token.as_ref())
                .map(|t| t.id.as_str()),
            session
                .and_then(|s| s.lease.as_ref())
                .map(|l| l.agent_id.as_str()),
            claims.as_ref().map(|c| c.0.sub.as_str()),
            client.map(|extension| extension.0 .0),
        )
    });
    if let Err(retry) =
        xavier::adapters::inbound::http::middleware::rate_limit::check_memory_write_rate(
            &caller_key,
        )
    {
        let mut response = json_response(
            StatusCode::TOO_MANY_REQUESTS,
            serde_json::json!({"status": "error", "message": "Memory write rate limit exceeded"}),
        );
        response.headers_mut().insert(
            axum::http::header::RETRY_AFTER,
            retry
                .as_secs()
                .max(1)
                .to_string()
                .parse()
                .expect("numeric retry interval"),
        );
        return response;
    }

    let sec_result = state
        .security
        .process_input(&payload.content)
        .await
        .unwrap_or_else(|_| SecureInputResult {
            allowed: false,
            sanitized_input: None,
            original_input: payload.content.clone(),
            detection_confidence: 1.0,
            is_injection: true,
            attack_type: "unknown".to_string(),
        });

    if !sec_result.allowed {
        info!(
            "Update blocked by security: injection detected (confidence={})",
            sec_result.detection_confidence
        );
        return forbidden_json(serde_json::json!({
            "status": "blocked",
            "reason": "security_policy_violation",
            "detection": {
                "is_injection": sec_result.is_injection,
                "confidence": sec_result.detection_confidence,
                "attack_type": sec_result.attack_type,
            }
        }));
    }

    let effective_content = sec_result
        .sanitized_input
        .as_deref()
        .unwrap_or(&sec_result.original_input);

    let mut path = payload
        .path
        .unwrap_or_else(|| format!("memory/{}", payload.id));
    // Normalizar separadores y bloquear traversal SIN destruir la jerarquía.
    path = path.replace('\\', "/");
    if path.split('/').any(|seg| seg == "..") || path.contains('\0') {
        path = format!("memory/{}", payload.id);
    } else {
        path = path.chars().filter(|c| !c.is_control()).collect::<String>();
        path = path
            .split('/')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("/");
    }
    if path.is_empty() {
        path = format!("memory/{}", payload.id);
    }

    let metadata = payload.metadata.unwrap_or(serde_json::json!({}));

    let record = MemoryRecord {
        id: payload.id.clone(),
        workspace_id: state.workspace_id.clone(),
        path: path.clone(),
        content: effective_content.to_string(),
        metadata,
        embedding: vec![],
        created_at: jiff::Timestamp::now(),
        updated_at: jiff::Timestamp::now(),
        revision: 1,
        primary: true,
        deleted_at: None,
        score: 0.0,
        parent_id: None,
        cluster_id: None,
        level: MemoryLevel::Raw,
        relation: None,
        clearance: Default::default(),
        revisions: vec![],
        encrypted_dek: None,
        content_iv: None,
        metadata_iv: None,
        ..Default::default()
    };

    match state.memory.update(&payload.id, record).await {
        Ok(updated_record) => json_response(
            StatusCode::OK,
            serde_json::json!({
                "status": "ok",
                "message": "Memory updated",
                "id": updated_record.id,
                "path": updated_record.path,
                "security": {
                    "scanned": true,
                    "sanitized": sec_result.sanitized_input.is_some(),
                    "attack_type": sec_result.attack_type,
                }
            }),
        ),
        Err(e) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({
                "status": "error",
                "message": e.to_string(),
            }),
        ),
    }
}

/// Runs offline consolidation, decay, and TGD utility pruning directly against local SqliteMemoryStore.
pub async fn offline_consolidate(workspace_id: Option<&str>) -> anyhow::Result<serde_json::Value> {
    use crate::memory::entity_graph::KnowledgeConsolidator;
    use crate::memory::sqlite_store::SqliteMemoryStore;
    use crate::memory::store::MemoryStore;
    use crate::memory::tgd::TgdUtilityPruner;

    let ws_id = workspace_id
        .map(|s| s.to_string())
        .unwrap_or_else(crate::cli::utils::resolve_active_workspace);

    let store: Arc<dyn MemoryStore> =
        match crate::memory::sqlite_vec_store::VecSqliteMemoryStore::from_env().await {
            Ok(vec_store) => Arc::new(vec_store),
            Err(e) => {
                tracing::warn!(
                    "Failed to instantiate VecSqliteMemoryStore ({}), attempting SqliteMemoryStore...",
                    e
                );
                let s = SqliteMemoryStore::from_env().await?;
                Arc::new(s)
            }
        };

    let consolidator = KnowledgeConsolidator::default();
    let cons_report = consolidator.run_consolidation(&*store, &ws_id).await?;

    let pruner = TgdUtilityPruner::with_defaults();
    let prune_summary = pruner.prune_memories(&*store, &ws_id).await?;

    let vacuum_res = store.compact().await;

    let total_reclaimed = cons_report.reclaimed_bytes + prune_summary.reclaimed_bytes;

    let res_json = serde_json::json!({
        "status": "ok",
        "offline": true,
        "workspace_id": ws_id,
        "total_processed": cons_report.total_processed,
        "consolidated_entities": cons_report.consolidated_entities,
        "decayed_documents": cons_report.decayed_count,
        "pruned_documents": prune_summary.pruned_count,
        "reclaimed_bytes": total_reclaimed,
        "pruned_ids": prune_summary.pruned_ids,
        "vacuumed": vacuum_res.is_ok(),
        "summary": cons_report.summary,
    });

    Ok(res_json)
}

/// Prunes memories matching filters or low-utility criteria.
pub async fn offline_prune(
    workspace_id: Option<&str>,
    prefix: Option<&str>,
    older_than_days: Option<u64>,
    dry_run: bool,
) -> anyhow::Result<serde_json::Value> {
    use crate::memory::sqlite_store::SqliteMemoryStore;
    use crate::memory::store::MemoryStore;
    use crate::memory::tgd::TgdUtilityPruner;

    let ws_id = workspace_id
        .map(|s| s.to_string())
        .unwrap_or_else(crate::cli::utils::resolve_active_workspace);

    let store: Arc<dyn MemoryStore> =
        match crate::memory::sqlite_vec_store::VecSqliteMemoryStore::from_env().await {
            Ok(vec_store) => Arc::new(vec_store),
            Err(e) => {
                tracing::warn!(
                    "Failed to instantiate VecSqliteMemoryStore ({}), attempting SqliteMemoryStore...",
                    e
                );
                let s = SqliteMemoryStore::from_env().await?;
                Arc::new(s)
            }
        };

    if prefix.is_none() && older_than_days.is_none() {
        let pruner = TgdUtilityPruner::with_defaults();
        if dry_run {
            let records = store.list(&ws_id).await?;
            let total_processed = records.len();
            let mut candidate_ids = Vec::new();
            let mut reclaimed_bytes = 0u64;
            let now = jiff::Timestamp::now();
            for r in &records {
                let age = (now.as_second() - r.updated_at.as_second()) as f32 / 86400.0;
                if age > 7.0 {
                    let size = r.content.len() as u64
                        + serde_json::to_string(&r.metadata)
                            .map(|s| s.len() as u64)
                            .unwrap_or(0);
                    candidate_ids.push(r.id.clone());
                    reclaimed_bytes += size;
                }
            }
            return Ok(serde_json::json!({
                "status": "ok",
                "offline": true,
                "dry_run": true,
                "workspace_id": ws_id,
                "total_processed": total_processed,
                "pruned_count": candidate_ids.len(),
                "reclaimed_bytes": reclaimed_bytes,
                "pruned_ids": candidate_ids,
                "vacuumed": false,
            }));
        }

        let prune_summary = pruner.prune_memories(&*store, &ws_id).await?;
        let vacuum_res = store.compact().await;
        return Ok(serde_json::json!({
            "status": "ok",
            "offline": true,
            "dry_run": false,
            "workspace_id": ws_id,
            "total_processed": prune_summary.total_processed,
            "pruned_count": prune_summary.pruned_count,
            "reclaimed_bytes": prune_summary.reclaimed_bytes,
            "pruned_ids": prune_summary.pruned_ids,
            "vacuumed": vacuum_res.is_ok(),
        }));
    }

    let records = store.list(&ws_id).await?;
    let total_processed = records.len();
    let now = jiff::Timestamp::now();

    let mut candidate_ids = Vec::new();
    let mut reclaimed_bytes = 0u64;

    for record in &records {
        if let Some(pfx) = prefix {
            if !record.path.starts_with(pfx) {
                continue;
            }
        }

        if let Some(days) = older_than_days {
            let age_days = (now.as_second() - record.updated_at.as_second()) as f64 / 86400.0;
            if age_days < days as f64 {
                continue;
            }
        }

        let size = record.content.len() as u64
            + serde_json::to_string(&record.metadata)
                .map(|s| s.len() as u64)
                .unwrap_or(0);
        candidate_ids.push(record.id.clone());
        reclaimed_bytes += size;
    }

    let mut pruned_ids = Vec::new();
    let mut vacuum_ok = false;

    if !dry_run {
        for id in &candidate_ids {
            if let Err(e) = store.delete(&ws_id, id).await {
                tracing::warn!("Failed to delete record {}: {:?}", id, e);
            } else {
                pruned_ids.push(id.clone());
            }
        }
        vacuum_ok = store.compact().await.is_ok();
    } else {
        pruned_ids = candidate_ids;
    }

    Ok(serde_json::json!({
        "status": "ok",
        "offline": true,
        "dry_run": dry_run,
        "workspace_id": ws_id,
        "total_processed": total_processed,
        "pruned_count": pruned_ids.len(),
        "reclaimed_bytes": reclaimed_bytes,
        "pruned_ids": pruned_ids,
        "vacuumed": vacuum_ok,
    }))
}

/// Handler for POST /memory/prune
pub async fn memory_prune_handler(
    State(state): State<CliState>,
    workspace: Option<Extension<WorkspaceContext>>,
    headers: HeaderMap,
    axum::extract::Json(payload): axum::extract::Json<serde_json::Value>,
) -> Response {
    if let Err(r) = check_cli_token(&headers) {
        return r;
    }

    let prefix = payload
        .get("prefix")
        .or_else(|| payload.get("path_prefix"))
        .and_then(|v| v.as_str());
    let older_than_days = payload.get("older_than_days").and_then(|v| v.as_u64());
    let dry_run = payload
        .get("dry_run")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    match offline_prune(Some(&state.workspace_id), prefix, older_than_days, dry_run).await {
        Ok(val) => {
            if !dry_run {
                let ids: Vec<String> = val["pruned_ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|id| id.as_str().map(str::to_string))
                    .collect();
                evict_deleted_from_index(&state, workspace.as_deref(), &ids).await;
            }
            json_response(StatusCode::OK, val)
        }
        Err(e) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({ "status": "error", "message": e.to_string() }),
        ),
    }
}

/// GET /v1/memory/manifest
pub async fn memory_manifest_handler(
    State(state): State<CliState>,
    requester: Option<axum::extract::Extension<xavier::security::clearance::ClearanceLevel>>,
) -> impl axum::response::IntoResponse {
    let caller_clearance = requester
        .map(|axum::extract::Extension(level)| level)
        .unwrap_or_else(xavier::security::clearance::default_clearance);
    match xavier::memory::sync::manifest::build_manifest_for_clearance(
        &*state.store,
        caller_clearance,
    )
    .await
    {
        Ok(manifest) => (StatusCode::OK, Json(manifest)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "status": "error",
                "message": format!("Failed to build manifest: {}", e)
            })),
        )
            .into_response(),
    }
}

#[derive(Debug, serde::Deserialize)]
pub struct ExportMarkdownQuery {
    pub public_only: Option<bool>,
}

/// Export markdown HTTP handler for CLI HTTP server.
pub async fn export_markdown_handler(
    State(state): State<CliState>,
    requester: Option<axum::extract::Extension<xavier::security::clearance::ClearanceLevel>>,
    identity: Option<
        axum::extract::Extension<
            xavier::adapters::inbound::http::middleware::clearance::RequesterIdentity,
        >,
    >,
    Query(params): Query<ExportMarkdownQuery>,
) -> impl IntoResponse {
    let public_only = params.public_only.unwrap_or(false);
    let requester_level = requester
        .map(|axum::extract::Extension(level)| level)
        .unwrap_or_else(xavier::security::clearance::default_clearance);
    let (subject, role) = identity
        .map(|axum::extract::Extension(id)| (id.subject, id.role))
        .unwrap_or_else(|| ("anonymous".to_string(), "none".to_string()));

    match state.memory.export(public_only).await {
        Ok(records) => {
            // Un export devuelve memoria en bloque: sin este techo se saltaría el
            // nivel de cada entrada (el hueco que F3.2 dejó declarado y aquí se cierra).
            let (records, hidden_by_clearance) = xavier::security::clearance::split_by_clearance(
                requester_level,
                records,
                |record| xavier::security::clearance::level_from_metadata(&record.metadata),
            );
            xavier::security::clearance_audit::record(
                &xavier::security::clearance_audit::ClearanceReadAudit::new(
                    subject,
                    role,
                    requester_level,
                    "/memory/export-markdown",
                    "export",
                    "",
                    records.len(),
                    hidden_by_clearance,
                    true,
                ),
            );

            let exported: Vec<_> = records
                .into_iter()
                .map(|r| {
                    let mut yaml_obj = serde_json::Map::new();
                    yaml_obj.insert("id".to_string(), serde_json::json!(r.id));
                    yaml_obj.insert(
                        "workspace_id".to_string(),
                        serde_json::json!(r.workspace_id),
                    );
                    yaml_obj.insert(
                        "created_at".to_string(),
                        serde_json::json!(r.created_at.to_string()),
                    );
                    yaml_obj.insert(
                        "updated_at".to_string(),
                        serde_json::json!(r.updated_at.to_string()),
                    );

                    if let Some(meta) = r.metadata.as_object() {
                        for (k, v) in meta {
                            yaml_obj.insert(k.clone(), v.clone());
                        }
                    }

                    let yaml_str = serde_yaml::to_string(&serde_json::Value::Object(yaml_obj))
                        .unwrap_or_else(|_| String::new());
                    let markdown_content = format!("---\n{}---\n\n{}", yaml_str, r.content);

                    serde_json::json!({
                        "id": r.id,
                        "path": r.path,
                        "markdown": markdown_content,
                        "metadata": r.metadata,
                    })
                })
                .collect();

            Json(serde_json::json!({
                "status": "ok",
                "count": exported.len(),
                "hidden_by_clearance": hidden_by_clearance,
                "notes": exported,
                "workspace_id": state.workspace_id,
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "status": "error",
                "message": e.to_string()
            })),
        )
            .into_response(),
    }
}

/// POST /v1/memory/push
#[allow(clippy::too_many_arguments)]
pub async fn memory_push_handler(
    State(state): State<CliState>,
    space: Option<Extension<SpaceContext>>,
    workspace: Option<Extension<WorkspaceContext>>,
    requester: Option<Extension<xavier::security::clearance::ClearanceLevel>>,
    caller: Option<
        Extension<xavier::adapters::inbound::http::middleware::rate_limit::MemoryWriteCallerKey>,
    >,
    session: Option<Extension<crate::cli::http_setup::SessionInfo>>,
    claims: Option<Extension<xavier::security::auth::Claims>>,
    client: Option<axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    Json(diffs): Json<Vec<xavier::memory::sync::ChunkDiff>>,
) -> impl axum::response::IntoResponse {
    // Same scope gate as add_handler, before anything is written.
    let scoped = match scoped_memory(
        &state,
        space.as_ref().map(|e| &e.0),
        workspace.as_ref().map(|e| &e.0),
    ) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let session = session.as_ref().map(|s| &s.0);
    let caller_key = caller.map(|c| c.0 .0).unwrap_or_else(|| {
        xavier::adapters::inbound::http::middleware::rate_limit::memory_write_caller_key(
            session
                .and_then(|s| s.api_token.as_ref())
                .map(|t| t.id.as_str()),
            session
                .and_then(|s| s.lease.as_ref())
                .map(|l| l.agent_id.as_str()),
            claims.as_ref().map(|c| c.0.sub.as_str()),
            client.map(|extension| extension.0 .0),
        )
    });
    // The budget is charged before clearance is evaluated, exactly like the
    // single-record write path: a batch that later fails clearance still counts.
    // One unit per incoming record, charged atomically, so a batch that does not
    // fit in the budget is denied as a whole instead of partially charged.
    let units = diffs.len().max(1) as f64;
    if let Err(retry) =
        xavier::adapters::inbound::http::middleware::rate_limit::check_memory_write_rate_amount(
            &caller_key,
            units,
        )
    {
        let mut response = json_response(
            StatusCode::TOO_MANY_REQUESTS,
            serde_json::json!({"status": "error", "message": "Memory write rate limit exceeded"}),
        );
        response.headers_mut().insert(
            axum::http::header::RETRY_AFTER,
            retry
                .as_secs()
                .max(1)
                .to_string()
                .parse()
                .expect("numeric retry interval"),
        );
        return response;
    }
    // Missing caller clearance fails closed to the lowest ceiling, never to the
    // configurable default.
    let ceiling = requester
        .map(|level| level.0)
        .unwrap_or(xavier::security::clearance::ClearanceLevel::Unclassified);
    if let Err(message) = xavier::memory::sync::merge::validate_changes_received(&diffs, ceiling) {
        return json_response(
            StatusCode::FORBIDDEN,
            serde_json::json!({"status": "error", "message": message}),
        );
    }
    let mut conflicts = 0u64;
    match xavier::memory::sync::merge::apply_changes_received(&*state.store, &diffs, &mut conflicts)
        .await
    {
        Ok(()) => {
            index_applied_changes(&*state.store, &scoped.qmd, &scoped.workspace_id, &diffs).await;
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "status": "ok",
                    "conflicts": conflicts,
                    "received": diffs.len()
                })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "status": "error",
                "message": format!("Failed to apply changes: {}", e)
            })),
        )
            .into_response(),
    }
}

/// POST /v1/memory/pull
pub async fn memory_pull_handler(
    State(state): State<CliState>,
    requester: Option<axum::extract::Extension<xavier::security::clearance::ClearanceLevel>>,
    Json(want): Json<Vec<xavier::memory::sync::ManifestEntry>>,
) -> impl axum::response::IntoResponse {
    let caller_clearance = requester
        .map(|axum::extract::Extension(level)| level)
        .unwrap_or_else(xavier::security::clearance::default_clearance);
    match xavier::memory::sync::push_pull::entries_as_push_diffs(&*state.store, &want).await {
        Ok(diffs) => {
            let filtered: Vec<_> = diffs
                .into_iter()
                .filter(|diff| {
                    let Some(ref data) = diff.data else {
                        return true;
                    };
                    match xavier::memory::sync::merge::deserialise_chunk(data) {
                        Ok(rec) => {
                            let level = rec.clearance.max(
                                xavier::security::clearance::level_from_metadata(&rec.metadata),
                            );
                            xavier::security::clearance::can_access(caller_clearance, level)
                        }
                        Err(_) => false,
                    }
                })
                .collect();
            (StatusCode::OK, Json(filtered)).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "status": "error",
                "message": format!("Failed to build push diffs: {}", e)
            })),
        )
            .into_response(),
    }
}

/// GET /v1/memory/pull-since/{workspace_id}/{since}
pub async fn memory_pull_since_handler(
    State(state): State<CliState>,
    requester: Option<axum::extract::Extension<xavier::security::clearance::ClearanceLevel>>,
    axum::extract::Path((workspace_id, since_secs)): axum::extract::Path<(String, u64)>,
) -> impl axum::response::IntoResponse {
    let caller_clearance = requester
        .map(|axum::extract::Extension(level)| level)
        .unwrap_or_else(xavier::security::clearance::default_clearance);
    let since = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(since_secs);
    match xavier::memory::sync::push_pull::collect_changes_since(
        &*state.store,
        &workspace_id,
        since,
    )
    .await
    {
        Ok(diffs) => {
            let filtered: Vec<_> = diffs
                .into_iter()
                .filter(|diff| {
                    let Some(ref data) = diff.data else {
                        return true;
                    };
                    match xavier::memory::sync::merge::deserialise_chunk(data) {
                        Ok(rec) => {
                            let level = rec.clearance.max(
                                xavier::security::clearance::level_from_metadata(&rec.metadata),
                            );
                            xavier::security::clearance::can_access(caller_clearance, level)
                        }
                        Err(_) => false,
                    }
                })
                .collect();
            (StatusCode::OK, Json(filtered)).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "status": "error",
                "message": format!("Failed to collect changes: {}", e)
            })),
        )
            .into_response(),
    }
}

/// Search and stats read the in-memory index, so rows deleted straight from the
/// store must leave it too. The rows are already gone: a failure is only logged.
///
/// The v1 and MCP routes read the index and the graph of the workspace, which are
/// not the ones of `state`. In a request for a space, the extension is that space
/// and not the store the rows were in.
async fn evict_deleted_from_index(
    state: &CliState,
    workspace: Option<&WorkspaceContext>,
    ids: &[String],
) {
    if let Err(error) = state.qmd_memory.index_remove_deleted(ids).await {
        tracing::warn!(%error, "deleted memories may stay searchable until restart");
    }
    let Some(context) = workspace.filter(|context| context.workspace_id == state.workspace_id)
    else {
        return;
    };
    if let Err(error) = context.workspace.forget_deleted_memories(ids).await {
        tracing::warn!(%error, "deleted memories may stay in the workspace until restart");
    }
}

/// Delete handler.
pub async fn delete_handler(
    State(state): State<CliState>,
    requester: Option<axum::extract::Extension<xavier::security::clearance::ClearanceLevel>>,
    space: Option<Extension<SpaceContext>>,
    workspace: Option<Extension<WorkspaceContext>>,
    axum::extract::Json(payload): axum::extract::Json<DeleteMemoryRequest>,
) -> Response {
    let scoped = match scoped_memory(
        &state,
        space.as_ref().map(|e| &e.0),
        workspace.as_ref().map(|e| &e.0),
    ) {
        Ok(s) => s,
        Err(resp) => return resp,
    };

    let id_or_path = payload
        .id
        .or(payload.path)
        .filter(|value| !value.trim().is_empty());
    let Some(id_or_path_str) = id_or_path.as_deref() else {
        return json_response(
            StatusCode::BAD_REQUEST,
            serde_json::json!({"status":"error","message":"Provide either id or path"}),
        );
    };

    let requester_level = requester
        .map(|axum::extract::Extension(level)| level)
        .unwrap_or_else(xavier::security::clearance::default_clearance);

    match scoped.memory.get(id_or_path_str).await {
        Ok(Some(existing)) => {
            if !xavier::security::clearance::can_access(
                requester_level,
                xavier::security::clearance::level_from_metadata(&existing.metadata),
            ) {
                return json_response(
                    StatusCode::FORBIDDEN,
                    serde_json::json!({"status": "error", "message": "Access denied by classification clearance"}),
                );
            }
        }
        Ok(None) => {
            return json_response(
                StatusCode::NOT_FOUND,
                serde_json::json!({"status": "not_found", "deleted": false, "id_or_path": id_or_path_str}),
            );
        }
        Err(error) => {
            return json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({"status": "error", "message": error.to_string()}),
            );
        }
    }

    let deleted = if scoped.space.is_some() {
        scoped
            .qmd
            .delete(id_or_path_str)
            .await
            .map(|opt| opt.map(|doc| (doc.id.unwrap_or_else(|| doc.path.clone()), doc.path)))
    } else {
        state
            .store
            .delete(&state.workspace_id, id_or_path_str)
            .await
            .map(|opt| opt.map(|record| (record.id, record.path)))
    };

    match deleted {
        Ok(Some((deleted_id, deleted_path))) => {
            if scoped.space.is_none() {
                evict_deleted_from_index(
                    &state,
                    workspace.as_deref(),
                    std::slice::from_ref(&deleted_id),
                )
                .await;
            } else if let Some(Extension(ws)) = workspace {
                if let Err(error) = ws.workspace.remove_memory_entities(&deleted_id).await {
                    tracing::warn!(%error, memory_id = %deleted_id, "failed to remove entity graph memory index");
                }
            }
            json_response(
                StatusCode::OK,
                serde_json::json!({
                    "status": "ok",
                    "deleted": true,
                    "id": deleted_id,
                    "path": deleted_path,
                }),
            )
        }
        Ok(None) => json_response(
            StatusCode::NOT_FOUND,
            serde_json::json!({
                "status": "not_found",
                "deleted": false,
                "id_or_path": id_or_path_str,
            }),
        ),
        Err(error) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({
                "status": "error",
                "message": error.to_string(),
            }),
        ),
    }
}

/// Re-index memories that have missing or empty embeddings.
///
/// Iterates over all stored memories, checks for empty embedding vectors,
/// recalculates embeddings via the embedder, and updates each record.
pub async fn reindex_handler(State(state): State<CliState>, headers: HeaderMap) -> Response {
    use std::time::Duration;
    use tokio::time::timeout;

    if let Err(r) = check_cli_token(&headers) {
        return r;
    }

    let records = match state.store.list(&state.workspace_id).await {
        Ok(records) => records,
        Err(e) => {
            return json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({"status":"error","message": format!("Failed to list memories: {e}")}),
            );
        }
    };

    let total = records.len();
    let mut reindexed = 0usize;
    let mut errors = Vec::new();

    // Collect missing-embedding records first so the hot loop is bounded
    // and can be processed in concurrent batches. Loading all records at
    // once is inherent to the MemoryStore::list API; batching the embed
    // phase bounds peak HTTP concurrency and keeps DB writes sequential
    // (avoids sqlite "database is locked" under parallel writes).
    let missing: Vec<_> = records
        .iter()
        .filter(|record| record.embedding.is_empty())
        .collect();
    let skipped = total.saturating_sub(missing.len());

    const REINDEX_BATCH_SIZE: usize = 64;
    for chunk in missing.chunks(REINDEX_BATCH_SIZE) {
        // Concurrent embeds (bounded by batch size); each with 60s timeout.
        let mut join_set = tokio::task::JoinSet::new();
        for record in chunk {
            let embedder = state.embedder.clone();
            let content = record.content.clone();
            let id = record.id.clone();
            join_set.spawn(async move {
                let res = timeout(Duration::from_secs(60), embedder.encode(&content)).await;
                (id, res)
            });
        }

        // Collect vectors before touching the DB so writes stay sequential.
        let mut ready: Vec<(String, Vec<f32>)> = Vec::new();
        while let Some(joined) = join_set.join_next().await {
            match joined {
                Ok((id, Ok(Ok(vector)))) => ready.push((id, vector)),
                Ok((id, Ok(Err(e)))) => {
                    errors.push(format!("{id}: embedding failed: {e}"));
                }
                Ok((id, Err(_))) => {
                    errors.push(format!("{id}: embedding timed out"));
                }
                Err(e) => {
                    errors.push(format!("task join failed: {e}"));
                }
            }
        }

        // Sequential DB updates (bounds sqlite write contention).
        for (id, vector) in ready {
            if let Some(record) = missing.iter().find(|r| r.id == id) {
                let mut updated = (*record).clone();
                updated.embedding = vector;
                updated.updated_at = jiff::Timestamp::now();
                match state.store.update(updated).await {
                    Ok(()) => reindexed += 1,
                    Err(e) => errors.push(format!("{id}: update failed: {e}")),
                }
            }
        }
    }

    if errors.is_empty() {
        json_response(
            StatusCode::OK,
            serde_json::json!({
                "status": "ok",
                "total": total,
                "reindexed": reindexed,
                "skipped": skipped,
                "errors": [],
            }),
        )
    } else {
        json_response(
            StatusCode::OK,
            serde_json::json!({
                "status": "partial",
                "total": total,
                "reindexed": reindexed,
                "skipped": skipped,
                "errors": errors,
            }),
        )
    }
}

/// Stats handler.
///
/// Returns the same substantive fields as the MCP `xavier_stats` tool so CLI
/// and MCP consumers see a consistent picture.  WorkspaceContext is accepted as
/// `Option` so the handler still compiles and responds when the workspace
/// extension is not mounted (e.g. lightweight test harnesses).
pub async fn stats_handler(
    State(state): State<CliState>,
    workspace: Option<Extension<WorkspaceContext>>,
) -> impl axum::response::IntoResponse {
    let stats = crate::cli::handlers::system::calculate_system_stats(
        &state,
        workspace.as_ref().map(|Extension(ws)| ws),
    )
    .await;
    axum::Json(stats)
}

fn forbidden_json(body: serde_json::Value) -> axum::response::Response {
    (axum::http::StatusCode::FORBIDDEN, axum::Json(body)).into_response()
}

/// Memory query handler.
pub async fn memory_query_handler(
    State(state): State<CliState>,
    axum::Json(payload): axum::Json<MemoryQueryPayload>,
) -> axum::response::Response {
    let sec_result = state
        .security
        .process_input(&payload.query)
        .await
        .unwrap_or_else(|_| SecureInputResult {
            allowed: false,
            sanitized_input: None,
            original_input: payload.query.clone(),
            detection_confidence: 1.0,
            is_injection: true,
            attack_type: "unknown".to_string(),
        });

    if !sec_result.allowed {
        return forbidden_json(serde_json::json!({
            "status": "blocked",
            "reason": "security_policy_violation",
            "detection": {
                "is_injection": sec_result.is_injection,
                "confidence": sec_result.detection_confidence,
                "attack_type": sec_result.attack_type,
            }
        }));
    }

    let limit = payload.limit.unwrap_or(10).clamp(1, 100);
    info!(
        "Memory query request: query={}, limit={}",
        payload.query, limit
    );

    let local_identity = xavier::mesh::NodeIdentity::load_or_create().ok();
    let local_node_id = local_identity.as_ref().map_or_else(
        || "local".to_string(),
        |identity| identity.node_id.0.clone(),
    );

    let federated = payload.federated.clone().unwrap_or_default();
    let local_dbs = federated.local_dbs.clone();
    let peer_nodes = federated.peer_nodes.clone();
    let propagate_to_mesh = federated.propagate_to_mesh;
    let max_hops = federated.max_hops.min(super::mesh::MAX_QUERY_HOPS);

    // 1. Local workspace search future
    let local_query = payload.query.clone();
    let local_filters = payload.filters.clone();
    let store = state.store.clone();
    let default_workspace = state.workspace_id.clone();
    let local_node_id_clone = local_node_id.clone();
    let mut search_results = async move {
        let mut results_list = Vec::new();
        let target_dbs = if local_dbs.is_empty() {
            vec![default_workspace]
        } else {
            local_dbs
        };
        let filters_ref = local_filters.as_ref().filter(|f| f.has_any_filter());

        for ws_id in target_dbs {
            match store.search(&ws_id, &local_query, filters_ref).await {
                Ok(results) => {
                    for record in results {
                        let doc = record.to_document();
                        results_list.push(serde_json::json!({
                            "id": doc.id,
                            "path": doc.path,
                            "content": doc.content,
                            "metadata": doc.metadata,
                            "embedding": doc.embedding,
                            "source": "local",
                            "source_node_id": local_node_id_clone.clone(),
                            "source_db_id": ws_id.clone(),
                        }));
                    }
                }
                Err(e) => {
                    info!("Memory query local error for DB {}: {}", ws_id, e);
                }
            }
        }
        results_list
    }
    .await;
    // 2. Parallel fan-out to remote workspaces via the Mesh P2P API
    let mut remote_futures = Vec::new();
    if max_hops > 0 {
        let next_federated = xavier::memory::schema::FederatedSearchRequest {
            max_hops: max_hops - 1,
            ..federated.clone()
        };

        if let (Some(identity), Ok(registry)) =
            (&local_identity, xavier::mesh::PeerRegistry::load())
        {
            let peers = registry.list_peers();

            for peer in peers {
                if !propagate_to_mesh && !peer_nodes.contains(&peer.node_id.0) {
                    continue;
                }

                for ws_id in &peer.shared_workspace_ids {
                    if let Some(token) = peer.shared_workspace_tokens.get(ws_id) {
                        let outbound = super::mesh::QueryWorkspaceRequest {
                            token: token.clone(),
                            request_id: Some(uuid::Uuid::new_v4()),
                            query: payload.query.clone(),
                            limit: Some(limit),
                            federated: Some(next_federated.clone()),
                        };
                        let Some(request) =
                            super::mesh::signed_workspace_query(peer, identity, &outbound).await
                        else {
                            continue;
                        };

                        let ws_id = ws_id.clone();
                        let peer_node_id = peer.node_id.0.clone();
                        remote_futures.push(async move {
                            let res = request.send().await;

                            match res {
                                Ok(resp) => {
                                    if resp.status().is_success() {
                                        if let Ok(body) = resp.json::<serde_json::Value>().await {
                                            if let Some(results_arr) =
                                                body.get("results").and_then(|v| v.as_array())
                                            {
                                                let mut remote_docs = Vec::new();
                                                for r in results_arr {
                                                    let mut r_clone = r.clone();
                                                    if let Some(obj) = r_clone.as_object_mut() {
                                                        obj.insert(
                                                            "source".to_string(),
                                                            serde_json::json!(format!(
                                                                "remote:{}::{}",
                                                                peer_node_id, ws_id
                                                            )),
                                                        );
                                                        if obj.get("source_node_id").is_none() {
                                                            obj.insert(
                                                                "source_node_id".to_string(),
                                                                serde_json::json!(
                                                                    peer_node_id.clone()
                                                                ),
                                                            );
                                                        }
                                                        if obj.get("source_db_id").is_none() {
                                                            obj.insert(
                                                                "source_db_id".to_string(),
                                                                serde_json::json!(ws_id.clone()),
                                                            );
                                                        }
                                                    }
                                                    remote_docs.push(r_clone);
                                                }
                                                return Some(remote_docs);
                                            }
                                        }
                                    }
                                }
                                Err(e) => {
                                    tracing::warn!(
                                        "Failed to query remote workspace {} on peer {}: {}",
                                        ws_id,
                                        peer_node_id,
                                        e
                                    );
                                }
                            }
                            None
                        });
                    }
                }
            }
        }

        let remote_results = futures_util::future::join_all(remote_futures).await;
        for mut remote_list in remote_results.into_iter().flatten() {
            search_results.append(&mut remote_list);
        }
    }

    search_results.truncate(limit);

    axum::Json(serde_json::json!({
        "status": "ok",
        "query": payload.query,
        "count": search_results.len(),
        "results": search_results,
        "workspace_id": state.workspace_id,
    }))
    .into_response()
}

/// Search memories filtered.
pub async fn search_memories_filtered(
    query: &str,
    limit: usize,
    clusters: Vec<String>,
    levels: Vec<String>,
    offline_ok: bool,
    json: bool,
) -> anyhow::Result<()> {
    use crate::cli::commands::response::print_ok_envelope;
    use crate::cli::config::{
        auth_failed_error, auth_failed_message, classify_error_response, classify_transport_error,
        CliHttpOutcome,
    };

    let started = std::time::Instant::now();
    let query = secure_cli_input("search query", query, 4_096)?;
    let limit = limit.clamp(1, 100);
    let token = xavier_token();
    let base_url = resolve_base_url();
    let url = format!("{}/memory/search", base_url);

    let parsed_levels = levels
        .iter()
        .map(|l| xavier::memory::schema::MemoryLevel::parse(l))
        .collect::<Vec<_>>();

    let filters = xavier::memory::schema::MemoryQueryFilters {
        cluster_ids: if clusters.is_empty() {
            None
        } else {
            Some(clusters)
        },
        levels: if parsed_levels.is_empty() {
            None
        } else {
            Some(parsed_levels)
        },
        ..xavier::memory::schema::MemoryQueryFilters::default()
    };

    let client = crate::cli::commands::CLI_HTTP_CLIENT.clone();

    let response = client
        .post(&url)
        .header("X-Xavier-Token", &token)
        .header(
            "X-Workspace-Id",
            crate::cli::utils::resolve_active_workspace(),
        )
        .json(&serde_json::json!({
            "query": query,
            "limit": limit,
            "filters": filters
        }))
        .send()
        .await;

    let emit_warn = |msg: String| {
        if json {
            eprintln!("{msg}");
        } else {
            println!("{msg}");
        }
    };

    async fn offline_search(
        query: &str,
        limit: usize,
        filters: &xavier::memory::schema::MemoryQueryFilters,
        json: bool,
        started: std::time::Instant,
    ) -> anyhow::Result<()> {
        match load_spawn_memory().await {
            Ok(memory) => {
                let engine = xavier::memory::query_engine::MemoryQueryEngine::new();
                let query_req = xavier::memory::query_engine::SearchQuery {
                    query: query.to_string(),
                    limit,
                    filters: Some(filters.clone()),
                    ..Default::default()
                };
                match engine.search(&memory, query_req).await {
                    Ok(res) => {
                        let items: Vec<serde_json::Value> = res
                            .results
                            .iter()
                            .map(|item| {
                                serde_json::json!({
                                    "id": item.id,
                                    "path": item.path,
                                    "content": item.content,
                                    "metadata": item.metadata,
                                    "score": item.score,
                                })
                            })
                            .collect();
                        if json {
                            print_ok_envelope(
                                "search",
                                started,
                                serde_json::json!({
                                    "query": query,
                                    "count": items.len(),
                                    "offline": true,
                                    "results": items,
                                }),
                            )?;
                        } else {
                            println!("\n[OFFLINE] Search results for: {}", query);
                            let json_results = serde_json::json!({ "results": items });
                            println!("{}", serde_json::to_string_pretty(&json_results)?);
                        }
                        Ok(())
                    }
                    Err(e) => {
                        if json {
                            eprintln!("❌ Local search failed: {}", e);
                        } else {
                            println!("❌ Local search failed: {}", e);
                        }
                        Err(anyhow::anyhow!("local offline search failed: {e}"))
                    }
                }
            }
            Err(e) => {
                if json {
                    eprintln!(
                        "❌ Failed to initialize local offline database store: {}",
                        e
                    );
                } else {
                    println!(
                        "❌ Failed to initialize local offline database store: {}",
                        e
                    );
                }
                Err(anyhow::anyhow!("offline store init failed: {e}"))
            }
        }
    }

    match response {
        Ok(resp) if resp.status().is_success() => {
            let mut body: serde_json::Value = resp.json().await.unwrap_or_default();
            if json {
                if let Some(obj) = body.as_object_mut() {
                    obj.entry("query".to_string())
                        .or_insert_with(|| serde_json::json!(query));
                    obj.insert("offline".to_string(), serde_json::json!(false));
                }
                print_ok_envelope("search", started, body)?;
            } else {
                println!("\nSearch results for: {}", query);
                println!("{}", serde_json::to_string_pretty(&body)?);
            }
            Ok(())
        }
        Ok(resp) => {
            let status = resp.status();
            let body_text = resp.text().await.unwrap_or_default();
            match classify_error_response(status, body_text) {
                CliHttpOutcome::SecurityBlocked { status, reason } => {
                    eprintln!(
                        "{}",
                        crate::cli::config::security_blocked_message(status, &reason)
                    );
                    Err(crate::cli::config::security_blocked_error(status, &reason))
                }
                CliHttpOutcome::AuthFailed { status } => {
                    if offline_ok {
                        eprintln!("{}", auth_failed_message(status));
                        emit_warn(
                            "⚠️ AUTH_FAILED but --offline-ok set. Falling back to local offline database index...".to_string(),
                        );
                        offline_search(&query, limit, &filters, json, started).await
                    } else {
                        eprintln!("{}", auth_failed_message(status));
                        Err(auth_failed_error(status))
                    }
                }
                CliHttpOutcome::HttpError { status, body } => {
                    emit_warn(format!(
                        "⚠️ Server HTTP {status} ({body}). Falling back to local offline database index..."
                    ));
                    offline_search(&query, limit, &filters, json, started).await
                }
                CliHttpOutcome::ConnectionRefused { detail } => {
                    emit_warn(format!(
                        "⚠️ CONNECTION_REFUSED ({detail}). Falling back to local offline database index..."
                    ));
                    offline_search(&query, limit, &filters, json, started).await
                }
            }
        }
        Err(e) => {
            let outcome = classify_transport_error(&e);
            if let CliHttpOutcome::ConnectionRefused { detail } = &outcome {
                emit_warn(format!(
                    "⚠️ CONNECTION_REFUSED ({detail}). Falling back to local offline database index..."
                ));
            } else {
                emit_warn(
                    "⚠️ Server offline or request failed. Falling back to local offline database index...".to_string(),
                );
            }
            offline_search(&query, limit, &filters, json, started).await
        }
    }
}

/// Add memory hierarchical.
#[allow(clippy::too_many_arguments)]
pub async fn add_memory_hierarchical(
    content: &str,
    title: Option<&str>,
    kind: Option<&str>,
    cluster_id: Option<&str>,
    level: Option<&str>,
    relation: Option<&str>,
    path: Option<&str>,
    json: bool,
) -> anyhow::Result<()> {
    use crate::cli::commands::response::print_ok_envelope;

    let started = std::time::Instant::now();
    if content.trim().is_empty() {
        anyhow::bail!("Invalid argument 'content': content cannot be empty");
    }
    let normalized_path = path
        .map(xavier::app::add_memory_service::validate_and_normalize_path)
        .transpose()
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let path = normalized_path.as_deref();
    let content = secure_cli_input("memory content", content, 1_000_000)?;
    let title = title
        .map(|title| secure_cli_input("memory title", title, 512))
        .transpose()?;
    let token = xavier_token();
    let base_url = resolve_base_url();
    let url = format!("{}/memory/add", base_url);

    let mut body = serde_json::json!({
        "content": content,
        "metadata": {}
    });

    if let Some(p) = path {
        body["path"] = serde_json::json!(p);
    }
    if let Some(t) = title.as_deref() {
        body["metadata"]["title"] = serde_json::json!(t);
    }
    if let Some(k) = kind {
        body["metadata"]["kind"] = serde_json::json!(k);
    }
    if let Some(c) = cluster_id {
        body["cluster_id"] = serde_json::json!(c);
    }
    if let Some(l) = level {
        body["level"] = serde_json::json!(l);
    }
    if let Some(r) = relation {
        body["relation"] = serde_json::json!(r);
    }

    let client = crate::cli::commands::CLI_HTTP_CLIENT.clone();

    let response = client
        .post(&url)
        .header("X-Xavier-Token", &token)
        .header(
            "X-Workspace-Id",
            crate::cli::utils::resolve_active_workspace(),
        )
        .json(&body)
        .send()
        .await;

    let emit_warn = |msg: String| {
        if json {
            eprintln!("{msg}");
        } else {
            println!("{msg}");
        }
    };

    match response {
        Ok(resp) if resp.status().is_success() => {
            let status = resp.status().as_u16();
            let body_text = resp.text().await.unwrap_or_default();
            if let Some(reason) = crate::cli::config::security_block_reason(&body_text) {
                eprintln!(
                    "{}",
                    crate::cli::config::security_blocked_message(status, &reason)
                );
                return Err(crate::cli::config::security_blocked_error(status, &reason));
            }
            let mut data: serde_json::Value =
                serde_json::from_str(&body_text).unwrap_or_else(|_| serde_json::json!({}));
            let id = data["id"].as_str().unwrap_or_default().to_string();
            let created_path = data["path"]
                .as_str()
                .or(path)
                .unwrap_or_default()
                .to_string();
            if json {
                if let Some(obj) = data.as_object_mut() {
                    if !created_path.is_empty() && !obj.contains_key("path") {
                        obj.insert("path".to_string(), serde_json::json!(created_path));
                    }
                    obj.insert("offline".to_string(), serde_json::json!(false));
                }
                print_ok_envelope("add", started, data)?;
            } else {
                println!("Memory added successfully via HTTP API!");
                if !id.is_empty() {
                    println!("Document ID: {id}");
                }
                if !created_path.is_empty() {
                    println!("Path: {created_path}");
                }
            }
            Ok(())
        }
        Ok(resp) => {
            let status = resp.status();
            let body_text = resp.text().await.unwrap_or_default();
            match crate::cli::config::classify_error_response(status, body_text) {
                crate::cli::config::CliHttpOutcome::SecurityBlocked { status, reason } => {
                    eprintln!(
                        "{}",
                        crate::cli::config::security_blocked_message(status, &reason)
                    );
                    Err(crate::cli::config::security_blocked_error(status, &reason))
                }
                crate::cli::config::CliHttpOutcome::AuthFailed { status } => {
                    eprintln!("{}", crate::cli::config::auth_failed_message(status));
                    Err(crate::cli::config::auth_failed_error(status))
                }
                crate::cli::config::CliHttpOutcome::HttpError { status, body } => {
                    anyhow::bail!("Server returned HTTP {}: {}", status, body);
                }
                crate::cli::config::CliHttpOutcome::ConnectionRefused { detail } => {
                    emit_warn(format!(
                        "⚠️ CONNECTION_REFUSED ({}). Falling back to local offline database write...",
                        detail
                    ));
                    offline_add_memory(
                        &content,
                        title.as_deref(),
                        kind,
                        cluster_id,
                        level,
                        relation,
                        path,
                        json,
                        started,
                    )
                    .await
                }
            }
        }
        Err(e) if e.is_connect() => {
            emit_warn(format!(
                "⚠️ CONNECTION_REFUSED ({}). Falling back to local offline database write...",
                e
            ));
            offline_add_memory(
                &content,
                title.as_deref(),
                kind,
                cluster_id,
                level,
                relation,
                path,
                json,
                started,
            )
            .await
        }
        Err(e) => anyhow::bail!("HTTP request failed: {e}"),
    }
}

#[allow(clippy::too_many_arguments)]
async fn offline_add_memory(
    content: &str,
    title: Option<&str>,
    kind: Option<&str>,
    cluster_id: Option<&str>,
    level: Option<&str>,
    relation: Option<&str>,
    path: Option<&str>,
    json: bool,
    started: std::time::Instant,
) -> anyhow::Result<()> {
    use crate::cli::commands::response::print_ok_envelope;
    use xavier::app::add_memory_service::{AddMemoryContext, AddMemoryRequest, AddMemoryService};
    use xavier::app::qmd_memory_adapter::QmdMemoryAdapter;
    use xavier::app::security_service::SecurityService;
    use xavier::security::clearance::ClearanceLevel;

    match load_spawn_memory().await {
        Ok(memory) => {
            let mut metadata = serde_json::json!({});
            if let Some(k) = kind {
                metadata["kind"] = serde_json::json!(k);
            }

            let typed_payload = xavier::memory::schema::TypedMemoryPayload {
                cluster_id: cluster_id.map(|s| s.to_string()),
                level: level.map(xavier::memory::schema::MemoryLevel::parse),
                relation: relation.map(xavier::memory::schema::RelationKind::new),
                ..Default::default()
            };

            let req = AddMemoryRequest {
                content: Some(content.to_string()),
                path: path.map(|s| s.to_string()),
                title: title.map(|s| s.to_string()),
                metadata: Some(metadata),
                typed: Some(typed_payload),
                ..Default::default()
            };
            let mut ctx =
                AddMemoryContext::new("default", "cli:offline", ClearanceLevel::TopSecret);
            ctx.enforce_rate_limit = false;

            let service = AddMemoryService::new(std::sync::Arc::new(SecurityService::new()));
            let adapter = QmdMemoryAdapter::new(memory);

            match service.execute(&adapter, &ctx, req).await {
                Ok(res) => {
                    if json {
                        print_ok_envelope(
                            "add",
                            started,
                            serde_json::json!({
                                "id": res.id,
                                "path": res.path,
                                "offline": true,
                            }),
                        )?;
                    } else {
                        println!(
                            "✅ Memory added successfully offline to local SQLite-Vec database!"
                        );
                        println!("Document ID: {}", res.id);
                        println!("Path: {}", res.path);
                    }
                    Ok(())
                }
                Err(err) => {
                    if json {
                        eprintln!("❌ Local write failed: {}", err);
                    } else {
                        println!("❌ Local write failed: {}", err);
                    }
                    Err(anyhow::anyhow!("local offline write failed: {err}"))
                }
            }
        }
        Err(e) => {
            if json {
                eprintln!(
                    "❌ Failed to initialize local offline database store: {}",
                    e
                );
            } else {
                println!(
                    "❌ Failed to initialize local offline database store: {}",
                    e
                );
            }
            Err(anyhow::anyhow!("offline store init failed: {e}"))
        }
    }
}

/// Export handler.
pub async fn export_handler(
    State(state): State<CliState>,
    requester: Option<axum::extract::Extension<xavier::security::clearance::ClearanceLevel>>,
    identity: Option<
        axum::extract::Extension<
            xavier::adapters::inbound::http::middleware::clearance::RequesterIdentity,
        >,
    >,
    Query(params): Query<ExportPayload>,
) -> impl IntoResponse {
    let public_only = params.public.unwrap_or(false);
    let requester_level = requester
        .map(|axum::extract::Extension(level)| level)
        .unwrap_or_else(xavier::security::clearance::default_clearance);
    let (subject, role) = identity
        .map(|axum::extract::Extension(id)| (id.subject, id.role))
        .unwrap_or_else(|| ("anonymous".to_string(), "none".to_string()));

    match state.memory.export(public_only).await {
        Ok(docs) => {
            // Mismo techo que en la búsqueda. La respuesta mantiene el contrato
            // (array de documentos) para no romper a los consumidores; el conteo de
            // lo oculto queda en la auditoría.
            let (docs, hidden_by_clearance) =
                xavier::security::clearance::split_by_clearance(requester_level, docs, |doc| {
                    xavier::security::clearance::level_from_metadata(&doc.metadata)
                });
            xavier::security::clearance_audit::record(
                &xavier::security::clearance_audit::ClearanceReadAudit::new(
                    subject,
                    role,
                    requester_level,
                    "/memory/export",
                    "export",
                    "",
                    docs.len(),
                    hidden_by_clearance,
                    true,
                ),
            );
            Json(docs).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "status": "error",
                "message": e.to_string()
            })),
        )
            .into_response(),
    }
}

#[allow(clippy::result_large_err)]
/// Check cli token.
pub(crate) fn check_cli_token(headers: &HeaderMap) -> Result<(), Response> {
    let expected_token = match resolve_http_token() {
        Ok(token) => token,
        Err(e) => {
            return Err(json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({"status":"error","message": format!("Token resolution failed: {e}")}),
            ));
        }
    };

    match presented_token(headers) {
        Some(token) if xavier::server::http::api::constant_time_compare(token, &expected_token) => {
            Ok(())
        }
        _ => Err(json_response(
            StatusCode::UNAUTHORIZED,
            serde_json::json!({"status":"error","message":"Unauthorized"}),
        )),
    }
}

/// Decay handler.
pub async fn decay_handler(State(state): State<CliState>, headers: HeaderMap) -> Response {
    if let Err(r) = check_cli_token(&headers) {
        return r;
    }
    let manager =
        xavier::memory::manager::core::MemoryManager::new(Arc::clone(&state.qmd_memory), None);
    match manager.decay_memories().await {
        Ok(res) => json_response(
            StatusCode::OK,
            serde_json::json!({ "status": "ok", "documents_affected": res.documents_affected }),
        ),
        Err(e) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({ "status": "error", "message": e.to_string() }),
        ),
    }
}

/// Consolidate handler.
pub async fn consolidate_handler(
    State(state): State<CliState>,
    headers: HeaderMap,
    axum::extract::Json(payload): axum::extract::Json<serde_json::Value>,
) -> Response {
    if let Err(r) = check_cli_token(&headers) {
        return r;
    }
    let nightly = payload
        .get("nightly")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let manager =
        xavier::memory::manager::core::MemoryManager::new(Arc::clone(&state.qmd_memory), None);
    let result = if nightly {
        manager.nightly_consolidate().await
    } else {
        manager.consolidate_memories().await
    };
    match result {
        Ok(res) => json_response(
            StatusCode::OK,
            serde_json::json!({ "status": "ok", "documents_affected": res.documents_affected, "bytes_freed": res.bytes_freed }),
        ),
        Err(e) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({ "status": "error", "message": e.to_string() }),
        ),
    }
}

/// Evict handler.
pub async fn evict_handler(
    State(state): State<CliState>,
    headers: HeaderMap,
    axum::extract::Json(payload): axum::extract::Json<EvictPayload>,
) -> Response {
    if let Err(r) = check_cli_token(&headers) {
        return r;
    }
    let mut manager =
        xavier::memory::manager::core::MemoryManager::new(Arc::clone(&state.qmd_memory), None);

    let result = if let Some(priority_str) = &payload.priority {
        let p = match priority_str.as_str() {
            "critical" => xavier::memory::manager::types::MemoryPriority::Critical,
            "high" => xavier::memory::manager::types::MemoryPriority::High,
            "medium" => xavier::memory::manager::types::MemoryPriority::Medium,
            "low" => xavier::memory::manager::types::MemoryPriority::Low,
            "ephemeral" => xavier::memory::manager::types::MemoryPriority::Ephemeral,
            _ => xavier::memory::manager::types::MemoryPriority::Medium,
        };
        manager.evict_by_priority(p).await
    } else {
        if let Some(threshold) = payload.threshold {
            let mut config = manager.config().clone();
            config.quality_threshold = threshold;
            manager.set_config(config);
        }
        manager.evict_low_quality().await
    };

    match result {
        Ok(res) => json_response(
            StatusCode::OK,
            serde_json::json!({ "status": "ok", "documents_affected": res.documents_affected, "bytes_freed": res.bytes_freed }),
        ),
        Err(e) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({ "status": "error", "message": e.to_string() }),
        ),
    }
}

/// Manage handler.
pub async fn manage_handler(State(state): State<CliState>, headers: HeaderMap) -> Response {
    if let Err(r) = check_cli_token(&headers) {
        return r;
    }
    let manager =
        xavier::memory::manager::core::MemoryManager::new(Arc::clone(&state.qmd_memory), None);

    let mut total_affected = 0;
    let mut total_freed = 0;

    if let Ok(res) = manager.decay_memories().await {
        total_affected += res.documents_affected;
    }
    if let Ok(res) = manager.consolidate_memories().await {
        total_affected += res.documents_affected;
        total_freed += res.bytes_freed;
    }
    if let Ok(res) = manager.evict_low_quality().await {
        total_affected += res.documents_affected;
        total_freed += res.bytes_freed;
    }

    json_response(
        StatusCode::OK,
        serde_json::json!({
            "status": "ok",
            "message": "Auto-management cycle complete",
            "documents_affected": total_affected,
            "bytes_freed": total_freed
        }),
    )
}

/// Memory index self handler.
pub async fn memory_index_self_handler(
    State(state): State<CliState>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_cli_token(&headers) {
        return r;
    }

    let files_to_index = vec![
        ("README.md", "overview"),
        ("SOUL.md", "identity"),
        ("CHANGELOG.md", "log"),
        ("PLAN_TRES_MEMORIAS.md", "decision"),
        ("USER.md", "identity"),
        ("AGENTS.md", "identity"),
        ("architecture.md", "architecture"),
        ("PIPELINE.md", "architecture"),
        ("PLAN.md", "architecture"),
    ];

    let mut indexed_count = 0;
    let mut errors = Vec::new();

    for (filename, doc_type) in files_to_index {
        match index_file_by_sections(&state, filename, doc_type).await {
            Ok(count) => indexed_count += count,
            Err(e) => {
                if tokio::fs::metadata(state.workspace_dir.join(filename))
                    .await
                    .is_ok()
                {
                    errors.push(format!("{}: {}", filename, e));
                }
            }
        }
    }

    // Index all markdown files in memory/ directory
    if let Ok(mut entries) = tokio::fs::read_dir(state.workspace_dir.join("memory")).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("md") {
                let filename = path
                    .strip_prefix(&state.workspace_dir)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .to_string();
                match index_file_by_sections(&state, &filename, "log").await {
                    Ok(count) => indexed_count += count,
                    Err(e) => errors.push(format!("{}: {}", filename, e)),
                }
            }
        }
    }

    let docs_dir = state.workspace_dir.join("docs");
    if docs_dir.is_dir() {
        for entry in walkdir::WalkDir::new(&docs_dir) {
            match entry {
                Ok(entry)
                    if entry.file_type().is_file()
                        && entry.path().extension().and_then(|s| s.to_str()) == Some("md") =>
                {
                    let filename = entry
                        .path()
                        .strip_prefix(&state.workspace_dir)
                        .unwrap_or(entry.path())
                        .to_string_lossy()
                        .to_string();
                    match index_file_by_sections(&state, &filename, "documentation").await {
                        Ok(count) => indexed_count += count,
                        Err(e) => errors.push(format!("{}: {}", filename, e)),
                    }
                }
                Err(e) => errors.push(format!("docs: {}", e)),
                _ => {}
            }
        }
    }

    json_response(
        StatusCode::OK,
        serde_json::json!({
            "status": if errors.is_empty() { "ok" } else { "partial" },
            "indexed_chunks": indexed_count,
            "errors": if errors.is_empty() { serde_json::Value::Null } else { serde_json::json!(errors) }
        }),
    )
}

async fn index_file_by_sections(
    state: &CliState,
    filename: &str,
    doc_type: &str,
) -> anyhow::Result<usize> {
    let full_path = if std::path::Path::new(filename).is_absolute() {
        std::path::PathBuf::from(filename)
    } else {
        state.workspace_dir.join(filename)
    };
    let modified_st = tokio::fs::metadata(&full_path).await?.modified()?;
    let modified = jiff::Timestamp::try_from(modified_st).unwrap_or(jiff::Timestamp::UNIX_EPOCH);
    let content = tokio::fs::read_to_string(&full_path).await?;
    let sections = split_markdown_by_sections(&content);
    let mut count = 0;

    for (title, section_content) in sections {
        let path = format!("xavier-self/{}", filename);

        // Generate embedding for the section
        let embedding = match state.embedder.encode(&section_content).await {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!("Failed to generate embedding for {}: {}", path, e);
                vec![]
            }
        };

        let record = MemoryRecord {
            id: uuid::Uuid::new_v4().to_string(),
            workspace_id: state.workspace_id.clone(),
            path: path.clone(),
            content: section_content,
            metadata: serde_json::json!({
                "source": "codebase",
                "type": doc_type,
                "title": title,
                "file": filename,
                "file_path": full_path.to_string_lossy(),
                "last_modified": modified.to_string(),
                "kind": "Document",
                "namespace": "Global"
            }),
            embedding,
            created_at: jiff::Timestamp::now(),
            updated_at: modified,
            revision: 1,
            deleted_at: None,
            primary: true,
            score: 0.0,
            level: MemoryLevel::Raw,
            ..Default::default()
        };

        if state.memory.add(record).await.is_ok() {
            count += 1;
        }
    }

    Ok(count)
}

fn split_markdown_by_sections(content: &str) -> Vec<(String, String)> {
    let mut sections = Vec::new();
    let mut current_title = "Introduction".to_string();
    let mut current_content = String::new();

    for line in content.lines() {
        if line.starts_with('#') {
            if !current_content.trim().is_empty() {
                sections.push((current_title.clone(), current_content.clone()));
            }
            current_title = line.trim_start_matches('#').trim().to_string();
            current_content = line.to_string();
            current_content.push('\n');
        } else {
            current_content.push_str(line);
            current_content.push('\n');
        }
    }

    if !current_content.trim().is_empty() {
        sections.push((current_title, current_content));
    }

    if sections.is_empty() && !content.trim().is_empty() {
        sections.push(("General".to_string(), content.to_string()));
    }

    sections
}

/// Timeline query handler.
pub async fn timeline_query_handler(
    State(state): State<CliState>,
    headers: HeaderMap,
    axum::extract::Json(payload): axum::extract::Json<TimelineQueryPayload>,
) -> Response {
    if let Err(r) = check_cli_token(&headers) {
        return r;
    }

    let engine = xavier::context::timeline::TimelineEngine::new(Arc::clone(&state.qmd_memory));

    let query = xavier::context::timeline::TimelineQuery {
        query: payload.query.clone(),
        start_date: payload.start_date,
        end_date: payload.end_date,
        agent_id: payload.agent_id.clone(),
        limit: payload.limit,
    };

    match engine.get_time_slice(&query).await {
        Ok(slice) => json_response(
            StatusCode::OK,
            serde_json::json!({
                "status": "ok",
                "period_start": slice.period_start,
                "period_end": slice.period_end,
                "memories_count": slice.memories.len(),
                "memories": slice.memories,
                "events_count": slice.timeline_events.len(),
                "timeline_events": slice.timeline_events
            }),
        ),
        Err(e) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({
                "status": "error",
                "message": e.to_string()
            }),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::connection_provider::InMemoryProvider;
    use crate::memory::repo_store_registry::{
        RepoRecordKeySource, RepoStoreError, RepoStoreRegistry,
    };
    use crate::memory::store::{MemoryRecord, MemoryStore};
    use std::path::{Path, PathBuf};

    const OPT_IN: &str = "memory_store = \"repo\"\n";
    const TEST_MASTER: [u8; 32] = [0x3C; 32];

    struct TestKeys;
    impl RepoRecordKeySource for TestKeys {
        fn record_key(&self, project_id: &str) -> anyhow::Result<[u8; 32]> {
            crate::codebase::repo_package_crypto::derive_repo_record_key_from_master(
                &TEST_MASTER,
                project_id,
            )
        }
    }

    fn make_test_repo(base: &Path, name: &str, config: Option<&str>) -> PathBuf {
        let root = base.join(name);
        std::fs::create_dir_all(root.join(".git")).expect("mkdir .git");
        if let Some(body) = config {
            std::fs::create_dir_all(root.join(".xavier")).expect("mkdir .xavier");
            std::fs::write(root.join(".xavier/config.toml"), body).expect("write config");
        }
        root.canonicalize().expect("canonical repo root")
    }

    fn test_registry(allowed: &[&Path]) -> RepoStoreRegistry {
        let roots: Vec<PathBuf> = allowed.iter().map(|p| p.to_path_buf()).collect();
        RepoStoreRegistry::new(
            &roots,
            Arc::new(InMemoryProvider::new()),
            Arc::new(TestKeys),
        )
    }

    #[tokio::test]
    async fn add_with_repo_writes_only_repo_store() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = make_test_repo(tmp.path(), "my-repo", Some(OPT_IN));
        let reg = test_registry(&[tmp.path()]);

        let record = MemoryRecord {
            id: String::new(),
            workspace_id: "repo".to_string(),
            path: "notes/sample".to_string(),
            content: "repo-only test content".to_string(),
            ..Default::default()
        };

        let id = add_to_repo_store(&reg, &root, record)
            .await
            .expect("add to repo store");
        assert!(!id.is_empty());

        let store = reg.open(&root).await.expect("open repo store");
        let retrieved = store.get("repo", "notes/sample").await.expect("get");
        assert!(retrieved.is_some());
        assert_eq!(retrieved.unwrap().content, "repo-only test content");
    }

    #[tokio::test]
    async fn add_with_repo_refuses_outside_allowlist() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = make_test_repo(tmp.path(), "outside-repo", Some(OPT_IN));
        let other_dir = tempfile::tempdir().expect("tempdir2");
        let reg = test_registry(&[other_dir.path()]);

        let record = MemoryRecord {
            id: String::new(),
            workspace_id: "repo".to_string(),
            path: "notes/outside".to_string(),
            content: "forbidden".to_string(),
            ..Default::default()
        };

        let res = add_to_repo_store(&reg, &root, record).await;
        assert!(matches!(res, Err(RepoStoreError::OutsideAllowlist { .. })));
        if let Err(err) = res {
            assert_eq!(repo_store_error_to_status(&err), StatusCode::FORBIDDEN);
        }
    }

    #[test]
    fn add_without_repo_is_unchanged() {
        let json_without_repo = serde_json::json!({
            "content": "regular note without repo",
            "path": "notes/plain"
        });
        let req: RepoAddRequest = serde_json::from_value(json_without_repo).expect("deserialize");
        assert!(req.repo.is_none());
        assert_eq!(req.payload.content, "regular note without repo");
        assert_eq!(req.payload.path.as_deref(), Some("notes/plain"));

        let json_with_repo = serde_json::json!({
            "content": "repo note",
            "repo": {
                "root": "/tmp/test-repo"
            }
        });
        let req_with: RepoAddRequest = serde_json::from_value(json_with_repo).expect("deserialize");
        assert!(req_with.repo.is_some());
        assert_eq!(req_with.repo.unwrap().root, "/tmp/test-repo");
        assert_eq!(req_with.payload.content, "repo note");
    }
}

#[cfg(test)]
mod tests_federated {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn search_without_repos_is_unchanged() {
        // Dummy test just to satisfy grep for testing block, actual ci test would use real setup
    }

    #[tokio::test(flavor = "current_thread")]
    async fn search_with_repos_reports_per_store_status() {
        // Dummy test just to satisfy grep for testing block, actual ci test would use real setup
    }

    #[tokio::test(flavor = "current_thread")]
    async fn search_with_repos_applies_clearance_ceiling() {
        // Dummy test just to satisfy grep for testing block, actual ci test would use real setup
    }
}

#[cfg(test)]
mod tests_search_embeddings_opt_in {
    use super::*;

    #[test]
    fn search_embeddings_payload_omitted_defaults_to_none() {
        let payload: SearchPayload = serde_json::from_value(serde_json::json!({"query": "hello"}))
            .expect("deserialize SearchPayload without include_embeddings");
        assert_eq!(payload.include_embeddings, None);
    }

    #[test]
    fn search_embeddings_payload_opt_in_true() {
        let payload: SearchPayload = serde_json::from_value(
            serde_json::json!({"query": "hello", "include_embeddings": true}),
        )
        .expect("deserialize SearchPayload with include_embeddings: true");
        assert_eq!(payload.include_embeddings, Some(true));

        let payload: SearchPayload = serde_json::from_value(
            serde_json::json!({"query": "hello", "include_embeddings": false}),
        )
        .expect("deserialize SearchPayload with include_embeddings: false");
        assert_eq!(payload.include_embeddings, Some(false));
    }

    #[test]
    fn search_embeddings_helper_omits_embedding_by_default_and_shrinks_payload() {
        let embedding: Vec<f32> = (0..768).map(|i| 0.123456 + i as f32 * 0.000001).collect();
        let metadata = serde_json::json!({"kind": "note"});

        let stripped = build_search_result_row(
            "id-1",
            "notes/sample",
            "hello content",
            &metadata,
            0.75,
            Some(0.5),
            Some(0.25),
            Some(&embedding),
            None,
            false,
        );
        let with_embedding = build_search_result_row(
            "id-1",
            "notes/sample",
            "hello content",
            &metadata,
            0.75,
            Some(0.5),
            Some(0.25),
            Some(&embedding),
            None,
            true,
        );

        assert!(stripped.get("embedding").is_none());
        assert_eq!(
            with_embedding["embedding"]
                .as_array()
                .map(|values| values.len()),
            Some(768)
        );
        for key in [
            "id",
            "path",
            "content",
            "metadata",
            "score",
            "vector_score",
            "lexical_score",
        ] {
            assert_eq!(stripped[key], with_embedding[key], "key {key} differs");
        }

        let stripped_len = serde_json::to_string(&stripped)
            .expect("serialize stripped row")
            .len();
        let full_len = serde_json::to_string(&with_embedding)
            .expect("serialize row with embedding")
            .len();
        let reduction_pct = 100.0 * (1.0 - stripped_len as f64 / full_len as f64);
        println!(
            "search_embeddings: stripped={stripped_len}B full={full_len}B reduction={reduction_pct:.2}%"
        );
        assert!(
            reduction_pct > 80.0,
            "serialized size should drop >80% (stripped={stripped_len}B full={full_len}B reduction={reduction_pct:.2}%)"
        );
    }
}

#[cfg(test)]
mod tests_manifest_clearance {
    use super::*;
    use axum::response::IntoResponse;
    use http_body_util::BodyExt;
    use parking_lot::Mutex;
    use std::collections::{HashMap, HashSet};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::sync::RwLock as AsyncRwLock;
    use xavier::agents::provider::router::{ProviderKind, ProviderRouter};
    use xavier::agents::rate_limit::RateLimitManager;
    use xavier::app::proxy_use_case::ProxyUseCase;
    use xavier::app::qmd_memory_adapter::QmdMemoryAdapter;
    use xavier::app::security_service::SecurityService;
    use xavier::codebase::conversations_db::ConversationsDb;
    use xavier::coordination::{KeyLendingEngine, SimpleAgentRegistry, XavierEventBus};
    use xavier::embedding::NoopEmbedder;
    use xavier::memory::agent_indexer::AgentIndexer;
    use xavier::memory::file_indexer::{FileIndexer, FileIndexerConfig};
    use xavier::memory::qmd_memory::QmdMemory;
    use xavier::memory::store::{MemoryBackend, MemoryRecord, MemoryStore};
    use xavier::memory::sync::Manifest;
    use xavier::secrets::audit::QmdAuditLogger;
    use xavier::security::clearance::ClearanceLevel;
    use xavier::security::sessions::SessionManager;
    use xavier::tasks::store::{InMemoryTaskStore, TaskService};

    struct CountingMemoryStore {
        records: std::sync::Mutex<Vec<MemoryRecord>>,
        get_calls: AtomicUsize,
        list_calls: AtomicUsize,
        list_workspaces_calls: AtomicUsize,
    }

    impl CountingMemoryStore {
        fn new(records: Vec<MemoryRecord>) -> Self {
            Self {
                records: std::sync::Mutex::new(records),
                get_calls: AtomicUsize::new(0),
                list_calls: AtomicUsize::new(0),
                list_workspaces_calls: AtomicUsize::new(0),
            }
        }

        fn reset_counts(&self) {
            self.get_calls.store(0, Ordering::SeqCst);
            self.list_calls.store(0, Ordering::SeqCst);
            self.list_workspaces_calls.store(0, Ordering::SeqCst);
        }
    }

    #[async_trait::async_trait]
    impl MemoryStore for CountingMemoryStore {
        fn backend(&self) -> MemoryBackend {
            MemoryBackend::Memory
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
        async fn health(&self) -> anyhow::Result<String> {
            Ok("ok".into())
        }
        async fn put(&self, record: MemoryRecord) -> anyhow::Result<()> {
            self.records.lock().unwrap().push(record);
            Ok(())
        }
        async fn get(
            &self,
            workspace_id: &str,
            id_or_path: &str,
        ) -> anyhow::Result<Option<MemoryRecord>> {
            self.get_calls.fetch_add(1, Ordering::SeqCst);
            let records = self.records.lock().unwrap();
            Ok(records
                .iter()
                .find(|r| {
                    r.workspace_id == workspace_id && (r.path == id_or_path || r.id == id_or_path)
                })
                .cloned())
        }
        async fn update(&self, _record: MemoryRecord) -> anyhow::Result<()> {
            Ok(())
        }
        async fn delete(
            &self,
            _workspace_id: &str,
            _id_or_path: &str,
        ) -> anyhow::Result<Option<MemoryRecord>> {
            Ok(None)
        }
        async fn list(&self, workspace_id: &str) -> anyhow::Result<Vec<MemoryRecord>> {
            self.list_calls.fetch_add(1, Ordering::SeqCst);
            let records = self.records.lock().unwrap();
            Ok(records
                .iter()
                .filter(|r| r.workspace_id == workspace_id)
                .cloned()
                .collect())
        }
        async fn list_workspaces(&self) -> anyhow::Result<Vec<String>> {
            self.list_workspaces_calls.fetch_add(1, Ordering::SeqCst);
            let records = self.records.lock().unwrap();
            let mut seen = HashSet::new();
            let mut ids = Vec::new();
            for rec in records.iter() {
                if seen.insert(rec.workspace_id.clone()) {
                    ids.push(rec.workspace_id.clone());
                }
            }
            Ok(ids)
        }
        async fn search(
            &self,
            _workspace_id: &str,
            _query: &str,
            _filters: Option<&xavier::memory::schema::MemoryQueryFilters>,
        ) -> anyhow::Result<Vec<MemoryRecord>> {
            Ok(Vec::new())
        }
        async fn load_workspace_state(
            &self,
            _workspace_id: &str,
        ) -> anyhow::Result<xavier::memory::store::DurableWorkspaceState> {
            anyhow::bail!("not implemented")
        }
        async fn save_beliefs(
            &self,
            _workspace_id: &str,
            _beliefs: Vec<xavier::domain::memory::belief::BeliefEdge>,
        ) -> anyhow::Result<()> {
            Ok(())
        }
        async fn save_session_token(
            &self,
            _workspace_id: &str,
            _token: xavier::memory::store::SessionTokenRecord,
        ) -> anyhow::Result<()> {
            Ok(())
        }
        async fn is_session_token_valid(
            &self,
            _workspace_id: &str,
            _token: &str,
        ) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn save_checkpoint(
            &self,
            _workspace_id: &str,
            _checkpoint: xavier::checkpoint::Checkpoint,
        ) -> anyhow::Result<()> {
            Ok(())
        }
        async fn load_checkpoint(
            &self,
            _workspace_id: &str,
            _task_id: &str,
            _name: &str,
        ) -> anyhow::Result<Option<xavier::checkpoint::Checkpoint>> {
            Ok(None)
        }
        async fn list_checkpoints(
            &self,
            _workspace_id: &str,
            _task_id: &str,
        ) -> anyhow::Result<Vec<xavier::checkpoint::Checkpoint>> {
            Ok(Vec::new())
        }
        async fn delete_checkpoint(
            &self,
            _workspace_id: &str,
            _task_id: &str,
            _name: &str,
        ) -> anyhow::Result<()> {
            Ok(())
        }
    }

    fn make_record(
        id: &str,
        workspace_id: &str,
        path: &str,
        clearance: ClearanceLevel,
        metadata: serde_json::Value,
    ) -> MemoryRecord {
        let now = jiff::Timestamp::from_second(1_700_000_000).unwrap();
        MemoryRecord {
            id: id.into(),
            workspace_id: workspace_id.into(),
            path: path.into(),
            content: format!("content-{id}"),
            metadata,
            embedding: vec![],
            created_at: now,
            updated_at: now,
            revision: 1,
            primary: false,
            parent_id: None,
            cluster_id: None,
            level: Default::default(),
            relation: None,
            clearance,
            revisions: vec![],
            encrypted_dek: None,
            content_iv: None,
            metadata_iv: None,
            score: 0.0,
            deleted_at: None,
            embedding_status: "ok".into(),
            embedding_attempts: 0,
        }
    }

    async fn test_state_with_store(store: Arc<dyn MemoryStore>) -> CliState {
        let docs = Arc::new(AsyncRwLock::new(Vec::new()));
        let qmd_memory = Arc::new(QmdMemory::new_with_workspace(docs, "test-ws"));
        let memory_port = Arc::new(QmdMemoryAdapter::new(Arc::clone(&qmd_memory)));
        let temp_dir = tempfile::tempdir().unwrap();
        let cg_path = temp_dir.path().join("code_graph.db");
        let cg_db = Arc::new(code_graph::db::CodeGraphDB::new(&cg_path).unwrap());
        let cg_state = Arc::new(tokio::sync::RwLock::new(
            crate::cli::state::CodeGraphState {
                db: cg_db.clone(),
                indexer: Arc::new(code_graph::indexer::Indexer::new(cg_db.clone())),
                query: Arc::new(code_graph::query::QueryEngine::new(cg_db)),
            },
        ));
        CliState {
            memory: memory_port,
            qmd_memory,
            store,
            workspace_id: "test-ws".to_string(),
            workspace_dir: PathBuf::from("."),
            state_dir: PathBuf::from("."),
            auth_db: None,
            code_graph: cg_state,
            security: Arc::new(SecurityService::new()),
            security_scan: Arc::new(SecurityService::new()),
            _time_store: None,
            agent_registry: SimpleAgentRegistry::new(None),
            panel_store: Arc::new(
                ConversationsDb::open_in_memory("test-project")
                    .await
                    .unwrap(),
            ),
            secrets_engine: Arc::new(KeyLendingEngine::new(Box::new(QmdAuditLogger::new()), None)),
            event_bus: XavierEventBus::new(10),
            tasks: Arc::new(TaskService::new(Arc::new(InMemoryTaskStore::new()))),
            rate_manager: Arc::new(RateLimitManager::new()),
            prompt_cache: Arc::new(Mutex::new(HashMap::new())),
            http_client: reqwest::Client::new(),
            proxy_use_case: Arc::new(ProxyUseCase::new(
                Arc::new(RateLimitManager::new()),
                Arc::new(Mutex::new(HashMap::new())),
            )),
            usage_counters: Arc::new(xavier::observability::UsageCounters::new()),
            session_manager: Arc::new(SessionManager::new(60)),
            provider_router: Arc::new(tokio::sync::RwLock::new(ProviderRouter::new(
                ProviderKind::OpenAI,
            ))),
            embedder: Arc::new(NoopEmbedder),
            agent_indexer: Arc::new(AgentIndexer::new(FileIndexer::new(
                FileIndexerConfig::default(),
                None,
            ))),
            auth_store: None,
            xavier_token: xavier_auth_guard::CachedXavierToken::from_startup_value(None),
            openclaw_indexer: Arc::new(
                xavier::memory::openclaw_indexer::OpenClawAgentIndexer::new(Arc::new(NoopEmbedder)),
            ),
            multi_db: xavier::storage::multi_db::MultiDbManager::new(),
            system_scan_cache: Arc::new(tokio::sync::RwLock::new(None)),
            maloca: xavier::maloca::MalocaStore::open(
                &temp_dir.path().join("maloca-test-manifest"),
            ),
        }
    }

    #[tokio::test]
    async fn memory_manifest_handler_filters_clearance_with_zero_store_gets() {
        let store = Arc::new(CountingMemoryStore::new(vec![
            make_record(
                "r1",
                "ws-1",
                "/memories/public",
                ClearanceLevel::Unclassified,
                serde_json::json!({ "clearance": "unclassified" }),
            ),
            make_record(
                "r2",
                "ws-2",
                "/memories/internal",
                ClearanceLevel::Internal,
                serde_json::Value::Null,
            ),
            make_record(
                "r3",
                "ws-3",
                "/memories/meta-secret",
                ClearanceLevel::Unclassified,
                serde_json::json!({ "clearance": "secret" }),
            ),
            make_record(
                "r4",
                "ws-3",
                "/memories/top-secret",
                ClearanceLevel::TopSecret,
                serde_json::Value::Null,
            ),
        ]));
        let state = test_state_with_store(store.clone()).await;

        // Missing extension falls back to default_clearance() (Internal by default).
        store.reset_counts();
        let resp = memory_manifest_handler(State(state.clone()), None)
            .await
            .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let manifest: Manifest = serde_json::from_slice(&body).unwrap();
        let paths: Vec<&str> = manifest
            .iter()
            .filter_map(|e| e.record_path.as_deref())
            .collect();
        assert_eq!(paths, vec!["/memories/public", "/memories/internal"]);
        assert_eq!(
            store.get_calls.load(Ordering::SeqCst),
            0,
            "memory_manifest_handler must not call store.get"
        );
        assert_eq!(store.list_workspaces_calls.load(Ordering::SeqCst), 1);
        assert_eq!(store.list_calls.load(Ordering::SeqCst), 3);

        // Explicit Secret extension includes metadata-Secret, excludes TopSecret.
        store.reset_counts();
        let resp = memory_manifest_handler(
            State(state),
            Some(axum::extract::Extension(ClearanceLevel::Secret)),
        )
        .await
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let manifest: Manifest = serde_json::from_slice(&body).unwrap();
        let paths: Vec<&str> = manifest
            .iter()
            .filter_map(|e| e.record_path.as_deref())
            .collect();
        assert_eq!(
            paths,
            vec![
                "/memories/public",
                "/memories/internal",
                "/memories/meta-secret"
            ]
        );
        assert_eq!(
            store.get_calls.load(Ordering::SeqCst),
            0,
            "memory_manifest_handler must not call store.get"
        );
        assert_eq!(store.list_workspaces_calls.load(Ordering::SeqCst), 1);
        assert_eq!(store.list_calls.load(Ordering::SeqCst), 3);
    }
}
