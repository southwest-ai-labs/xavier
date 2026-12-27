//! Bridge between the live `QmdMemory` search backends and the pure
//! `xavier-retrieval` [`HybridRetrievalPipeline`] (Fase C — capability wiring).
//!
//! The pipeline runs 3-way Adaptive RRF (BM25 + dense + AST) and always
//! protects reranking with a `FallbackChain` whose deterministic member is
//! [`LexicalWindowReranker`]. The live search routes (HTTP `/memory/search` and
//! MCP `mem_search` / `mem_context`) go through [`search_pipelined`], so the
//! pipeline cannot be bypassed by any of them.
//!
//! Degradation policy:
//! - no embedder configured -> lexical mode, not degraded;
//! - embedder/vector configured but failed/timed out -> lexical/BM25 fallback,
//!   reported as `degraded = true` with a reason;
//! - primary reranker failed -> `FallbackChain` degrades to the lexical
//!   reranker and reports `degraded = true`;
//! - pipeline/backend error -> returned as `Err` (callers must not answer 200
//!   with silently empty results).

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use xavier_ports::{CapabilityHealth, CircuitBreakerConfig, PortError};
use xavier_retrieval::{
    HybridRetrievalPipeline, LexicalWindowReranker, QueryIntent, RerankerPort, RetrievalCandidate,
    RetrievalConfig, RetrievalResponse,
};

use crate::memory::qmd_memory::{MemoryDocument, QmdMemory, SearchMode};
use crate::memory::schema::MemoryQueryFilters;

/// Deterministic reranker id that must always be present in the live pipeline.
pub const LEXICAL_RERANKER_ID: &str = "lexical-window-deterministic";

static GLOBAL_PIPELINE: LazyLock<Arc<HybridRetrievalPipeline>> = LazyLock::new(|| {
    let config = RetrievalConfig {
        rrf_pool_size: 30,
        // The HTTP/MCP layer owns pagination and its own character budgets.
        // A high ceiling here keeps pipeline packing from silently dropping
        // items before the caller's limit/clearance filters run.
        final_limit: 200,
        snippet_window_chars: 240,
        max_total_chars: 10_000_000,
        ast_seed_top_n: 5,
        ast_max_neighbors: 12,
        ast_boost_factor: 0.18,
    };
    let rerankers: Vec<Arc<dyn RerankerPort>> = vec![Arc::new(LexicalWindowReranker::default())];
    Arc::new(HybridRetrievalPipeline::new(
        config,
        CircuitBreakerConfig::default(),
        rerankers,
    ))
});

/// The process-wide retrieval pipeline shared by search routes and `/health`.
pub fn global_pipeline() -> &'static Arc<HybridRetrievalPipeline> {
    &GLOBAL_PIPELINE
}

/// `/health` snapshot of the retrieval `FallbackChain` (no secret material).
pub fn retrieval_health_snapshot() -> CapabilityHealth {
    global_pipeline().health_snapshot()
}

/// Result metadata surfaced to HTTP/MCP so degradation is observable.
#[derive(Debug, Clone)]
pub struct PipelinedSearch {
    pub docs: Vec<MemoryDocument>,
    pub mode: SearchMode,
    pub degraded: bool,
    pub degraded_reason: Option<String>,
    pub reranker_adapter: String,
    pub intent: QueryIntent,
}

fn embedder_configured() -> bool {
    crate::memory::embedder::EmbeddingClient::is_configured_from_env()
}

/// Runs the pure retrieval pipeline over already-retrieved documents.
///
/// Documents are keyed by id (falling back to a path key) and ranked through
/// Adaptive RRF + the FallbackChain-protected reranker. `hybrid_signal` adds a
/// second (dense) RRF vote for the same ranked candidates when the vector leg
/// contributed; otherwise the dense leg stays empty and the result is pure
/// lexical/BM25.
pub fn rerank_with_pipeline(
    pipeline: &HybridRetrievalPipeline,
    query: &str,
    docs: Vec<MemoryDocument>,
    hybrid_signal: bool,
) -> Result<(Vec<MemoryDocument>, RetrievalResponse), PortError> {
    let mut candidates: HashMap<String, RetrievalCandidate> = HashMap::with_capacity(docs.len());
    let mut docs_by_key: HashMap<String, MemoryDocument> = HashMap::with_capacity(docs.len());
    let mut ranked_ids: Vec<String> = Vec::with_capacity(docs.len());

    for (index, doc) in docs.into_iter().enumerate() {
        let base_key = doc
            .id
            .clone()
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| format!("path:{}", doc.path));
        // A duplicate id in the input must not collapse distinct documents in
        // the candidate map; keep both by suffixing later collisions.
        let key = if candidates.contains_key(&base_key) {
            format!("{base_key}#{index}")
        } else {
            base_key
        };
        let kind = doc
            .metadata
            .get("kind")
            .and_then(|value| value.as_str())
            .unwrap_or("unknown")
            .to_string();
        let updated_at_ms = doc
            .metadata
            .get("updated_at")
            .and_then(|value| value.as_str())
            .and_then(|value| value.parse::<jiff::Timestamp>().ok())
            .map(|ts| ts.as_millisecond().max(0) as u64)
            .unwrap_or(0);
        candidates.insert(
            key.clone(),
            RetrievalCandidate {
                id: key.clone(),
                path: doc.path.clone(),
                kind,
                content: doc.content.clone(),
                dedupe_key: None,
                updated_at_ms,
                symbols: Vec::new(),
            },
        );
        docs_by_key.insert(key.clone(), doc);
        ranked_ids.push(key);
    }

    let dense_ids: &[String] = if hybrid_signal { &ranked_ids } else { &[] };
    let response = pipeline.execute(query, &candidates, &ranked_ids, dense_ids, &[], None)?;

    let ordered_docs = response
        .items
        .iter()
        .filter_map(|item| docs_by_key.get(&item.id).cloned())
        .collect::<Vec<_>>();

    Ok((ordered_docs, response))
}

/// Requested retrieval mode passed by HTTP, MCP, and CLI callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestedSearchMode {
    /// Combined BM25 + dense vector + Adaptive RRF retrieval (default).
    #[default]
    Hybrid,
    /// Lexical BM25-only retrieval (skips embedding/vector leg; not degraded).
    Bm25,
    /// Dense vector cosine similarity retrieval; degrades to BM25 if embeddings are unavailable.
    Semantic,
}

impl RequestedSearchMode {
    /// Parse a user-supplied mode string (`"hybrid"`, `"bm25"`, `"lexical"`, `"semantic"`, `"vector"`).
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "hybrid" => Some(Self::Hybrid),
            "bm25" | "lexical" => Some(Self::Bm25),
            "semantic" | "vector" => Some(Self::Semantic),
            _ => None,
        }
    }

    /// Canonical wire representation (`"hybrid"`, `"bm25"`, or `"semantic"`).
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Hybrid => "hybrid",
            Self::Bm25 => "bm25",
            Self::Semantic => "semantic",
        }
    }

    /// Map to the store-level `HybridSearchMode` used by federated repository stores.
    pub fn to_store_mode(&self) -> crate::memory::store::HybridSearchMode {
        match self {
            Self::Hybrid => crate::memory::store::HybridSearchMode::Both,
            Self::Bm25 => crate::memory::store::HybridSearchMode::Text,
            Self::Semantic => crate::memory::store::HybridSearchMode::Vector,
        }
    }
}

/// Live search entry point shared by HTTP `/memory/search`, `/v1/memories/search`,
/// `/headless/memory/search`, and the MCP memory tools.
pub async fn search_pipelined(
    memory: &QmdMemory,
    query: &str,
    limit: usize,
    filters: Option<&MemoryQueryFilters>,
) -> anyhow::Result<PipelinedSearch> {
    search_pipelined_with_mode(memory, query, limit, filters, RequestedSearchMode::Hybrid).await
}

/// Mode-aware live search entry point executing `hybrid`, `bm25`, or `semantic` retrieval.
pub async fn search_pipelined_with_mode(
    memory: &QmdMemory,
    query: &str,
    limit: usize,
    filters: Option<&MemoryQueryFilters>,
    requested_mode: RequestedSearchMode,
) -> anyhow::Result<PipelinedSearch> {
    // Lazy workspaces load their docs from the persistent store on first use;
    // a store failure is a backend error and must propagate, never look like
    // an empty result set.
    memory.ensure_loaded().await?;

    match requested_mode {
        RequestedSearchMode::Hybrid => {
            let (docs, mode) = memory
                .search_filtered_with_mode(query, limit, filters)
                .await?;
            let hybrid_signal = mode == SearchMode::Hybrid;
            let embedder_was_configured = embedder_configured();
            finish_pipelined_search(
                query,
                docs,
                mode,
                hybrid_signal,
                embedder_was_configured,
                None,
            )
        }
        RequestedSearchMode::Bm25 => {
            let docs = memory.bm25_search(query, limit, filters).await?;
            // Caller explicitly requested lexical BM25: not a degradation even
            // if an embedder happens to be configured.
            finish_pipelined_search(query, docs, SearchMode::Lexical, false, false, None)
        }
        RequestedSearchMode::Semantic => {
            let timeout_ms = std::env::var("XAVIER_EMBEDDING_FALLBACK_BUDGET_MS")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(2000);
            let query_vector = match tokio::time::timeout(
                std::time::Duration::from_millis(timeout_ms),
                crate::memory::qmd::reader::generate_embedding(query),
            )
            .await
            {
                Ok(Ok(v)) if !v.is_empty() => Some(v),
                _ => None,
            };

            if let Some(vec) = query_vector {
                let docs = memory.vsearch_filtered(vec, limit, filters).await?;
                finish_pipelined_search(query, docs, SearchMode::Semantic, true, true, None)
            } else {
                let docs = memory.bm25_search(query, limit, filters).await?;
                finish_pipelined_search(
                    query,
                    docs,
                    SearchMode::Lexical,
                    false,
                    true,
                    Some(
                        "semantic search requested but embedding/vector backend unavailable; degraded to lexical/BM25"
                            .to_string(),
                    ),
                )
            }
        }
    }
}

fn finish_pipelined_search(
    query: &str,
    docs: Vec<MemoryDocument>,
    mode: SearchMode,
    hybrid_signal: bool,
    embedder_was_configured: bool,
    forced_degraded_reason: Option<String>,
) -> anyhow::Result<PipelinedSearch> {
    let (ordered_docs, response) =
        rerank_with_pipeline(global_pipeline(), query, docs, hybrid_signal)
            .map_err(|err| anyhow::anyhow!("hybrid retrieval pipeline failed: {err}"))?;

    let mut degraded = response.degraded;
    let mut degraded_reason = forced_degraded_reason;
    if mode == SearchMode::Lexical && embedder_was_configured {
        degraded = true;
        if degraded_reason.is_none() {
            degraded_reason =
                Some("embedding/vector backend unavailable; degraded to lexical/BM25".to_string());
        }
    }
    if response.degraded {
        degraded = true;
        if degraded_reason.is_none() {
            degraded_reason = Some("reranker degraded to fallback adapter".to_string());
        }
    }

    Ok(PipelinedSearch {
        docs: ordered_docs,
        mode,
        degraded,
        degraded_reason,
        reranker_adapter: response.reranker_adapter,
        intent: response.intent,
    })
}

/// Fallback used by callers (MCP `mem_context`) that enforce an outer timeout:
/// runs the pipeline over the BM25 lexical leg and reports the degradation.
pub async fn search_lexical_fallback(
    memory: &QmdMemory,
    query: &str,
    limit: usize,
    filters: Option<&MemoryQueryFilters>,
    reason: &str,
) -> anyhow::Result<PipelinedSearch> {
    let docs = memory.bm25_search(query, limit, filters).await?;
    finish_pipelined_search(
        query,
        docs,
        SearchMode::Lexical,
        false,
        true,
        Some(reason.to_string()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::qmd_memory::QmdMemory;
    use std::any::Any as StdAny;

    struct FailingStore;

    #[async_trait::async_trait]
    impl crate::memory::store::MemoryStore for FailingStore {
        fn backend(&self) -> crate::memory::store::MemoryBackend {
            crate::memory::store::MemoryBackend::Memory
        }
        fn as_any(&self) -> &dyn StdAny {
            self
        }
        async fn health(&self) -> anyhow::Result<String> {
            anyhow::bail!("store unavailable")
        }
        async fn put(&self, _record: crate::memory::store::MemoryRecord) -> anyhow::Result<()> {
            anyhow::bail!("store unavailable")
        }
        async fn get(
            &self,
            _workspace_id: &str,
            _id_or_path: &str,
        ) -> anyhow::Result<Option<crate::memory::store::MemoryRecord>> {
            anyhow::bail!("store unavailable")
        }
        async fn update(&self, _record: crate::memory::store::MemoryRecord) -> anyhow::Result<()> {
            anyhow::bail!("store unavailable")
        }
        async fn delete(
            &self,
            _workspace_id: &str,
            _id_or_path: &str,
        ) -> anyhow::Result<Option<crate::memory::store::MemoryRecord>> {
            anyhow::bail!("store unavailable")
        }
        async fn list(
            &self,
            _workspace_id: &str,
        ) -> anyhow::Result<Vec<crate::memory::store::MemoryRecord>> {
            anyhow::bail!("store unavailable")
        }
        async fn search(
            &self,
            _workspace_id: &str,
            _query: &str,
            _filters: Option<&MemoryQueryFilters>,
        ) -> anyhow::Result<Vec<crate::memory::store::MemoryRecord>> {
            anyhow::bail!("store unavailable")
        }
        async fn load_workspace_state(
            &self,
            _workspace_id: &str,
        ) -> anyhow::Result<crate::memory::store::DurableWorkspaceState> {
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

    fn doc(id: &str, path: &str, content: &str) -> MemoryDocument {
        MemoryDocument {
            id: Some(id.to_string()),
            path: path.to_string(),
            content: content.to_string(),
            metadata: serde_json::json!({"kind": "document"}),
            ..Default::default()
        }
    }

    #[test]
    fn fasec_global_pipeline_always_has_lexical_reranker_active() {
        let health = retrieval_health_snapshot();
        assert_eq!(health.port_name, "retrieval_reranker");
        assert_eq!(
            health.active_adapter.as_deref(),
            Some(LEXICAL_RERANKER_ID),
            "LexicalWindowReranker must be always active: {health:?}"
        );
        assert!(
            health
                .adapters
                .iter()
                .any(|adapter| adapter.adapter_id == LEXICAL_RERANKER_ID),
            "lexical reranker missing from chain: {health:?}"
        );
    }

    #[test]
    fn fasec_lexical_window_reranker_reorders_pipeline_results() {
        // `doc-partial` is ranked first in the BM25 leg, but `doc-full` contains
        // every query term + the exact phrase, so the always-on lexical reranker
        // must move it to the top.
        let docs = vec![
            doc("doc-partial", "notes/partial.md", "alpha only"),
            doc(
                "doc-full",
                "notes/full.md",
                "alpha beta gamma exact phrase match",
            ),
        ];
        let (ordered, response) =
            rerank_with_pipeline(global_pipeline(), "alpha beta gamma", docs, false)
                .expect("pipeline must succeed");
        assert_eq!(response.reranker_adapter, LEXICAL_RERANKER_ID);
        assert_eq!(
            ordered.first().map(|d| d.id.as_deref()),
            Some(Some("doc-full")),
            "reranker should promote the exact-phrase candidate"
        );
        assert_eq!(ordered.len(), 2);
    }

    #[tokio::test]
    async fn fasec_search_pipelined_reports_lexical_without_embedder_as_not_degraded() {
        let _env = crate::settings::tests::TempEnv::new();
        for key in [
            "XAVIER_EMBEDDING_PROVIDER_MODE",
            "XAVIER_EMBED_PROVIDER",
            "XAVIER_EMBEDDER",
            "XAVIER_EMBEDDING_URL",
            "XAVIER_EMBEDDING_LOCAL_URL",
            "XAVIER_OLLAMA_URL",
            "XAVIER_OLLAMA_MODEL",
            "XAVIER_EMBEDDING_MODEL",
        ] {
            std::env::remove_var(key);
        }
        // The default config falls back to a local Ollama endpoint, so an
        // explicitly disabled embedder is the honest "not configured" state.
        std::env::set_var("XAVIER_EMBEDDER", "disabled");
        let memory = QmdMemory::new(Arc::new(tokio::sync::RwLock::new(vec![doc(
            "d1",
            "notes/one.md",
            "alpha beta gamma runtime",
        )])));
        let result = search_pipelined(&memory, "alpha beta gamma", 5, None)
            .await
            .expect("lexical search works");
        assert_eq!(result.mode, SearchMode::Lexical);
        assert!(!result.degraded);
        assert_eq!(result.reranker_adapter, LEXICAL_RERANKER_ID);
        assert_eq!(result.docs.len(), 1);
        assert_eq!(result.docs[0].id.as_deref(), Some("d1"));
    }

    #[test]
    fn disabled_embedder_is_not_configured_even_with_an_endpoint_url() {
        let _env = crate::settings::tests::TempEnv::new();
        std::env::set_var("XAVIER_EMBEDDER", "disabled");
        std::env::set_var("XAVIER_EMBEDDING_URL", "http://127.0.0.1:0/v1/embeddings");
        assert!(!embedder_configured());
    }

    #[tokio::test]
    async fn fasec_search_pipelined_reports_degradation_when_configured_embedder_is_unavailable() {
        let _env = crate::settings::tests::TempEnv::new();
        for key in [
            "XAVIER_EMBEDDING_PROVIDER_MODE",
            "XAVIER_EMBED_PROVIDER",
            "XAVIER_EMBEDDER",
            "XAVIER_EMBEDDING_URL",
            "XAVIER_EMBEDDING_LOCAL_URL",
            "XAVIER_OLLAMA_URL",
            "XAVIER_OLLAMA_MODEL",
            "XAVIER_EMBEDDING_MODEL",
            "XAVIER_EMBEDDING_FALLBACK_BUDGET_MS",
            "OPENAI_API_KEY",
            "XAVIER_EMBEDDING_API_KEY",
        ] {
            std::env::remove_var(key);
        }
        // Point the embedder at a closed loopback port and keep the budget tiny
        // so the test is fast; the pipeline must fall back to lexical/BM25 and
        // report degradation instead of hanging or returning empty.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        drop(listener);
        let base = format!("http://{addr}");
        std::env::set_var("XAVIER_EMBEDDER", "ollama");
        std::env::set_var("XAVIER_OLLAMA_URL", format!("{base}/api/embed"));
        std::env::set_var("XAVIER_OLLAMA_MODEL", "test-embed");
        std::env::set_var("XAVIER_OLLAMA_DIMS", "8");
        std::env::set_var("_XAVIER_TEST_OLLAMA_PROBE_URL", format!("{base}/v1/models"));
        std::env::set_var("XAVIER_EMBEDDING_FALLBACK_BUDGET_MS", "150");

        let memory = QmdMemory::new(Arc::new(tokio::sync::RwLock::new(vec![doc(
            "d1",
            "notes/one.md",
            "alpha beta gamma runtime",
        )])));
        let result = search_pipelined(&memory, "alpha beta gamma", 5, None)
            .await
            .expect("embedder failure must degrade, not error");
        std::env::remove_var("_XAVIER_TEST_OLLAMA_PROBE_URL");
        assert_eq!(result.mode, SearchMode::Lexical);
        assert!(result.degraded, "degradation must be reported");
        assert!(result
            .degraded_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("lexical/BM25")));
        assert_eq!(result.docs.len(), 1);
        assert_eq!(result.reranker_adapter, LEXICAL_RERANKER_ID);
    }

    #[tokio::test]
    async fn fasec_backend_error_propagates_instead_of_silent_empty_results() {
        let memory = QmdMemory::new_lazy("ws");
        memory.set_store(Arc::new(FailingStore)).await;
        let err = search_pipelined(&memory, "alpha", 5, None)
            .await
            .expect_err("a backend load failure must propagate as an error");
        assert!(
            err.to_string().contains("store unavailable"),
            "unexpected error: {err}"
        );

        let engine = crate::memory::query_engine::MemoryQueryEngine::new();
        let query = crate::memory::query_engine::SearchQuery {
            query: "alpha".to_string(),
            limit: 5,
            ..Default::default()
        };
        assert!(
            engine.search(&memory, query).await.is_err(),
            "the query engine must not mask a backend error as Ok(empty)"
        );
    }
}
