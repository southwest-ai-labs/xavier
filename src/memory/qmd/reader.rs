//! QMD document reader
//!
//! Provides the implementation and data structures for this module's
//! responsibilities within the Xavier cognitive memory system.
use anyhow::Result;
use sha2::{Digest, Sha256};
use std::sync::atomic::Ordering as AtomicOrdering;
use std::time::Instant;

use crate::memory::qmd_memory::config::EMBEDDING_CACHE;
use crate::memory::qmd_memory::config::EMBEDDING_CACHE_TTL_SECS;
use crate::memory::qmd_memory::query_builder::normalize_query;
use crate::memory::qmd_memory::types::{
    CachedSearchResult, EmbeddingCacheEntry, MemoryDocument, MemoryUsage, SearchCacheKey,
};
use crate::memory::qmd_memory::utils::extract_speakers;
use crate::memory::qmd_memory::QmdMemory;
use crate::memory::schema::{matches_filters, matches_filters_resolving, MemoryQueryFilters};
use crate::utils::crypto::hex_encode;

// ── Embedding cache operations ───────────────────────────────────────

/// Embedding cache key.
pub fn embedding_cache_key(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    hex_encode(&hasher.finalize())
}

/// Clean embedding cache.
pub async fn clean_embedding_cache() {
    let mut cache = EMBEDDING_CACHE.write().await;
    let now = Instant::now();
    cache.retain(|_, entry| {
        now.duration_since(entry.cached_at).as_secs() < EMBEDDING_CACHE_TTL_SECS
    });
}

/// Generate embedding.
pub async fn generate_embedding(text: &str) -> Result<Vec<f32>> {
    if !crate::memory::embedder::EmbeddingClient::is_configured_from_env() {
        return Ok(Vec::new());
    }
    let preprocessed = preprocess_for_embedding(text);
    let cache_key = embedding_cache_key(&preprocessed);

    // CRITICAL FIX: Check embedding cache first to avoid redundant API calls
    {
        let cache = EMBEDDING_CACHE.read().await;
        if let Some(entry) = cache.get(&cache_key) {
            // Check if entry is still valid (within TTL)
            if Instant::now().duration_since(entry.cached_at).as_secs() < EMBEDDING_CACHE_TTL_SECS {
                tracing::debug!("Embedding cache HIT for key: {}", &cache_key[..16]);
                return Ok(entry.vector.clone());
            }
        }
    }

    let mut last_error = None;
    let mut delay_ms: u64 = 100;
    let max_delay_ms: u64 = 2000;
    let embed_timeout = crate::memory::embedder::embedding_timeout();

    let embedder = crate::memory::embedder::EmbeddingClient::from_env()?;
    for attempt in 0..3 {
        let embed_future = embedder.embed(&preprocessed);
        match tokio::time::timeout(embed_timeout, embed_future).await {
            Ok(Ok(vector)) => {
                let mut cache = EMBEDDING_CACHE.write().await;
                cache.insert(
                    cache_key,
                    EmbeddingCacheEntry {
                        vector: vector.clone(),
                        cached_at: Instant::now(),
                    },
                );
                // Bound memory: global HashMap had no capacity limit (only
                // 1h TTL, cleaned every 10 inserts). Under bulk reindex it
                // grew without bound (each 768d vec ~3KB + overhead).
                // Cap at 5000 entries; evict expired first, then arbitrary
                // oldest batch if still over budget.
                const MAX_EMBEDDING_CACHE_ENTRIES: usize = 5000;
                if cache.len() > MAX_EMBEDDING_CACHE_ENTRIES {
                    let now = Instant::now();
                    cache.retain(|_, entry| {
                        now.duration_since(entry.cached_at).as_secs() < EMBEDDING_CACHE_TTL_SECS
                    });
                }
                if cache.len() > MAX_EMBEDDING_CACHE_ENTRIES {
                    let excess = cache.len() - MAX_EMBEDDING_CACHE_ENTRIES;
                    let keys: Vec<String> = cache.keys().take(excess).cloned().collect();
                    for key in keys {
                        cache.remove(&key);
                    }
                }
                let needs_clean = cache.len() % 10 == 0;
                drop(cache);
                if needs_clean {
                    clean_embedding_cache().await;
                }
                return Ok(vector);
            }
            Ok(Err(error)) => {
                last_error = Some(error);
                if attempt < 2 {
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                    delay_ms = (delay_ms * 2).min(max_delay_ms);
                }
            }
            Err(_timeout_err) => {
                last_error = Some(anyhow::anyhow!(
                    "embedding request timed out after {:?}",
                    embed_timeout
                ));
                if attempt < 2 {
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                    delay_ms = (delay_ms * 2).min(max_delay_ms);
                }
            }
        }
    }

    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("embedding generation failed")))
}

/// Preprocess for embedding.
pub fn preprocess_for_embedding(text: &str) -> String {
    let speakers = extract_speakers(text);

    if speakers.is_empty() {
        // Still preprocess to handle quoted speech
        return preserve_quoted_speech(text);
    }

    // Build structured speaker context with turn-taking info
    let speaker_list: Vec<String> = speakers.iter().map(|s| format!("[{}]", s)).collect();

    // Preserve quoted speech which often contains answers
    let text_with_quotes = preserve_quoted_speech(text);

    let speaker_ctx = format!(
        "Conversation between: {}. \nQuote context: {}\n\n",
        speaker_list.join(", "),
        speaker_list.join(" said, ")
    );
    format!("{}{}", speaker_ctx, text_with_quotes)
}

/// Preserve quoted speech.
pub fn preserve_quoted_speech(text: &str) -> String {
    // Static regex: compiling on every embedding/search call burned CPU
    // (Regex::new per call). Hoist to a LazyLock so the hot path reuses it.
    static QUOTE_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"["']([^"']+)["']"#).expect("valid quote regex")
    });
    // Replace quoted text with a marker to emphasize it in embeddings
    let mut result = text.to_string();
    let mut quote_count = 0;
    result = QUOTE_RE
        .replace_all(&result, |caps: &regex::Captures| {
            quote_count += 1;
            let quote = &caps[1];
            format!("[QUOTE{}: {}]", quote_count, quote)
        })
        .to_string();

    result
}

// ── Search cache operations ───────────────────────────────────────────

/// Search with cache filtered.
pub async fn search_with_cache_filtered(
    memory: &QmdMemory,
    query_text: &str,
    limit: usize,
    filters: Option<&MemoryQueryFilters>,
) -> Result<CachedSearchResult> {
    // An unloaded pool would answer, and cache, an empty page.
    memory.ensure_loaded().await?;
    let normalized_query = normalize_query(query_text);
    let cache_key = SearchCacheKey {
        workspace_id: memory.workspace_id.clone(),
        query: normalized_query.clone(),
        limit,
        filters: serde_json::to_string(&filters).unwrap_or_default(),
    };

    if let Some(cached) = memory.search_cache.read().await.get(&cache_key).cloned() {
        memory
            .cache_counters
            .hits
            .fetch_add(1, AtomicOrdering::Relaxed);
        return Ok(CachedSearchResult {
            documents: cached,
            cache_hit: true,
        });
    }

    let epoch_before = memory.mutation_epoch();
    let include_activity = filters.and_then(|f| f.include_activity).unwrap_or(false);
    let docs = memory.docs.clone().read_owned().await;
    let workspace_id = memory.workspace_id.clone();
    let owned_filters = filters.cloned();
    let scoring_query = normalized_query.clone();
    let cancelled = tokio_util::sync::CancellationToken::new();
    let _cancel_on_drop = cancelled.clone().drop_guard();
    let documents = tokio::task::spawn_blocking(move || {
        let lq = crate::memory::qmd::search::scoring::LexicalQuery::new(&scoring_query);
        let mut scored: Vec<(f32, usize)> = docs
            .iter()
            .enumerate()
            .take_while(|_| !cancelled.is_cancelled())
            .filter_map(|(index, doc)| {
                let resolved = matches_filters_resolving(
                    &doc.path,
                    &doc.metadata,
                    &workspace_id,
                    owned_filters.as_ref(),
                )?;
                if !include_activity && crate::memory::schema::is_noise_content(&doc.content) {
                    return None;
                }
                let score =
                    crate::memory::qmd::search::scoring::lexical_score_with_query_and_resolved(
                        doc,
                        &lq,
                        resolved.as_ref(),
                    );
                (score > 0.0).then_some((score, index))
            })
            .collect();
        let compare = |left: &(f32, usize), right: &(f32, usize)| {
            right
                .0
                .partial_cmp(&left.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| docs[left.1].path.cmp(&docs[right.1].path))
                .then_with(|| left.1.cmp(&right.1))
        };
        if scored.len() > limit {
            scored.select_nth_unstable_by(limit, compare);
            scored.truncate(limit);
        }
        scored.sort_unstable_by(compare);
        // Copy only the selected documents, not the entire corpus.
        scored
            .into_iter()
            .map(|(_, index)| docs[index].clone())
            .collect::<Vec<_>>()
    })
    .await?;

    {
        let mut search_cache = memory.search_cache.write().await;
        if memory.mutation_epoch() == epoch_before {
            search_cache.insert(cache_key, documents.clone());
            // Bound memory: search_cache was an unbounded HashMap keyed by
            // (workspace, query, limit, filters). Each value clones up to
            // `limit` docs with 768d embeddings — under diverse query load
            // this grew without bound (GBs). Cap at 1000 entries; evict
            // everything on overflow (correctness preserved via miss).
            const MAX_SEARCH_CACHE_ENTRIES: usize = 1000;
            if search_cache.len() > MAX_SEARCH_CACHE_ENTRIES {
                search_cache.clear();
                search_cache.insert(
                    SearchCacheKey {
                        workspace_id: memory.workspace_id.clone(),
                        query: normalized_query.clone(),
                        limit,
                        filters: serde_json::to_string(&filters).unwrap_or_default(),
                    },
                    documents.clone(),
                );
            }
        }
    }
    memory
        .cache_counters
        .misses
        .fetch_add(1, AtomicOrdering::Relaxed);

    Ok(CachedSearchResult {
        documents,
        cache_hit: false,
    })
}

/// Invalidate cache.
pub async fn invalidate_cache(memory: &QmdMemory) {
    memory.mutation_epoch.fetch_add(1, AtomicOrdering::SeqCst);
    memory.search_cache.write().await.clear();
    crate::search::hybrid::invalidate_hybrid_cache().await;
    memory.clear_semantic_caches().await;
}

// ── Read / query operations ───────────────────────────────────────────

/// Init.
pub async fn init(memory: &QmdMemory) -> Result<()> {
    if let Some(store) = memory.store().await {
        let state = store.load_workspace_state(&memory.workspace_id).await?;
        let docs: Vec<MemoryDocument> = state
            .memories
            .into_iter()
            .map(|record| record.to_document())
            .collect();
        let loaded_memories = docs.len();
        *memory.docs.write().await = docs;
        tracing::info!(
            workspace_id = %memory.workspace_id,
            loaded_memories = loaded_memories,
            "QmdMemory loaded from persistent store"
        );
    }
    Ok(())
}

/// Get.
pub async fn get(memory: &QmdMemory, path_or_id: &str) -> Result<Option<MemoryDocument>> {
    {
        let docs = memory.docs.read().await;
        if let Some(doc) = docs
            .iter()
            .find(|doc| doc.path == path_or_id || doc.id.as_deref() == Some(path_or_id))
        {
            return Ok(Some(doc.clone()));
        }
    }

    if let Some(store) = memory.store().await {
        if let Ok(Some(record)) = store.get(&memory.workspace_id, path_or_id).await {
            return Ok(Some(record.to_document()));
        }
    }

    Ok(None)
}

/// Usage.
pub async fn usage(memory: &QmdMemory) -> MemoryUsage {
    let docs = memory.docs.read().await;
    MemoryUsage {
        document_count: docs.len(),
        storage_bytes: docs.iter().map(MemoryDocument::estimated_bytes).sum(),
    }
}

/// Cache metrics.
pub async fn cache_metrics(memory: &QmdMemory) -> crate::memory::qmd_memory::types::CacheMetrics {
    crate::memory::qmd_memory::types::CacheMetrics {
        hits: memory.cache_counters.hits.load(AtomicOrdering::Relaxed),
        misses: memory.cache_counters.misses.load(AtomicOrdering::Relaxed),
        entries: memory.search_cache.read().await.len(),
    }
}

/// Export.
pub async fn export(memory: &QmdMemory, public_only: bool) -> Result<Vec<MemoryDocument>> {
    let docs = memory.docs.read().await;
    let mut exported: Vec<MemoryDocument> = docs
        .iter()
        .filter(|doc| {
            if !public_only {
                return true;
            }
            // If public_only, check metadata for visibility
            let is_private = doc
                .metadata
                .get("is_private")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let visibility = doc
                .metadata
                .get("visibility")
                .and_then(|v| v.as_str())
                .unwrap_or("public");

            !is_private && visibility != "private"
        })
        .cloned()
        .collect();

    // Auto-redact sensitive PII data before exporting/sharing
    let redaction_engine = crate::security::redaction::RedactionEngine::default();
    for doc in &mut exported {
        doc.content = redaction_engine.redact(&doc.content);
    }

    Ok(exported)
}

#[cfg(test)]
mod latency_regression {
    use super::*;
    use std::future::Future;
    use std::sync::Arc;
    use tokio::sync::RwLock;

    #[tokio::test]
    async fn lexical_cache_miss_yields_and_preserves_ranking() {
        let docs = (0..2000)
            .map(|i| MemoryDocument {
                id: Some(i.to_string()),
                path: format!("docs/{i:04}"),
                content: "runtime memoria rust ".repeat(100),
                embedding: vec![0.5; 768],
                ..Default::default()
            })
            .collect();
        let memory = QmdMemory::new(Arc::new(RwLock::new(docs)));
        let started = Instant::now();
        let search =
            memory.search_with_cache_filtered("como configurar runtime memoria en rust", 5, None);
        tokio::pin!(search);
        let yielded = std::future::poll_fn(|cx| {
            std::task::Poll::Ready(search.as_mut().poll(cx).is_pending())
        })
        .await;
        eprintln!("lexical first poll: {:?}", started.elapsed());
        assert!(
            yielded,
            "lexical scoring blocked the Tokio worker until completion"
        );
        let result = search.await.unwrap();
        eprintln!("lexical miss: {:?}", started.elapsed());
        assert!(!result.cache_hit);
        assert_eq!(result.documents.len(), 5);
        assert_eq!(result.documents[0].path, "docs/0000");
        let cached = memory
            .search_with_cache_filtered("como configurar runtime memoria en rust", 5, None)
            .await
            .unwrap();
        assert!(cached.cache_hit);
        assert_eq!(cached.documents[0].path, "docs/0000");
    }

    #[tokio::test]
    async fn test_search_with_cache_filtered_ranking_equivalence() {
        // Build ~200 mixed docs
        let words = [
            "alpha",
            "beta",
            "gamma",
            "delta",
            "epsilon",
            "zeta",
            "eta",
            "theta",
            "sunrise",
            "support group",
            "counsel",
            "charity race",
            "single",
            "transgender",
            "rendimiento",
            "memoria",
            "optimización",
            "búsqueda",
        ];
        let mut docs = Vec::with_capacity(200);
        for i in 0..200 {
            let mut content = format!("Document {} notes: ", i);
            for w in 0..10 {
                let word = words[(i * 3 + w * 7) % words.len()];
                content.push_str(word);
                content.push(' ');
            }
            let mut metadata = serde_json::Map::new();
            if i % 3 == 0 {
                metadata.insert(
                    "memory_kind".to_string(),
                    serde_json::Value::String("fact_atom".to_string()),
                );
            }
            if i % 5 == 0 {
                metadata.insert(
                    "category".to_string(),
                    serde_json::Value::String("conversation".to_string()),
                );
            }
            metadata.insert(
                "created_at".to_string(),
                serde_json::Value::String("2026-05-15T10:00:00Z".to_string()),
            );

            docs.push(MemoryDocument {
                id: Some(format!("doc-{}", i)),
                path: format!("memory/{}/note.md", i),
                content,
                metadata: serde_json::Value::Object(metadata),
                ..Default::default()
            });
        }

        let memory = QmdMemory::new(Arc::new(RwLock::new(docs.clone())));

        let queries = [
            "sunrise support group",
            "rendimiento de memoria",
            "alpha beta gamma",
            "counsel and charity race",
            "nonexistent query string",
        ];

        for query in queries {
            let normalized_query = normalize_query(query);
            let eval_now = jiff::Timestamp::now();
            // Compute reference ranking using reference_lexical_score_at with a single query timestamp
            let mut ref_scored: Vec<(f32, usize)> = docs
                .iter()
                .enumerate()
                .filter_map(|(idx, doc)| {
                    let s = crate::memory::qmd::search::scoring::reference_lexical_score_at(
                        doc,
                        &normalized_query,
                        eval_now,
                    );
                    (s > 0.0).then_some((s, idx))
                })
                .collect();
            let compare = |left: &(f32, usize), right: &(f32, usize)| {
                right
                    .0
                    .partial_cmp(&left.0)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| docs[left.1].path.cmp(&docs[right.1].path))
                    .then_with(|| left.1.cmp(&right.1))
            };
            ref_scored.sort_by(compare);
            ref_scored.truncate(10);
            let expected_paths: Vec<String> = ref_scored
                .into_iter()
                .map(|(_, idx)| docs[idx].path.clone())
                .collect();

            // Clear cache and search with search_with_cache_filtered
            memory.search_cache.write().await.clear();
            let result = search_with_cache_filtered(&memory, query, 10, None)
                .await
                .unwrap();
            let actual_paths: Vec<String> = result.documents.into_iter().map(|d| d.path).collect();

            assert_eq!(
                expected_paths, actual_paths,
                "Ranking mismatch for query '{}'",
                query
            );
        }
    }

    #[tokio::test]
    #[ignore = "manual benchmark for lexical scan on 532,000 synthetic documents"]
    async fn lexical_scan_bench_532k() {
        println!("Generating 532,000 synthetic MemoryDocuments...");
        let words = [
            "performance",
            "memoria",
            "rendimiento",
            "búsqueda",
            "ranking",
            "optimización",
            "execution",
            "sistema",
            "configuración",
            "parámetro",
            "vector",
            "algoritmo",
            "documento",
            "archivo",
            "registro",
            "contexto",
            "consulta",
            "híbrido",
            "lexical",
            "puntuación",
            "Xavier",
            "Rust",
            "mem_search",
            "context_search",
            "evaluación",
            "análisis",
            "desarrollo",
            "servidor",
            "proceso",
            "índice",
        ];
        let total_docs = 532_000;
        let mut docs = Vec::with_capacity(total_docs);
        for i in 0..total_docs {
            let num_words = 30 + (i % 180); // ~200 - 1500 chars
            let mut content = String::with_capacity(num_words * 10);
            for w in 0..num_words {
                let word = words[(i * 7 + w * 13) % words.len()];
                if w > 0 {
                    content.push(' ');
                }
                content.push_str(word);
            }

            let mut metadata = serde_json::Map::new();
            if i % 10 == 0 {
                let kind = match (i / 10) % 4 {
                    0 => "fact_atom",
                    1 => "entity_state",
                    2 => "temporal_event",
                    _ => "summary_fact",
                };
                metadata.insert(
                    "memory_kind".to_string(),
                    serde_json::Value::String(kind.to_string()),
                );
                metadata.insert(
                    "category".to_string(),
                    serde_json::Value::String("conversation".to_string()),
                );
                metadata.insert(
                    "created_at".to_string(),
                    serde_json::Value::String("2026-05-15T10:00:00Z".to_string()),
                );
            }

            docs.push(MemoryDocument {
                id: Some(format!("doc-{}", i)),
                path: format!("memory/{}/note.md", i),
                content,
                metadata: serde_json::Value::Object(metadata),
                ..Default::default()
            });
        }

        let memory = QmdMemory::new(Arc::new(RwLock::new(docs)));

        let queries = [
            "rendimiento de busqueda en rust",
            "Xavier memory ranking optimization",
            "analisis y desarrollo de algoritmo hibrido",
        ];

        println!("Running benchmark on 532k documents (limit 10)...");
        for (idx, q) in queries.iter().enumerate() {
            // Evict cache before query to ensure cache miss each time
            memory.search_cache.write().await.clear();

            let start = Instant::now();
            let res = search_with_cache_filtered(&memory, q, 10, None)
                .await
                .unwrap();
            let elapsed = start.elapsed();
            println!(
                "Query {} (\"{}\"): {:.2} ms (returned {} docs, cache_hit: {})",
                idx + 1,
                q,
                elapsed.as_secs_f64() * 1000.0,
                res.documents.len(),
                res.cache_hit
            );
        }
    }
}

#[cfg(test)]
mod cache_invalidation_regression {
    use super::*;
    use crate::memory::semantic_cache::{QueryEmbedder, SemanticCache};
    use crate::memory::sqlite_vec_store::{VecSqliteMemoryStore, VecSqliteStoreConfig};
    use crate::search::hooks::SearchHook;
    use crate::search::hybrid::HybridSearcher;
    use crate::search::rrf::ScoredResult;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use tokio::sync::RwLock;

    struct ConstEmbedder;
    impl QueryEmbedder for ConstEmbedder {
        fn embed<'a>(
            &'a self,
            _input: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<f32>>> + Send + 'a>> {
            Box::pin(async { Ok(vec![1.0, 0.0]) })
        }
    }

    struct InvalidateOnFirstEmbed {
        memory: Arc<QmdMemory>,
        triggered: AtomicBool,
    }
    impl QueryEmbedder for InvalidateOnFirstEmbed {
        fn embed<'a>(
            &'a self,
            _input: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<f32>>> + Send + 'a>> {
            Box::pin(async move {
                if !self.triggered.swap(true, Ordering::SeqCst) {
                    self.memory.invalidate_cache().await;
                }
                Ok(vec![1.0, 0.0])
            })
        }
    }

    struct DeleteOnPostQueryHook {
        memory: Arc<QmdMemory>,
        target_path: String,
    }
    #[async_trait::async_trait]
    impl SearchHook for DeleteOnPostQueryHook {
        fn name(&self) -> &str {
            "delete-on-post-query"
        }
        async fn post_query(&self, _: &str, _: &mut Vec<ScoredResult>) -> anyhow::Result<()> {
            let _ = self.memory.delete(&self.target_path).await?;
            Ok(())
        }
    }

    fn locked_hybrid_searcher() -> HybridSearcher {
        let _env = crate::settings::tests::TempEnv::new();
        HybridSearcher::new()
    }

    async fn open_memory(db_path: std::path::PathBuf, ws: &str) -> (QmdMemory, Arc<SemanticCache>) {
        let store = Arc::new(
            VecSqliteMemoryStore::new(VecSqliteStoreConfig {
                path: db_path,
                embedding_dimensions: 4,
            })
            .await
            .expect("init store"),
        );
        let memory = QmdMemory::new_with_workspace(Arc::new(RwLock::new(Vec::new())), ws);
        memory.set_store(store).await;
        memory.init().await.expect("init memory");
        let semantic_cache = Arc::new(
            SemanticCache::new_with_embedder(0.95, Arc::new(ConstEmbedder))
                .with_mutation_epoch(memory.shared_mutation_epoch()),
        );
        memory.attach_semantic_cache(&semantic_cache);
        (memory, semantic_cache)
    }

    #[tokio::test]
    async fn write_delete_restart_invalidates_all_caches_and_returns_zero_hits() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("unified_cache_invalidation.db");
        let ws = "unified-cache-invalidation-ws";
        let query = "cobalt lantern ephemeral";
        let hybrid = locked_hybrid_searcher();

        {
            let (memory, semantic_cache) = open_memory(db_path.clone(), ws).await;
            let e0 = memory.mutation_epoch();
            let doc_id = memory
                .add_document(
                    "notes/ephemeral.md".into(),
                    "unique cobalt lantern ephemeral record".into(),
                    serde_json::json!({}),
                )
                .await
                .expect("add");
            let e1 = memory.mutation_epoch();
            assert!(e1 > e0, "write must increment mutation epoch");

            // Populate lexical, hybrid, and semantic caches
            let lex1 = memory
                .search_with_cache_filtered(query, 5, None)
                .await
                .unwrap();
            assert_eq!((lex1.documents.len(), lex1.cache_hit), (1, false));
            let lex2 = memory
                .search_with_cache_filtered(query, 5, None)
                .await
                .unwrap();
            assert_eq!((lex2.documents.len(), lex2.cache_hit), (1, true));
            assert_eq!(
                hybrid.search(&memory, query, 5, None).await.unwrap().len(),
                1
            );
            semantic_cache.put(query, "cached lantern").await.unwrap();
            assert_eq!(
                semantic_cache.get(query).await.unwrap().as_deref(),
                Some("cached lantern")
            );

            // Update increments epoch and invalidates all caches
            let mut doc = memory.get(&doc_id).await.unwrap().unwrap();
            doc.content = "updated cobalt lantern ephemeral record".into();
            memory.update(doc).await.unwrap();
            let e2 = memory.mutation_epoch();
            assert!(e2 > e1, "update must increment mutation epoch");
            assert!(semantic_cache.get(query).await.unwrap().is_none());

            // Re-populate all caches before delete
            let _ = memory
                .search_with_cache_filtered(query, 5, None)
                .await
                .unwrap();
            let _ = hybrid.search(&memory, query, 5, None).await.unwrap();
            semantic_cache.put(query, "updated lantern").await.unwrap();
            assert!(semantic_cache.get(query).await.unwrap().is_some());

            // Delete and verify zero hits across all caches immediately
            assert!(memory.delete("notes/ephemeral.md").await.unwrap().is_some());
            assert!(
                memory.mutation_epoch() > e2,
                "delete must increment mutation epoch"
            );

            let lex_after = memory
                .search_with_cache_filtered(query, 5, None)
                .await
                .unwrap();
            assert!(lex_after.documents.is_empty() && !lex_after.cache_hit);
            assert!(hybrid
                .search(&memory, query, 5, None)
                .await
                .unwrap()
                .is_empty());
            assert!(semantic_cache.get(query).await.unwrap().is_none());
        }

        // Restart from persisted SQLite DB and verify zero hits across all caches
        let (restarted_mem, restarted_sem) = open_memory(db_path, ws).await;
        assert!(restarted_mem
            .search_with_cache_filtered(query, 5, None)
            .await
            .unwrap()
            .documents
            .is_empty());
        assert!(hybrid
            .search(&restarted_mem, query, 5, None)
            .await
            .unwrap()
            .is_empty());
        assert!(restarted_sem.get(query).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn concurrent_invalidation_prevents_stale_cache_inserts() {
        // 1. Lexical search_cache guard during spawn_blocking
        let docs = (0..2000)
            .map(|i| MemoryDocument {
                id: Some(format!("lex-{i}")),
                path: format!("docs/{i:04}"),
                content: "ephemeral_concurrency_token rust ".repeat(50),
                ..Default::default()
            })
            .collect();
        let lex_memory =
            QmdMemory::new_with_workspace(Arc::new(RwLock::new(docs)), "concurrency-lexical-ws");
        let search = lex_memory.search_with_cache_filtered("ephemeral_concurrency_token", 5, None);
        tokio::pin!(search);
        let yielded = std::future::poll_fn(|cx| {
            std::task::Poll::Ready(search.as_mut().poll(cx).is_pending())
        })
        .await;
        assert!(yielded, "lexical search should yield into spawn_blocking");
        lex_memory.invalidate_cache().await;
        let _ = search.await.unwrap();
        assert!(lex_memory.search_cache.read().await.is_empty());

        // 2. Hybrid HYBRID_SEARCH_CACHE guard during search execution
        let hyb_memory = Arc::new(QmdMemory::new_with_workspace(
            Arc::new(RwLock::new(Vec::new())),
            "concurrency-hybrid-ws",
        ));
        hyb_memory
            .add_document(
                "hybrid/doc1.md".into(),
                "hybrid_concurrency_token fox".into(),
                serde_json::json!({}),
            )
            .await
            .unwrap();
        let mut racing = locked_hybrid_searcher();
        racing.hooks.add_hook(Arc::new(DeleteOnPostQueryHook {
            memory: Arc::clone(&hyb_memory),
            target_path: "hybrid/doc1.md".into(),
        }));
        let _ = racing
            .search(&hyb_memory, "hybrid_concurrency_token", 5, None)
            .await
            .unwrap();
        let clean = locked_hybrid_searcher();
        assert!(clean
            .search(&hyb_memory, "hybrid_concurrency_token", 5, None)
            .await
            .unwrap()
            .is_empty());

        // 3. SemanticCache::put and put_if_epoch guard during concurrent invalidation
        let sem_memory = Arc::new(QmdMemory::new_with_workspace(
            Arc::new(RwLock::new(Vec::new())),
            "concurrency-semantic-ws",
        ));
        let semantic_cache = Arc::new(
            SemanticCache::new_with_embedder(
                0.95,
                Arc::new(InvalidateOnFirstEmbed {
                    memory: Arc::clone(&sem_memory),
                    triggered: AtomicBool::new(false),
                }),
            )
            .with_mutation_epoch(sem_memory.shared_mutation_epoch()),
        );
        sem_memory.attach_semantic_cache(&semantic_cache);
        let stale_epoch = sem_memory.mutation_epoch();
        semantic_cache
            .put("cobalt lantern", "stale during embed")
            .await
            .unwrap();
        assert!(semantic_cache
            .get("cobalt lantern")
            .await
            .unwrap()
            .is_none());
        semantic_cache
            .put_if_epoch("cobalt lantern", "stale old epoch", stale_epoch)
            .await
            .unwrap();
        assert!(semantic_cache
            .get("cobalt lantern")
            .await
            .unwrap()
            .is_none());
    }
}
