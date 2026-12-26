//! Embedding-based search with pronoun resolution and query expansion.
//!
//! Generates query embeddings, resolves pronouns against known speakers,
//! expands queries with context terms, and performs filtered retrieval.

use anyhow::Result;

use crate::memory::qmd_memory::reader::generate_embedding;
use crate::memory::qmd_memory::types::MemoryDocument;
use crate::memory::qmd_memory::utils::*;
use crate::memory::qmd_memory::QmdMemory;
use crate::memory::schema::MemoryQueryFilters;

use super::hybrid::query_filtered;
use super::vector::{vsearch, vsearch_filtered};

/// Embedding-based search without filters.
pub async fn query_with_embedding(
    memory: &QmdMemory,
    query_text: &str,
    limit: usize,
) -> Result<Vec<MemoryDocument>> {
    query_with_embedding_filtered(memory, query_text, limit, None)
        .await
        .map(|r| r.documents)
}

/// Result of an embedding-based search, including degradation status.
pub struct EmbeddingSearchResult {
    pub documents: Vec<MemoryDocument>,
    pub degraded: bool,
}

/// Embedding-based search with optional filters.
pub async fn query_with_embedding_filtered(
    memory: &QmdMemory,
    query_text: &str,
    limit: usize,
    filters: Option<&MemoryQueryFilters>,
) -> Result<EmbeddingSearchResult> {
    // Before the deadline below: it bounds the search, not the first load.
    memory.ensure_loaded().await?;
    let global_deadline_ms = std::env::var("XAVIER_SEARCH_DEADLINE_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(2000);

    match tokio::time::timeout(
        std::time::Duration::from_millis(global_deadline_ms),
        query_with_embedding_filtered_inner(memory, query_text, limit, filters),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => {
            tracing::warn!(
                deadline_ms = global_deadline_ms,
                "search global deadline exceeded, degrading gracefully to cached BM25 results"
            );
            let fallback_docs = memory
                .search_with_cache_filtered(query_text, limit, filters)
                .await
                .map(|r| r.documents)
                .unwrap_or_default();
            Ok(EmbeddingSearchResult {
                documents: fallback_docs,
                degraded: true,
            })
        }
    }
}

/// Is stage-4 query expansion enabled?
///
/// Defaults to enabled (recall-friendly); set `XAVIER_SEARCH_EXPANSION=0` on nodes where
/// the second, longer-query search is too expensive for the latency budget.
fn expansion_enabled() -> bool {
    std::env::var("XAVIER_SEARCH_EXPANSION")
        .map(|v| {
            !matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off" | "no"
            )
        })
        .unwrap_or(true)
}

async fn query_with_embedding_filtered_inner(
    memory: &QmdMemory,
    query_text: &str,
    limit: usize,
    filters: Option<&MemoryQueryFilters>,
) -> Result<EmbeddingSearchResult> {
    let total_start = std::time::Instant::now();

    // Stage 1: Speaker extraction & pronoun resolution
    let stage1_start = std::time::Instant::now();
    let mut processed_query = query_text.to_string();

    let query_has_pronoun = {
        let q_lower = query_text.to_lowercase();
        q_lower.contains("she")
            || q_lower.contains("he")
            || q_lower.contains("her")
            || q_lower.contains("his")
            || q_lower.contains("him")
    };

    // Full-corpus scans are CPU-bound: keep them off the Tokio workers.
    let docs = std::sync::Arc::clone(&memory.docs).read_owned().await;
    let (locomo_only, speakers_list) = tokio::task::spawn_blocking(move || {
        let locomo_only = !docs.is_empty()
            && docs
                .iter()
                .all(|doc| is_locomo_document(&doc.path, &doc.metadata));
        let mut speakers_list = Vec::new();
        if query_has_pronoun {
            let mut all_speakers = std::collections::HashSet::new();
            for doc in docs.iter() {
                for speaker in extract_speakers(&doc.content) {
                    all_speakers.insert(speaker);
                }
            }
            speakers_list = all_speakers.into_iter().collect::<Vec<_>>();
        }
        (locomo_only, speakers_list)
    })
    .await
    .map_err(|e| anyhow::anyhow!("corpus scan task failed: {e}"))?;

    if !speakers_list.is_empty() {
        processed_query = resolve_pronouns(&processed_query, &speakers_list);
    }

    if let Some(target_speaker) = extract_speaker_from_query(query_text) {
        if !processed_query.contains(&target_speaker) {
            processed_query = format!("{} {}", target_speaker, processed_query);
        }
    }
    let stage1_duration = stage1_start.elapsed();

    if locomo_only {
        let res = query_filtered(memory, &processed_query, Vec::new(), limit, filters)
            .await
            .map(|docs| EmbeddingSearchResult {
                documents: docs,
                degraded: false,
            });
        tracing::info!(
            total_ms = total_start.elapsed().as_millis(),
            stage1_ms = stage1_duration.as_millis(),
            degraded = false,
            locomo_only = true,
            "search completed"
        );
        return res;
    }

    // Stage 2: Query embedding generation
    let stage2_start = std::time::Instant::now();
    let timeout_ms = std::env::var("XAVIER_EMBEDDING_FALLBACK_BUDGET_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(2000);

    let (query_vector, degraded) = match tokio::time::timeout(
        std::time::Duration::from_millis(timeout_ms),
        generate_embedding(&processed_query),
    )
    .await
    {
        Ok(Ok(v)) if !v.is_empty() => (v, false),
        Ok(Ok(_)) => (Vec::new(), true),
        Ok(Err(e)) => {
            tracing::warn!(
                error = %e,
                "embedding generation failed, falling back to BM25/substring"
            );
            (Vec::new(), true)
        }
        Err(_) => {
            tracing::warn!(
                timeout_ms = timeout_ms,
                "embedding generation timed out, falling back to BM25/substring"
            );
            (Vec::new(), true)
        }
    };
    let stage2_duration = stage2_start.elapsed();

    if query_vector.is_empty() {
        let res = memory
            .search_with_cache_filtered(&processed_query, limit, filters)
            .await
            .map(|r| EmbeddingSearchResult {
                documents: r.documents,
                degraded,
            });
        tracing::info!(
            total_ms = total_start.elapsed().as_millis(),
            stage1_ms = stage1_duration.as_millis(),
            stage2_ms = stage2_duration.as_millis(),
            degraded = degraded,
            "search completed (no vector)"
        );
        return res;
    }

    // Stage 3: Hybrid vector retrieval
    let stage3_start = std::time::Instant::now();
    let initial_results = vsearch_filtered(memory, query_vector.clone(), 3, filters)
        .await
        .unwrap_or_default();
    let stage3_duration = stage3_start.elapsed();

    // Stage 4: Reranking & expansion
    let stage4_start = std::time::Instant::now();
    // Expansion issues a SECOND full search with a longer query. On large corpora that
    // dominates the request (measured 12-53s on a 35k-memory store while the first pass
    // stayed at 0.1-0.4s) and it only adds recall on top of results already computed.
    // Latency-critical nodes can disable it with XAVIER_SEARCH_EXPANSION=0.
    if expansion_enabled() && !initial_results.is_empty() {
        let mut context_terms = Vec::new();

        let common_words: std::collections::HashSet<&str> = std::collections::HashSet::from_iter([
            "the", "a", "an", "is", "are", "was", "were", "be", "been", "being", "have", "has",
            "had", "do", "does", "did", "will", "would", "could", "should", "may", "might", "must",
            "shall", "can", "need", "dare", "to", "of", "in", "for", "on", "with", "at", "by",
            "from", "as", "into", "through", "during", "before", "after", "above", "below", "that",
            "this", "these", "those", "it", "its", "they", "them", "what", "which", "who", "whom",
            "whose", "where", "when", "why", "how",
        ]);

        for doc in initial_results.iter().take(2) {
            for word in doc.content.split_whitespace() {
                let w_clean = word
                    .trim_matches(|c: char| !c.is_alphanumeric())
                    .to_lowercase();
                if w_clean.len() >= 4
                    && !common_words.contains(w_clean.as_str())
                    && !processed_query.to_lowercase().contains(&w_clean)
                {
                    context_terms.push(w_clean);
                }
            }
        }

        if context_terms.len() >= 2 {
            let expanded_query = format!("{} {}", processed_query, context_terms.join(" "));
            let expanded_vector = match tokio::time::timeout(
                std::time::Duration::from_millis(timeout_ms),
                generate_embedding(&expanded_query),
            )
            .await
            {
                Ok(Ok(vector)) => vector,
                _ => Vec::new(),
            };
            if !expanded_vector.is_empty() {
                // Merge, don't replace: the expanded query widens recall, but
                // the original query's ranking (exact/unique-token matches)
                // keeps priority. Pure replacement buried exact matches below
                // take(limit) whenever expansion terms matched other docs.
                let base = query_filtered(
                    memory,
                    &processed_query,
                    query_vector.clone(),
                    limit,
                    filters,
                )
                .await
                .unwrap_or_default();
                let mut seen: std::collections::HashSet<String> = base
                    .iter()
                    .map(|d| d.id.clone().unwrap_or_else(|| format!("path:{}", d.path)))
                    .collect();
                let mut merged = base;
                if let Ok(expanded_docs) =
                    query_filtered(memory, &expanded_query, expanded_vector, limit, filters).await
                {
                    for d in expanded_docs {
                        let key = d.id.clone().unwrap_or_else(|| format!("path:{}", d.path));
                        if seen.insert(key) {
                            merged.push(d);
                        }
                    }
                }
                merged.truncate(limit);
                let res = Ok(EmbeddingSearchResult {
                    documents: merged,
                    degraded: false,
                });
                tracing::info!(
                    total_ms = total_start.elapsed().as_millis(),
                    stage1_ms = stage1_duration.as_millis(),
                    stage2_ms = stage2_duration.as_millis(),
                    stage3_ms = stage3_duration.as_millis(),
                    stage4_ms = stage4_start.elapsed().as_millis(),
                    degraded = false,
                    expanded = true,
                    "search completed"
                );
                return res;
            }
        }
    }

    let res = query_filtered(memory, &processed_query, query_vector, limit, filters)
        .await
        .map(|docs| EmbeddingSearchResult {
            documents: docs,
            degraded,
        });
    tracing::info!(
        total_ms = total_start.elapsed().as_millis(),
        stage1_ms = stage1_duration.as_millis(),
        stage2_ms = stage2_duration.as_millis(),
        stage3_ms = stage3_duration.as_millis(),
        stage4_ms = stage4_start.elapsed().as_millis(),
        degraded = degraded,
        expanded = false,
        "search completed"
    );
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::RwLock as AsyncRwLock;

    const TEST_DIM: usize = 8;

    #[test]
    fn test_expansion_gate_env() {
        let _temp_env = crate::settings::tests::TempEnv::new();

        std::env::remove_var("XAVIER_SEARCH_EXPANSION");
        assert!(expansion_enabled(), "expansion must default to enabled");

        for off in ["0", "false", "OFF", "No"] {
            std::env::set_var("XAVIER_SEARCH_EXPANSION", off);
            assert!(!expansion_enabled(), "'{off}' must disable expansion");
        }
        for on in ["1", "true", "yes", "on"] {
            std::env::set_var("XAVIER_SEARCH_EXPANSION", on);
            assert!(expansion_enabled(), "'{on}' must keep expansion enabled");
        }

        std::env::remove_var("XAVIER_SEARCH_EXPANSION");
    }

    fn test_doc(path: &str, content: &str) -> MemoryDocument {
        MemoryDocument {
            id: Some(path.to_string()),
            path: path.to_string(),
            content: content.to_string(),
            metadata: serde_json::json!({}),
            embedding: vec![0.5; TEST_DIM],
            ..Default::default()
        }
    }

    /// Minimal HTTP stub: fast on every route except POST /api/embed bodies
    /// containing `slow_marker`, which sleep `slow_secs` before responding.
    async fn run_slow_embed_server(slow_marker: &'static str, slow_secs: u64) -> String {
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
                    let body_str = String::from_utf8_lossy(&body);
                    let (payload, status) = if head.starts_with("GET /v1/models") {
                        (
                            r#"{"object":"list","data":[{"id":"test-embed","object":"model"}]}"#
                                .to_string(),
                            200,
                        )
                    } else if head.starts_with("POST /api/embed") {
                        if body_str.contains(slow_marker) {
                            tokio::time::sleep(Duration::from_secs(slow_secs)).await;
                        }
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

    /// The query-expansion embedding call must respect
    /// XAVIER_EMBEDDING_FALLBACK_BUDGET_MS instead of hanging on a slow
    /// provider (P0: POST /v1/memories/search hung, connections piled up).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)]
    async fn test_expanded_embedding_uses_fallback_budget() {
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
        // "registration" only appears in the *expanded* query (as a context
        // term from the docs), so only the second embedding call is slow.
        let base = run_slow_embed_server("registration", 3).await;
        std::env::set_var("XAVIER_OLLAMA_URL", format!("{base}/api/embed"));
        std::env::set_var("XAVIER_OLLAMA_MODEL", "test-embed");
        std::env::set_var("XAVIER_OLLAMA_DIMS", TEST_DIM.to_string());
        std::env::set_var("_XAVIER_TEST_OLLAMA_PROBE_URL", format!("{base}/v1/models"));
        std::env::set_var("XAVIER_EMBEDDING_FALLBACK_BUDGET_MS", "500");

        let docs = vec![
            test_doc("notes/alpha", "alpha cluster registration workflow ledger"),
            test_doc("notes/beta", "alpha cluster registration workflow index"),
        ];
        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(docs)));

        let start = Instant::now();
        let result = query_with_embedding_filtered(&memory, "node provisioning", 5, None)
            .await
            .expect("search must not fail");
        let elapsed = start.elapsed();

        std::env::remove_var("_XAVIER_TEST_OLLAMA_PROBE_URL");

        assert!(
            !result.degraded,
            "first embedding must succeed so the expansion path is exercised"
        );
        assert!(
            !result.documents.is_empty(),
            "hybrid search must return docs"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "expanded embedding must respect the 500ms fallback budget, took {elapsed:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)]
    async fn test_global_search_deadline_degrades_gracefully() {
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
            "XAVIER_SEARCH_DEADLINE_MS",
            "OPENAI_API_KEY",
            "XAVIER_EMBEDDING_API_KEY",
        ] {
            std::env::remove_var(key);
        }

        // Server sleeps for 3 seconds on all embed requests
        let base = run_slow_embed_server("node", 3).await;
        std::env::set_var("XAVIER_OLLAMA_URL", format!("{base}/api/embed"));
        std::env::set_var("XAVIER_OLLAMA_MODEL", "test-embed");
        std::env::set_var("XAVIER_OLLAMA_DIMS", TEST_DIM.to_string());
        std::env::set_var("_XAVIER_TEST_OLLAMA_PROBE_URL", format!("{base}/v1/models"));
        std::env::set_var("XAVIER_SEARCH_DEADLINE_MS", "300");

        let docs = vec![test_doc(
            "notes/alpha",
            "alpha cluster node provisioning workflow",
        )];
        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(docs)));

        let start = Instant::now();
        let result = query_with_embedding_filtered(&memory, "node provisioning", 5, None)
            .await
            .expect("search must not error on deadline expiration");
        let elapsed = start.elapsed();

        std::env::remove_var("_XAVIER_TEST_OLLAMA_PROBE_URL");

        assert!(
            result.degraded,
            "search result must mark degraded = true when global deadline is hit"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "search must abort within global deadline (~300ms), took {elapsed:?}"
        );
        assert!(
            !result.documents.is_empty(),
            "search should return cached/BM25 documents on fallback"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)]
    async fn test_fresh_doc_without_embedding_found_lexically() {
        // WS1 regression: a freshly written doc whose embedding is still
        // pending (empty vector, e.g. provider hiccup at write time) must
        // remain retrievable through the lexical fallback path.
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
            "OPENAI_API_KEY",
            "XAVIER_EMBEDDING_API_KEY",
        ] {
            std::env::remove_var(key);
        }

        let mut pending = test_doc("notes/fresh-ws1", "ws1marker fresh document vector pending");
        pending.embedding = Vec::new();
        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(vec![pending])));

        // Zero fallback budget forces the query-vector timeout deterministically,
        // regardless of whether a provider is reachable in this environment.
        std::env::set_var("XAVIER_EMBEDDING_FALLBACK_BUDGET_MS", "0");

        let result = query_with_embedding_filtered(&memory, "ws1marker", 5, None)
            .await
            .expect("search must not fail");
        assert!(
            result.degraded,
            "query embedding is unavailable, result must be marked degraded"
        );
        assert!(
            result.documents.iter().any(|d| d.path == "notes/fresh-ws1"),
            "fresh vector-pending doc must be found lexically"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)]
    async fn test_expansion_merge_keeps_exact_match() {
        // Regression: stage-4 expansion used to REPLACE results, burying
        // unique-token docs below take(limit). The merged path keeps the
        // original query ranking first and appends expansion-only docs.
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
            "OPENAI_API_KEY",
            "XAVIER_EMBEDDING_API_KEY",
        ] {
            std::env::remove_var(key);
        }
        let base = run_slow_embed_server("___never_matches___", 0).await;
        std::env::set_var("XAVIER_OLLAMA_URL", format!("{base}/api/embed"));
        std::env::set_var("XAVIER_OLLAMA_MODEL", "test-embed");
        std::env::set_var("XAVIER_OLLAMA_DIMS", TEST_DIM.to_string());
        std::env::set_var("_XAVIER_TEST_OLLAMA_PROBE_URL", format!("{base}/v1/models"));

        let docs = vec![
            test_doc("notes/fresh", "zzmergeprobe isolation probe"),
            test_doc(
                "notes/other-a",
                "alpha cluster registration workflow ledger",
            ),
            test_doc("notes/other-b", "alpha cluster registration workflow index"),
        ];
        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(docs)));

        let result = query_with_embedding_filtered(&memory, "zzmergeprobe", 2, None)
            .await
            .expect("search must not fail");
        std::env::remove_var("_XAVIER_TEST_OLLAMA_PROBE_URL");
        assert!(
            result.documents.iter().any(|d| d.path == "notes/fresh"),
            "exact-match doc must survive expansion merge"
        );
        assert_eq!(
            result.documents.first().map(|d| d.path.as_str()),
            Some("notes/fresh"),
            "original-query ranking keeps priority over expansion"
        );
    }
}
