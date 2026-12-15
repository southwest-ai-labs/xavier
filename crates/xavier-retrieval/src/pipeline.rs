use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use xavier_ports::{
    CapabilityHealth, CircuitBreakerConfig, FallbackChain, FallbackPolicy, NamedAdapter, PortError,
};

use crate::ast_expand::{apply_ast_structural_boost, AstNeighbor, CodeGraphLookupPort};
use crate::reranker::{extract_query_window, RerankerPort};
use crate::rrf::{fuse_three_way_rrf, QueryIntent, RetrievalCandidate};

/// Thin wrapper allowing `Arc<dyn RerankerPort>` inside `FallbackChain<A>`.
pub struct BoxedRerankerAdapter {
    inner: Arc<dyn RerankerPort>,
}

impl BoxedRerankerAdapter {
    pub fn new(inner: Arc<dyn RerankerPort>) -> Self {
        Self { inner }
    }
}

impl NamedAdapter for BoxedRerankerAdapter {
    fn adapter_id(&self) -> &str {
        self.inner.adapter_id()
    }

    fn security_tier(&self) -> u8 {
        self.inner.security_tier()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetrievalConfig {
    pub rrf_pool_size: usize,
    pub final_limit: usize,
    pub snippet_window_chars: usize,
    pub max_total_chars: usize,
    pub ast_seed_top_n: usize,
    pub ast_max_neighbors: usize,
    pub ast_boost_factor: f64,
}

impl Default for RetrievalConfig {
    fn default() -> Self {
        Self {
            rrf_pool_size: 30,
            final_limit: 5,
            snippet_window_chars: 240,
            max_total_chars: 4_000,
            ast_seed_top_n: 5,
            ast_max_neighbors: 12,
            ast_boost_factor: 0.18,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackedContextItem {
    pub id: String,
    pub path: String,
    pub kind: String,
    pub score: f64,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetrievalResponse {
    pub intent: QueryIntent,
    pub reranker_adapter: String,
    pub degraded: bool,
    pub total_chars: usize,
    pub truncated: bool,
    pub items: Vec<PackedContextItem>,
    pub unhydrated_ast_neighbors: Vec<AstNeighbor>,
}

/// Complete 3-way hybrid retrieval orchestrator with FallbackChain-protected reranking.
pub struct HybridRetrievalPipeline {
    config: RetrievalConfig,
    reranker_chain: FallbackChain<BoxedRerankerAdapter>,
}

impl HybridRetrievalPipeline {
    pub fn new(
        config: RetrievalConfig,
        cb_config: CircuitBreakerConfig,
        rerankers: Vec<Arc<dyn RerankerPort>>,
    ) -> Self {
        let wrapped = rerankers
            .into_iter()
            .map(BoxedRerankerAdapter::new)
            .collect();
        Self {
            config,
            reranker_chain: FallbackChain::new(
                "retrieval_reranker",
                FallbackPolicy::Ordered,
                cb_config,
                wrapped,
            ),
        }
    }

    pub fn health_snapshot(&self) -> CapabilityHealth {
        self.reranker_chain.health_snapshot()
    }

    pub fn set_reranker_enabled(&self, adapter_id: &str, enabled: bool) -> bool {
        self.reranker_chain.set_adapter_enabled(adapter_id, enabled)
    }

    pub fn execute(
        &self,
        query: &str,
        candidates: &HashMap<String, RetrievalCandidate>,
        bm25_ranked_ids: &[String],
        dense_ranked_ids: &[String],
        ast_ranked_ids: &[String],
        code_graph: Option<&dyn CodeGraphLookupPort>,
    ) -> Result<RetrievalResponse, PortError> {
        let (intent, mut pool) = fuse_three_way_rrf(
            query,
            candidates,
            bm25_ranked_ids,
            dense_ranked_ids,
            ast_ranked_ids,
            self.config.rrf_pool_size,
        );

        let unhydrated_ast_neighbors = if let Some(graph) = code_graph {
            apply_ast_structural_boost(
                &mut pool,
                graph,
                self.config.ast_seed_top_n,
                self.config.ast_max_neighbors,
                self.config.ast_boost_factor,
            )
        } else {
            Vec::new()
        };

        let rerank_outcome = self
            .reranker_chain
            .execute(|adapter| adapter.inner.rerank(query, &pool))?;

        let score_map: HashMap<String, f64> = rerank_outcome.value.into_iter().collect();
        pool.sort_by(|a, b| {
            let sa = score_map
                .get(&a.candidate.id)
                .copied()
                .unwrap_or(a.fused_score);
            let sb = score_map
                .get(&b.candidate.id)
                .copied()
                .unwrap_or(b.fused_score);
            sb.total_cmp(&sa)
                .then_with(|| a.candidate.id.cmp(&b.candidate.id))
        });

        let mut items = Vec::new();
        let mut total_chars = 0usize;
        let mut truncated = false;

        for hit in pool.into_iter().take(self.config.final_limit) {
            let score = score_map
                .get(&hit.candidate.id)
                .copied()
                .unwrap_or(hit.fused_score);
            let snippet = extract_query_window(
                &hit.candidate.content,
                query,
                self.config.snippet_window_chars,
            );
            let item_chars = snippet.chars().count();
            if total_chars + item_chars > self.config.max_total_chars && !items.is_empty() {
                truncated = true;
                break;
            }
            total_chars += item_chars;
            items.push(PackedContextItem {
                id: hit.candidate.id,
                path: hit.candidate.path,
                kind: hit.candidate.kind,
                score,
                snippet,
            });
        }

        Ok(RetrievalResponse {
            intent,
            reranker_adapter: rerank_outcome.adapter_id,
            degraded: rerank_outcome.degraded,
            total_chars,
            truncated,
            items,
            unhydrated_ast_neighbors,
        })
    }
}
