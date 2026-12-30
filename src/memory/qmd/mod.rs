//! QMD (Queryable Memory Document) storage module
//!
//! Aggregates and re-exports the sub-modules within this module,
//! providing the public API surface for module consumers.
use anyhow::Result;
use autometrics::autometrics;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock as AsyncRwLock;

use regex::Regex;
use std::fmt;
use std::str::FromStr;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;
pub mod cache_warming;
pub mod config;
pub mod hash;
pub mod query_builder;
pub mod reader;
pub mod search;
pub mod store_adapter;
pub mod types;
pub mod utils;
pub mod writer;

pub use cache_warming::*;
pub use config::*;
pub use hash::*;
pub use query_builder::*;
pub use reader::*;
pub use search::*;
pub use store_adapter::CoordinatedMemoryStore;
pub use types::*;
pub use utils::*;
pub use writer::*;

use crate::memory::hierarchy::MemoryHierarchyNode;
use crate::memory::schema::{matches_filters, MemoryQueryFilters, TypedMemoryPayload};
use crate::memory::store::{MemoryStore, StoreMutationEvent};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::{RwLock as StdRwLock, Weak};

/// Which retrieval signal actually produced a search result set.
///
/// Surfaced to HTTP/MCP clients so a fresh install without a reachable
/// embedding endpoint (or one that's timing out) is visibly running in
/// lexical/FTS-only mode instead of silently degrading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchMode {
    /// Results include a contribution from vector/embedding similarity and lexical/BM25.
    Hybrid,
    /// Results are purely from vector/embedding cosine similarity.
    Semantic,
    /// Results are lexical/FTS/BM25 only (no embedder configured, or the
    /// embedding call failed/timed out and search degraded gracefully).
    Lexical,
}

impl SearchMode {
    fn from_vector_used(vector_used: bool) -> Self {
        if vector_used {
            SearchMode::Hybrid
        } else {
            SearchMode::Lexical
        }
    }

    /// String form used in JSON API responses ("hybrid" / "semantic" / "lexical").
    pub fn as_str(&self) -> &'static str {
        match self {
            SearchMode::Hybrid => "hybrid",
            SearchMode::Semantic => "semantic",
            SearchMode::Lexical => "lexical",
        }
    }
}

#[derive(Clone)]
pub struct QmdMemory {
    pub(crate) workspace_id: String,
    pub(crate) docs: Arc<AsyncRwLock<Vec<MemoryDocument>>>,
    pub(crate) search_cache: Arc<AsyncRwLock<HashMap<SearchCacheKey, Vec<MemoryDocument>>>>,
    pub(crate) mutation_epoch: Arc<AtomicU64>,
    pub(crate) semantic_caches:
        Arc<StdRwLock<Vec<Weak<crate::memory::semantic_cache::SemanticCache>>>>,
    pub(crate) cache_counters: Arc<CacheCounters>,
    pub(crate) store: Arc<AsyncRwLock<Option<Arc<dyn MemoryStore>>>>,
    pub(crate) cache_warmup: Option<Arc<PredictiveCacheWarmup>>,
    pub(crate) belief_graph: Option<crate::memory::belief_graph::SharedBeliefGraph>,
    /// When true, documents are loaded lazily on first access instead of at init().
    pub(crate) lazy_loaded: Arc<AtomicBool>,
    /// Whether the lazy load has been triggered at least once.
    pub(crate) loaded: Arc<AtomicBool>,
    /// Serializes the first lazy load so concurrent callers load once.
    pub(crate) load_lock: Arc<tokio::sync::Mutex<()>>,
    /// Abort handle for the background store-mutation subscriber task.
    pub(crate) mutation_listener: Arc<AsyncRwLock<Option<tokio::task::AbortHandle>>>,
    /// Serializes store-backed writers (`add`, `update`) without holding `docs.write()`
    /// across backing-store I/O so concurrent readers are never stalled.
    pub(crate) write_lock: Arc<tokio::sync::Mutex<()>>,
    #[cfg(test)]
    pub(crate) lazy_init_calls: Arc<std::sync::atomic::AtomicUsize>,
}

impl fmt::Debug for QmdMemory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QmdMemory")
            .field("workspace_id", &self.workspace_id)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct NormalizedId(String);

impl FromStr for NormalizedId {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        static RE_NON_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\w]+").unwrap());
        static RE_UNDERSCORES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"_+").unwrap());

        // 1. NFKC normalization
        let nfkc = s.nfkc().collect::<String>();

        // 2. regex [^\w]+ -> underscore
        let with_underscores = RE_NON_WORD.replace_all(&nfkc, "_");

        // 3. underscore collapse
        let collapsed = RE_UNDERSCORES.replace_all(&with_underscores, "_");

        // 4. casefold
        Ok(NormalizedId(collapsed.to_lowercase()))
    }
}

impl fmt::Display for NormalizedId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl NormalizedId {
    /// As str.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Creates a NormalizedId without applying normalization rules.
    /// Internal use only or for pre-normalized strings.
    pub fn from_str_unchecked(s: &str) -> Self {
        Self(s.to_string())
    }
}

impl QmdMemory {
    /// New.
    pub fn new(docs: Arc<AsyncRwLock<Vec<MemoryDocument>>>) -> Self {
        Self::new_with_workspace(docs, "default")
    }

    /// New with workspace.
    pub fn new_with_workspace(
        docs: Arc<AsyncRwLock<Vec<MemoryDocument>>>,
        workspace_id: impl Into<String>,
    ) -> Self {
        Self {
            workspace_id: workspace_id.into(),
            docs,
            search_cache: Arc::new(AsyncRwLock::new(HashMap::new())),
            mutation_epoch: Arc::new(AtomicU64::new(0)),
            semantic_caches: Arc::new(StdRwLock::new(Vec::new())),
            cache_counters: Arc::new(CacheCounters::default()),
            store: Arc::new(AsyncRwLock::new(None)),
            cache_warmup: Some(Arc::new(PredictiveCacheWarmup::new())),
            belief_graph: None,
            lazy_loaded: Arc::new(AtomicBool::new(false)),
            loaded: Arc::new(AtomicBool::new(false)),
            load_lock: Arc::new(tokio::sync::Mutex::new(())),
            mutation_listener: Arc::new(AsyncRwLock::new(None)),
            write_lock: Arc::new(tokio::sync::Mutex::new(())),
            #[cfg(test)]
            lazy_init_calls: Arc::default(),
        }
    }

    /// New with workspace and lazy loading flag.
    pub fn new_lazy(workspace_id: impl Into<String>) -> Self {
        Self {
            workspace_id: workspace_id.into(),
            docs: Arc::new(AsyncRwLock::new(Vec::new())),
            search_cache: Arc::new(AsyncRwLock::new(HashMap::new())),
            mutation_epoch: Arc::new(AtomicU64::new(0)),
            semantic_caches: Arc::new(StdRwLock::new(Vec::new())),
            cache_counters: Arc::new(CacheCounters::default()),
            store: Arc::new(AsyncRwLock::new(None)),
            cache_warmup: Some(Arc::new(PredictiveCacheWarmup::new())),
            belief_graph: None,
            lazy_loaded: Arc::new(AtomicBool::new(true)),
            loaded: Arc::new(AtomicBool::new(false)),
            load_lock: Arc::new(tokio::sync::Mutex::new(())),
            mutation_listener: Arc::new(AsyncRwLock::new(None)),
            write_lock: Arc::new(tokio::sync::Mutex::new(())),
            #[cfg(test)]
            lazy_init_calls: Arc::default(),
        }
    }

    /// Workspace id.
    pub fn workspace_id(&self) -> &str {
        &self.workspace_id
    }

    /// Set store and subscribe to its post-commit mutation stream if supported.
    pub async fn set_store(&self, store: Arc<dyn MemoryStore>) {
        if let Some(prev) = self.mutation_listener.write().await.take() {
            prev.abort();
        }
        let maybe_rx = store.subscribe_mutations();
        *self.store.write().await = Some(store);

        let Some(mut rx) = maybe_rx else { return };
        let ws = self.workspace_id.clone();
        let (docs_w, cache_w, epoch_w, lazy_w, loaded_w, store_w, write_lock_w) = (
            Arc::downgrade(&self.docs),
            Arc::downgrade(&self.search_cache),
            Arc::downgrade(&self.mutation_epoch),
            Arc::downgrade(&self.lazy_loaded),
            Arc::downgrade(&self.loaded),
            Arc::downgrade(&self.store),
            Arc::downgrade(&self.write_lock),
        );
        let handle = tokio::spawn(async move {
            use tokio::sync::broadcast::error::{RecvError, TryRecvError};
            let flag =
                |w: &Weak<AtomicBool>| w.upgrade().is_some_and(|b| b.load(AtomicOrdering::Acquire));
            loop {
                let (mut batch, mut lagged) = match rx.recv().await {
                    Ok(ev) => (vec![ev], false),
                    Err(RecvError::Lagged(skipped)) => {
                        tracing::warn!(workspace_id = %ws, skipped, "QmdMemory mutation listener lagged; reloading");
                        (Vec::new(), true)
                    }
                    Err(RecvError::Closed) => break,
                };
                while !lagged {
                    match rx.try_recv() {
                        Ok(ev) => batch.push(ev),
                        Err(TryRecvError::Lagged(_)) => lagged = true,
                        Err(TryRecvError::Empty | TryRecvError::Closed) => break,
                    }
                }
                let (Some(docs_arc), Some(cache_arc), Some(wl_arc)) =
                    (docs_w.upgrade(), cache_w.upgrade(), write_lock_w.upgrade())
                else {
                    break;
                };
                let unloaded = flag(&lazy_w) && !flag(&loaded_w);
                if lagged {
                    if !unloaded {
                        if let Some(s) = store_w.upgrade() {
                            if let Some(s) = s.read().await.clone() {
                                if let Ok(st) = s.load_workspace_state(&ws).await {
                                    let _wg = wl_arc.lock().await;
                                    *docs_arc.write().await =
                                        st.memories.into_iter().map(|r| r.to_document()).collect();
                                }
                            }
                        }
                    }
                } else {
                    batch.retain(|ev| match ev {
                        StoreMutationEvent::Upserted(r) => r.workspace_id == ws,
                        StoreMutationEvent::EmbeddingUpdated { workspace_id, .. }
                        | StoreMutationEvent::Deleted { workspace_id, .. } => workspace_id == &ws,
                    });
                    if batch.is_empty() {
                        continue;
                    }
                    if !unloaded {
                        let _wg = wl_arc.lock().await;
                        let mut docs = docs_arc.write().await;
                        for event in batch {
                            match event {
                                StoreMutationEvent::Upserted(record) => {
                                    let doc = record.to_document();
                                    let slot = docs.iter_mut().find(|d| {
                                        (doc.id.is_some() && d.id == doc.id)
                                            || (d.id.is_none() && d.path == doc.path)
                                    });
                                    if let Some(cur) = slot {
                                        *cur = doc;
                                    } else {
                                        docs.push(doc);
                                    }
                                }
                                StoreMutationEvent::EmbeddingUpdated { id, embedding, .. } => {
                                    if let Some(cur) =
                                        docs.iter_mut().find(|d| d.id.as_deref() == Some(&id))
                                    {
                                        cur.content_vector =
                                            (!embedding.is_empty()).then(|| embedding.clone());
                                        cur.embedding = embedding;
                                    }
                                }
                                StoreMutationEvent::Deleted { ids, .. } => {
                                    docs.retain(|d| {
                                        d.id.as_deref()
                                            .is_none_or(|id| !ids.iter().any(|x| x == id))
                                    });
                                }
                            }
                        }
                    }
                }
                if let Some(ep) = epoch_w.upgrade() {
                    ep.fetch_add(1, AtomicOrdering::SeqCst);
                }
                cache_arc.write().await.clear();
                crate::search::hybrid::invalidate_hybrid_cache().await;
            }
        });
        *self.mutation_listener.write().await = Some(handle.abort_handle());
    }

    /// Set belief graph.
    pub fn set_belief_graph(&mut self, graph: crate::memory::belief_graph::SharedBeliefGraph) {
        self.belief_graph = Some(graph);
    }

    /// Store.
    pub async fn store(&self) -> Option<Arc<dyn MemoryStore>> {
        self.store.read().await.clone()
    }

    /// Synchronized `MemoryStore` facade that delegates reads to the backing
    /// store and mirrors every write/delete into this `QmdMemory`'s in-memory
    /// document pool and search cache.
    pub async fn coordinated_store(&self) -> Option<Arc<dyn MemoryStore>> {
        self.store().await.map(|inner| {
            Arc::new(CoordinatedMemoryStore::new(self.clone(), inner)) as Arc<dyn MemoryStore>
        })
    }

    /// Load workspace state from persistent store on startup.
    /// This is CRITICAL for persistence - without this, data written to the configured store
    /// before a restart would be lost on restart.
    pub async fn init(&self) -> Result<()> {
        if self.lazy_loaded.load(AtomicOrdering::Relaxed) {
            // Lazy mode: skip loading docs at init, they'll be loaded on first access.
            tracing::info!(
                workspace_id = %self.workspace_id,
                "QmdMemory initialized in lazy mode (docs will load on first access)"
            );
            return Ok(());
        }
        reader::init(self).await
    }

    /// Ensure documents are loaded from persistent store.
    /// In lazy mode, this is a no-op on subsequent calls.
    /// In eager mode (default), this is also a no-op since init() already loaded.
    pub async fn ensure_loaded(&self) -> Result<()> {
        if !self.lazy_loaded.load(AtomicOrdering::Relaxed) {
            // Eager mode: already loaded by init(), nothing to do.
            return Ok(());
        }
        if self.loaded.load(AtomicOrdering::Acquire) {
            // Already loaded in a previous call.
            return Ok(());
        }
        // Detached: a caller that gives up (request timeout) must not throw the
        // load away, or a large store would restart it on every request.
        let memory = self.clone();
        tokio::spawn(async move { memory.load_once().await }).await?
    }

    async fn load_once(&self) -> Result<()> {
        // One loader at a time; later callers find `loaded` set. A failed
        // load leaves it unset, so the next call retries.
        let _guard = self.load_lock.lock().await;
        if self.loaded.load(AtomicOrdering::Acquire) {
            return Ok(());
        }
        #[cfg(test)]
        {
            self.lazy_init_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            // Give concurrent callers a chance to race the load.
            tokio::task::yield_now().await;
        }
        reader::init(self).await?;
        self.loaded.store(true, AtomicOrdering::Release);
        Ok(())
    }

    /// Returns true if this instance uses lazy loading.
    pub fn is_lazy(&self) -> bool {
        self.lazy_loaded.load(AtomicOrdering::Relaxed)
    }

    /// Returns true if the lazy pool has been loaded at least once.
    pub fn is_loaded(&self) -> bool {
        self.loaded.load(AtomicOrdering::Relaxed)
    }

    /// Activate or deactivate cache warming.
    /// When enabled, the most frequently accessed documents are
    /// kept in cache for faster retrieval.
    pub async fn set_cache_warming(&self, enabled: bool, top_k: usize) {
        if let Some(ref warmup) = self.cache_warmup {
            warmup.set_enabled(enabled).await;
            let _ = top_k;
        }
    }

    #[autometrics]
    /// Search.
    pub async fn search(&self, query_text: &str, limit: usize) -> Result<Vec<MemoryDocument>> {
        self.search_filtered(query_text, limit, None).await
    }

    /// Bm25 search.
    pub async fn bm25_search(
        &self,
        query: &str,
        limit: usize,
        filters: Option<&MemoryQueryFilters>,
    ) -> Result<Vec<MemoryDocument>> {
        let include_activity = filters.and_then(|f| f.include_activity).unwrap_or(false);
        let docs = self.all_documents().await;
        let workspace_id = self.workspace_id.clone();
        let filters = filters.cloned();
        let query = query.to_string();

        // Full-corpus filtering + BM25 scoring is CPU-bound: run it off the
        // Tokio workers.
        tokio::task::spawn_blocking(move || {
            let filtered_docs: Vec<MemoryDocument> = docs
                .into_iter()
                .filter(|doc| {
                    matches_filters(&doc.path, &doc.metadata, &workspace_id, filters.as_ref())
                })
                .filter(|doc| {
                    include_activity || !crate::memory::schema::is_noise_content(&doc.content)
                })
                .collect();

            if filtered_docs.is_empty() {
                return Vec::new();
            }

            let scored = crate::search::bm25::score_documents(
                &query,
                &filtered_docs,
                crate::search::bm25::Bm25Params::default(),
            );

            let mut results = Vec::new();
            for (score, id) in scored.into_iter().take(limit) {
                if let Some(doc) = filtered_docs
                    .iter()
                    .find(|d| d.id.as_deref() == Some(&id) || d.path == id)
                {
                    let mut d = doc.clone();
                    d.score = score;
                    results.push(d);
                }
            }
            results
        })
        .await
        .map_err(|e| anyhow::anyhow!("bm25 scan task failed: {e}"))
    }

    /// Cheap check (no search or embedding): whether any document was recorded
    /// under this session id.
    pub async fn has_session_document(&self, session_id: &str) -> Result<bool> {
        self.ensure_loaded().await?;
        let prefix = format!("sessions/{session_id}/");
        let docs = self.docs.read().await;
        Ok(docs.iter().any(|doc| {
            doc.path.starts_with(&prefix)
                || doc.metadata.get("session_id").and_then(|v| v.as_str()) == Some(session_id)
                || doc
                    .metadata
                    .pointer("/namespace/session_id")
                    .and_then(|v| v.as_str())
                    == Some(session_id)
        }))
    }

    /// Search filtered.
    pub async fn search_filtered(
        &self,
        query_text: &str,
        limit: usize,
        filters: Option<&MemoryQueryFilters>,
    ) -> Result<Vec<MemoryDocument>> {
        self.search_filtered_with_mode(query_text, limit, filters)
            .await
            .map(|(docs, _mode)| docs)
    }

    /// Same as [`search_filtered`](Self::search_filtered) but also reports the
    /// [`SearchMode`] actually used to produce the results: `Hybrid` when the
    /// embedding/vector signal contributed, `Lexical` when the results came
    /// purely from FTS/BM25/cache (no embedder configured, or the embedding
    /// call failed/timed out and search degraded gracefully instead of
    /// hanging). Callers that expose search over HTTP/MCP should surface this
    /// so clients know when they're running without semantic search.
    pub async fn search_filtered_with_mode(
        &self,
        query_text: &str,
        limit: usize,
        filters: Option<&MemoryQueryFilters>,
    ) -> Result<(Vec<MemoryDocument>, SearchMode)> {
        self.search_filtered_opt(query_text, limit, filters, true)
            .await
    }

    pub(crate) async fn search_filtered_opt(
        &self,
        query_text: &str,
        limit: usize,
        filters: Option<&MemoryQueryFilters>,
        apply_lifecycle: bool,
    ) -> Result<(Vec<MemoryDocument>, SearchMode)> {
        let (optimized, vector_used) =
            search::hybrid::search_hybrid_opt(self, query_text, limit, filters, apply_lifecycle)
                .await?;
        if !optimized.is_empty() {
            return Ok((optimized, SearchMode::from_vector_used(vector_used)));
        }

        let docs = Arc::clone(&self.docs).read_owned().await;
        let locomo_only = tokio::task::spawn_blocking(move || {
            !docs.is_empty()
                && docs
                    .iter()
                    .all(|doc| is_locomo_document(&doc.path, &doc.metadata))
        })
        .await
        .map_err(|e| anyhow::anyhow!("locomo scan task failed: {e}"))?;

        if locomo_only {
            return Ok((
                self.search_with_cache_filtered(query_text, limit, filters)
                    .await?
                    .documents,
                SearchMode::Lexical,
            ));
        }

        if std::env::var("XAVIER_EMBEDDING_URL").is_ok()
            || crate::memory::embedder::EmbeddingClient::is_configured_from_env()
        {
            if let Ok(results) =
                query_with_embedding_filtered(self, query_text, limit, filters).await
            {
                if !results.documents.is_empty() {
                    return Ok((
                        results.documents,
                        SearchMode::from_vector_used(!results.degraded),
                    ));
                }
            }
        }

        let cache_results = self
            .search_with_cache_filtered(query_text, limit, filters)
            .await?;
        if !cache_results.documents.is_empty() {
            return Ok((cache_results.documents, SearchMode::Lexical));
        }

        // SPRINT 1: BM25 fallback — search self.docs directly with full BM25 scoring
        // This guarantees data saved via memory_save (which writes to QmdMemory.docs)
        // is always findable, even if the MemoryStore path returns empty.
        let bm25_results = self.bm25_search(query_text, limit, filters).await?;
        if !bm25_results.is_empty() {
            return Ok((bm25_results, SearchMode::Lexical));
        }

        Ok((Vec::new(), SearchMode::Lexical))
    }

    /// Search hybrid optimized.
    pub async fn search_hybrid_optimized(
        &self,
        query_text: &str,
        limit: usize,
        filters: Option<&MemoryQueryFilters>,
    ) -> Result<Vec<MemoryDocument>> {
        search::search_hybrid_optimized(self, query_text, limit, filters).await
    }

    /// Search hybrid optimized, also reporting whether the vector/embedding
    /// signal contributed (see [`search_filtered_with_mode`](Self::search_filtered_with_mode)).
    pub async fn search_hybrid_optimized_with_mode(
        &self,
        query_text: &str,
        limit: usize,
        filters: Option<&MemoryQueryFilters>,
    ) -> Result<(Vec<MemoryDocument>, bool)> {
        search::search_hybrid_optimized_with_mode(self, query_text, limit, filters).await
    }

    /// Export.
    pub async fn export(&self, public_only: bool) -> Result<Vec<MemoryDocument>> {
        self.ensure_loaded().await?;
        reader::export(self, public_only).await
    }

    /// Search with cache.
    pub async fn search_with_cache(
        &self,
        query_text: &str,
        limit: usize,
    ) -> Result<CachedSearchResult> {
        self.search_with_cache_filtered(query_text, limit, None)
            .await
    }

    /// Search with cache filtered.
    pub async fn search_with_cache_filtered(
        &self,
        query_text: &str,
        limit: usize,
        filters: Option<&MemoryQueryFilters>,
    ) -> Result<CachedSearchResult> {
        reader::search_with_cache_filtered(self, query_text, limit, filters).await
    }

    /// Vsearch.
    pub async fn vsearch(
        &self,
        query_vector: Vec<f32>,
        limit: usize,
    ) -> Result<Vec<MemoryDocument>> {
        search::vsearch(self, query_vector, limit).await
    }

    /// Vsearch filtered by criteria before truncation.
    pub async fn vsearch_filtered(
        &self,
        query_vector: Vec<f32>,
        limit: usize,
        filters: Option<&crate::memory::schema::MemoryQueryFilters>,
    ) -> Result<Vec<MemoryDocument>> {
        search::vsearch_filtered(self, query_vector, limit, filters).await
    }

    /// Query with hybrid search.
    pub async fn query_with_hybrid_search(
        &self,
        query_text: &str,
        query_vector: Vec<f32>,
        limit: usize,
    ) -> Result<Vec<MemoryDocument>> {
        search::query_with_hybrid_search(self, query_text, query_vector, limit).await
    }

    /// Query.
    pub async fn query(
        &self,
        query_text: &str,
        query_vector: Vec<f32>,
        limit: usize,
    ) -> Result<Vec<MemoryDocument>> {
        self.query_filtered(query_text, query_vector, limit, None)
            .await
    }

    /// Query filtered.
    pub async fn query_filtered(
        &self,
        query_text: &str,
        query_vector: Vec<f32>,
        limit: usize,
        filters: Option<&MemoryQueryFilters>,
    ) -> Result<Vec<MemoryDocument>> {
        search::query_filtered(self, query_text, query_vector, limit, filters).await
    }

    /// Get.
    pub async fn get(&self, path_or_id: &str) -> Result<Option<MemoryDocument>> {
        self.ensure_loaded().await?;
        reader::get(self, path_or_id).await
    }

    /// Add.
    pub async fn add(&self, doc: MemoryDocument) -> Result<()> {
        writer::add(self, doc).await
    }

    /// Update.
    pub async fn update(&self, doc: MemoryDocument) -> Result<()> {
        writer::update(self, doc).await
    }

    #[autometrics]
    /// Add document.
    pub async fn add_document(
        &self,
        path: String,
        content: String,
        metadata: serde_json::Value,
    ) -> Result<String> {
        writer::add_document(self, path, content, metadata).await
    }

    /// Add document typed.
    pub async fn add_document_typed(
        &self,
        path: String,
        content: String,
        metadata: serde_json::Value,
        typed: Option<TypedMemoryPayload>,
    ) -> Result<String> {
        writer::add_document_typed(self, path, content, metadata, typed).await
    }

    /// Add document typed with embedding.
    pub async fn add_document_typed_with_embedding(
        &self,
        path: String,
        content: String,
        metadata: serde_json::Value,
        typed: Option<TypedMemoryPayload>,
        embedding: Option<Vec<f32>>,
    ) -> Result<String> {
        writer::add_document_typed_with_embedding(self, path, content, metadata, typed, embedding)
            .await
    }

    /// Index-only upsert (no store write); see [`writer::index_upsert`].
    pub async fn index_upsert(&self, doc: MemoryDocument) -> Result<()> {
        writer::index_upsert(self, doc).await
    }

    /// Index-only removal (no store write); see [`writer::index_remove`].
    pub async fn index_remove(&self, path_or_id: &str) -> Result<Option<MemoryDocument>> {
        writer::index_remove(self, path_or_id).await
    }

    /// Index-only removal of deleted ids; see [`writer::index_remove_deleted`].
    pub async fn index_remove_deleted(&self, ids: &[String]) -> Result<usize> {
        writer::index_remove_deleted(self, ids).await
    }

    /// Delete.
    pub async fn delete(&self, path_or_id: &str) -> Result<Option<MemoryDocument>> {
        writer::delete(self, path_or_id).await
    }

    /// Delete multiple documents by path or ID in a single batched pass.
    pub async fn delete_many(&self, paths_or_ids: &[String]) -> Result<usize> {
        writer::delete_many(self, paths_or_ids).await
    }

    /// Clear.
    pub async fn clear(&self) -> Result<usize> {
        writer::clear(self).await
    }

    /// Count.
    pub async fn count(&self) -> Result<usize> {
        self.ensure_loaded().await?;
        Ok(self.docs.read().await.len())
    }

    /// All documents.
    pub async fn all_documents(&self) -> Vec<MemoryDocument> {
        let _ = self.ensure_loaded().await;
        self.docs.read().await.clone()
    }

    /// Borrow the in-memory document slice under a read lock without cloning.
    ///
    /// Ensures lazy-loaded workspaces are initialized before acquiring the read
    /// guard, runs `f` synchronously against `&[MemoryDocument]`, and drops the
    /// guard before returning `R`.
    pub async fn with_documents<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&[MemoryDocument]) -> R,
    {
        let _ = self.ensure_loaded().await;
        let guard = self.docs.read().await;
        let result = f(&guard);
        drop(guard);
        result
    }

    /// Live document count without cloning (diagnostics only).
    pub async fn doc_count(&self) -> usize {
        self.docs.read().await.len()
    }

    /// Ls.
    pub async fn ls(&self, path_prefix: &str) -> Result<Vec<NavEntry>> {
        self.ensure_loaded().await?;
        // [B1] Predictive cache warming based on navigation patterns
        if let Some(warmup) = &self.cache_warmup {
            let _ = warmup
                .predictive_warm(path_prefix, &Default::default())
                .await;
        }

        let prefix = if path_prefix.is_empty() || path_prefix == "/" {
            "".to_string()
        } else {
            let mut p = path_prefix.to_string();
            if p.starts_with('/') {
                p.remove(0);
            }
            if !p.is_empty() && !p.ends_with('/') {
                p.push('/');
            }
            p
        };

        let result = self
            .with_documents(|docs| {
                let mut entries: HashMap<String, NavEntry> = HashMap::new();

                for doc in docs {
                    let doc_path = if doc.path.starts_with('/') {
                        &doc.path[1..]
                    } else {
                        &doc.path
                    };

                    if doc_path.starts_with(&prefix) {
                        let remainder = &doc_path[prefix.len()..];
                        if remainder.is_empty() {
                            continue;
                        }

                        let parts: Vec<&str> = remainder.split('/').collect();
                        let name = parts[0];
                        let is_dir = parts.len() > 1;
                        let is_doc = parts.len() == 1;

                        let entry_path = if prefix.is_empty() {
                            name.to_string()
                        } else {
                            format!("{}{}", prefix, name)
                        };

                        let entry = entries.entry(name.to_string()).or_insert_with(|| NavEntry {
                            name: name.to_string(),
                            path: entry_path,
                            is_dir: false,
                            is_doc: false,
                            id: None,
                        });

                        if is_dir {
                            entry.is_dir = true;
                        }
                        if is_doc {
                            entry.is_doc = true;
                            entry.id = doc.id.clone();
                        }
                    }
                }

                let mut result: Vec<NavEntry> = entries.into_values().collect();
                result.sort_by(|a, b| a.name.cmp(&b.name));
                result
            })
            .await;

        Ok(result)
    }

    /// Usage.
    pub async fn usage(&self) -> MemoryUsage {
        let _ = self.ensure_loaded().await;
        reader::usage(self).await
    }

    /// Cache metrics.
    pub async fn cache_metrics(&self) -> CacheMetrics {
        reader::cache_metrics(self).await
    }

    /// Multi hop context.
    pub async fn multi_hop_context(
        &self,
        query: &str,
        seed_docs: &[MemoryDocument],
        filters: Option<&MemoryQueryFilters>,
        deadline: tokio::time::Instant,
    ) -> Vec<MemoryDocument> {
        search::multi_hop_context(self, query, seed_docs, filters, deadline).await
    }

    /// Invalidate cache.
    pub async fn invalidate_cache(&self) {
        reader::invalidate_cache(self).await
    }

    /// Current monotonic mutation epoch incremented on every write, update, or delete.
    pub fn mutation_epoch(&self) -> u64 {
        self.mutation_epoch.load(AtomicOrdering::SeqCst)
    }

    /// Shared handle to this memory's mutation epoch for coordinated cache invalidation.
    pub fn shared_mutation_epoch(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.mutation_epoch)
    }

    /// Register a `SemanticCache` so every mutation automatically clears it.
    pub fn attach_semantic_cache(&self, cache: &Arc<crate::memory::semantic_cache::SemanticCache>) {
        let weak = Arc::downgrade(cache);
        let mut caches = self
            .semantic_caches
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        caches.retain(|existing| existing.strong_count() > 0);
        if !caches.iter().any(|existing| existing.ptr_eq(&weak)) {
            caches.push(weak);
        }
    }

    /// Clear all live attached `SemanticCache` instances and prune dropped ones.
    pub(crate) async fn clear_semantic_caches(&self) {
        let live_caches: Vec<Arc<crate::memory::semantic_cache::SemanticCache>> = {
            let mut caches = self
                .semantic_caches
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut live = Vec::with_capacity(caches.len());
            caches.retain(|weak| {
                if let Some(cache) = weak.upgrade() {
                    live.push(cache);
                    true
                } else {
                    false
                }
            });
            live
        };

        for cache in live_caches {
            cache.clear().await;
        }
    }

    /// List directory.
    pub async fn list_directory(&self, path: &str) -> Result<Vec<MemoryHierarchyNode>> {
        if let Some(store) = self.store().await {
            store.ls(&self.workspace_id, path).await
        } else {
            // Fallback for in-memory only QmdMemory (no persistent store)
            let records: Vec<crate::memory::store::MemoryRecord> = self
                .with_documents(|docs| {
                    docs.iter()
                        .map(|doc| {
                            crate::memory::store::MemoryRecord::from_document(
                                &self.workspace_id,
                                doc,
                                true,
                                None,
                            )
                        })
                        .collect()
                })
                .await;
            Ok(crate::memory::hierarchy::MemoryTree::build_ls(
                records, path,
            ))
        }
    }

    /// Find nearest neighbors for a given vector.
    pub async fn nearest_neighbors_query(
        &self,
        query_vector: Vec<f32>,
        limit: usize,
    ) -> Result<Vec<MemoryDocument>> {
        self.vsearch(query_vector, limit).await
    }

    /// Expand search results by depth: each hop adds the parent of every
    /// document (via `parent_id`, or the metadata the store derives it from)
    /// and its same-cluster peers.
    pub async fn expand_depth(
        &self,
        results: &[MemoryDocument],
        depth: usize,
        filters: Option<&MemoryQueryFilters>,
    ) -> Result<Vec<MemoryDocument>> {
        if depth == 0 {
            return Ok(results.to_vec());
        }
        let (added, _capped) = self
            .expand_depth_bounded(results, depth, filters, usize::MAX)
            .await?;
        let mut all_docs = results.to_vec();
        all_docs.extend(added);
        Ok(all_docs)
    }

    /// In-memory documents carrying `cluster_id`. An empty-query search does not
    /// enumerate a cluster, so membership is read from the document set itself.
    async fn cluster_members(&self, cluster_id: &str) -> Vec<MemoryDocument> {
        let docs = self.docs.read().await;
        docs.iter()
            .filter(|doc| doc.cluster_id.as_deref() == Some(cluster_id))
            .cloned()
            .collect()
    }

    /// Same expansion as [`expand_depth`](Self::expand_depth), but returns only
    /// the documents it adds (never `results` or a repeat of them) and stops
    /// once `max_new` have been added. The flag is true when more documents
    /// were available than `max_new` allowed.
    ///
    /// Each cluster is searched at most once per call, so hop 2 costs at most
    /// one cluster search per distinct cluster in the frontier, and the frontier
    /// never grows past `max_new` documents.
    pub(crate) async fn expand_depth_bounded(
        &self,
        results: &[MemoryDocument],
        depth: usize,
        filters: Option<&MemoryQueryFilters>,
        max_new: usize,
    ) -> Result<(Vec<MemoryDocument>, bool)> {
        let mut added: Vec<MemoryDocument> = Vec::new();
        if depth == 0 {
            return Ok((added, false));
        }
        self.ensure_loaded().await?;

        let mut seen_ids: std::collections::HashSet<String> = results
            .iter()
            .filter_map(|d| d.id.clone().or_else(|| Some(d.path.clone())))
            .collect();
        let mut searched_clusters: std::collections::HashSet<String> =
            std::collections::HashSet::new();

        let mut current_idxs: Vec<String> = results
            .iter()
            .filter_map(|d| d.id.clone().or_else(|| Some(d.path.clone())))
            .collect();

        let mut capped = false;
        'hops: for _ in 1..=depth {
            let mut next_ids: Vec<String> = Vec::new();
            for doc_id in &current_idxs {
                let Ok(Some(doc)) = self.get(doc_id).await else {
                    continue;
                };

                // Parent: the in-memory copy of a fresh write has no parent_id,
                // so fall back to the metadata the store derives it from.
                let parent_id = doc
                    .parent_id
                    .clone()
                    .or_else(|| writer::derive_parent_id(&doc));
                if let Some(parent_id) = parent_id {
                    if !seen_ids.contains(&parent_id) {
                        if let Ok(Some(parent)) = self.get(&parent_id).await {
                            if matches_filters(
                                &parent.path,
                                &parent.metadata,
                                &self.workspace_id,
                                filters,
                            ) {
                                if added.len() >= max_new {
                                    capped = true;
                                    break 'hops;
                                }
                                seen_ids.insert(parent_id.clone());
                                next_ids.push(parent_id);
                                added.push(parent);
                            }
                        }
                    }
                }

                // Same-cluster peers, searched once per cluster.
                if let Some(cluster) = doc.cluster_id.clone() {
                    if searched_clusters.insert(cluster.clone()) {
                        for peer in self.cluster_members(&cluster).await {
                            let Some(peer_id) = peer.id.clone() else {
                                continue;
                            };
                            if peer_id == *doc_id
                                || seen_ids.contains(&peer_id)
                                || !matches_filters(
                                    &peer.path,
                                    &peer.metadata,
                                    &self.workspace_id,
                                    filters,
                                )
                            {
                                continue;
                            }
                            if added.len() >= max_new {
                                capped = true;
                                break 'hops;
                            }
                            seen_ids.insert(peer_id.clone());
                            next_ids.push(peer_id);
                            added.push(peer);
                        }
                    }
                }
            }
            if next_ids.is_empty() {
                break;
            }
            current_idxs = next_ids;
        }

        Ok((added, capped))
    }
}

// ── Free functions ──────────────────────────────────────────────────

/// Query with embedding.
pub async fn query_with_embedding(
    memory: &QmdMemory,
    query_text: &str,
    limit: usize,
) -> Result<Vec<MemoryDocument>> {
    search::query_with_embedding(memory, query_text, limit).await
}

/// Query with embedding filtered.
pub async fn query_with_embedding_filtered(
    memory: &QmdMemory,
    query_text: &str,
    limit: usize,
    filters: Option<&MemoryQueryFilters>,
) -> Result<search::EmbeddingSearchResult> {
    search::query_with_embedding_filtered(memory, query_text, limit, filters).await
}

// ── Tests ────────────────────────────────────────────────────────────

#[cfg(test)]
#[allow(hidden_glob_reexports, unsafe_code)]
mod tests {
    #[tokio::test]
    async fn concurrent_lazy_loads_run_once() {
        let memory = QmdMemory::new_lazy("lazy-once-test");
        let calls = (0..16)
            .map(|_| {
                let memory = memory.clone();
                tokio::spawn(async move { memory.ensure_loaded().await })
            })
            .collect::<Vec<_>>();
        for call in calls {
            call.await.unwrap().unwrap();
        }
        assert!(memory.is_loaded());
        assert_eq!(
            memory
                .lazy_init_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }

    use super::*;
    use std::env;

    #[tokio::test]
    async fn a_cancelled_first_caller_does_not_discard_the_load() {
        let memory = QmdMemory::new_lazy("lazy-cancel-test");
        // Holds the load back until its first caller has given up.
        let blocked = memory.load_lock.clone().lock_owned().await;
        let first =
            tokio::time::timeout(std::time::Duration::from_millis(20), memory.ensure_loaded());
        assert!(first.await.is_err(), "the first caller must time out");
        drop(blocked);

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !memory.is_loaded() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the load must finish without its caller");
    }

    /// Each entry point starts from its own unloaded pool with one stored record.
    #[tokio::test]
    async fn every_search_entry_point_loads_the_pool_first() {
        use crate::memory::store::{InMemoryMemoryStore, MemoryRecord, MemoryStore};
        const WORKSPACE: &str = "lazy-search-test";
        let store = Arc::new(InMemoryMemoryStore::new());
        store
            .put(MemoryRecord {
                id: "stored".into(),
                workspace_id: WORKSPACE.into(),
                path: "notes/stored".into(),
                content: "harbour lantern".into(),
                embedding: vec![1.0, 0.0],
                ..Default::default()
            })
            .await
            .unwrap();
        let unloaded = || async {
            let memory = QmdMemory::new_lazy(WORKSPACE);
            memory.set_store(store.clone()).await;
            memory
        };

        let query = "harbour lantern";
        let cached = unloaded().await;
        let found = cached.search_with_cache_filtered(query, 5, None).await;
        assert_eq!(found.unwrap().documents.len(), 1, "cached lexical search");
        let embedding = query_with_embedding_filtered(&unloaded().await, query, 5, None).await;
        assert_eq!(embedding.unwrap().documents.len(), 1, "embedding search");
        let vector = search::vsearch_filtered(&unloaded().await, vec![1.0, 0.0], 5, None).await;
        assert_eq!(vector.unwrap().len(), 1, "vector search");
        let bm25 = search::bm25_search(&unloaded().await, query, 5).await;
        assert_eq!(bm25.unwrap().len(), 1, "bm25 search");
    }

    #[tokio::test]
    async fn expand_depth_finds_parent_of_freshly_written_doc() {
        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(Vec::new())));
        let parent_id = memory
            .add_document(
                "docs/c2/parent".to_string(),
                "parent note describing the release plan".to_string(),
                serde_json::json!({ "clearance": "UNCLASSIFIED" }),
            )
            .await
            .expect("test assertion");
        let child_id = memory
            .add_document(
                "docs/c2/child".to_string(),
                "child note with one release detail".to_string(),
                serde_json::json!({ "parent_id": parent_id, "clearance": "UNCLASSIFIED" }),
            )
            .await
            .expect("test assertion");
        let child = memory
            .get(&child_id)
            .await
            .expect("test assertion")
            .expect("freshly written child is readable");

        let expanded = memory
            .expand_depth(std::slice::from_ref(&child), 1, None)
            .await
            .expect("test assertion");

        let paths: Vec<&str> = expanded.iter().map(|doc| doc.path.as_str()).collect();
        assert!(
            expanded
                .iter()
                .any(|doc| doc.id.as_deref() == Some(parent_id.as_str())),
            "depth 1 must add the parent of a freshly written doc, got {paths:?}"
        );
    }

    #[tokio::test]
    async fn repeated_searches_hit_cache() {
        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(Vec::new())));
        memory
            .add_document(
                "docs/cache".to_string(),
                "cache acceleration for repeated searches".to_string(),
                serde_json::json!({}),
            )
            .await
            .expect("test assertion");

        let first = memory
            .search_with_cache("cache acceleration", 5)
            .await
            .expect("test assertion");
        let second = memory
            .search_with_cache("cache acceleration", 5)
            .await
            .expect("test assertion");
        let metrics = memory.cache_metrics().await;

        assert!(!first.cache_hit);
        assert!(second.cache_hit);
        assert_eq!(metrics.misses, 1);
        assert_eq!(metrics.hits, 1);
        assert_eq!(metrics.entries, 1);
    }

    #[tokio::test]
    async fn mutating_memory_invalidates_cache() {
        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(Vec::new())));
        memory
            .add_document(
                "docs/original".to_string(),
                "performance tuning for xavier".to_string(),
                serde_json::json!({}),
            )
            .await
            .expect("test assertion");

        let _ = memory
            .search_with_cache("performance", 5)
            .await
            .expect("test assertion");
        assert_eq!(memory.cache_metrics().await.entries, 1);

        memory
            .add_document(
                "docs/new".to_string(),
                "new performance tuning guide".to_string(),
                serde_json::json!({}),
            )
            .await
            .expect("test assertion");

        assert_eq!(memory.cache_metrics().await.entries, 0);
    }

    #[tokio::test]
    async fn add_document_skips_embedding_when_service_not_configured() {
        // SAFETY:
        // - `env::remove_var` and `env::set_var` are unsafe in a multithreaded
        //   context because they can race with other threads reading the same var.
        // - This is a single-threaded test (`#[tokio::test]` runs on one thread),
        //   and env var access is sequential within this scope.
        // - The modified vars are test-specific and no other test accesses them
        //   concurrently (tests run in parallel but each has isolated env via
        //   `env_lock()` elsewhere, and these vars are unique to this test).
        unsafe {
            env::remove_var("XAVIER_EMBEDDING_URL");
            env::set_var("XAVIER_EMBEDDER", "disabled");
        }

        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(Vec::new())));
        memory
            .add_document(
                "docs/offline".to_string(),
                "offline startup should not require embeddings".to_string(),
                serde_json::json!({ "source": "test" }),
            )
            .await
            .expect("test assertion");

        let stored = memory
            .get("docs/offline")
            .await
            .expect("test assertion")
            .expect("test assertion");
        assert!(stored.embedding.is_empty());

        // Cleanup: restore env vars so other tests (e.g. reindex_null_embeddings) are not affected
        // SAFETY: cleanup counterpart to the setup block above: this only
        // restores/removes the same two test-specific vars this test
        // mutated (`XAVIER_EMBEDDING_URL` back to the localhost embedding
        // URL, `XAVIER_EMBEDDER` removed) and mutates no other env state.
        unsafe {
            env::set_var(
                "XAVIER_EMBEDDING_URL",
                "http://localhost:11434/v1/embeddings",
            );
            env::remove_var("XAVIER_EMBEDDER");
        }
    }

    #[tokio::test]
    async fn add_document_creates_clean_locomo_derivatives() {
        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(Vec::new())));
        memory
            .add_document(
                "locomo/conv-26/session_1/D1:17".to_string(),
                "Caroline: I've been researching adoption agencies lately.".to_string(),
                serde_json::json!({
                    "benchmark": "locomo",
                    "speaker": "Caroline",
                    "session_time": "8 May, 2023"
                }),
            )
            .await
            .expect("test assertion");

        let stored = memory.all_documents().await;
        assert!(stored.len() > 1);
        let derived = stored
            .iter()
            .find(|doc| {
                doc.metadata.get("memory_kind").and_then(|v| v.as_str()) == Some("fact_atom")
            })
            .expect("derived fact atom");
        assert_eq!(
            derived
                .metadata
                .get("normalized_value")
                .and_then(|v| v.as_str()),
            Some("Adoption agencies")
        );
        assert!(!derived.content.contains("source_path"));
    }

    #[tokio::test]
    async fn locomo_search_prioritizes_temporal_derivatives_over_session_summaries() {
        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(Vec::new())));
        memory
            .add_document(
                "locomo/conv-26/session_1/summary".to_string(),
                "Caroline and Melanie spoke on 8 May, 2023. Caroline discussed several LGBTQ experiences and many other summer memories.".to_string(),
                serde_json::json!({
                    "benchmark": "locomo",
                    "session_time": "1:56 pm on 8 May, 2023",
                    "category": "session_summary",
                }),
            )
            .await
            .expect("test assertion");
        memory
            .add_document(
                "locomo/conv-26/session_1/D1:3".to_string(),
                "Caroline: I went to a LGBTQ support group yesterday and it was so powerful."
                    .to_string(),
                serde_json::json!({
                    "benchmark": "locomo",
                    "session_time": "1:56 pm on 8 May, 2023",
                    "speaker": "Caroline",
                    "category": "conversation",
                }),
            )
            .await
            .expect("test assertion");

        let results = memory
            .search("When did Caroline go to the LGBTQ support group?", 5)
            .await
            .expect("test assertion");

        assert!(!results.is_empty());
        assert_eq!(
            results[0]
                .metadata
                .get("memory_kind")
                .and_then(|value| value.as_str()),
            Some("temporal_event")
        );
        assert_eq!(
            results[0]
                .metadata
                .get("resolved_date")
                .and_then(|value| value.as_str()),
            Some("7 May 2023")
        );
    }

    #[tokio::test]
    async fn add_document_normalizes_locomo_dia_ids_for_primary_and_derived_docs() {
        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(Vec::new())));
        memory
            .add_document(
                "locomo/conv-26/session_1/D1:03".to_string(),
                "Caroline: I went to a LGBTQ support group yesterday and it was so powerful."
                    .to_string(),
                serde_json::json!({
                    "benchmark": "locomo",
                    "speaker": "Caroline",
                    "session_time": "1:56 pm on 8 May, 2023",
                    "dia_id": "d1:03",
                    "category": "conversation",
                }),
            )
            .await
            .expect("test assertion");

        let stored = memory.all_documents().await;
        let primary = stored
            .iter()
            .find(|doc| doc.path == "locomo/conv-26/session_1/D1:03")
            .expect("primary locomo document");
        assert_eq!(
            primary
                .metadata
                .get("normalized_dia_id")
                .and_then(|value| value.as_str()),
            Some("D1:3")
        );
        assert_eq!(
            primary
                .metadata
                .get("dia_id")
                .and_then(|value| value.as_str()),
            Some("D1:3")
        );

        let derived = stored
            .iter()
            .find(|doc| doc.path.ends_with("#derived/temporal_event/0"))
            .expect("derived temporal event");
        assert_eq!(
            derived
                .metadata
                .get("source_path")
                .and_then(|value| value.as_str()),
            Some("locomo/conv-26/session_1/D1:3")
        );
        assert_eq!(
            derived
                .metadata
                .get("source_dia_id")
                .and_then(|value| value.as_str()),
            Some("D1:3")
        );
    }

    #[tokio::test]
    async fn hybrid_search_uses_rrf_to_combine_keyword_and_vector_hits() {
        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(Vec::new())));
        memory
            .add(MemoryDocument {
                id: Some("kw-doc".to_string()),
                path: "docs/keyword".to_string(),
                content: "Alice moved to Paris in 2020 to work as a software engineer.".to_string(),
                metadata: serde_json::json!({}),
                content_vector: Some(vec![0.0, 1.0]),
                embedding: vec![0.0, 1.0],
                ..Default::default()
            })
            .await
            .expect("test assertion");
        memory
            .add(MemoryDocument {
                id: Some("semantic-doc".to_string()),
                path: "docs/semantic".to_string(),
                content:
                    "Alice's favorite programming language is Rust, which she learned in 2021."
                        .to_string(),
                metadata: serde_json::json!({}),
                content_vector: Some(vec![1.0, 0.0]),
                embedding: vec![1.0, 0.0],
                ..Default::default()
            })
            .await
            .expect("test assertion");
        memory
            .add(MemoryDocument {
                id: Some("noise-doc".to_string()),
                path: "docs/noise".to_string(),
                content: "Bob studied design and architecture in Boston.".to_string(),
                metadata: serde_json::json!({}),
                content_vector: Some(vec![0.0, 0.2]),
                embedding: vec![0.0, 0.2],
                ..Default::default()
            })
            .await
            .expect("test assertion");

        let results = memory
            .query_with_hybrid_search("Where did Alice move in 2020?", vec![1.0, 0.0], 3)
            .await
            .expect("test assertion");

        let paths: Vec<&str> = results.iter().map(|doc| doc.path.as_str()).collect();
        assert!(paths.iter().take(2).any(|path| *path == "docs/keyword"));
        assert!(paths.iter().take(2).any(|path| *path == "docs/semantic"));
    }

    #[test]
    fn test_extract_speakers() {
        let text = "Caroline: Hello\n[James]: Hi\nSpeaker: Alice\nPerson: Robert\nGuest: Emma";
        let speakers = extract_speakers(text);
        assert!(speakers.contains(&"Caroline".to_string()));
        assert!(speakers.contains(&"James".to_string()));
        assert!(speakers.contains(&"Alice".to_string()));
        assert!(speakers.contains(&"Robert".to_string()));
        assert!(speakers.contains(&"Emma".to_string()));
    }

    #[test]
    fn test_extract_speaker_from_query() {
        assert_eq!(
            extract_speaker_from_query("Who is Caroline?"),
            Some("Caroline".to_string())
        );
        assert_eq!(
            extract_speaker_from_query("What did James say?"),
            Some("James".to_string())
        );
        assert_eq!(
            extract_speaker_from_query("When was Alice there?"),
            Some("Alice".to_string())
        );
        assert_eq!(
            extract_speaker_from_query("Where is Robert?"),
            Some("Robert".to_string())
        );
        assert_eq!(
            extract_speaker_from_query("Why did Emma laugh?"),
            Some("Emma".to_string())
        );
    }

    #[test]
    fn test_resolve_pronouns() {
        let speakers = vec!["Caroline".to_string(), "James".to_string()];

        // Single female candidate
        assert_eq!(
            resolve_pronouns("What did she say?", &speakers),
            "What did Caroline say?"
        );

        // Single male candidate
        assert_eq!(
            resolve_pronouns("What did he say?", &speakers),
            "What did James say?"
        );

        // Multiple female candidates - no resolution
        let speakers_multiple = vec!["Caroline".to_string(), "Alice".to_string()];
        assert_eq!(
            resolve_pronouns("What did she say?", &speakers_multiple),
            "What did she say?"
        );
    }

    #[test]
    fn test_is_likely_speaker() {
        assert!(is_likely_speaker("Caroline"));
        assert!(is_likely_speaker("James"));
        assert!(!is_likely_speaker("Who"));
        assert!(!is_likely_speaker("What"));
        assert!(!is_likely_speaker("She"));
        assert!(!is_likely_speaker("The"));
    }

    #[test]
    fn test_normalized_id() {
        let cases = vec![
            ("Foo.Bar", "foo_bar"),
            ("foo__bar", "foo_bar"),
            ("ID-123", "id_123"),
            ("   Space   ", "_space_"),
            ("Special!@#$%^&*()Chars", "special_chars"),
            ("NFKC\u{00B2}", "nfkc2"), // superscript 2
            ("CaseFold_TEST", "casefold_test"),
        ];

        for (input, expected) in cases {
            let normalized: NormalizedId = input.parse().unwrap();
            assert_eq!(normalized.as_str(), expected, "Failed for input: {}", input);
        }
    }

    #[tokio::test]
    async fn test_ls_navigation() {
        use serde_json::json;
        let memory = QmdMemory::new(Arc::new(AsyncRwLock::new(Vec::new())));

        memory
            .add_document("docs/api/v1".to_string(), "v1".to_string(), json!({}))
            .await
            .unwrap();
        memory
            .add_document("docs/api/v2".to_string(), "v2".to_string(), json!({}))
            .await
            .unwrap();
        memory
            .add_document(
                "docs/readme.md".to_string(),
                "readme".to_string(),
                json!({}),
            )
            .await
            .unwrap();
        memory
            .add_document("blog/post1".to_string(), "post1".to_string(), json!({}))
            .await
            .unwrap();

        // Test root ls
        let root = memory.ls("").await.unwrap();
        assert_eq!(root.len(), 2);
        assert_eq!(root[0].name, "blog");
        assert!(root[0].is_dir);
        assert!(!root[0].is_doc);
        assert_eq!(root[1].name, "docs");
        assert!(root[1].is_dir);

        // Test docs ls
        let docs = memory.ls("docs").await.unwrap();
        assert_eq!(docs.len(), 2);
        assert_eq!(docs[0].name, "api");
        assert!(docs[0].is_dir);
        assert_eq!(docs[1].name, "readme.md");
        assert!(docs[1].is_doc);

        // Test docs/api ls
        let api = memory.ls("docs/api").await.unwrap();
        assert_eq!(api.len(), 2);
        assert_eq!(api[0].name, "v1");
        assert!(api[0].is_doc);
        assert_eq!(api[1].name, "v2");
        assert!(api[1].is_doc);
    }

    #[tokio::test]
    async fn with_documents_and_ls_match_on_lazy_and_populated_workspaces() {
        use crate::memory::store::{InMemoryMemoryStore, MemoryRecord, MemoryStore};

        const WORKSPACE: &str = "lazy-projection-test";
        let store = Arc::new(InMemoryMemoryStore::new());
        let records = vec![
            MemoryRecord {
                id: "doc-1".into(),
                workspace_id: WORKSPACE.into(),
                path: "docs/api/v1".into(),
                content: "v1 spec".into(),
                embedding: vec![0.1; 16],
                ..Default::default()
            },
            MemoryRecord {
                id: "doc-2".into(),
                workspace_id: WORKSPACE.into(),
                path: "docs/readme.md".into(),
                content: "readme".into(),
                embedding: vec![0.2; 16],
                ..Default::default()
            },
            MemoryRecord {
                id: "doc-3".into(),
                workspace_id: WORKSPACE.into(),
                path: "notes/todo".into(),
                content: "todo".into(),
                embedding: vec![0.3; 16],
                ..Default::default()
            },
        ];
        for rec in &records {
            store.put(rec.clone()).await.unwrap();
        }

        // Populated (in-memory) workspace without persistent store
        let populated = QmdMemory::new_with_workspace(
            Arc::new(AsyncRwLock::new(
                records.iter().map(MemoryRecord::to_document).collect(),
            )),
            WORKSPACE,
        );

        // Unloaded lazy workspace backed by store
        let lazy_for_with_docs = QmdMemory::new_lazy(WORKSPACE);
        lazy_for_with_docs.set_store(store.clone()).await;
        assert!(lazy_for_with_docs.is_lazy());
        assert!(!lazy_for_with_docs.is_loaded());

        let populated_paths: Vec<String> = populated
            .with_documents(|docs| docs.iter().map(|d| d.path.clone()).collect())
            .await;
        let lazy_paths: Vec<String> = lazy_for_with_docs
            .with_documents(|docs| docs.iter().map(|d| d.path.clone()).collect())
            .await;
        assert!(lazy_for_with_docs.is_loaded());
        assert_eq!(lazy_paths, populated_paths);

        // Fresh lazy workspace for ls
        let lazy_for_ls = QmdMemory::new_lazy(WORKSPACE);
        lazy_for_ls.set_store(store.clone()).await;
        assert!(!lazy_for_ls.is_loaded());
        assert_eq!(
            serde_json::to_value(lazy_for_ls.ls("").await.unwrap()).unwrap(),
            serde_json::to_value(populated.ls("").await.unwrap()).unwrap()
        );
        assert!(lazy_for_ls.is_loaded());
        assert_eq!(
            serde_json::to_value(lazy_for_ls.ls("docs").await.unwrap()).unwrap(),
            serde_json::to_value(populated.ls("docs").await.unwrap()).unwrap()
        );

        // In-memory list_directory fallback (no persistent store)
        let dir_nodes = populated.list_directory("docs").await.unwrap();
        assert_eq!(dir_nodes.len(), 2);
    }

    #[tokio::test]
    async fn store_mutations_sync_live_qmd_and_persist_after_restart() {
        use crate::adapters::inbound::http::routes::{
            clear_memory_store, get_memory_store, init_memory_store,
        };
        use crate::memory::sqlite_vec_store::{VecSqliteMemoryStore, VecSqliteStoreConfig};
        use crate::memory::store::{MemoryRecord, MemoryStore};

        let tick = || tokio::time::sleep(std::time::Duration::from_millis(30));
        let mk = |id: &str, ws: &str, c: &str| MemoryRecord {
            id: id.into(),
            workspace_id: ws.into(),
            path: format!("importers/{id}"),
            content: c.into(),
            ..Default::default()
        };
        let dir = tempfile::tempdir().unwrap();
        let cfg = VecSqliteStoreConfig {
            path: dir.path().join("broadcast.db"),
            embedding_dimensions: 0,
        };
        let store = Arc::new(VecSqliteMemoryStore::new(cfg.clone()).await.unwrap());
        init_memory_store(store.clone() as Arc<dyn MemoryStore>);
        let mem = QmdMemory::new_with_workspace(Arc::new(AsyncRwLock::new(Vec::new())), "ws-a");
        mem.set_store(store.clone()).await;
        mem.init().await.unwrap();
        assert!(mem.search("zephyrblade", 5).await.unwrap().is_empty());

        for (id, ws, body) in [
            ("r1", "ws-a", "Note zephyrblade"),
            ("r2", "ws-b", "Other zephyrblade"),
        ] {
            store.put_without_embedding(mk(id, ws, body)).await.unwrap();
        }
        tick().await;
        let hits = mem.search("zephyrblade", 5).await.unwrap();
        assert_eq!((hits.len(), hits[0].id.as_deref()), (1, Some("r1")));

        let shared = get_memory_store()
            .and_then(|s| s.as_any().downcast_ref::<VecSqliteMemoryStore>().cloned())
            .expect("shared VecSqliteMemoryStore registered");
        let emb = vec![0.25_f32; 8];
        shared
            .set_embedding("ws-a", "r1", emb.clone())
            .await
            .unwrap();
        clear_memory_store();
        tick().await;
        assert_eq!(mem.get("r1").await.unwrap().unwrap().embedding, emb);

        let mut up = store.get("ws-a", "r1").await.unwrap().unwrap();
        (up.content, up.embedding) = ("Updated cobaltforge".into(), vec![0.5_f32; 8]);
        store.update(up).await.unwrap();
        tick().await;
        let hits = mem.search("cobaltforge", 5).await.unwrap();
        assert_eq!(
            (hits.len(), hits[0].embedding.as_slice()),
            (1, &[0.5; 8][..])
        );

        drop((mem, store));
        let reopened = Arc::new(VecSqliteMemoryStore::new(cfg).await.unwrap());
        let after = QmdMemory::new_with_workspace(Arc::new(AsyncRwLock::new(Vec::new())), "ws-a");
        after.set_store(reopened.clone()).await;
        after.init().await.unwrap();
        let h2 = after.search("cobaltforge", 5).await.unwrap();
        assert_eq!((h2.len(), h2[0].embedding.as_slice()), (1, &[0.5; 8][..]));

        reopened.delete("ws-a", "r1").await.unwrap();
        tick().await;
        assert!(after.search("cobaltforge", 5).await.unwrap().is_empty());
    }
}
