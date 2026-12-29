//! HTTP API v1 endpoint definitions
//!
//! Provides the implementation and data structures for this module's
//! responsibilities within the Xavier cognitive memory system.
use crate::embedding;
use crate::server::http::types::*;
use crate::workspace::WorkspaceContext;
use axum::{
    extract::Json,
    http::StatusCode,
    response::{IntoResponse, Response},
    Extension,
};
use tracing::info;

/// Memory add.
pub async fn memory_add(
    Extension(workspace): Extension<WorkspaceContext>,
    Json(payload): Json<AddMemoryRequest>,
) -> impl IntoResponse {
    info!(
        path = payload.path.as_deref().unwrap_or("default"),
        "memory_add"
    );
    let path = payload.path.unwrap_or_else(|| "default".to_string());
    let content = payload.content;
    let mut metadata = payload.metadata.unwrap_or(serde_json::json!({}));
    if let Some(object) = metadata.as_object_mut() {
        let agent_id = object
            .get("agent_id")
            .and_then(|v| v.as_str())
            .unwrap_or("http");
        object.insert(
            "_audit".to_string(),
            serde_json::json!({ "agent_id": agent_id, "operation": "memory.add" }),
        );
    }
    let typed = crate::memory::schema::TypedMemoryPayload {
        kind: payload.kind,
        evidence_kind: payload.evidence_kind,
        namespace: payload.namespace,
        provenance: payload.provenance,
        cluster_id: payload.cluster_id,
        level: payload.level,
        zone: None,
        relation: payload.relation,
        clearance: None,
    };
    if let Err(error) = workspace
        .workspace
        .ensure_within_storage_limit(&path, &content, &metadata)
        .await
    {
        return crate::error::ApiError::validation(error.to_string()).into_response();
    }
    #[derive(Debug, serde::Serialize)]
    pub struct AddMemoryResponse {
        pub status: &'static str,
        pub message: &'static str,
        pub workspace_id: String,
        /// `true` when the embedding is being computed asynchronously in the
        /// background (record was persisted immediately via lexical/FTS so a
        /// fresh install with an unreachable/misconfigured embedding endpoint
        /// never blocks or fails this write; `xavier reindex` also backfills
        /// any record left in this state). `false` when no embedder is
        /// configured at all, so no background embedding will ever run.
        pub embedding_pending: bool,
    }

    // Persist the record immediately with an empty vector so the write never
    // blocks on (or fails because of) an unreachable/misconfigured embedding
    // endpoint — the lexical/FTS index is always populated synchronously.
    // The real embedding, when an embedder is configured, is computed and
    // backfilled in the background (mirrors the MCP `create_memory` fast
    // path). Records left without an embedding default to
    // `embedding_status = 'pending'` and are picked up by `xavier reindex`.
    let embedding_pending = embedding::EmbedderConfig::from_env().is_configured();

    if let Err(error) = workspace
        .workspace
        .ingest_typed(
            path.clone(),
            content.clone(),
            metadata.clone(),
            Some(typed.clone()),
            Some(Vec::new()),
            false,
        )
        .await
    {
        return crate::error::ApiError::internal(format!("failed to add memory: {}", error))
            .into_response();
    }

    if embedding_pending {
        let ws_clone = workspace.workspace.clone();
        tokio::spawn(async move {
            if crate::memory::qmd::writer::bus_quota_exhausted(&path) {
                tracing::debug!(
                    path = %path,
                    "memory_add: skipping background embedding: bus quota exhausted"
                );
                return;
            }
            match crate::memory::qmd_memory::reader::generate_embedding(&content).await {
                Ok(vector) if !vector.is_empty() => {
                    if let Err(error) = ws_clone
                        .ingest_typed(path, content, metadata, Some(typed), Some(vector), false)
                        .await
                    {
                        tracing::warn!(
                            error = %error,
                            "memory_add: background embedding backfill failed"
                        );
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(
                        error = %error,
                        "memory_add: background embedding generation failed; record stays pending for xavier reindex"
                    );
                }
            }
        });
    }

    Json(AddMemoryResponse {
        status: "ok",
        message: "Document added to memory",
        workspace_id: workspace.workspace_id,
        embedding_pending,
    })
    .into_response()
}

/// Memory search.
pub async fn memory_search(
    Extension(workspace): Extension<WorkspaceContext>,
    requester: Option<Extension<crate::security::clearance::ClearanceLevel>>,
    Json(payload): Json<SearchRequest>,
) -> Response {
    use crate::memory::search_coordinator::{
        CoordinatedSearchRequest, MemorySearchCoordinator, SearchAuditContext,
    };

    let requester_clearance = requester
        .map(|Extension(level)| level)
        .unwrap_or_else(crate::security::clearance::default_clearance);
    let req = CoordinatedSearchRequest {
        query: payload.query.clone(),
        limit: Some(payload.limit),
        filters: payload.filters,
        requester_clearance,
        audit: Some(SearchAuditContext {
            subject: "http-v1".to_string(),
            role: requester_clearance.as_str().to_string(),
            route: "/v1/memory/search".to_string(),
            operation: "memory.search".to_string(),
        }),
        ..Default::default()
    };

    match MemorySearchCoordinator::search(
        &workspace.workspace.memory,
        Some(&workspace.workspace.memory_manager),
        req,
    )
    .await
    {
        Ok(coordinated) => Json(SearchResponse {
            status: "ok".to_string(),
            results: coordinated
                .docs
                .into_iter()
                .map(|doc| SearchHit {
                    id: doc.id,
                    path: doc.path,
                    content: doc.content,
                    metadata: doc.metadata,
                })
                .collect(),
            query: payload.query,
            mode: coordinated.search_mode.as_str().to_string(),
        })
        .into_response(),
        Err(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "status": "error",
                "error": format!("memory search failed: {error}"),
                "degraded": true,
                "results": [],
            })),
        )
            .into_response(),
    }
}

/// Memory hybrid search.
pub async fn memory_hybrid_search(
    Extension(workspace): Extension<WorkspaceContext>,
    Json(payload): Json<HybridSearchRequest>,
) -> Response {
    let mode = payload.search_type.unwrap_or_default();
    match workspace
        .workspace
        .durable_store()
        .hybrid_search(
            &workspace.workspace_id,
            &payload.query,
            mode,
            payload.filters.as_ref(),
            payload.limit,
        )
        .await
    {
        Ok(results) => Json(HybridSearchResponse {
            status: "ok".to_string(),
            results: results
                .into_iter()
                .map(|result| HybridSearchHit {
                    id: result.record.id,
                    path: result.record.path,
                    content: result.record.content,
                    metadata: result.record.metadata,
                    score: result.score,
                    vector_score: result.vector_score,
                    lexical_score: result.lexical_score,
                    kg_score: result.kg_score,
                    bm25: result.bm25,
                })
                .collect(),
            query: payload.query,
            mode,
        })
        .into_response(),
        Err(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "status": "error",
                "error": format!("memory hybrid search failed: {error}"),
                "degraded": true,
                "results": [],
            })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::qmd_memory::QmdMemory;
    use crate::memory::schema::MemoryQueryFilters;
    use crate::memory::store::{DurableWorkspaceState, MemoryBackend, MemoryRecord, MemoryStore};
    use crate::workspace::WorkspaceState;
    use axum::{body::Body, http::Request, routing::post, Router};
    use std::any::Any as StdAny;
    use std::sync::Arc;
    use tower::ServiceExt;

    struct FailingStore;

    #[async_trait::async_trait]
    impl MemoryStore for FailingStore {
        fn backend(&self) -> MemoryBackend {
            MemoryBackend::Memory
        }
        fn as_any(&self) -> &dyn StdAny {
            self
        }
        async fn health(&self) -> anyhow::Result<String> {
            anyhow::bail!("store unavailable")
        }
        async fn put(&self, _record: MemoryRecord) -> anyhow::Result<()> {
            anyhow::bail!("store unavailable")
        }
        async fn get(
            &self,
            _workspace_id: &str,
            _id_or_path: &str,
        ) -> anyhow::Result<Option<MemoryRecord>> {
            anyhow::bail!("store unavailable")
        }
        async fn update(&self, _record: MemoryRecord) -> anyhow::Result<()> {
            anyhow::bail!("store unavailable")
        }
        async fn delete(
            &self,
            _workspace_id: &str,
            _id_or_path: &str,
        ) -> anyhow::Result<Option<MemoryRecord>> {
            anyhow::bail!("store unavailable")
        }
        async fn list(&self, _workspace_id: &str) -> anyhow::Result<Vec<MemoryRecord>> {
            anyhow::bail!("store unavailable")
        }
        async fn search(
            &self,
            _workspace_id: &str,
            _query: &str,
            _filters: Option<&MemoryQueryFilters>,
        ) -> anyhow::Result<Vec<MemoryRecord>> {
            anyhow::bail!("store unavailable")
        }
        async fn load_workspace_state(
            &self,
            _workspace_id: &str,
        ) -> anyhow::Result<DurableWorkspaceState> {
            anyhow::bail!("store unavailable")
        }
        async fn save_beliefs(
            &self,
            _workspace_id: &str,
            _beliefs: Vec<crate::domain::memory::belief::BeliefEdge>,
        ) -> anyhow::Result<()> {
            anyhow::bail!("store unavailable")
        }
        async fn save_session_token(
            &self,
            _workspace_id: &str,
            _token: crate::memory::store::SessionTokenRecord,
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
            _checkpoint: crate::checkpoint::Checkpoint,
        ) -> anyhow::Result<()> {
            anyhow::bail!("store unavailable")
        }
        async fn load_checkpoint(
            &self,
            _workspace_id: &str,
            _task_id: &str,
            _name: &str,
        ) -> anyhow::Result<Option<crate::checkpoint::Checkpoint>> {
            anyhow::bail!("store unavailable")
        }
        async fn list_checkpoints(
            &self,
            _workspace_id: &str,
            _task_id: &str,
        ) -> anyhow::Result<Vec<crate::checkpoint::Checkpoint>> {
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
    async fn hybrid_search_backend_error_returns_503_with_error_shape_and_empty_results() {
        let temp = tempfile::tempdir().unwrap();
        let docs = Arc::new(tokio::sync::RwLock::new(Vec::new()));
        let memory = Arc::new(QmdMemory::new_with_workspace(docs, "test-ws"));
        let workspace = WorkspaceState::new_minimal(
            "test-ws".to_string(),
            temp.path().to_path_buf(),
            memory,
            Arc::new(FailingStore),
        )
        .await;
        let ctx = WorkspaceContext {
            workspace_id: "test-ws".to_string(),
            workspace: Arc::new(workspace),
        };
        let app = Router::new()
            .route("/memory/hybrid", post(memory_hybrid_search))
            .layer(Extension(ctx));

        let req = Request::builder()
            .method("POST")
            .uri("/memory/hybrid")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"query":"anything","limit":5}"#))
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["status"], "error");
        assert_eq!(body["degraded"], true);
        assert_eq!(body["results"], serde_json::json!([]));
        assert!(
            body["error"]
                .as_str()
                .is_some_and(|e| e.contains("hybrid search")),
            "body: {body}"
        );
    }
}
