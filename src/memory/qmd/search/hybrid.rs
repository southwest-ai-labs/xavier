//! Hybrid search combining keyword (lexical) and vector retrieval.
//!
//! Uses reciprocal rank fusion (RRF) to merge keyword and vector results,
//! plus multi-hop context expansion and re-ranking.

use std::collections::HashMap;

use anyhow::Result;
use autometrics::autometrics;

use crate::memory::qmd_memory::config::*;
use crate::memory::qmd_memory::query_builder;
use crate::memory::qmd_memory::query_builder::{extract_candidate_terms_internal, normalize_query};
use crate::memory::qmd_memory::types::MemoryDocument;
use crate::memory::qmd_memory::utils::*;
use crate::memory::qmd_memory::QmdMemory;
use crate::memory::schema::MemoryQueryFilters;

use super::scoring::contextual_boost;
use super::vector::{vsearch, vsearch_filtered};

/// A single fused search candidate.
///
/// `fused` is the rank score used for ordering; `relevance` is the
/// normalized direct-query match strength in [0,1] used for the relevance
/// floor (multi-hop context-expansion documents carry `0.0`: the query
/// never matched them directly, they only boost already-seen documents).
#[derive(Debug, Clone)]
pub struct ScoredCandidate {
    pub fused: f32,
    pub relevance: f32,
    pub doc: MemoryDocument,
}

/// Test-only delay injected before the direct lexical pass (ms).
#[cfg(test)]
pub(crate) static TEST_DIRECT_PASS_DELAY_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Test-only: set when the multi-hop stage was admitted by the deadline.
#[cfg(test)]
pub(crate) static TEST_MULTI_HOP_RAN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Which retrieval leg produced a ranked document list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetrievalLeg {
    Lexical,
    Vector,
}

/// Hybrid search with variant expansion, multi-hop context, and RRF re-ranking.
///
/// Thin wrapper over [`search_hybrid_optimized_with_mode`] that drops the
/// `vector_used` flag, kept for the many call sites that only need the
/// documents. Prefer the `_with_mode` variant when the caller wants to
/// surface "hybrid" vs "lexical-only" degradation to a client/response.
#[autometrics]
pub async fn search_hybrid_optimized(
    memory: &QmdMemory,
    query_text: &str,
    limit: usize,
    filters: Option<&MemoryQueryFilters>,
) -> Result<Vec<MemoryDocument>> {
    search_hybrid_optimized_with_mode(memory, query_text, limit, filters)
        .await
        .map(|(docs, _vector_used)| docs)
}

/// Same as [`search_hybrid_optimized`] but also reports whether the vector
/// (embedding) signal actually contributed to the result set. `false` means
/// the result is lexical/FTS-only, either because no embedder is configured
/// or because the embedding call failed/timed out and search degraded
/// gracefully instead of hanging.
#[autometrics]
pub async fn search_hybrid_optimized_with_mode(
    memory: &QmdMemory,
    query_text: &str,
    limit: usize,
    filters: Option<&MemoryQueryFilters>,
) -> Result<(Vec<MemoryDocument>, bool)> {
    search_hybrid_optimized_with_mode_impl(memory, query_text, limit, filters, true).await
}

/// Internal variant used by [`crate::memory::hybrid_retrieval::search_pipelined`], where the
/// downstream reranker applies the lifecycle penalty once so documents are never penalized twice.
pub(crate) async fn search_hybrid_optimized_with_mode_unpenalized(
    memory: &QmdMemory,
    query_text: &str,
    limit: usize,
    filters: Option<&MemoryQueryFilters>,
) -> Result<(Vec<MemoryDocument>, bool)> {
    search_hybrid_optimized_with_mode_impl(memory, query_text, limit, filters, false).await
}

async fn search_hybrid_optimized_with_mode_impl(
    memory: &QmdMemory,
    query_text: &str,
    limit: usize,
    filters: Option<&MemoryQueryFilters>,
    apply_lifecycle_penalty: bool,
) -> Result<(Vec<MemoryDocument>, bool)> {
    let deadline_ms = std::env::var("XAVIER_SEARCH_DEADLINE_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(2000);
    let expansion_budget_ms = std::env::var("XAVIER_SEARCH_EXPANSION_BUDGET_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(250);
    let expansion_budget = std::time::Duration::from_millis(expansion_budget_ms);
    let total_budget = std::time::Duration::from_millis(deadline_ms);
    let query_bundle = query_builder::build_query_bundle_internal(query_text);
    let mut candidate_scores: HashMap<String, ScoredCandidate> = HashMap::new();
    let mut vector_used = false;

    // The direct lexical pass (variant 0) is mandatory and never budgeted:
    // the clocks for optional stages start only after it returns.
    if let Some(direct_query) = query_bundle.variants.first() {
        #[cfg(test)]
        {
            let delay = TEST_DIRECT_PASS_DELAY_MS.load(std::sync::atomic::Ordering::SeqCst);
            if delay > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
            }
        }
        let cache_hit = memory
            .search_with_cache_filtered(direct_query, limit.max(3), filters)
            .await?;
        merge_ranked_candidates(
            &mut candidate_scores,
            cache_hit.documents,
            direct_query,
            query_bundle.weight_for(direct_query) * KEYWORD_WEIGHT,
            RetrievalLeg::Lexical,
        );
    }

    let deadline = tokio::time::Instant::now() + total_budget;
    let variants_deadline = deadline.min(tokio::time::Instant::now() + expansion_budget);

    // Additional variants share the optional-work budget.
    for (index, expanded_query) in query_bundle.variants.iter().enumerate().skip(1) {
        if tokio::time::Instant::now() >= variants_deadline {
            tracing::debug!(
                stage = "variants",
                skipped_from = index,
                budget_ms = expansion_budget_ms,
                "hybrid search: remaining variants dropped by budget"
            );
            break;
        }
        let retrieval = memory.search_with_cache_filtered(expanded_query, limit.max(3), filters);
        let cache_hit = match tokio::time::timeout_at(variants_deadline, retrieval).await {
            Ok(result) => result?,
            Err(_) => {
                tracing::debug!(
                    stage = "variants",
                    variant_index = index,
                    budget_ms = expansion_budget_ms,
                    "hybrid search: variant timed out, dropped by budget"
                );
                break;
            }
        };
        merge_ranked_candidates(
            &mut candidate_scores,
            cache_hit.documents,
            expanded_query,
            query_bundle.weight_for(expanded_query) * KEYWORD_WEIGHT,
            RetrievalLeg::Lexical,
        );
    }

    // 2. Vector retrieval (when embedder is configured). Bounded by a short,
    // configurable fallback budget (`XAVIER_EMBEDDING_FALLBACK_BUDGET_MS`,
    // default 2s): on a fresh install with an unreachable embedding
    // endpoint, `generate_embedding` alone can retry for 10s+ internally.
    // Without this outer timeout that unbounded wait used to make
    // `mem_search`/`memory_search` hang well past client/middleware
    // timeouts instead of degrading to the lexical results already
    // gathered above.
    if tokio::time::Instant::now() < deadline
        && (crate::memory::embedder::EmbeddingClient::is_configured_from_env()
            || std::env::var("XAVIER_EMBEDDING_URL").is_ok())
    {
        let embed_budget = crate::memory::embedder::embedding_fallback_budget()
            .min(deadline.saturating_duration_since(tokio::time::Instant::now()));
        match tokio::time::timeout(
            embed_budget,
            crate::memory::qmd_memory::reader::generate_embedding(&query_bundle.normalized_query),
        )
        .await
        {
            Ok(Ok(vector)) if !vector.is_empty() => {
                match tokio::time::timeout_at(
                    deadline,
                    vsearch_filtered(memory, vector, limit.max(5), filters),
                )
                .await
                {
                    Ok(Ok(filtered_hits)) => {
                        vector_used = true;
                        merge_ranked_candidates(
                            &mut candidate_scores,
                            filtered_hits,
                            &query_bundle.normalized_query,
                            SEMANTIC_WEIGHT,
                            RetrievalLeg::Vector,
                        );
                    }
                    Ok(Err(error)) => {
                        tracing::warn!(
                            stage = "vector_search",
                            error = %error,
                            "hybrid search: vector search failed, degrading to lexical-only"
                        );
                    }
                    Err(_) => {
                        tracing::warn!(
                            stage = "vector_search",
                            "hybrid search: vector search hit the deadline, dropped by budget"
                        );
                    }
                }
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                tracing::warn!(
                    stage = "vector_embedding",
                    error = %error,
                    "hybrid search: embedding generation failed, degrading to lexical-only"
                );
            }
            Err(_) => {
                tracing::warn!(
                    stage = "vector_embedding",
                    budget_ms = embed_budget.as_millis() as u64,
                    "hybrid search: embedding generation timed out, degrading to lexical-only"
                );
            }
        }
    }

    if candidate_scores.is_empty() {
        return Ok((Vec::new(), vector_used));
    }

    let mut candidates: Vec<ScoredCandidate> = candidate_scores.values().cloned().collect();
    candidates.sort_by(|left, right| {
        right
            .fused
            .partial_cmp(&left.fused)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.doc.path.cmp(&right.doc.path))
    });

    let seed_docs: Vec<MemoryDocument> = candidates
        .iter()
        .take(limit.max(3))
        .map(|candidate| candidate.doc.clone())
        .collect();

    let multi_hop_docs = if tokio::time::Instant::now() < deadline {
        // multi_hop_context honours the deadline itself and returns the
        // partial expansion gathered so far.
        #[cfg(test)]
        TEST_MULTI_HOP_RAN.store(true, std::sync::atomic::Ordering::SeqCst);
        let hop_deadline = deadline.min(tokio::time::Instant::now() + expansion_budget);
        memory
            .multi_hop_context(query_text, &seed_docs, filters, hop_deadline)
            .await
    } else {
        tracing::debug!(
            stage = "multi_hop",
            "hybrid search: multi-hop skipped, deadline already reached"
        );
        Vec::new()
    };

    for doc in multi_hop_docs {
        let score = contextual_boost(&query_bundle.normalized_query, &doc, 0.45);
        candidate_scores
            .entry(doc.id.clone().unwrap_or_else(|| doc.path.clone()))
            .and_modify(|entry| entry.fused += score)
            .or_insert(ScoredCandidate {
                fused: score,
                // The query never matched this document directly: it is
                // context expansion, so it must not pass the relevance floor.
                relevance: 0.0,
                doc,
            });
    }

    let penalties =
        apply_lifecycle_penalty.then(crate::retrieval::scoring::LifecyclePenalties::from_env);
    let reranked =
        rank_candidates_with_penalties(candidate_scores.into_values().collect(), limit, penalties);

    Ok((
        reranked
            .into_iter()
            .take(limit)
            .map(|candidate| {
                let mut doc = candidate.doc;
                doc.score = candidate.fused;
                doc
            })
            .collect(),
        vector_used,
    ))
}

/// Merge ranked candidates using RRF + contextual boost + temporal decay.
///
/// `signal` is the rank constant (`1/(RRF_K+rank+1)`) for the [`RetrievalLeg::Lexical`]
/// leg — FTS yields an honest rank but no calibrated score — and the real
/// cosine similarity already stored in `doc.score` by `vsearch` (normalized
/// to [0,1]) for the [`RetrievalLeg::Vector`] leg.
pub fn merge_ranked_candidates(
    candidate_scores: &mut HashMap<String, ScoredCandidate>,
    documents: Vec<MemoryDocument>,
    query: &str,
    query_weight: f32,
    leg: RetrievalLeg,
) {
    let half_life_days = std::env::var("XAVIER_TEMPORAL_HALF_LIFE_DAYS")
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .unwrap_or(30.0);

    for (rank, doc) in documents.into_iter().enumerate() {
        let key = doc.id.clone().unwrap_or_else(|| doc.path.clone());
        let rrf_score = 1.0 / (RRF_K + (rank as f32) + 1.0);
        let signal = match leg {
            RetrievalLeg::Lexical => rrf_score,
            RetrievalLeg::Vector => doc.score.clamp(0.0, 1.0),
        };
        // A lexical hit is a direct match: full relevance, so the floor can
        // never drop it (its rank constant is far below MIN_RELEVANCE_SCORE).
        let relevance = match leg {
            RetrievalLeg::Lexical => 1.0,
            RetrievalLeg::Vector => signal,
        };
        let rerank = contextual_boost(query, &doc, query_weight);
        let created_at = doc
            .metadata
            .get("created_at")
            .or_else(|| doc.metadata.get("timestamp"))
            .or_else(|| doc.metadata.get("updated_at"))
            .and_then(|v| v.as_str());
        let decay = if is_locomo_document(&doc.path, &doc.metadata) {
            1.0
        } else {
            super::scoring::temporal_decay_multiplier(created_at, half_life_days)
        };
        let combined = ((signal * query_weight) + rerank) * decay;
        candidate_scores
            .entry(key)
            .and_modify(|entry| {
                entry.fused += combined;
                entry.relevance = entry.relevance.max(relevance);
            })
            .or_insert(ScoredCandidate {
                fused: combined,
                relevance,
                doc,
            });
    }
}

/// The single place that orders fused candidates: sort by `fused` desc,
/// then `relevance` desc, then `doc.path` asc (deterministic); cap at
pub fn compute_dynamic_decay_multiplier(doc: &MemoryDocument, now: jiff::Timestamp) -> f32 {
    let timestamp_str = doc
        .metadata
        .get("last_modified")
        .or_else(|| doc.metadata.get("updated_at"))
        .or_else(|| doc.metadata.get("created_at"))
        .and_then(|v| v.as_str());

    let age_days = if let Some(ts) = timestamp_str {
        if let Ok(parsed) = ts.parse::<jiff::Timestamp>() {
            (now.duration_since(parsed).as_secs_f64().max(0.0) / 86400.0) as f32
        } else {
            30.0
        }
    } else {
        30.0
    };

    // Recency boost: items touched in the last 24h-72h get up to +50% boost
    let recency_boost = (1.0 / (1.0 + age_days / 3.0)).clamp(0.0, 1.0);

    // Age penalty: items idle for >30 days get dampening
    let age_penalty = (age_days / 60.0).clamp(0.0, 1.0);

    // Dynamic multiplier bounded between 0.3x (hard floor) and 1.5x (ceiling)
    (1.0 + 0.5 * recency_boost - 0.7 * age_penalty).clamp(0.3, 1.5)
}

/// `MAX_RERANK_CANDIDATES`; drop anything below the relevance floor unless
/// the floor would empty a non-empty list (then it is not applied).
///
/// Sorting before truncating is the point: truncating first drops the best
/// document whenever it is not among the first values of a HashMap
/// iteration.
pub fn rank_candidates(candidates: Vec<ScoredCandidate>, limit: usize) -> Vec<ScoredCandidate> {
    let penalties = crate::retrieval::scoring::LifecyclePenalties::from_env();
    rank_candidates_with_penalties(candidates, limit, Some(penalties))
}

fn rank_candidates_with_penalties(
    mut candidates: Vec<ScoredCandidate>,
    limit: usize,
    penalties: Option<crate::retrieval::scoring::LifecyclePenalties>,
) -> Vec<ScoredCandidate> {
    let now = jiff::Timestamp::now();
    for candidate in candidates.iter_mut() {
        let decay = compute_dynamic_decay_multiplier(&candidate.doc, now);
        let lifecycle = penalties
            .map(|p| p.penalty_for_doc(&candidate.doc))
            .unwrap_or(1.0);
        candidate.fused *= decay * lifecycle;
    }
    candidates.sort_by(|left, right| {
        right
            .fused
            .partial_cmp(&left.fused)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                right
                    .relevance
                    .partial_cmp(&left.relevance)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| left.doc.path.cmp(&right.doc.path))
    });
    candidates.truncate(MAX_RERANK_CANDIDATES.max(limit));
    if candidates.is_empty() {
        return candidates;
    }
    let kept: Vec<ScoredCandidate> = candidates
        .iter()
        .filter(|candidate| candidate.relevance >= MIN_RELEVANCE_SCORE)
        .cloned()
        .collect();
    if kept.is_empty() {
        candidates
    } else {
        kept
    }
}

/// Hybrid search combining keyword BM25 and vector cosine similarity via RRF.
pub async fn query_with_hybrid_search(
    memory: &QmdMemory,
    query_text: &str,
    query_vector: Vec<f32>,
    limit: usize,
) -> Result<Vec<MemoryDocument>> {
    let mut scores: HashMap<String, ScoredCandidate> = HashMap::new();

    let keyword_hits = memory
        .search_with_cache_filtered(query_text, limit * 3, None)
        .await?;
    for (rank, doc) in keyword_hits.documents.into_iter().enumerate() {
        let key = doc
            .id
            .clone()
            .unwrap_or_else(|| format!("path:{}", doc.path));
        let signal = 1.0 / (RRF_K + rank as f32 + 1.0);
        let fused = signal * KEYWORD_WEIGHT;
        scores
            .entry(key)
            .and_modify(|entry: &mut ScoredCandidate| {
                entry.fused += fused;
                entry.relevance = entry.relevance.max(signal);
            })
            .or_insert(ScoredCandidate {
                fused,
                relevance: signal,
                doc,
            });
    }

    let vector_hits = vsearch(memory, query_vector, limit * 3).await?;
    for doc in vector_hits.into_iter() {
        let key = doc
            .id
            .clone()
            .unwrap_or_else(|| format!("path:{}", doc.path));
        // The real cosine similarity (`vsearch` normalizes it to [0,1]),
        // not the rank constant: a top-ranked vector hit with similarity
        // 1.0 must outweigh a top-ranked lexical hit (0.7/61 vs 0.3/61
        // under rank-only fusion buried the vector leg).
        let signal = doc.score.clamp(0.0, 1.0);
        let fused = signal * SEMANTIC_WEIGHT;
        scores
            .entry(key)
            .and_modify(|entry: &mut ScoredCandidate| {
                entry.fused += fused;
                entry.relevance = entry.relevance.max(signal);
            })
            .or_insert(ScoredCandidate {
                fused,
                relevance: signal,
                doc,
            });
    }

    // NOTE: deliberately no relevance floor here (unlike `rank_candidates`).
    // This entry point has no multi-hop context-expansion leg, so every
    // candidate matched the query directly through at least one leg; the
    // floor exists to drop expansion noise, and a rank-based lexical
    // relevance (max 1/(RRF_K+1)) can never clear it, so flooring would
    // discard genuine direct matches whenever any vector hit survives.
    let mut fused: Vec<ScoredCandidate> = scores.into_values().collect();
    let now = jiff::Timestamp::now();
    let penalties = crate::retrieval::scoring::LifecyclePenalties::from_env();
    for candidate in fused.iter_mut() {
        let decay = compute_dynamic_decay_multiplier(&candidate.doc, now);
        let lifecycle = penalties.penalty_for_doc(&candidate.doc);
        candidate.fused *= decay * lifecycle;
    }
    fused.sort_by(|left, right| {
        right
            .fused
            .partial_cmp(&left.fused)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                right
                    .relevance
                    .partial_cmp(&left.relevance)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| left.doc.path.cmp(&right.doc.path))
    });
    fused.truncate(MAX_RERANK_CANDIDATES.max(limit));

    Ok(fused
        .into_iter()
        .map(|candidate| {
            let mut doc = candidate.doc;
            doc.score = candidate.fused;
            doc
        })
        .take(limit)
        .collect())
}

/// Filtered search combining keyword and vector results.
pub async fn query_filtered(
    memory: &QmdMemory,
    query_text: &str,
    query_vector: Vec<f32>,
    limit: usize,
    filters: Option<&MemoryQueryFilters>,
) -> Result<Vec<MemoryDocument>> {
    query_filtered_with_vector_results(memory, query_text, query_vector, limit, filters, None).await
}

/// Internal filtered search combining keyword and vector results, optionally reusing
/// precomputed vector hits to avoid scanning the corpus twice for the same query vector.
pub(super) async fn query_filtered_with_vector_results(
    memory: &QmdMemory,
    query_text: &str,
    query_vector: Vec<f32>,
    limit: usize,
    filters: Option<&MemoryQueryFilters>,
    precomputed_vector_results: Option<Vec<MemoryDocument>>,
) -> Result<Vec<MemoryDocument>> {
    let mut keyword_results = memory
        .search_with_cache_filtered(query_text, limit, filters)
        .await?
        .documents;

    let locomo_only = !keyword_results.is_empty()
        && keyword_results
            .iter()
            .all(|doc| is_locomo_document(&doc.path, &doc.metadata));

    let mut expanded_terms = Vec::new();
    let expansion_seed = if locomo_only {
        keyword_results
            .iter()
            .find(|doc| {
                doc.metadata.get("category").and_then(|v| v.as_str()) != Some("session_summary")
            })
            .or_else(|| keyword_results.first())
    } else {
        keyword_results.first()
    };

    if let Some(top_doc) = expansion_seed {
        let query_lower = query_text.to_lowercase();
        for w in top_doc.content.split_whitespace() {
            let w_clean = w
                .trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase();
            if w_clean.len() >= 3 && !query_lower.contains(&w_clean) {
                expanded_terms.push(w_clean);
            }
        }
        expanded_terms.truncate(5);
    }

    for entity in expanded_terms {
        if let Ok(expanded) = memory.search_with_cache_filtered(&entity, 2, filters).await {
            for doc in expanded.documents {
                if keyword_results.len() > 1 {
                    keyword_results.insert(1, doc);
                } else {
                    keyword_results.push(doc);
                }
            }
        }
    }

    let mut seen = std::collections::HashSet::new();
    keyword_results.retain(|doc| {
        let key = doc.id.clone().unwrap_or_else(|| doc.path.clone());
        seen.insert(key)
    });

    let vector_results = if query_vector.is_empty() {
        Vec::new()
    } else if let Some(mut precomputed) = precomputed_vector_results {
        precomputed.truncate(limit);
        precomputed
    } else {
        vsearch_filtered(memory, query_vector.clone(), limit, filters)
            .await
            .unwrap_or_default()
    };

    if vector_results.is_empty() {
        if keyword_results.is_empty() {
            // Diagnostic: both stages missed. Log what the query looked like
            // against the live index so empty-search reports are actionable
            // (lexical miss vs vector miss vs over-filtering).
            let indexed_docs = memory.docs.read().await.len();
            tracing::debug!(
                query = %query_text,
                limit = limit,
                indexed_docs = indexed_docs,
                query_vector_empty = query_vector.is_empty(),
                has_filters = filters.is_some(),
                "hybrid search produced zero candidates"
            );
        }
        return Ok(keyword_results.into_iter().take(limit).collect());
    }

    let mut scores: HashMap<String, (f32, MemoryDocument)> = HashMap::new();

    for (rank, doc) in keyword_results.into_iter().enumerate() {
        let key = doc
            .id
            .clone()
            .unwrap_or_else(|| format!("path:{}", doc.path));
        let rrf_score = 1.0 / (RRF_K + rank as f32 + 1.0);
        scores.insert(key, (rrf_score * KEYWORD_WEIGHT, doc));
    }

    for (rank, doc) in vector_results.into_iter().enumerate() {
        let key = doc
            .id
            .clone()
            .unwrap_or_else(|| format!("path:{}", doc.path));
        let rrf_score = 1.0 / (RRF_K + rank as f32 + 1.0);
        if let Some((existing, _)) = scores.get_mut(&key) {
            *existing += rrf_score * SEMANTIC_WEIGHT;
        } else {
            scores.insert(key, (rrf_score * SEMANTIC_WEIGHT, doc));
        }
    }

    let mut fused: Vec<(f32, MemoryDocument)> = scores.into_values().collect();
    fused.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

    Ok(fused
        .into_iter()
        .map(|(score, mut d)| {
            d.score = score;
            d
        })
        .take(limit)
        .collect())
}

/// BM25-style lexical search over all documents.
pub async fn bm25_search(
    memory: &QmdMemory,
    query: &str,
    limit: usize,
) -> Result<Vec<MemoryDocument>> {
    memory.ensure_loaded().await?;
    let normalized = normalize_query(query);
    let docs = memory.docs.read().await;
    let lq = super::scoring::LexicalQuery::new(&normalized);

    let mut scores: Vec<(f32, MemoryDocument)> = docs
        .iter()
        .filter_map(|doc| {
            let score = super::scoring::lexical_score_with_query(doc, &lq);
            if score > 0.0 {
                let mut d = doc.clone();
                d.score = score;
                Some((score, d))
            } else {
                None
            }
        })
        .collect();

    scores.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.path.cmp(&b.1.path))
    });

    Ok(scores.into_iter().take(limit).map(|(_, d)| d).collect())
}

/// Expand context by finding related documents from seed documents.
pub async fn multi_hop_context(
    memory: &QmdMemory,
    query_text: &str,
    seed_docs: &[MemoryDocument],
    filters: Option<&MemoryQueryFilters>,
    deadline: tokio::time::Instant,
) -> Vec<MemoryDocument> {
    let mut expanded = Vec::new();
    let query_terms = normalize_query(query_text);

    for doc in seed_docs.iter().take(MAX_MULTI_HOP_DEPTH) {
        let mut extracted = extract_candidate_terms_internal(&doc.content);
        extracted.extend(extract_candidate_terms_internal(&doc.path));
        extracted.sort();
        extracted.dedup();
        for term in extracted.into_iter().take(MAX_EXPANSIONS) {
            if query_terms.contains(&term) {
                continue;
            }
            if tokio::time::Instant::now() >= deadline {
                tracing::debug!(
                    stage = "multi_hop",
                    gathered = expanded.len(),
                    "hybrid search: multi-hop hit the deadline, returning partial results"
                );
                return expanded;
            }
            match tokio::time::timeout_at(
                deadline,
                memory.search_with_cache_filtered(&term, 2, filters),
            )
            .await
            {
                Ok(Ok(results)) => expanded.extend(results.documents),
                Ok(Err(_)) => {}
                Err(_) => {
                    tracing::debug!(
                        stage = "multi_hop",
                        gathered = expanded.len(),
                        "hybrid search: multi-hop hit the deadline, returning partial results"
                    );
                    return expanded;
                }
            }
        }
    }

    expanded
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::RwLock as AsyncRwLock;

    const TEST_DIM: usize = 8;

    fn test_doc(path: &str, content: &str) -> MemoryDocument {
        MemoryDocument {
            id: Some(path.to_string()),
            path: path.to_string(),
            content: content.to_string(),
            metadata: serde_json::json!({}),
            ..Default::default()
        }
    }

    #[test]
    fn test_dynamic_decay_multiplier_fresh_vs_stale() {
        let now = jiff::Timestamp::now();
        let fresh_ts = now.to_string();
        let stale_ts = now
            .checked_sub(jiff::Span::new().hours(180 * 24))
            .unwrap()
            .to_string();

        let mut fresh_doc = test_doc("fresh.md", "fresh");
        fresh_doc.metadata = serde_json::json!({ "updated_at": fresh_ts });

        let mut stale_doc = test_doc("stale.md", "stale");
        stale_doc.metadata = serde_json::json!({ "updated_at": stale_ts });

        let m_fresh = compute_dynamic_decay_multiplier(&fresh_doc, now);
        let m_stale = compute_dynamic_decay_multiplier(&stale_doc, now);

        assert!(
            (m_fresh - 1.5).abs() < 0.01,
            "Fresh document should hit the ceiling (1.5), got {}",
            m_fresh
        );
        assert!(
            (m_stale - 0.3).abs() < 0.01,
            "Stale document should hit the floor (0.3), got {}",
            m_stale
        );
    }

    #[test]
    fn test_dynamic_decay_reranking_orders_fresh_ahead_of_stale() {
        let now = jiff::Timestamp::now();
        let fresh_ts = now.to_string();
        let stale_ts = now
            .checked_sub(jiff::Span::new().hours(180 * 24))
            .unwrap()
            .to_string();

        let mut fresh_doc = test_doc("fresh.md", "a");
        fresh_doc.metadata = serde_json::json!({ "updated_at": fresh_ts });

        let mut stale_doc = test_doc("stale.md", "b");
        stale_doc.metadata = serde_json::json!({ "updated_at": stale_ts });

        let candidates = vec![
            ScoredCandidate {
                fused: 1.0,
                relevance: 0.5,
                doc: stale_doc,
            },
            ScoredCandidate {
                fused: 1.0,
                relevance: 0.5,
                doc: fresh_doc,
            },
        ];

        // Ensure rank_candidates orders the fresh doc first despite having the same initial score
        let reranked = rank_candidates(candidates, 5);
        assert_eq!(reranked.len(), 2);
        assert_eq!(reranked[0].doc.path, "fresh.md");
        assert_eq!(reranked[1].doc.path, "stale.md");

        assert!(reranked[0].fused > reranked[1].fused);
    }

    #[test]
    fn test_dynamic_decay_preserves_floor_at_0_3() {
        let now = jiff::Timestamp::now();
        let old_ts = now
            .checked_sub(jiff::Span::new().hours(3650 * 24))
            .unwrap()
            .to_string(); // 10 years ago

        let mut old_doc = test_doc("old.md", "old");
        old_doc.metadata = serde_json::json!({ "updated_at": old_ts });

        let m_old = compute_dynamic_decay_multiplier(&old_doc, now);

        assert!(
            (m_old - 0.3).abs() < 0.01,
            "Document from 10 years ago should clamp at 0.3, got {}",
            m_old
        );
        assert!(m_old > 0.0);
    }

    /// Minimal HTTP stub: fast on every route except POST /api/embed, which
    /// sleeps `slow_secs` before responding — simulates the fresh-install
    /// scenario in issue #2544 where the configured embedding endpoint is
    /// reachable but never answers in time.
    async fn run_slow_embed_server(slow_secs: u64) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test embed server");
        let addr = listener.local_addr().expect("test server addr");
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut chunk = vec![0u8; 8192];
                    let mut req = Vec::new();
                    loop {
                        match socket.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => {
                                req.extend_from_slice(&chunk[..n]);
                                if req.windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                                if req.len() > 65536 {
                                    return;
                                }
                            }
                        }
                    }
                    let head_end = req.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or(0) + 4;
                    let head = String::from_utf8_lossy(&req[..head_end]).to_string();
                    let content_len: usize = head
                        .lines()
                        .filter_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            if k.trim().eq_ignore_ascii_case("content-length") {
                                v.trim().parse::<usize>().ok()
                            } else {
                                None
                            }
                        })
                        .next()
                        .unwrap_or(0);
                    let mut body = req[head_end.min(req.len())..].to_vec();
                    while body.len() < content_len {
                        match socket.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => body.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let (payload, status) = if head.starts_with("GET /v1/models") {
                        (
                            r#"{"object":"list","data":[{"id":"test-embed","object":"model"}]}"#
                                .to_string(),
                            200,
                        )
                    } else if head.starts_with("POST /api/embed") {
                        tokio::time::sleep(Duration::from_secs(slow_secs)).await;
                        let vec_json = ["0.5"; TEST_DIM].join(",");
                        (
                            format!(r#"{{"model":"test-embed","embeddings":[[{vec_json}]]}}"#),
                            200,
                        )
                    } else {
                        (r#"{"error":"not found"}"#.to_string(), 404)
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}")
    }

    /// Regression for issue #2544: `search_hybrid_optimized` used to call
    /// `generate_embedding` for the query vector with no outer timeout, so a
    /// configured-but-unreachable/hanging embedding endpoint made
    /// `mem_search`/`memory_search` hang for 15s+ (3 retries x 5s) instead of
    /// falling back to the lexical results already gathered. It must now
    /// degrade to lexical-only within the configured fallback budget.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)]
    async fn test_search_hybrid_optimized_degrades_to_lexical_on_embedder_timeout() {
        let _temp_env = crate::settings::tests::TempEnv::new();
        for key in [
            "XAVIER_EMBEDDING_PROVIDER_MODE",
            "XAVIER_EMBED_PROVIDER",
            "XAVIER_EMBEDDER",
            "XAVIER_EMBEDDING_URL",
            "XAVIER_EMBEDDING_LOCAL_URL",
            "XAVIER_EMBEDDING_MODEL",
            "XAVIER_OLLAMA_MODEL",
            "XAVIER_OLLAMA_URL",
            "XAVIER_OLLAMA_DIMS",
            "XAVIER_EMBEDDING_FALLBACK_BUDGET_MS",
            "OPENAI_API_KEY",
            "XAVIER_EMBEDDING_API_KEY",
            "XAVIER_EMBEDDING_CLOUD_MODEL",
        ] {
            std::env::remove_var(key);
        }

        // Embed endpoint sleeps 5s on every call; the fallback budget below
        // is far shorter, so the outer timeout must win.
        let base = run_slow_embed_server(5).await;
        std::env::set_var("XAVIER_OLLAMA_URL", format!("{base}/api/embed"));
        std::env::set_var("XAVIER_OLLAMA_MODEL", "test-embed");
        std::env::set_var("XAVIER_OLLAMA_DIMS", TEST_DIM.to_string());
        std::env::set_var("_XAVIER_TEST_OLLAMA_PROBE_URL", format!("{base}/v1/models"));
        std::env::set_var("XAVIER_EMBEDDING_FALLBACK_BUDGET_MS", "300");

        let docs = vec![test_doc(
            "notes/alpha",
            "alpha cluster registration workflow ledger",
        )];
        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(docs)));

        let start = Instant::now();
        let (results, vector_used) =
            search_hybrid_optimized_with_mode(&memory, "alpha registration", 5, None)
                .await
                .expect("hybrid search must not error when the embedder hangs");
        let elapsed = start.elapsed();

        std::env::remove_var("_XAVIER_TEST_OLLAMA_PROBE_URL");

        assert!(
            !vector_used,
            "vector signal must not be reported as used when the embedder times out"
        );
        assert!(
            !results.is_empty(),
            "lexical results must still be returned when the embedder hangs"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "search must degrade to lexical within ~2s (300ms budget), took {elapsed:?}"
        );
    }

    #[test]
    fn test_merge_ranked_candidates_rrf_and_decay() {
        let mut candidate_scores: HashMap<String, ScoredCandidate> = HashMap::new();

        let now = jiff::Timestamp::now();
        let fresh_now = now.to_string();
        let stale_old = now
            .checked_sub(jiff::Span::new().hours(120 * 24))
            .unwrap()
            .to_string();

        let doc_fresh = MemoryDocument {
            id: Some("doc_fresh".to_string()),
            path: "notes/rust_performance.md".to_string(),
            content: "Rust memory management and async runtime optimization".to_string(),
            metadata: serde_json::json!({
                "created_at": fresh_now
            }),
            ..Default::default()
        };

        let doc_stale = MemoryDocument {
            id: Some("doc_stale".to_string()),
            path: "notes/legacy_notes.md".to_string(),
            content: "Rust memory management and async runtime optimization".to_string(),
            metadata: serde_json::json!({
                "created_at": stale_old
            }),
            ..Default::default()
        };

        // Pass 1: Lexical rank list (both present at rank 0 and 1)
        merge_ranked_candidates(
            &mut candidate_scores,
            vec![doc_stale.clone(), doc_fresh.clone()],
            "rust memory",
            1.0,
            RetrievalLeg::Lexical,
        );

        // Pass 2: Vector rank list where doc_fresh is present
        merge_ranked_candidates(
            &mut candidate_scores,
            vec![doc_fresh.clone()],
            "rust memory",
            0.5,
            RetrievalLeg::Vector,
        );

        let fresh_score = candidate_scores.get("doc_fresh").unwrap().fused;
        let stale_score = candidate_scores.get("doc_stale").unwrap().fused;

        assert!(
            fresh_score > stale_score,
            "Fresh record with dual lexical+vector RRF votes should rank higher than stale record (fresh: {}, stale: {})",
            fresh_score,
            stale_score
        );
    }

    fn scored(path: &str, fused: f32, relevance: f32) -> ScoredCandidate {
        ScoredCandidate {
            fused,
            relevance,
            doc: test_doc(path, "contenido de prueba"),
        }
    }

    /// Corpus doc with an explicit neutral kind: without it,
    /// `infer_kind_from_path` tags every `*.md` path as `File`, which adds
    /// a flat +5.0 lexical bonus on ANY query — an unrelated query would
    /// then always match everything and could never return empty, and a
    /// vector-only doc would also match lexically (masking the vector leg).
    fn neutral_kind_doc(path: &str, content: &str) -> MemoryDocument {
        let mut doc = test_doc(path, content);
        doc.metadata = serde_json::json!({"kind": "document"});
        doc
    }

    /// Regression: candidates were truncated BEFORE sorting, so the best
    /// document was dropped whenever it was not among the first 32 values
    /// of a HashMap iteration. The input is a Vec (deterministic): the
    /// winner sits past the truncation point and must still come first.
    #[test]
    fn rank_candidates_sorts_before_truncating() {
        let mut input = Vec::new();
        for index in 0..39 {
            input.push(scored(
                &format!("notas/doc{index:02}.md"),
                index as f32,
                0.5,
            ));
        }
        input.push(scored("zzz/ultimo.md", 1000.0, 0.5));
        let ranked = rank_candidates(input, 5);
        assert_eq!(ranked[0].doc.path, "zzz/ultimo.md");
        assert_eq!(ranked.len(), MAX_RERANK_CANDIDATES);
    }

    /// The relevance floor drops context-expansion noise (relevance 0.0)
    /// but must never empty a non-empty candidate list.
    #[test]
    fn rank_candidates_drops_zero_relevance_but_never_empties() {
        let mixed = vec![
            scored("notas/ruido.md", 5.0, 0.0),
            scored("notas/bueno.md", 0.1, 0.6),
        ];
        let ranked = rank_candidates(mixed, 5);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].doc.path, "notas/bueno.md");

        let all_zero = vec![scored("notas/solo.md", 5.0, 0.0)];
        let ranked = rank_candidates(all_zero, 5);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].doc.path, "notas/solo.md");
    }

    /// Regression: lexical relevance was the rank constant (<= 1/61), below
    /// the floor, so any vector hit above the floor dropped every
    /// lexical-only match.
    #[test]
    fn relevance_floor_keeps_lexical_only_match_next_to_vector_hit() {
        let mut candidate_scores: HashMap<String, ScoredCandidate> = HashMap::new();
        let lexical = neutral_kind_doc("notas/lexico.md", "codigo de error e1234");
        let mut vector = neutral_kind_doc("notas/vector.md", "texto sin relacion");
        vector.score = 0.9;
        merge_ranked_candidates(
            &mut candidate_scores,
            vec![lexical],
            "e1234",
            KEYWORD_WEIGHT,
            RetrievalLeg::Lexical,
        );
        merge_ranked_candidates(
            &mut candidate_scores,
            vec![vector],
            "e1234",
            SEMANTIC_WEIGHT,
            RetrievalLeg::Vector,
        );
        let ranked = rank_candidates(candidate_scores.into_values().collect(), 5);
        let paths: Vec<&str> = ranked.iter().map(|c| c.doc.path.as_str()).collect();
        assert!(paths.contains(&"notas/lexico.md"), "got {paths:?}");
        assert!(paths.contains(&"notas/vector.md"), "got {paths:?}");
    }

    fn remove_embedding_env_keys() {
        for key in [
            "XAVIER_EMBEDDING_PROVIDER_MODE",
            "XAVIER_EMBED_PROVIDER",
            "XAVIER_EMBEDDER",
            "XAVIER_EMBEDDING_URL",
            "XAVIER_EMBEDDING_LOCAL_URL",
            "XAVIER_EMBEDDING_MODEL",
            "XAVIER_OLLAMA_MODEL",
            "XAVIER_OLLAMA_URL",
            "XAVIER_OLLAMA_DIMS",
            "XAVIER_EMBEDDING_FALLBACK_BUDGET_MS",
            "OPENAI_API_KEY",
            "XAVIER_EMBEDDING_API_KEY",
            "XAVIER_EMBEDDING_CLOUD_MODEL",
        ] {
            std::env::remove_var(key);
        }
    }

    /// The short precisely-relevant Spanish doc must outrank a 200-fold
    /// repetition spam doc, and repeated runs must agree exactly.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn hybrid_ranks_spanish_doc_first_in_tempdir() {
        let _temp_env = crate::settings::tests::TempEnv::new();
        remove_embedding_env_keys();
        // `tempfile` is NOT a dev-dependency: build the scratch dir by hand.
        let data_dir =
            std::env::temp_dir().join(format!("xavier-hybrid-rank-{}", std::process::id()));
        std::fs::create_dir_all(&data_dir).expect("create scratch data dir");
        std::env::set_var("XAVIER_DATA_DIR", &data_dir);

        let ruido = vec!["factura luz viernes pagar"; 200].join(" ");
        let docs = vec![
            neutral_kind_doc(
                "notas/factura.md",
                "la factura de la luz vence el viernes y hay que pagarla",
            ),
            neutral_kind_doc(
                "notas/gato.md",
                "el gato duerme en el sofá todas las tardes",
            ),
            neutral_kind_doc("notas/ruido.md", &ruido),
        ];
        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(docs)));

        let first = search_hybrid_optimized(&memory, "factura de la luz", 2, None)
            .await
            .expect("hybrid search must succeed");
        assert!(
            !first.is_empty(),
            "expected candidates for a matching query"
        );
        assert_eq!(first[0].path, "notas/factura.md");
        assert!(first.len() <= 2);

        let second = search_hybrid_optimized(&memory, "factura de la luz", 2, None)
            .await
            .expect("hybrid search must succeed");
        let first_paths: Vec<&str> = first.iter().map(|doc| doc.path.as_str()).collect();
        let second_paths: Vec<&str> = second.iter().map(|doc| doc.path.as_str()).collect();
        assert_eq!(
            first_paths, second_paths,
            "repeated runs must agree exactly"
        );

        std::fs::remove_dir_all(&data_dir).ok();
    }

    /// The vector leg must use the real cosine similarity, not the rank
    /// constant: a doc with cosine 1.0 but no query term must beat a doc
    /// that only matches lexically (rank-only fusion scored 0.7/61 vs
    /// 0.3/61 and the lexical doc won).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn query_with_hybrid_search_uses_real_vector_similarity() {
        let _temp_env = crate::settings::tests::TempEnv::new();
        remove_embedding_env_keys();
        let query_vector = vec![1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        // Neutral kind: the vector doc must NOT match lexically (the `File`
        // kind bonus would make it a keyword hit too and mask the signal
        // under test); the lexical doc keeps matching by term only.
        let mut vector_doc = neutral_kind_doc("notas/vector.md", "el gato duerme en el sofá");
        vector_doc.embedding = query_vector.clone();
        let mut lexical_doc = neutral_kind_doc("notas/lexico.md", "manual del qubit cuántico");
        lexical_doc.embedding = vec![0.0; TEST_DIM];
        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(vec![lexical_doc, vector_doc])));

        let results = query_with_hybrid_search(&memory, "qubit", query_vector, 5)
            .await
            .expect("hybrid search must succeed");
        assert!(!results.is_empty(), "expected candidates");
        assert_eq!(results[0].path, "notas/vector.md");
    }

    /// A query matching nothing must return no candidates (no
    /// context-expansion noise promoted to results).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unrelated_spanish_query_returns_no_candidates() {
        let _temp_env = crate::settings::tests::TempEnv::new();
        remove_embedding_env_keys();
        let data_dir = std::env::temp_dir().join(format!(
            "xavier-hybrid-rank-unrelated-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&data_dir).expect("create scratch data dir");
        std::env::set_var("XAVIER_DATA_DIR", &data_dir);

        let ruido = vec!["factura luz viernes pagar"; 200].join(" ");
        let docs = vec![
            neutral_kind_doc(
                "notas/factura.md",
                "la factura de la luz vence el viernes y hay que pagarla",
            ),
            neutral_kind_doc(
                "notas/gato.md",
                "el gato duerme en el sofá todas las tardes",
            ),
            neutral_kind_doc("notas/ruido.md", &ruido),
        ];
        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(docs)));

        let results = search_hybrid_optimized(&memory, "fotosíntesis clorofila", 5, None)
            .await
            .expect("hybrid search must succeed");
        assert!(
            results.is_empty(),
            "unrelated query must return no candidates"
        );

        std::fs::remove_dir_all(&data_dir).ok();
    }
}

#[cfg(test)]
mod latency_regression {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::RwLock;

    #[tokio::test]
    async fn optional_expansion_deadline_preserves_direct_hits() {
        let _env = crate::settings::tests::TempEnv::new();
        std::env::set_var("XAVIER_EMBEDDER", "disabled");
        for (global_ms, expansion_ms) in [("10", "1000"), ("1000", "10")] {
            std::env::set_var("XAVIER_SEARCH_DEADLINE_MS", global_ms);
            std::env::set_var("XAVIER_SEARCH_EXPANSION_BUDGET_MS", expansion_ms);
            for query in ["xavier", "fast runtime"] {
                let memory = QmdMemory::new(Arc::new(RwLock::new(vec![MemoryDocument {
                    id: Some("direct".into()),
                    path: "docs/runtime".into(),
                    content: "xavier fast runtime startup".into(),
                    ..Default::default()
                }])));
                memory
                    .search_with_cache_filtered(query, 5, None)
                    .await
                    .unwrap();
                // Direct hits are cached; uncached variants/context must wait for this writer.
                let _writer = memory.docs.write().await;
                let (hits, vector_used) = tokio::time::timeout(
                    Duration::from_millis(250),
                    search_hybrid_optimized_with_mode(&memory, query, 5, None),
                )
                .await
                .expect("optional expansion ignored the search deadline")
                .unwrap();
                assert!(!vector_used);
                assert_eq!(hits.len(), 1);
                assert_eq!(hits[0].id.as_deref(), Some("direct"));
            }
        }
    }

    #[tokio::test]
    async fn slow_direct_pass_does_not_consume_optional_budgets() {
        let _env = crate::settings::tests::TempEnv::new();
        std::env::set_var("XAVIER_EMBEDDER", "disabled");
        std::env::set_var("XAVIER_SEARCH_DEADLINE_MS", "2000");
        std::env::set_var("XAVIER_SEARCH_EXPANSION_BUDGET_MS", "2000");
        let docs = vec![
            MemoryDocument {
                id: Some("a".into()),
                path: "docs/a".into(),
                content: "xavier fast runtime startup".into(),
                ..Default::default()
            },
            MemoryDocument {
                id: Some("b".into()),
                path: "docs/b".into(),
                content: "runtime only note".into(),
                ..Default::default()
            },
        ];
        let run = |delay: u64, deadline: &'static str, expansion: &'static str| {
            let docs = docs.clone();
            async move {
                std::env::set_var("XAVIER_SEARCH_DEADLINE_MS", deadline);
                std::env::set_var("XAVIER_SEARCH_EXPANSION_BUDGET_MS", expansion);
                TEST_DIRECT_PASS_DELAY_MS.store(delay, std::sync::atomic::Ordering::SeqCst);
                TEST_MULTI_HOP_RAN.store(false, std::sync::atomic::Ordering::SeqCst);
                let memory = QmdMemory::new(Arc::new(RwLock::new(docs)));
                let (hits, _) = search_hybrid_optimized_with_mode(&memory, "fast runtime", 5, None)
                    .await
                    .unwrap();
                TEST_DIRECT_PASS_DELAY_MS.store(0, std::sync::atomic::Ordering::SeqCst);
                (
                    hits.len(),
                    TEST_MULTI_HOP_RAN.load(std::sync::atomic::Ordering::SeqCst),
                )
            }
        };
        let (baseline, _) = run(0, "2000", "2000").await;
        // Direct pass is slower than both budgets; optional stages must still run.
        let (slow, hop_ran) = run(400, "150", "150").await;
        assert!(
            hop_ran,
            "multi-hop skipped: budget started before direct pass"
        );
        assert_eq!(slow, baseline, "slow direct pass starved optional stages");
    }

    #[tokio::test]
    async fn multi_hop_returns_partial_results_at_deadline() {
        let _env = crate::settings::tests::TempEnv::new();
        std::env::set_var("XAVIER_EMBEDDER", "disabled");
        let docs = vec![
            MemoryDocument {
                id: Some("seed".into()),
                path: "docs/seed".into(),
                content: "alphaterm betaterm".into(),
                ..Default::default()
            },
            MemoryDocument {
                id: Some("rel".into()),
                path: "docs/rel".into(),
                content: "alphaterm related".into(),
                ..Default::default()
            },
        ];
        let memory = QmdMemory::new(Arc::new(RwLock::new(docs.clone())));
        let far = tokio::time::Instant::now() + Duration::from_secs(5);
        let full = multi_hop_context(&memory, "zzz", &docs[..1], None, far).await;
        assert!(!full.is_empty(), "fixture must yield multi-hop docs");

        // Hold the write lock so uncached searches block: deadline must return
        // what was gathered (no panic, no hang) instead of discarding it.
        let _writer = memory.docs.write().await;
        let soon = tokio::time::Instant::now() + Duration::from_millis(100);
        let started = std::time::Instant::now();
        let partial = tokio::time::timeout(
            Duration::from_secs(2),
            multi_hop_context(&memory, "zzz", &docs[..1], None, soon),
        )
        .await
        .expect("multi_hop_context ignored its deadline");
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(partial.len() <= full.len());
    }

    #[tokio::test]
    #[ignore = "manual latency profile with a production-sized synthetic corpus"]
    async fn latency_profile() {
        use crate::memory::qmd_memory::{
            config::EMBEDDING_CACHE, reader, types::EmbeddingCacheEntry,
        };
        use crate::memory::query_engine::{MemoryQueryEngine, SearchQuery};
        let _env = crate::settings::tests::TempEnv::new();
        std::env::remove_var("XAVIER_EMBEDDING_PROVIDER");
        std::env::set_var("XAVIER_EMBEDDING_PROVIDER_MODE", "local");
        std::env::set_var("XAVIER_EMBEDDER", "openai-compatible");
        std::env::set_var("XAVIER_EMBEDDING_URL", "http://127.0.0.1:0/v1/embeddings");
        std::env::set_var("XAVIER_SEARCH_DEADLINE_MS", "2000");
        std::env::set_var("XAVIER_SEARCH_EXPANSION_BUDGET_MS", "250");
        let content = "goal governance consensus tokenomics mesh como configurar el runtime de memoria cognitiva en rust ".repeat(50);
        let memory = QmdMemory::new(Arc::new(RwLock::new(
            (0..26_107)
                .map(|i| MemoryDocument {
                    id: Some(i.to_string()),
                    path: format!("docs/{i:05}"),
                    content: content.clone(),
                    embedding: vec![0.5; 768],
                    ..Default::default()
                })
                .collect(),
        )));
        let engine = MemoryQueryEngine::new();
        for query in [
            "goal",
            "governance consensus tokenomics mesh",
            "como configurar el runtime de memoria cognitiva en rust",
        ] {
            let normalized = query_builder::normalize_query(query);
            let key = reader::embedding_cache_key(&reader::preprocess_for_embedding(&normalized));
            let previous = EMBEDDING_CACHE.write().await.insert(
                key.clone(),
                EmbeddingCacheEntry {
                    vector: vec![0.5; 768],
                    cached_at: std::time::Instant::now(),
                },
            );
            assert_eq!(
                reader::generate_embedding(&normalized).await.unwrap().len(),
                768
            );
            for pass in 0..2 {
                let started = std::time::Instant::now();
                let result = engine
                    .search(
                        &memory,
                        SearchQuery {
                            query: query.into(),
                            limit: 5,
                            filters: Some(MemoryQueryFilters {
                                zones: Some(crate::memory::schema::parse_zones_from_prompt(query)),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap();
                eprintln!(
                    "profile query={query:?} pass={pass} elapsed_ms={}",
                    started.elapsed().as_millis()
                );
                assert_eq!(result.results.len(), 5);
            }
            let mut cache = EMBEDDING_CACHE.write().await;
            if let Some(previous) = previous {
                cache.insert(key, previous);
            } else {
                cache.remove(&key);
            }
        }
    }

    #[tokio::test]
    async fn issue_4330_superseded_skill_demoted_in_hybrid_search_and_historical_still_reachable() {
        let _env = crate::settings::tests::TempEnv::new();
        std::env::set_var("XAVIER_EMBEDDER", "disabled");
        let now_str = jiff::Timestamp::now().to_string();
        let superseded = MemoryDocument {
            id: Some("rust-build-ramdisk".into()),
            path: "skills/rust-build-ramdisk#Lecciones janitor de targets".into(),
            content: "---\nstatus: SUPERSEDED\nsuperseded_by: rust-build-cache#The one rule\n---\n# rust-build-ramdisk\nRust build cache target janitor ramdisk rust build cache target".into(),
            metadata: serde_json::json!({"status": "SUPERSEDED", "updated_at": now_str}),
            ..Default::default()
        };
        let active = MemoryDocument {
            id: Some("rust-build-cache".into()),
            path: "skills/rust-build-cache#The one rule".into(),
            content: "# rust-build-cache\nThe one rule for rust build cache target directories."
                .into(),
            metadata: serde_json::json!({"status": "active", "updated_at": now_str}),
            ..Default::default()
        };
        let memory = QmdMemory::new(Arc::new(tokio::sync::RwLock::new(vec![superseded, active])));
        let (hits, _) =
            search_hybrid_optimized_with_mode(&memory, "rust build cache target", 5, None)
                .await
                .expect("hybrid search succeeds");
        assert_eq!(
            hits.first().and_then(|d| d.id.as_deref()),
            Some("rust-build-cache")
        );

        // Historical query with no active match still returns the superseded document.
        let (hist, _) = search_hybrid_optimized_with_mode(&memory, "janitor ramdisk", 5, None)
            .await
            .expect("historical search succeeds");
        assert_eq!(
            hist.first().and_then(|d| d.id.as_deref()),
            Some("rust-build-ramdisk")
        );
    }
}
