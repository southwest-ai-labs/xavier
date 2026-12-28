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

use super::hybrid::{
    expansion_budget, query_filtered, query_filtered_with_vector_results, search_deadline,
};
use super::vector::vsearch_filtered;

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
#[derive(Clone)]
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
    let deadline = search_deadline();
    // Best answer so far: hitting the deadline must not throw away finished work.
    let best = std::sync::Mutex::new(None);

    match tokio::time::timeout(
        deadline,
        query_with_embedding_filtered_inner(memory, query_text, limit, filters, &best),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => {
            let best = best.into_inner().unwrap_or_else(|e| e.into_inner());
            tracing::warn!(
                deadline_ms = deadline.as_millis() as u64,
                partial = best.is_some(),
                "search deadline exceeded, answering with the results found so far"
            );
            if let Some(best) = best {
                return Ok(best);
            }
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
    best: &std::sync::Mutex<Option<EmbeddingSearchResult>>,
) -> Result<EmbeddingSearchResult> {
    let keep_best = |documents: Vec<MemoryDocument>, degraded: bool| {
        *best.lock().unwrap_or_else(|e| e.into_inner()) = Some(EmbeddingSearchResult {
            documents,
            degraded,
        });
    };
    let total_start = std::time::Instant::now();

    // Stage 1: Speaker extraction & pronoun resolution
    let stage1_start = std::time::Instant::now();
    let mut processed_query = query_text.to_string();

    // Whole words: "the" contains "he", and a match reads the whole corpus.
    let query_has_pronoun = query_text
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| {
            ["she", "he", "her", "his", "him"]
                .iter()
                .any(|pronoun| word.eq_ignore_ascii_case(pronoun))
        });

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

    // The keyword search runs meanwhile. Its result is the answer if the vector
    // search does not finish, and is cached for the hybrid ranking below.
    let keyword_search = async {
        let found = memory
            .search_with_cache_filtered(&processed_query, limit, filters)
            .await?;
        keep_best(found.documents, true);
        anyhow::Ok(())
    };
    let embedding = tokio::time::timeout(
        std::time::Duration::from_millis(timeout_ms),
        generate_embedding(&processed_query),
    );
    let (keyword_search, embedding) = tokio::join!(keyword_search, embedding);
    keyword_search?;

    let (query_vector, degraded) = match embedding {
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
    let precomputed_vector_results = if expansion_enabled() {
        Some(
            vsearch_filtered(memory, query_vector.clone(), limit.max(3), filters)
                .await
                .unwrap_or_default(),
        )
    } else {
        None
    };
    let stage3_duration = stage3_start.elapsed();

    // Stage 4: Reranking & expansion
    let stage4_start = std::time::Instant::now();
    let base_vector_results = precomputed_vector_results.clone().map(|mut hits| {
        hits.truncate(limit);
        hits
    });
    let base = query_filtered_with_vector_results(
        memory,
        &processed_query,
        query_vector,
        limit,
        filters,
        base_vector_results,
    )
    .await?;
    keep_best(base.clone(), false);

    // Expansion issues a SECOND full search with a longer query. It only adds recall
    // on top of `base`, so it gets a small budget of its own and `base` is the answer
    // when that runs out. XAVIER_SEARCH_EXPANSION=0 disables it.
    let expanded = tokio::time::timeout(
        expansion_budget(),
        expanded_search(
            memory,
            &processed_query,
            precomputed_vector_results.as_deref().unwrap_or_default(),
            limit,
            filters,
            std::time::Duration::from_millis(timeout_ms),
        ),
    )
    .await
    .unwrap_or_default();
    let expanded_hits = expanded.len();

    // Merge, don't replace: the ranking of the original query keeps priority.
    // Pure replacement buried exact matches below take(limit) whenever the
    // expansion terms matched other docs.
    let mut documents = base;
    let mut seen: std::collections::HashSet<String> = documents.iter().map(document_key).collect();
    documents.extend(
        expanded
            .into_iter()
            .filter(|doc| seen.insert(document_key(doc))),
    );
    documents.truncate(limit);
    tracing::info!(
        total_ms = total_start.elapsed().as_millis(),
        stage1_ms = stage1_duration.as_millis(),
        stage2_ms = stage2_duration.as_millis(),
        stage3_ms = stage3_duration.as_millis(),
        stage4_ms = stage4_start.elapsed().as_millis(),
        degraded = false,
        expanded_hits,
        "search completed"
    );
    Ok(EmbeddingSearchResult {
        documents,
        degraded: false,
    })
}

fn document_key(doc: &MemoryDocument) -> String {
    doc.id
        .clone()
        .unwrap_or_else(|| format!("path:{}", doc.path))
}

/// Search again with terms taken from the best vector hits. Empty when there is
/// nothing to add.
async fn expanded_search(
    memory: &QmdMemory,
    query: &str,
    vector_hits: &[MemoryDocument],
    limit: usize,
    filters: Option<&MemoryQueryFilters>,
    embedding_timeout: std::time::Duration,
) -> Vec<MemoryDocument> {
    let query_lower = query.to_lowercase();
    let common_words: std::collections::HashSet<&str> = std::collections::HashSet::from_iter([
        "the", "a", "an", "is", "are", "was", "were", "be", "been", "being", "have", "has", "had",
        "do", "does", "did", "will", "would", "could", "should", "may", "might", "must", "shall",
        "can", "need", "dare", "to", "of", "in", "for", "on", "with", "at", "by", "from", "as",
        "into", "through", "during", "before", "after", "above", "below", "that", "this", "these",
        "those", "it", "its", "they", "them", "what", "which", "who", "whom", "whose", "where",
        "when", "why", "how",
    ]);

    let mut context_terms = Vec::new();
    for doc in vector_hits.iter().take(2) {
        for word in doc.content.split_whitespace() {
            let term = word
                .trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase();
            if term.len() >= 4
                && !common_words.contains(term.as_str())
                && !query_lower.contains(&term)
            {
                context_terms.push(term);
            }
        }
    }
    if context_terms.len() < 2 {
        return Vec::new();
    }

    let expanded_query = format!("{query} {}", context_terms.join(" "));
    let embedding = tokio::time::timeout(embedding_timeout, generate_embedding(&expanded_query));
    match embedding.await {
        Ok(Ok(vector)) if !vector.is_empty() => {
            query_filtered(memory, &expanded_query, vector, limit, filters)
                .await
                .unwrap_or_default()
        }
        _ => Vec::new(),
    }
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

    /// The second search for the expansion used up the deadline, and the finished
    /// vector search was thrown away for a keyword-only answer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)]
    async fn a_slow_expansion_does_not_degrade_a_finished_search() {
        let _temp_env = crate::settings::tests::TempEnv::new();
        for key in [
            "XAVIER_EMBEDDING_PROVIDER_MODE",
            "XAVIER_EMBED_PROVIDER",
            "XAVIER_EMBEDDER",
            "XAVIER_EMBEDDING_URL",
            "XAVIER_EMBEDDING_LOCAL_URL",
            "XAVIER_EMBEDDING_MODEL",
            "XAVIER_EMBEDDING_FALLBACK_BUDGET_MS",
            "XAVIER_SEARCH_EXPANSION",
            "XAVIER_SEARCH_EXPANSION_BUDGET_MS",
        ] {
            std::env::remove_var(key);
        }
        let base = run_slow_embed_server("registration", 5).await;
        std::env::set_var("XAVIER_OLLAMA_URL", format!("{base}/api/embed"));
        std::env::set_var("XAVIER_OLLAMA_MODEL", "test-embed");
        std::env::set_var("XAVIER_OLLAMA_DIMS", TEST_DIM.to_string());
        std::env::set_var("_XAVIER_TEST_OLLAMA_PROBE_URL", format!("{base}/v1/models"));
        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(vec![
            test_doc("notes/alpha", "alpha cluster registration workflow ledger"),
            test_doc("notes/beta", "alpha cluster registration workflow index"),
        ])));

        // The expansion stops at its own budget, and the deadline alone keeps the
        // finished search as well.
        for (deadline_ms, expansion_ms) in [("4000", "200"), ("800", "4000")] {
            std::env::set_var("XAVIER_SEARCH_DEADLINE_MS", deadline_ms);
            std::env::set_var("XAVIER_SEARCH_EXPANSION_BUDGET_MS", expansion_ms);
            let start = Instant::now();
            let result = query_with_embedding_filtered(&memory, "node provisioning", 5, None)
                .await
                .expect("search must not fail");
            let elapsed = start.elapsed();
            // No document has a word of the query: only the vector search finds them.
            assert_eq!(result.documents.len(), 2, "deadline {deadline_ms}");
            assert!(!result.degraded, "deadline {deadline_ms}");
            assert!(elapsed < Duration::from_secs(2), "took {elapsed:?}");
        }
        std::env::remove_var("_XAVIER_TEST_OLLAMA_PROBE_URL");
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)]
    async fn test_base_vector_scan_runs_once_per_request() {
        use std::sync::atomic::Ordering;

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
            "XAVIER_SEARCH_EXPANSION",
            "OPENAI_API_KEY",
            "XAVIER_EMBEDDING_API_KEY",
            "XAVIER_EMBEDDING_CLOUD_MODEL",
        ] {
            std::env::remove_var(key);
        }

        let base = run_slow_embed_server("___never_matches___", 0).await;
        std::env::set_var("XAVIER_OLLAMA_URL", format!("{base}/api/embed"));
        std::env::set_var("XAVIER_OLLAMA_MODEL", "test-embed");
        std::env::set_var("XAVIER_OLLAMA_DIMS", TEST_DIM.to_string());
        std::env::set_var("_XAVIER_TEST_OLLAMA_PROBE_URL", format!("{base}/v1/models"));

        let docs = vec![
            test_doc("notes/alpha", "alpha cluster registration workflow ledger"),
            test_doc("notes/beta", "alpha cluster registration workflow index"),
            test_doc("notes/gamma", "beta storage replication monitor"),
        ];
        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(docs)));

        // 1. XAVIER_SEARCH_EXPANSION=0: Stage 3 skipped, only 1 base scan inside query_filtered.
        std::env::set_var("XAVIER_SEARCH_EXPANSION", "0");
        super::super::vector::TEST_VSEARCH_FILTERED_CALLS.store(0, Ordering::SeqCst);
        let res_no_exp = query_with_embedding_filtered(&memory, "node provisioning", 2, None)
            .await
            .expect("search with expansion disabled must succeed");
        let calls_no_exp = super::super::vector::TEST_VSEARCH_FILTERED_CALLS.load(Ordering::SeqCst);
        assert!(!res_no_exp.degraded);
        assert_eq!(
            calls_no_exp, 1,
            "expansion=0 must run vsearch_filtered exactly once, got {calls_no_exp}"
        );

        // 2. XAVIER_SEARCH_EXPANSION=1 with expansion succeeding:
        //    1 base scan in Stage 3 (reused in base hybrid fusion) + 1 expanded scan = 2 total.
        std::env::set_var("XAVIER_SEARCH_EXPANSION", "1");
        super::super::vector::TEST_VSEARCH_FILTERED_CALLS.store(0, Ordering::SeqCst);
        let res_exp = query_with_embedding_filtered(&memory, "node provisioning", 2, None)
            .await
            .expect("search with expansion enabled must succeed");
        let calls_exp = super::super::vector::TEST_VSEARCH_FILTERED_CALLS.load(Ordering::SeqCst);
        assert!(!res_exp.degraded);
        assert_eq!(
            calls_exp, 2,
            "expansion=1 (expanded) must run vsearch_filtered twice (1 base + 1 expanded), got {calls_exp}"
        );

        // 3. XAVIER_SEARCH_EXPANSION=1 when no expansion terms qualify (< 2 context terms):
        //    1 base scan in Stage 3 (reused in non-expanded fallback) = 1 total.
        let short_docs = vec![test_doc("notes/short", "ok hi")];
        let short_memory = QmdMemory::new(Arc::new(AsyncRwLock::new(short_docs)));
        super::super::vector::TEST_VSEARCH_FILTERED_CALLS.store(0, Ordering::SeqCst);
        let res_no_terms =
            query_with_embedding_filtered(&short_memory, "node provisioning", 2, None)
                .await
                .expect("search without expansion terms must succeed");
        let calls_no_terms =
            super::super::vector::TEST_VSEARCH_FILTERED_CALLS.load(Ordering::SeqCst);
        assert!(!res_no_terms.degraded);
        assert_eq!(
            calls_no_terms, 1,
            "expansion=1 (no expansion terms) must run vsearch_filtered exactly once, got {calls_no_terms}"
        );

        std::env::remove_var("_XAVIER_TEST_OLLAMA_PROBE_URL");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_precomputed_vector_results_match_direct_query_filtered() {
        let query_vec = vec![1.0, 0.5, 0.25, 0.0, 0.0, 0.0, 0.0, 0.0];
        let docs = vec![
            MemoryDocument {
                id: Some("d0".into()),
                path: "notes/d0".into(),
                content: "alpha cluster deployment".into(),
                metadata: serde_json::json!({"kind": "document"}),
                embedding: vec![1.0, 0.5, 0.25, 0.0, 0.0, 0.0, 0.0, 0.0],
                ..Default::default()
            },
            MemoryDocument {
                id: Some("d1".into()),
                path: "notes/d1".into(),
                content: "alpha beta service".into(),
                metadata: serde_json::json!({"kind": "document"}),
                embedding: vec![0.8, 0.6, 0.1, 0.0, 0.0, 0.0, 0.0, 0.0],
                ..Default::default()
            },
            MemoryDocument {
                id: Some("d2".into()),
                path: "notes/d2".into(),
                content: "gamma delta storage".into(),
                metadata: serde_json::json!({"kind": "document"}),
                embedding: vec![0.6, 0.4, 0.3, 0.2, 0.0, 0.0, 0.0, 0.0],
                ..Default::default()
            },
            MemoryDocument {
                id: Some("d3".into()),
                path: "notes/d3".into(),
                content: "epsilon zeta network".into(),
                metadata: serde_json::json!({"kind": "document"}),
                embedding: vec![0.4, 0.3, 0.2, 0.1, 0.5, 0.0, 0.0, 0.0],
                ..Default::default()
            },
        ];
        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(docs)));

        for limit in [0usize, 1, 2, 3, 5] {
            let direct = query_filtered(&memory, "alpha", query_vec.clone(), limit, None)
                .await
                .expect("direct query_filtered");
            let mut precomputed = vsearch_filtered(&memory, query_vec.clone(), limit.max(3), None)
                .await
                .expect("vsearch_filtered");
            precomputed.truncate(limit);
            let reused = query_filtered_with_vector_results(
                &memory,
                "alpha",
                query_vec.clone(),
                limit,
                None,
                Some(precomputed),
            )
            .await
            .expect("reused query_filtered_with_vector_results");

            let direct_summary: Vec<(Option<&str>, &str, f32)> = direct
                .iter()
                .map(|d| (d.id.as_deref(), d.path.as_str(), d.score))
                .collect();
            let reused_summary: Vec<(Option<&str>, &str, f32)> = reused
                .iter()
                .map(|d| (d.id.as_deref(), d.path.as_str(), d.score))
                .collect();
            assert_eq!(
                reused_summary, direct_summary,
                "precomputed vector results must match direct query_filtered for limit={limit}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "manual benchmark for vector scan reuse on 2,500-doc 768-dim corpus"]
    #[allow(clippy::await_holding_lock)]
    async fn bench_vector_scan_reuse_2500_docs_768d() {
        use std::sync::atomic::Ordering;

        const BENCH_DOCS: usize = 2500;
        const BENCH_DIM: usize = 768;
        const ITERATIONS: usize = 10;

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
            "XAVIER_SEARCH_DEADLINE_MS",
            "XAVIER_SEARCH_EXPANSION",
            "OPENAI_API_KEY",
            "XAVIER_EMBEDDING_API_KEY",
            "XAVIER_EMBEDDING_CLOUD_MODEL",
        ] {
            std::env::remove_var(key);
        }

        // Local stub returning a 768-d vector (distinct for expanded queries).
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind bench embed server");
        let addr = listener.local_addr().expect("bench server addr");
        tokio::spawn(async move {
            let base_vec_json: String = (0..BENCH_DIM)
                .map(|j| if j % 2 == 0 { "0.7" } else { "0.3" })
                .collect::<Vec<_>>()
                .join(",");
            let exp_vec_json: String = (0..BENCH_DIM)
                .map(|j| if j % 3 == 0 { "0.8" } else { "0.2" })
                .collect::<Vec<_>>()
                .join(",");
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let base_vec = base_vec_json.clone();
                let exp_vec = exp_vec_json.clone();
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
                            r#"{"object":"list","data":[{"id":"bench-embed","object":"model"}]}"#
                                .to_string(),
                            200,
                        )
                    } else if head.starts_with("POST /api/embed") {
                        let vec_json = if body_str.contains("telemetry") {
                            &exp_vec
                        } else {
                            &base_vec
                        };
                        (
                            format!(r#"{{"model":"bench-embed","embeddings":[[{vec_json}]]}}"#),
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

        let base = format!("http://{addr}");
        std::env::set_var("XAVIER_OLLAMA_URL", format!("{base}/api/embed"));
        std::env::set_var("XAVIER_OLLAMA_MODEL", "bench-embed");
        std::env::set_var("XAVIER_OLLAMA_DIMS", BENCH_DIM.to_string());
        std::env::set_var("_XAVIER_TEST_OLLAMA_PROBE_URL", format!("{base}/v1/models"));
        std::env::set_var("XAVIER_SEARCH_DEADLINE_MS", "10000");

        let docs: Vec<MemoryDocument> = (0..BENCH_DOCS)
            .map(|i| {
                let mut emb = vec![0.1f32; BENCH_DIM];
                for (j, v) in emb.iter_mut().enumerate() {
                    *v = ((i * 31 + j * 17) % 100) as f32 / 100.0 + 0.01;
                }
                let content = if i < 5 {
                    format!("alpha cluster node provisioning telemetry ledger doc{i}")
                } else {
                    format!("background operational memory entry number {i} for benchmark corpus")
                };
                MemoryDocument {
                    id: Some(format!("bench-{i:04}")),
                    path: format!("notes/bench-{i:04}"),
                    content,
                    metadata: serde_json::json!({"kind": "document"}),
                    embedding: emb,
                    ..Default::default()
                }
            })
            .collect();
        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(docs)));

        for mode in ["0", "1"] {
            std::env::set_var("XAVIER_SEARCH_EXPANSION", mode);
            // Warmup (populates embedding & lexical caches)
            let warmup = query_with_embedding_filtered(&memory, "node provisioning", 5, None)
                .await
                .expect("warmup search");
            assert!(!warmup.degraded);
            assert_eq!(warmup.documents.len(), 5);

            super::super::vector::TEST_VSEARCH_FILTERED_CALLS.store(0, Ordering::SeqCst);
            let mut times_us = Vec::with_capacity(ITERATIONS);
            let mut last_docs = Vec::new();
            for _ in 0..ITERATIONS {
                let t0 = Instant::now();
                let res = query_with_embedding_filtered(&memory, "node provisioning", 5, None)
                    .await
                    .expect("bench search");
                times_us.push(t0.elapsed().as_micros());
                last_docs = res
                    .documents
                    .iter()
                    .map(|d| (d.path.clone(), format!("{:.6}", d.score)))
                    .collect();
            }
            let total_scans =
                super::super::vector::TEST_VSEARCH_FILTERED_CALLS.load(Ordering::SeqCst);
            times_us.sort_unstable();
            let median_ms = times_us[ITERATIONS / 2] as f64 / 1000.0;
            let mean_ms = times_us.iter().sum::<u128>() as f64 / (ITERATIONS as f64 * 1000.0);
            eprintln!(
                "BENCH expansion={mode} docs={BENCH_DOCS} dim={BENCH_DIM} iters={ITERATIONS} scans_per_req={} median_ms={median_ms:.3} mean_ms={mean_ms:.3} top={last_docs:?}",
                total_scans / ITERATIONS
            );
        }

        std::env::remove_var("_XAVIER_TEST_OLLAMA_PROBE_URL");
    }
}
