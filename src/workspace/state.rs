//! Workspace state management
//!
//! Provides the implementation and data structures for this module's
//! responsibilities within the Xavier cognitive memory system.
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::fs;
use tokio::sync::{broadcast, Mutex, RwLock};

use super::config::WorkspaceConfig;
use super::graph_snapshot::{reconcile, GraphSnapshotSaver, SAVE_DELAY};
use super::ops::*;
use super::usage::{
    EmbeddingProviderSnapshot, OptimizationMetrics, OptimizationUsageSnapshot, SyncPolicySnapshot,
    UsageCountersSnapshot, UsageEvent, UsageMetrics, WorkspaceLimitsSnapshot,
    WorkspaceUsageSnapshot,
};
use crate::agents::{router::RouteCategory, AgentRuntime, RuntimeConfig};
use crate::checkpoint::CheckpointManager;
use crate::codebase::connection_manager::{resolve_cap, STORE_BUDGET_ENV};
use crate::codebase::conversations_db::ConversationsDb;
use crate::memory::{
    belief_graph::{BeliefGraph, SharedBeliefGraph},
    entity_graph::{EntityGraph, SharedEntityGraph},
    fallback_store::FallbackMemoryStore,
    qmd_memory::{estimate_document_bytes, MemoryUsage, QmdMemory},
    schema::MemoryQueryFilters,
    semantic::SemanticMemory,
    sqlite_store::{SqliteMemoryStore, SqliteStoreConfig},
    sqlite_vec_store::{at_rest::SpaceCrypto, VecSqliteMemoryStore, VecSqliteStoreConfig},
    store::{MemoryBackend, MemoryRecord, MemoryStore, SessionTokenRecord},
    supabase_store::SupabaseMemoryStore,
    working::{MemoryItem, WorkingMemory, WorkingMemoryConfig},
};
use crate::retrieval::LayerWeights;
use crate::settings::XavierSettings;
use jiff::Timestamp;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionToken {
    pub token: String,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
}

async fn detect_cloud_backend() -> MemoryBackend {
    let settings = XavierSettings::current();

    // 1. Postgres / Neon detection (connection test)
    let pg_url = std::env::var("XAVIER_POSTGRES_URL")
        .ok()
        .or_else(|| settings.memory.postgres_url.clone());

    if let Some(_url) = pg_url {
        #[cfg(feature = "postgres")]
        {
            tracing::debug!("testing postgres connection for auto-backend...");
            let options = sqlx::postgres::PgPoolOptions::new()
                .max_connections(1)
                .acquire_timeout(std::time::Duration::from_secs(2));

            match options.connect(&_url).await {
                Ok(_) => {
                    tracing::info!("auto-detected postgres backend");
                    return MemoryBackend::Postgres;
                }
                Err(e) => {
                    tracing::debug!("postgres auto-detection failed: {}", e);
                }
            }
        }
        #[cfg(not(feature = "postgres"))]
        {
            tracing::warn!(
                "Postgres URL configured, but binary was built without `--features postgres`; falling back"
            );
        }
    }

    // 2. Supabase detection (env vars check)
    let supabase_url = std::env::var("XAVIER_SUPABASE_URL")
        .ok()
        .or_else(|| settings.memory.supabase_url.clone());
    let supabase_key = std::env::var("XAVIER_SUPABASE_KEY")
        .ok()
        .or_else(|| settings.memory.supabase_key.clone());

    if supabase_url.is_some() && supabase_key.is_some() {
        tracing::info!("auto-detected supabase backend");
        return MemoryBackend::Supabase;
    }

    // 3. Fallback to SQLite (vec)
    tracing::info!("falling back to local sqlite (vec) backend");
    MemoryBackend::Vec
}

pub struct WorkspaceState {
    pub(super) config: WorkspaceConfig,
    pub memory: Arc<QmdMemory>,
    pub runtime: Arc<AgentRuntime>,
    pub belief_graph: SharedBeliefGraph,
    pub entity_graph: SharedEntityGraph,
    pub(super) graph_snapshot: Arc<GraphSnapshotSaver>,
    pub semantic_memory: Arc<SemanticMemory>,
    pub memory_manager: Arc<crate::memory::manager::MemoryManager>,
    pub checkpoint_manager: Arc<CheckpointManager>,
    pub conversations_db: Arc<ConversationsDb>,
    pub(super) store: Arc<dyn MemoryStore>,
    pub(super) store_migrated_from_file: bool,
    pub(super) store_migration_detail: String,
    pub usage_state_path: PathBuf,
    pub(super) persist_lock: Mutex<()>,
    pub(super) requests_used: AtomicUsize,
    pub(super) usage_metrics: UsageMetrics,
    pub(super) optimization_metrics: OptimizationMetrics,
    pub hormer: Arc<crate::agents::hormer::Hormer>,
    pub zone_booster: Arc<crate::retrieval::gating::AdaptiveZoneBooster>,
    pub working_memory: Arc<RwLock<WorkingMemory>>,
    pub wiki_vram: Arc<RwLock<crate::wiki::WikiVramEngine>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedUsageState {
    pub requests_used: usize,
    pub total_units: u64,
    pub counters: Vec<UsageCountersSnapshot>,
    #[serde(default)]
    pub optimization: OptimizationUsageSnapshot,
}

const SPACE_FILE_STORE_NAME: &str = "memory.jsonl";
const SPACE_SQLITE_STORE_NAME: &str = "memory.sqlite";
/// Conversations database of a space, inside the space directory.
pub const SPACE_CONVERSATIONS_NAME: &str = "conversations.db";

/// Build a per-space store rooted at `root`. Never touches env/settings paths.
async fn build_space_store(
    root: &std::path::Path,
    config: &WorkspaceConfig,
    file_store_path: &std::path::Path,
    migration_marker_path: &std::path::Path,
    crypto: Option<&SpaceCrypto>,
) -> Result<(Arc<dyn MemoryStore>, bool, String)> {
    let backend = config.protocol.storage.backend;
    if !matches!(
        backend,
        MemoryBackend::File | MemoryBackend::Sqlite | MemoryBackend::Vec
    ) {
        return Err(anyhow!(
            "space storage backend {backend:?} is not allowed (only file, sqlite, vec)"
        ));
    }
    // Only the vec store can seal records with a space key: an encrypting
    // space on any other backend would store plaintext, so it is refused.
    if crypto.is_some() && backend != MemoryBackend::Vec {
        return Err(anyhow!(
            "space storage backend {backend:?} cannot encrypt records (encrypting spaces require vec)"
        ));
    }
    fs::create_dir_all(root).await?;
    let db_path = root.join(SPACE_SQLITE_STORE_NAME);
    match backend {
        MemoryBackend::File => Ok((
            Arc::new(FileMemoryStore::new(file_store_path.to_path_buf()).await?),
            false,
            format!("space file backend using {}", file_store_path.display()),
        )),
        MemoryBackend::Sqlite => {
            let store: Arc<dyn MemoryStore> =
                Arc::new(SqliteMemoryStore::new(SqliteStoreConfig { path: db_path }).await?);
            let m = migrate_file_store_if_needed(
                &config.id,
                file_store_path,
                migration_marker_path,
                Arc::clone(&store),
            )
            .await?;
            Ok((store, m.migrated, m.detail))
        }
        _ => {
            let mut vec_config = VecSqliteStoreConfig::from_env();
            vec_config.path = db_path;
            let mut vec_store = VecSqliteMemoryStore::new(vec_config).await?;
            if let Some(c) = crypto {
                vec_store = vec_store.with_space_crypto(c.clone());
            }
            let store: Arc<dyn MemoryStore> = Arc::new(vec_store);
            let m = migrate_file_store_if_needed(
                &config.id,
                file_store_path,
                migration_marker_path,
                Arc::clone(&store),
            )
            .await?;
            // A legacy plaintext JSON store of an encrypting space has been
            // imported (sealed) by now: overwrite and remove the clear copy.
            if crypto.is_some() {
                shred_file(file_store_path).await;
            }
            Ok((store, m.migrated, m.detail))
        }
    }
}

/// Best-effort secure delete: overwrite with zeros, sync, remove. A missing
/// file is fine.
async fn shred_file(path: &std::path::Path) {
    let Ok(meta) = fs::metadata(path).await else {
        return;
    };
    if meta.is_file() {
        let zeros = vec![0u8; meta.len() as usize];
        if let Ok(mut f) = fs::OpenOptions::new().write(true).open(path).await {
            use tokio::io::AsyncWriteExt;
            let _ = f.write_all(&zeros).await;
            let _ = f.sync_all().await;
        }
    }
    let _ = fs::remove_file(path).await;
}

impl WorkspaceState {
    /// New (default/legacy space: env-based store resolution).
    pub async fn new(
        config: WorkspaceConfig,
        runtime_config: RuntimeConfig,
        workspace_root: impl Into<PathBuf>,
    ) -> Result<Self> {
        Self::new_inner(config, runtime_config, workspace_root.into(), None, None).await
    }

    /// New for a space: the store lives under `store_root` (created if
    /// missing) and the backend comes from `config.protocol.storage.backend`.
    /// Only path-based backends (file, sqlite, vec) are accepted; nothing is
    /// read from env or shared settings paths.
    pub async fn new_for_space(
        config: WorkspaceConfig,
        runtime_config: RuntimeConfig,
        workspace_root: impl Into<PathBuf>,
        store_root: impl Into<PathBuf>,
    ) -> Result<Self> {
        Self::new_for_space_keyed(config, runtime_config, workspace_root, store_root, None).await
    }

    /// [`WorkspaceState::new_for_space`] for a space that may encrypt its
    /// records. With `crypto`, every memory record is sealed with that space's
    /// data key (never the default-space or node key) and the space's
    /// conversations database is disabled (it would hold message text in clear).
    pub async fn new_for_space_keyed(
        config: WorkspaceConfig,
        runtime_config: RuntimeConfig,
        workspace_root: impl Into<PathBuf>,
        store_root: impl Into<PathBuf>,
        crypto: Option<SpaceCrypto>,
    ) -> Result<Self> {
        Self::new_inner(
            config,
            runtime_config,
            workspace_root.into(),
            Some(store_root.into()),
            crypto,
        )
        .await
    }

    async fn new_inner(
        mut config: WorkspaceConfig,
        runtime_config: RuntimeConfig,
        workspace_root: PathBuf,
        store_root: Option<PathBuf>,
        space_crypto: Option<SpaceCrypto>,
    ) -> Result<Self> {
        if space_crypto.is_some() {
            // An encrypting space is local only: its store is never a source
            // for cloud sync or mirror, whatever the supplied config says.
            config.sync_policy = super::config::SyncPolicy::LocalOnly;
            config.protocol.sync.policy = super::config::SyncPolicy::LocalOnly;
        }
        fs::create_dir_all(&workspace_root).await?;
        let usage_state_path = workspace_root.join("usage.json");
        let file_store_path = match &store_root {
            Some(root) => root.join(SPACE_FILE_STORE_NAME),
            None => resolve_file_store_path(&workspace_root),
        };
        let migration_marker_path = durable_migration_marker_path(&file_store_path);

        if store_root.is_none() && config.memory_backend == MemoryBackend::Auto {
            config.memory_backend = detect_cloud_backend().await;
        }

        let (store, store_migrated_from_file, store_migration_detail): (
            Arc<dyn MemoryStore>,
            bool,
            String,
        ) = if let Some(root) = &store_root {
            build_space_store(
                root,
                &config,
                &file_store_path,
                &migration_marker_path,
                space_crypto.as_ref(),
            )
            .await?
        } else {
            match config.memory_backend {
                MemoryBackend::Auto => unreachable!("auto backend should have been resolved"),
                MemoryBackend::File => (
                    Arc::new(FileMemoryStore::new(file_store_path.clone()).await?),
                    false,
                    format!("file backend using {}", file_store_path.display()),
                ),
                MemoryBackend::Memory => (
                    Arc::new(InMemoryMemoryStore::new()),
                    false,
                    "ephemeral in-memory backend".to_string(),
                ),
                MemoryBackend::Sqlite => {
                    let store: Arc<dyn MemoryStore> =
                        Arc::new(SqliteMemoryStore::from_env().await?);
                    let migration = migrate_file_store_if_needed(
                        &config.id,
                        &file_store_path,
                        &migration_marker_path,
                        Arc::clone(&store),
                    )
                    .await?;
                    (store, migration.migrated, migration.detail)
                }
                MemoryBackend::Vec => {
                    let store: Arc<dyn MemoryStore> =
                        Arc::new(VecSqliteMemoryStore::from_env().await?);
                    let migration = migrate_file_store_if_needed(
                        &config.id,
                        &file_store_path,
                        &migration_marker_path,
                        Arc::clone(&store),
                    )
                    .await?;
                    (store, migration.migrated, migration.detail)
                }
                #[cfg(feature = "postgres")]
                MemoryBackend::Postgres => {
                    let store: Arc<dyn MemoryStore> = Arc::new(
                        crate::memory::postgres_store::PostgresMemoryStore::from_env().await?,
                    );
                    (store, false, "postgres backend".to_string())
                }
                #[cfg(not(feature = "postgres"))]
                MemoryBackend::Postgres => {
                    anyhow::bail!(
                        "Postgres memory backend requires compiling with --features postgres"
                    );
                }
                MemoryBackend::Supabase => {
                    let store: Arc<dyn MemoryStore> =
                        Arc::new(SupabaseMemoryStore::from_env().await?);
                    (store, false, "supabase backend".to_string())
                }
                MemoryBackend::Fallback => {
                    let store: Arc<dyn MemoryStore> =
                        Arc::new(FallbackMemoryStore::from_env().await?);
                    (store, false, "fallback chain backend".to_string())
                }
            }
        };
        store.set_dedup_settings(config.dedup.clone()).await;

        // LAZY LOADING: Skip loading all documents into RAM at startup.
        // The pool is loaded on first access (search, get, ls, etc.) instead.
        // Beliefs are always loaded (small payload).
        let eager_load = std::env::var("XAVIER_MEMORY_EAGER_LOAD")
            .map(|v| v == "1" || v == "true")
            .unwrap_or(false);

        let (mut memory, docs): (
            QmdMemory,
            Arc<tokio::sync::RwLock<Vec<crate::memory::qmd_memory::MemoryDocument>>>,
        ) = if eager_load {
            let durable_state = store.load_workspace_state(&config.id).await?;
            let docs = Arc::new(tokio::sync::RwLock::new(
                durable_state
                    .memories
                    .iter()
                    .map(MemoryRecord::to_document)
                    .collect(),
            ));
            let mem = QmdMemory::new_with_workspace(Arc::clone(&docs), config.id.clone());
            mem.set_store(Arc::clone(&store)).await;
            mem.init().await?;
            (mem, docs)
        } else {
            let mem = QmdMemory::new_lazy(config.id.clone());
            mem.set_store(Arc::clone(&store)).await;
            mem.init().await?;
            let docs = Arc::new(tokio::sync::RwLock::new(Vec::new()));
            (mem, docs)
        };

        let working_memory = Arc::new(RwLock::new(WorkingMemory::with_config(
            WorkingMemoryConfig::from_env(),
        )));
        {
            let wm = Arc::clone(&working_memory);
            let docs_clone = Arc::clone(&docs);
            let store_clone = Arc::clone(&store);
            let ws_id = config.id.clone();
            tokio::spawn(async move {
                // Solo interesan las ULTIMAS `capacity` memorias (abajo se recorta
                // a eso mismo), asi que se pide una rebanada acotada en vez de
                // cargar el estado completo del workspace (memorias + entidades +
                // creencias). OJO: hoy `list_filtered` NO acota en SQL —hace
                // `list()` y recorta en memoria—, asi que con 36 k memorias sigue
                // costando ~30 s; el arreglo de fondo es empujar el LIMIT a la
                // consulta (afecta tambien a `search`, que carga todo para filtrar).
                let capacity = wm.read().await.capacity();
                let filters = crate::memory::schema::MemoryQueryFilters {
                    workspace_id: Some(ws_id.clone()),
                    ..Default::default()
                };
                let initial_docs: Vec<crate::memory::qmd_memory::MemoryDocument> = {
                    let docs_guard = docs_clone.read().await;
                    if !docs_guard.is_empty() {
                        docs_guard.clone()
                    } else if let Ok(records) =
                        store_clone.list_filtered(&ws_id, &filters, capacity).await
                    {
                        records.into_iter().map(|r| r.to_document()).collect()
                    } else {
                        Vec::new()
                    }
                };
                let mut wm_guard = wm.write().await;
                // Ya vienen acotadas; el recorte se mantiene por si el almacen
                // devolviese mas de lo pedido.
                let capacity = wm_guard.capacity();
                let start = initial_docs.len().saturating_sub(capacity);
                for doc in &initial_docs[start..] {
                    let item =
                        MemoryItem::new(doc.id.as_deref().unwrap_or(&doc.path), &doc.content)
                            .with_metadata(doc.metadata.clone());
                    wm_guard.push(item);
                }
                tracing::info!("working memory initialized with {} items", wm_guard.len());
            });
        }

        let belief_graph = Arc::new(RwLock::new(BeliefGraph::new()));
        // Load beliefs from store (small payload, needed for belief graph init).
        if let Ok((beliefs, _tokens)) = store.load_workspace_metadata(&config.id).await {
            belief_graph.read().await.replace_relations(beliefs);
        }
        memory.set_belief_graph(Arc::clone(&belief_graph));
        let memory = Arc::new(memory);
        let entity_graph = Arc::new(EntityGraph::new());
        let graph_snapshot = GraphSnapshotSaver::new(
            Arc::clone(&entity_graph),
            Arc::clone(&store),
            config.id.clone(),
            SAVE_DELAY,
        );
        {
            let eg = Arc::clone(&entity_graph);
            let store_clone = Arc::clone(&store);
            let workspace_id = config.id.clone();
            let memory = Arc::clone(&memory);
            memory.ensure_loaded().await.ok();
            let saver = Arc::clone(&graph_snapshot);
            tokio::spawn(async move {
                let mut restored = false;
                match store_clone.load_entity_graph_snapshot(&workspace_id).await {
                    Ok(Some(snapshot)) => match eg.import_json(&snapshot).await {
                        Ok(()) => {
                            tracing::info!(
                                "entity graph restored from snapshot for workspace {}",
                                workspace_id
                            );
                            restored = true;
                        }
                        Err(error) => {
                            tracing::warn!(%error, "failed to import entity graph snapshot; falling back to full reindex");
                        }
                    },
                    Ok(None) => {
                        tracing::debug!("no entity graph snapshot found; starting full reindex");
                    }
                    Err(error) => {
                        tracing::warn!(%error, "failed to load entity graph snapshot; falling back to full reindex");
                    }
                }

                if restored {
                    match reconcile(&eg, &memory).await {
                        Ok(true) => saver.mark_changed(),
                        Ok(false) => {}
                        Err(error) => {
                            tracing::warn!(%error, "failed to bring the entity graph up to date");
                        }
                    }
                } else {
                    let docs = memory.all_documents().await;
                    for document in &docs {
                        let memory_id = document
                            .id
                            .as_deref()
                            .unwrap_or(document.path.as_str())
                            .to_string();
                        if let Err(error) = eg
                            .upsert_memory(&memory_id, &document.content, Some(&document.metadata))
                            .await
                        {
                            tracing::warn!(%error, memory_id = %memory_id, "failed to index entity graph from existing memory");
                        }
                    }
                    tracing::info!(
                        "entity graph indexing complete for {} documents",
                        docs.len()
                    );
                    // Save the result so the next start does not reindex.
                    saver.mark_changed();
                    if let Err(error) = saver.flush().await {
                        tracing::warn!(%error, "failed to save initial entity graph snapshot after reindexing");
                    }
                }
            });
        }
        let semantic_memory = Arc::new(SemanticMemory::new());
        let memory_manager = Arc::new(crate::memory::manager::MemoryManager::new(
            Arc::clone(&memory),
            Some(Arc::clone(&belief_graph)),
        ));
        let checkpoint_manager = Arc::new(CheckpointManager::with_store(
            config.id.clone(),
            Arc::clone(&store),
        ));
        let conversations_db = match &store_root {
            // Conversations hold message text, thread titles, beliefs and
            // checkpoints in clear: an encrypting space gets no persistent
            // conversations database (every call errors, no file is created).
            Some(_) if space_crypto.is_some() => {
                Arc::new(ConversationsDb::open_disabled(&config.id)?)
            }
            // A space keeps its conversations inside its own directory, so
            // they are isolated, trashed with the space and never land in the
            // node-global `~/.xavier/conversations`.
            Some(root) => Arc::new(
                ConversationsDb::open_at(&config.id, &root.join(SPACE_CONVERSATIONS_NAME)).await?,
            ),
            #[cfg(test)]
            None => Arc::new(ConversationsDb::open_in_memory(&config.id).await?),
            #[cfg(not(test))]
            None => Arc::new(ConversationsDb::open(&config.id).await?),
        };
        if space_crypto.is_none() {
            conversations_db.create_schema().await?;
        }

        let settings = XavierSettings::current();
        let navigation_policy = Arc::new(RwLock::new(crate::retrieval::NavigationPolicy::new(
            LayerWeights::new(
                settings.retrieval.learned_policy.working_weight,
                settings.retrieval.learned_policy.episodic_weight,
                settings.retrieval.learned_policy.semantic_weight,
            ),
            crate::retrieval::policy::TraversalWeights {
                semantic_similarity: settings.retrieval.learned_policy.semantic_similarity_weight,
                confidence: settings.retrieval.learned_policy.confidence_weight,
                edge_weight: settings.retrieval.learned_policy.edge_weight,
                recency: settings.retrieval.learned_policy.recency_weight,
                cross_layer: settings.retrieval.learned_policy.cross_layer_weight,
                cross_dir: settings.retrieval.learned_policy.cross_dir_weight,
                peripheral_hub: settings.retrieval.learned_policy.peripheral_hub_weight,
            },
            settings.retrieval.learned_policy.learning_rate,
        )));

        let zone_booster = Arc::new(crate::retrieval::gating::AdaptiveZoneBooster::new());
        let hormer = Arc::new(
            crate::agents::hormer::Hormer::new(Arc::clone(&navigation_policy))
                .with_booster(Arc::clone(&zone_booster)),
        );

        let wiki_vram = {
            let mut eng = crate::wiki::WikiVramEngine::new(768);
            let wiki_sqlite = workspace_root
                .join(".xavier")
                .join(crate::wiki::WIKI_SQLITE_FILE);
            if wiki_sqlite.exists() {
                if let Ok(storage) = crate::wiki::WikiStorageEngine::open(&wiki_sqlite) {
                    let _ = eng.load_from_storage(&storage);
                }
            }
            Arc::new(RwLock::new(eng))
        };

        let state = Self {
            runtime: Arc::new(
                AgentRuntime::new(
                    Arc::clone(&memory),
                    Some(Arc::clone(&belief_graph)),
                    runtime_config,
                )?
                .with_checkpoint_manager(Arc::clone(&checkpoint_manager)),
            ),
            belief_graph,
            entity_graph,
            graph_snapshot,
            semantic_memory,
            memory_manager,
            checkpoint_manager,
            conversations_db,
            store,
            store_migrated_from_file,
            store_migration_detail,
            usage_state_path,
            persist_lock: Mutex::new(()),
            config,
            memory,
            requests_used: AtomicUsize::new(0),
            usage_metrics: UsageMetrics::new(),
            optimization_metrics: OptimizationMetrics::new(),
            hormer,
            zone_booster,
            working_memory,
            wiki_vram,
        };

        if store_root.is_none() {
            crate::scheduler::daemon::MemoryDaemon::new(Arc::clone(&state.memory_manager)).spawn();
        } else {
            // A space does not start the node-global MemoryDaemon: its loops
            // read cwd-relative datasets, write tuning history under the
            // cwd's `.xavier` and run node-wide self-management checks. Only
            // the access-statistics flush (into the space's own store) is armed.
            let store = Arc::clone(&state.store);
            tokio::spawn(async move {
                crate::memory::access::ensure_flush_worker(Arc::clone(&store));
                crate::memory::access::spawn_shutdown_flush(store);
            });
        }

        state.load_usage_state().await?;
        Ok(state)
    }

    /// Config.
    pub fn config(&self) -> &WorkspaceConfig {
        &self.config
    }
    /// Durable store backend.
    pub fn durable_store_backend(&self) -> &'static str {
        self.store.backend().as_str()
    }
    /// Durable store.
    pub fn durable_store(&self) -> Arc<dyn MemoryStore> {
        Arc::clone(&self.store)
    }
    /// Durable store migrated from file.
    pub fn durable_store_migrated_from_file(&self) -> bool {
        self.store_migrated_from_file
    }
    /// Durable store migration detail.
    pub fn durable_store_migration_detail(&self) -> &str {
        &self.store_migration_detail
    }
    /// Durable store health.
    pub async fn durable_store_health(&self) -> Result<String> {
        self.store.health().await
    }

    /// Event tx channel.
    pub fn event_tx_channel(
        &self,
    ) -> Option<&broadcast::Sender<crate::server::events::RealtimeEvent>> {
        let store = self
            .store
            .as_ref()
            .as_any()
            .downcast_ref::<VecSqliteMemoryStore>()?;
        store.event_tx_ref()
    }

    /// Record request.
    pub async fn record_request(&self, event: UsageEvent) -> Result<()> {
        self.requests_used.fetch_add(1, Ordering::Relaxed);
        self.usage_metrics.record(event);
        self.persist_usage_state().await
    }

    /// Usage snapshot.
    pub async fn usage_snapshot(&self) -> WorkspaceUsageSnapshot {
        let usage = self.memory.usage().await;
        WorkspaceUsageSnapshot {
            workspace_id: self.config.id.clone(),
            plan: self.config.plan,
            document_count: usage.document_count,
            storage_bytes_used: usage.storage_bytes,
            storage_bytes_limit: self.config.storage_limit_bytes,
            storage_bytes_remaining: self
                .config
                .storage_limit_bytes
                .map(|limit| limit.saturating_sub(usage.storage_bytes)),
            requests_used: self.requests_used.load(Ordering::Relaxed),
            request_limit: self.config.request_limit,
            request_units_used: self.usage_metrics.total_units(),
            request_unit_limit: self.config.request_unit_limit,
            sync_policy: self.config.sync_policy,
            counters: self.usage_metrics.snapshots(),
            optimization: self.optimization_metrics.snapshot().await,
        }
    }

    /// Export sync.
    pub async fn export_sync(&self) -> Result<String> {
        let sync_dir = self
            .usage_state_path
            .parent()
            .ok_or_else(|| anyhow!("usage_state_path has no parent directory"))?
            .join("sync");
        let mut manifest = crate::sync::chunks::load_manifest(&sync_dir)?;
        let docs = self.memory.all_documents().await;
        crate::sync::chunks::export_to_chunk(&sync_dir, &docs, &mut manifest)
    }

    /// Import sync.
    pub async fn import_sync(&self) -> Result<usize> {
        let sync_dir = self
            .usage_state_path
            .parent()
            .ok_or_else(|| anyhow!("usage_state_path has no parent directory"))?
            .join("sync");
        let manifest = crate::sync::chunks::load_manifest(&sync_dir)?;
        let mut total_imported = 0;
        for hash in manifest.chunks.keys() {
            let docs = crate::sync::chunks::import_from_chunk(&sync_dir, hash)?;
            for doc in docs {
                if self
                    .memory
                    .get(doc.id.as_deref().unwrap_or(&doc.path))
                    .await?
                    .is_none()
                {
                    self.memory.add(doc).await?;
                    total_imported += 1;
                }
            }
        }
        Ok(total_imported)
    }

    /// Record optimization.
    pub async fn record_optimization(
        &self,
        route_category: RouteCategory,
        semantic_cache_hit: bool,
        llm_used: bool,
        model: Option<&str>,
    ) -> Result<()> {
        self.optimization_metrics
            .record(route_category, semantic_cache_hit, llm_used, model)
            .await;
        self.persist_usage_state().await
    }

    /// Limits snapshot.
    pub fn limits_snapshot(&self) -> WorkspaceLimitsSnapshot {
        WorkspaceLimitsSnapshot {
            workspace_id: self.config.id.clone(),
            plan: self.config.plan,
            storage_limit_bytes: self.config.storage_limit_bytes,
            request_limit: self.config.request_limit,
            request_unit_limit: self.config.request_unit_limit.unwrap_or(0),
            embedding_provider_mode: self.config.embedding_provider_mode,
            managed_google_embeddings: self.config.managed_google_embeddings,
            sync_policy: self.config.sync_policy,
        }
    }

    /// Sync policy snapshot.
    pub fn sync_policy_snapshot(&self) -> SyncPolicySnapshot {
        SyncPolicySnapshot {
            workspace_id: self.config.id.clone(),
            current: self.config.sync_policy,
            supported: crate::workspace::config::SyncPolicy::supported().to_vec(),
        }
    }

    /// Embedding provider snapshot.
    pub async fn embedding_provider_snapshot(&self) -> EmbeddingProviderSnapshot {
        use crate::memory::embedder::EmbeddingClient;
        use crate::settings::XavierSettings;
        let settings = XavierSettings::current();
        let configured_url = if settings.models.embedding_url.is_empty() {
            if settings.embedding.endpoint.is_empty() {
                None
            } else {
                Some(settings.embedding.endpoint.clone())
            }
        } else {
            Some(settings.models.embedding_url.clone())
        };
        let configured_model = if settings.models.embedding_model.is_empty() {
            None
        } else {
            Some(settings.models.embedding_model.clone())
        };
        let configured = EmbeddingClient::is_configured_from_env();
        let (available, last_error) = if configured {
            match EmbeddingClient::from_env() {
                Ok(client) => match client.health().await {
                    Ok(true) => (true, None),
                    Ok(false) => (
                        false,
                        Some("embedding service returned empty vectors".to_string()),
                    ),
                    Err(error) => (false, Some(error.to_string())),
                },
                Err(error) => (false, Some(error.to_string())),
            }
        } else {
            (false, None)
        };
        EmbeddingProviderSnapshot {
            workspace_id: self.config.id.clone(),
            mode: self.config.embedding_provider_mode,
            managed_google_embeddings: self.config.managed_google_embeddings,
            configured_model,
            configured_url,
            configured,
            available,
            last_error,
        }
    }

    /// Ensure within request limit.
    pub async fn ensure_within_request_limit(&self) -> Result<()> {
        if let Some(limit) = self.config.request_limit {
            let current = self.requests_used.load(Ordering::Relaxed);
            if current > limit {
                return Err(anyhow!(
                    "request quota exceeded for workspace {}: {} > {}",
                    self.config.id,
                    current,
                    limit
                ));
            }
        }
        if let Some(limit) = self.config.request_unit_limit {
            let current = self.usage_metrics.total_units();
            if current > limit {
                return Err(anyhow!(
                    "request unit quota exceeded for workspace {}: {} > {}",
                    self.config.id,
                    current,
                    limit
                ));
            }
        }
        Ok(())
    }

    /// Ensure within storage limit.
    pub async fn ensure_within_storage_limit(
        &self,
        path: &str,
        content: &str,
        metadata: &serde_json::Value,
    ) -> Result<()> {
        let Some(limit) = self.config.storage_limit_bytes else {
            return Ok(());
        };
        let MemoryUsage { storage_bytes, .. } = self.memory.usage().await;
        let projected = storage_bytes + estimate_document_bytes(path, content, metadata);
        if projected > limit {
            return Err(anyhow!("storage quota exceeded for workspace {}: projected {} bytes exceeds limit {} bytes", self.config.id, projected, limit));
        }
        Ok(())
    }

    /// Ingest.
    pub async fn ingest(
        &self,
        path: String,
        content: String,
        metadata: serde_json::Value,
        auto_curate: bool,
    ) -> Result<String> {
        self.ingest_typed(path, content, metadata, None, None, auto_curate)
            .await
    }

    /// Ingest typed.
    pub async fn ingest_typed(
        &self,
        path: String,
        content: String,
        metadata: serde_json::Value,
        typed: Option<crate::memory::schema::TypedMemoryPayload>,
        content_vector: Option<Vec<f32>>,
        auto_curate: bool,
    ) -> Result<String> {
        self.ensure_within_storage_limit(&path, &content, &metadata)
            .await?;
        let doc_id = if let Some(content_vector) = content_vector {
            self.memory
                .add_document_typed_with_embedding(
                    path,
                    content.clone(),
                    metadata.clone(),
                    typed,
                    Some(content_vector),
                )
                .await?
        } else {
            self.memory
                .add_document_typed(path, content.clone(), metadata.clone(), typed)
                .await?
        };
        self.index_memory_layers(&doc_id, &content, &metadata).await;
        if auto_curate {
            let action = crate::memory::manager::MemoryAction::Curate {
                doc_id: doc_id.clone(),
            };
            let _ = self.memory_manager.execute_actions(vec![action]).await;
        }
        Ok(doc_id)
    }

    /// Persist beliefs.
    pub async fn persist_beliefs(&self) -> Result<()> {
        let beliefs = self.belief_graph.read().await.get_relations();
        self.store.save_beliefs(&self.config.id, beliefs).await
    }

    /// Index memory entities.
    pub async fn index_memory_entities(
        &self,
        memory_id: &str,
        content: &str,
        metadata: &serde_json::Value,
    ) -> Result<()> {
        let result = self
            .entity_graph
            .upsert_memory(memory_id, content, Some(metadata))
            .await
            .map(|_| ());

        if result.is_ok() {
            self.graph_snapshot.mark_changed();

            let _ = crate::notifications::NOTIFICATIONS
                .notify(
                    crate::notifications::IslandId::Memory,
                    "Memory Indexed",
                    &format!("New memory indexed: {}", memory_id),
                    "success",
                )
                .await;
        } else if let Err(ref e) = result {
            let _ = crate::notifications::NOTIFICATIONS
                .notify(
                    crate::notifications::IslandId::Errors,
                    "Entity Indexing Failed",
                    &format!("Failed to index entities for {}: {}", memory_id, e),
                    "error",
                )
                .await;
        }

        result
    }

    /// Index memory layers.
    pub async fn index_memory_layers(
        &self,
        memory_id: &str,
        content: &str,
        metadata: &serde_json::Value,
    ) {
        if let Err(error) = self
            .index_memory_entities(memory_id, content, metadata)
            .await
        {
            tracing::warn!(%error, memory_id = %memory_id, "failed to index memory entities");
        }
        if let Err(error) = self.semantic_memory.index_memory(memory_id, content).await {
            tracing::warn!(%error, memory_id = %memory_id, "failed to index semantic memory");
        }

        // Upsert to working memory (hot set)
        let item = MemoryItem::new(memory_id, content).with_metadata(metadata.clone());
        self.working_memory.write().await.push(item);
    }

    /// Remove memory entities.
    pub async fn remove_memory_entities(&self, memory_id: &str) -> Result<()> {
        self.entity_graph.remove_memory(memory_id).await?;
        self.graph_snapshot.mark_changed();
        Ok(())
    }

    /// Drop memories that were deleted straight from the store from the search
    /// index and the entity graph of this workspace.
    pub async fn forget_deleted_memories(&self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        self.memory.index_remove_deleted(ids).await?;
        self.entity_graph
            .remove_memories(&ids.iter().cloned().collect())
            .await;
        self.graph_snapshot.mark_changed();
        Ok(())
    }

    /// Write the pending entity graph snapshot, for a graceful shutdown.
    pub async fn flush_entity_graph(&self) {
        if let Err(error) = self.graph_snapshot.flush().await {
            tracing::warn!(%error, "failed to save entity graph snapshot");
        }
    }

    /// List memory records.
    pub async fn list_memory_records(&self) -> Result<Vec<MemoryRecord>> {
        self.store.list(&self.config.id).await
    }
    /// List memory records filtered.
    pub async fn list_memory_records_filtered(
        &self,
        filters: MemoryQueryFilters,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>> {
        self.store
            .list_filtered(&self.config.id, &filters, limit)
            .await
    }
    /// Whether the persistent store holds any record for this session id.
    pub async fn has_session_records(&self, session_id: &str) -> Result<bool> {
        let filters = crate::memory::schema::MemoryQueryFilters {
            session_id: Some(session_id.to_owned()),
            ..Default::default()
        };
        Ok(!self
            .store
            .list_filtered(&self.config.id, &filters, 1)
            .await?
            .is_empty())
    }

    /// Whether the conversation log, the loaded documents or the persistent
    /// store know this session id. The lookups run concurrently; a positive
    /// answer from any of them wins over a failing one.
    pub async fn session_has_context(&self, session_id: &str) -> Result<bool> {
        let (conversations, documents, records) = tokio::join!(
            self.conversations_db.session_exists(session_id),
            self.memory.has_session_document(session_id),
            self.has_session_records(session_id),
        );
        let results = [conversations, documents, records];
        if results.iter().any(|result| matches!(result, Ok(true))) {
            return Ok(true);
        }
        match results.into_iter().find_map(Result::err) {
            Some(error) => Err(error),
            None => Ok(false),
        }
    }

    /// Test helper: write a record straight into the persistent store.
    #[cfg(test)]
    pub async fn put_store_record_for_tests(&self, record: MemoryRecord) -> Result<()> {
        self.store.put(record).await
    }

    /// Get memory record.
    pub async fn get_memory_record(&self, id_or_path: &str) -> Result<Option<MemoryRecord>> {
        self.store.get(&self.config.id, id_or_path).await
    }
    /// Delete memory record.
    pub async fn delete_memory_record(&self, id: &str) -> Result<Option<MemoryRecord>> {
        let res = self.store.delete(&self.config.id, id).await?;
        // evict when the index is eager or already lazily loaded; a not-yet-loaded
        // lazy index will read the store, which no longer has the record.
        // Best-effort: eviction errors do not fail an already-successful store deletion.
        if let Some(record) = &res {
            if !self.memory.is_lazy() || self.memory.is_loaded() {
                if let Err(error) = self.memory.index_remove(&record.id).await {
                    tracing::warn!(%error, id = %record.id, "failed to evict deleted memory record from in-memory index");
                }
            }
        }
        Ok(res)
    }

    /// Update primary memory.
    pub async fn update_primary_memory(
        &self,
        id: &str,
        path: String,
        content: String,
        metadata: serde_json::Value,
        typed: Option<crate::memory::schema::TypedMemoryPayload>,
    ) -> Result<Option<String>> {
        let Some(existing) = self.memory.get(id).await? else {
            return Ok(None);
        };
        let normalized = crate::memory::schema::normalize_metadata(
            &path,
            metadata,
            &self.config.id,
            typed.as_ref(),
        )?;
        let mut document = crate::memory::qmd_memory::MemoryDocument {
            id: existing.id.clone(),
            path,
            content,
            metadata: normalized,
            content_vector: Some(existing.embedding.clone()),
            embedding: existing.embedding.clone(),
            cluster_id: typed.as_ref().and_then(|t| t.cluster_id.clone()),
            parent_id: None,
            level: typed
                .as_ref()
                .and_then(|t| t.level)
                .unwrap_or(existing.level),
            relation: typed.as_ref().and_then(|t| t.relation.clone()),
            clearance: typed
                .as_ref()
                .and_then(|t| t.clearance)
                .unwrap_or(existing.clearance),
            minhash: None,
            score: 0.0,
            ..Default::default()
        };
        if let Some(object) = document.metadata.as_object_mut() {
            let revision = existing
                .metadata
                .get("revision")
                .and_then(|value| value.as_u64())
                .unwrap_or(1)
                + 1;
            let created_at = existing
                .metadata
                .get("created_at")
                .cloned()
                .unwrap_or_else(|| serde_json::json!(Timestamp::now().to_string()));
            object.insert("revision".to_string(), serde_json::json!(revision));
            object.insert("created_at".to_string(), created_at);
            object.insert(
                "updated_at".to_string(),
                serde_json::json!(Timestamp::now().to_string()),
            );
        }
        self.memory.update(document.clone()).await?;
        let memory_id = document.id.clone().unwrap_or_else(|| document.path.clone());
        self.index_memory_layers(&memory_id, &document.content, &document.metadata)
            .await;
        Ok(document.id)
    }

    /// Record session exchange.
    pub async fn record_session_exchange(
        &self,
        session_id: &str,
        source_app: &str,
        user_message: &str,
        assistant_message: &str,
    ) -> Result<String> {
        let timestamp = Timestamp::now();
        let path = format!(
            "sessions/{}/{}",
            session_id,
            timestamp.strftime("%Y%m%dT%H%M%S%.3fZ")
        );
        let content = format!("User: {user_message}\nAssistant: {assistant_message}");
        let metadata =
            serde_json::json!({ "session_time": timestamp.to_string(), "source": source_app, });
        let doc_id = self
            .memory
            .add_document_typed(
                path,
                content.clone(),
                metadata.clone(),
                Some(crate::memory::schema::TypedMemoryPayload {
                    kind: Some(crate::memory::schema::MemoryKind::Episodic),
                    evidence_kind: Some(crate::memory::schema::EvidenceKind::SessionSummary),
                    namespace: Some(crate::memory::schema::MemoryNamespace {
                        session_id: Some(session_id.to_string()),
                        ..crate::memory::schema::MemoryNamespace::default()
                    }),
                    provenance: Some(crate::memory::schema::MemoryProvenance {
                        source_app: Some(source_app.to_string()),
                        source_type: Some("session_exchange".to_string()),
                        recorded_at: Some(timestamp.to_string()),
                        ..crate::memory::schema::MemoryProvenance::default()
                    }),
                    ..Default::default()
                }),
            )
            .await?;

        // Session exchanges are hot, push to working memory
        let item = MemoryItem::new(&doc_id, &content).with_metadata(metadata);
        self.working_memory.write().await.push(item);

        Ok(doc_id)
    }

    async fn load_usage_state(&self) -> Result<()> {
        if !fs::try_exists(&self.usage_state_path)
            .await
            .unwrap_or(false)
        {
            return Ok(());
        }
        let payload = fs::read_to_string(&self.usage_state_path).await?;
        match serde_json::from_str::<PersistedUsageState>(&payload) {
            Ok(persisted) => {
                self.requests_used
                    .store(persisted.requests_used, Ordering::Relaxed);
                self.usage_metrics
                    .hydrate(persisted.total_units, &persisted.counters);
                self.optimization_metrics
                    .hydrate(&persisted.optimization)
                    .await;
            }
            Err(err) => {
                let ext = self
                    .usage_state_path
                    .extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or("");
                let ts = Timestamp::now().as_millisecond();
                let corrupt_ext = format!("{}.corrupt-{}", ext, ts);
                let corrupt_path = self.usage_state_path.with_extension(corrupt_ext);
                tracing::warn!(
                    "usage_state: corrupt payload in {}, moving to {}: {}",
                    self.usage_state_path.display(),
                    corrupt_path.display(),
                    err
                );
                if let Err(e) = fs::rename(&self.usage_state_path, &corrupt_path).await {
                    tracing::warn!("usage_state: failed to move corrupt usage file: {}", e);
                }
            }
        }
        Ok(())
    }

    async fn persist_usage_state(&self) -> Result<()> {
        let _guard = self.persist_lock.lock().await;
        let snapshot = PersistedUsageState {
            requests_used: self.requests_used.load(Ordering::Relaxed),
            total_units: self.usage_metrics.total_units(),
            counters: self.usage_metrics.snapshots(),
            optimization: self.optimization_metrics.snapshot().await,
        };
        let payload = serde_json::to_vec_pretty(&snapshot)?;
        let tmp_path = self.usage_state_path.with_extension("json.tmp");
        fs::write(&tmp_path, payload).await?;
        fs::rename(&tmp_path, &self.usage_state_path).await?;
        Ok(())
    }

    /// Generate session token.
    pub async fn generate_session_token(&self) -> Result<String> {
        let token = ulid::Ulid::new().to_string();
        let now = Timestamp::now();
        let expires_at = now.checked_add(jiff::Span::new().hours(12)).unwrap();
        self.store
            .save_session_token(
                &self.config.id,
                SessionTokenRecord {
                    token: token.clone(),
                    created_at: now,
                    expires_at,
                },
            )
            .await?;
        Ok(token)
    }

    /// Is session token valid.
    pub async fn is_session_token_valid(&self, token_str: &str) -> bool {
        self.store
            .is_session_token_valid(&self.config.id, token_str)
            .await
            .unwrap_or(false)
    }

    /// Get current documents in working memory (hot set) converted to MemoryDocument
    pub async fn working_documents(&self) -> Vec<crate::memory::qmd_memory::MemoryDocument> {
        let wm = self.working_memory.read().await;
        wm.items()
            .iter()
            .map(|item| crate::memory::qmd_memory::MemoryDocument {
                id: Some(item.id.clone()),
                content: item.content.clone(),
                metadata: item
                    .metadata
                    .clone()
                    .unwrap_or_else(|| serde_json::json!({})),
                ..Default::default()
            })
            .collect()
    }

    /// Creates a minimal workspace state for internal background tasks.
    pub async fn new_minimal(
        workspace_id: String,
        workspace_root: PathBuf,
        memory: Arc<QmdMemory>,
        store: Arc<dyn MemoryStore>,
    ) -> Self {
        use crate::checkpoint::CheckpointManager;
        use crate::memory::belief_graph::BeliefGraph;
        use crate::memory::entity_graph::EntityGraph;
        use crate::memory::semantic::SemanticMemory;
        use crate::workspace::config::{
            EmbeddingProviderMode, PlanTier, SyncPolicy, WorkspaceConfig,
        };

        let belief_graph = Arc::new(RwLock::new(BeliefGraph::new()));
        let entity_graph = Arc::new(EntityGraph::new());
        let graph_snapshot = GraphSnapshotSaver::new(
            Arc::clone(&entity_graph),
            Arc::clone(&store),
            workspace_id.clone(),
            SAVE_DELAY,
        );
        let semantic_memory = Arc::new(SemanticMemory::new());
        let memory_manager = Arc::new(crate::memory::manager::MemoryManager::new(
            Arc::clone(&memory),
            Some(Arc::clone(&belief_graph)),
        ));
        let checkpoint_manager = Arc::new(CheckpointManager::with_store(
            workspace_id.clone(),
            Arc::clone(&store),
        ));
        let working_memory = Arc::new(RwLock::new(WorkingMemory::new()));

        // Mocking conversations_db for minimal state
        #[cfg(any(test, feature = "test-utils"))]
        let conversations_db = Arc::new(ConversationsDb::new_test());
        #[cfg(not(any(test, feature = "test-utils")))]
        let conversations_db = Arc::new(
            ConversationsDb::open("minimal")
                .await
                .expect("failed to open minimal conversations_db"),
        );

        let navigation_policy = Arc::new(RwLock::new(
            crate::retrieval::NavigationPolicy::with_defaults(),
        ));
        let zone_booster = Arc::new(crate::retrieval::gating::AdaptiveZoneBooster::new());
        let hormer = Arc::new(
            crate::agents::hormer::Hormer::new(navigation_policy)
                .with_booster(Arc::clone(&zone_booster)),
        );

        #[cfg(any(test, feature = "test-utils"))]
        let runtime = Arc::new(AgentRuntime::new_test());
        #[cfg(not(any(test, feature = "test-utils")))]
        let runtime = Arc::new(
            AgentRuntime::new(memory.clone(), None, RuntimeConfig::default())
                .expect("failed to create minimal runtime"),
        );

        Self {
            config: WorkspaceConfig {
                id: workspace_id,
                token: "minimal-token".to_string(),
                plan: PlanTier::Community,
                memory_backend: store.backend(),
                storage_limit_bytes: None,
                request_limit: None,
                request_unit_limit: None,
                embedding_provider_mode: EmbeddingProviderMode::BringYourOwn,
                managed_google_embeddings: false,
                sync_policy: SyncPolicy::LocalOnly,
                protocol: Default::default(),
                dedup: crate::settings::types::DedupSettings::default(),
            },
            memory,
            runtime,
            belief_graph,
            entity_graph,
            graph_snapshot,
            semantic_memory,
            memory_manager,
            checkpoint_manager,
            conversations_db,
            store,
            store_migrated_from_file: false,
            store_migration_detail: "minimal".to_string(),
            usage_state_path: workspace_root.join("usage.json"),
            persist_lock: Mutex::new(()),
            requests_used: AtomicUsize::new(0),
            usage_metrics: UsageMetrics::new(),
            optimization_metrics: OptimizationMetrics::new(),
            hormer,
            zone_booster,
            working_memory,
            wiki_vram: Arc::new(RwLock::new(crate::wiki::WikiVramEngine::new(768))),
        }
    }
}

use crate::memory::store::{FileMemoryStore, InMemoryMemoryStore};

// ---- per-space workspace resolution (WP-13m) ----

/// Why a space's workspace could not be resolved. Callers map `Locked` to 423,
/// `EncryptionPending` to 501 and everything else to a refusal; nothing falls
/// back to the default space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpaceScopeError {
    /// Encrypted space whose key is not loaded.
    Locked,
    /// The space encrypts its records but no key ring is available to seal
    /// them. Refused before any store or file is created (fail closed): the
    /// space's memories must never be written in plaintext.
    EncryptionPending,
    /// Unknown, unavailable or failed-to-open space.
    Unavailable,
}

struct CachedSpaceWorkspace {
    storage_path: PathBuf,
    created_at: jiff::Timestamp,
    /// Whether the store was built with a space key; a change rebuilds it.
    encrypted: bool,
    /// Filled once, outside the cache lock; concurrent first requests for the
    /// same space share one build.
    cell: Arc<tokio::sync::OnceCell<super::registry::WorkspaceContext>>,
    last_used: u64,
}

/// Default bound of the space workspace cache (LRU).
const SPACE_CACHE_DEFAULT_MAX: usize = 64;
/// Ceiling of the space workspace cache. Each entry keeps its stores' pooled
/// connections open, so the bound must stay finite.
const SPACE_CACHE_CEILING: usize = 1024;

/// Max cached space workspaces, min 1. `XAVIER_SPACE_WORKSPACE_CACHE_MAX` wins,
/// then the shared `XAVIER_STORE_BUDGET`, then 64. Accepted values are clamped
/// to `1..=1024`.
fn space_cache_max() -> usize {
    resolve_cap(
        std::env::var("XAVIER_SPACE_WORKSPACE_CACHE_MAX")
            .ok()
            .as_deref(),
        std::env::var(STORE_BUDGET_ENV).ok().as_deref(),
        SPACE_CACHE_DEFAULT_MAX,
        1,
        SPACE_CACHE_CEILING,
    )
}

static SPACE_CACHE_TICK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Cache of per-space workspaces, keyed by space id. An entry is only reused
/// while the registered space still has the same directory AND creation
/// time, so a deleted (trashed) and re-created space never inherits the old
/// open store. Locking is checked on every request, never cached. The mutex
/// guards only the map; workspaces are built outside it.
static SPACE_WORKSPACES: std::sync::LazyLock<
    tokio::sync::Mutex<std::collections::HashMap<String, CachedSpaceWorkspace>>,
> = std::sync::LazyLock::new(|| tokio::sync::Mutex::new(std::collections::HashMap::new()));

/// Close the pooled connections of a space's vec store. The process-wide
/// `ConnectionManager` keys pools by file path, so after a space directory is
/// trashed and re-created at the same path a surviving pool would keep
/// serving the OLD (renamed) file to the new space.
fn release_space_connections(storage_path: &std::path::Path) {
    let id = crate::memory::sqlite_vec_store::project_id_for_path(
        &storage_path.join(SPACE_SQLITE_STORE_NAME),
    );
    crate::codebase::connection_manager::ConnectionManager::global().disconnect(&id);
    crate::codebase::connection_manager::ConnectionManager::global().disconnect(
        &crate::codebase::conversations_db::ConversationsDb::connection_id_for_path(
            &storage_path.join(SPACE_CONVERSATIONS_NAME),
        ),
    );
}

/// Drop the cached workspace of a space (delete, trash, lock).
pub async fn invalidate_space_workspace(space_id: &str) {
    if let Some(old) = SPACE_WORKSPACES.lock().await.remove(space_id) {
        release_space_connections(&old.storage_path);
    }
}

/// Whether a workspace for `space_id` is currently cached (diagnostics/tests).
pub async fn space_workspace_is_cached(space_id: &str) -> bool {
    SPACE_WORKSPACES.lock().await.contains_key(space_id)
}

/// Workspace config of a space: its own id, no shared token, and the backend,
/// limits, embedding and sync rules of the space's protocol. Never reads env
/// or node settings.
fn config_for_space(space_id: &str, protocol: super::protocol::SpaceProtocol) -> WorkspaceConfig {
    WorkspaceConfig {
        id: space_id.to_string(),
        token: String::new(),
        plan: protocol.limits.plan,
        memory_backend: protocol.storage.backend,
        storage_limit_bytes: protocol.limits.storage_limit_bytes,
        request_limit: protocol.limits.request_limit,
        request_unit_limit: None,
        embedding_provider_mode: protocol.embedding_mode,
        managed_google_embeddings: false,
        sync_policy: protocol.sync.policy,
        dedup: protocol.dedup.clone().unwrap_or_default(),
        protocol,
    }
}

/// Resolve (building lazily) the `WorkspaceContext` of `space_id`, rooted at
/// the space's own directory. Locked space -> `Locked`; the default
/// workspace is never returned here.
pub async fn space_workspace_context(
    manager: &crate::espacio::SpaceManager,
    space_id: &str,
) -> std::result::Result<super::registry::WorkspaceContext, SpaceScopeError> {
    let info = manager
        .get(space_id)
        .await
        .map_err(|_| SpaceScopeError::Unavailable)?;
    if info.id != space_id {
        return Err(SpaceScopeError::Unavailable);
    }
    let protocol = manager.protocol(space_id).await;
    if let Some(ring) = manager.key_ring() {
        if ring.is_locked(space_id) {
            invalidate_space_workspace(space_id).await;
            return Err(SpaceScopeError::Locked);
        }
    }
    // An encrypting space seals every record with its own data key. Fail
    // closed: without a key ring (or when the ring disagrees with the space's
    // encryption flag) no memory store or file is created for it.
    let flag = match manager.stores().get(space_id) {
        Ok(store) => store
            .encryption_flag()
            .map_err(|_| SpaceScopeError::Unavailable)?,
        Err(_) => return Err(SpaceScopeError::Unavailable),
    };
    let crypto = match manager.key_ring() {
        Some(ring) => match ring.record_handle(space_id) {
            Ok(Some(_)) => Some(SpaceCrypto::new(space_id, ring)),
            Ok(None) if flag => return Err(SpaceScopeError::Unavailable),
            Ok(None) => None,
            Err(e) => {
                return Err(match e.downcast_ref::<crate::espacio::keys::KeysError>() {
                    Some(crate::espacio::keys::KeysError::Locked(_)) => SpaceScopeError::Locked,
                    _ => SpaceScopeError::Unavailable,
                })
            }
        },
        None if flag => return Err(SpaceScopeError::EncryptionPending),
        None => None,
    };
    let encrypted = crypto.is_some();
    let cell = {
        let mut cache = SPACE_WORKSPACES.lock().await;
        let tick = SPACE_CACHE_TICK.fetch_add(1, Ordering::Relaxed);
        let stale = cache.get(space_id).is_some_and(|hit| {
            hit.storage_path != info.storage_path
                || hit.created_at != info.created_at
                || hit.encrypted != encrypted
        });
        if stale {
            if let Some(old) = cache.remove(space_id) {
                release_space_connections(&old.storage_path);
            }
        }
        let entry = cache
            .entry(space_id.to_string())
            .or_insert_with(|| CachedSpaceWorkspace {
                storage_path: info.storage_path.clone(),
                created_at: info.created_at,
                encrypted,
                cell: Arc::new(tokio::sync::OnceCell::new()),
                last_used: tick,
            });
        entry.last_used = tick;
        let cell = Arc::clone(&entry.cell);
        // LRU bound. No shutdown hook exists for a workspace's background
        // tasks (MemoryDaemon is detached), so eviction closes the store's
        // pooled connections and drops the cache's reference only.
        let max = space_cache_max();
        while cache.len() > max {
            let Some(victim) = cache
                .iter()
                .filter(|(id, _)| id.as_str() != space_id)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(id, _)| id.clone())
            else {
                break;
            };
            if let Some(old) = cache.remove(&victim) {
                release_space_connections(&old.storage_path);
            }
        }
        cell
    };
    let ctx = cell
        .get_or_try_init(|| async {
            // A fresh build always starts from a fresh pool for this path.
            release_space_connections(&info.storage_path);
            let ws = WorkspaceState::new_for_space_keyed(
                config_for_space(space_id, protocol.clone()),
                RuntimeConfig::default(),
                info.storage_path.join("workspace"),
                info.storage_path.clone(),
                crypto.clone(),
            )
            .await
            .map_err(|e| {
                tracing::error!(space = %space_id, error = %e, "space workspace unavailable");
                SpaceScopeError::Unavailable
            })?;
            Ok::<_, SpaceScopeError>(super::registry::WorkspaceContext {
                workspace_id: space_id.to_string(),
                workspace: Arc::new(ws),
            })
        })
        .await?;
    Ok(ctx.clone())
}

#[cfg(test)]
mod auto_detect_tests {
    use super::*;
    use crate::memory::store::MemoryBackend;
    use std::sync::LazyLock;
    use tokio::sync::Mutex;

    static SERIAL_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

    #[tokio::test]
    async fn test_detect_cloud_backend_fallback() {
        let _guard = SERIAL_LOCK.lock().await;
        let old_pg = std::env::var("XAVIER_POSTGRES_URL").ok();
        let old_sb_url = std::env::var("XAVIER_SUPABASE_URL").ok();
        let old_sb_key = std::env::var("XAVIER_SUPABASE_KEY").ok();

        std::env::remove_var("XAVIER_POSTGRES_URL");
        std::env::remove_var("XAVIER_SUPABASE_URL");
        std::env::remove_var("XAVIER_SUPABASE_KEY");

        let backend = detect_cloud_backend().await;
        assert_eq!(backend, MemoryBackend::Vec);

        if let Some(v) = old_pg {
            std::env::set_var("XAVIER_POSTGRES_URL", v);
        }
        if let Some(v) = old_sb_url {
            std::env::set_var("XAVIER_SUPABASE_URL", v);
        }
        if let Some(v) = old_sb_key {
            std::env::set_var("XAVIER_SUPABASE_KEY", v);
        }
    }

    #[tokio::test]
    async fn test_detect_cloud_backend_supabase() {
        let _guard = SERIAL_LOCK.lock().await;
        let old_pg = std::env::var("XAVIER_POSTGRES_URL").ok();
        let old_sb_url = std::env::var("XAVIER_SUPABASE_URL").ok();
        let old_sb_key = std::env::var("XAVIER_SUPABASE_KEY").ok();

        std::env::remove_var("XAVIER_POSTGRES_URL");
        std::env::set_var("XAVIER_SUPABASE_URL", "https://example.supabase.co");
        std::env::set_var("XAVIER_SUPABASE_KEY", "some-key");

        let backend = detect_cloud_backend().await;
        assert_eq!(backend, MemoryBackend::Supabase);

        std::env::remove_var("XAVIER_SUPABASE_URL");
        std::env::remove_var("XAVIER_SUPABASE_KEY");

        if let Some(v) = old_pg {
            std::env::set_var("XAVIER_POSTGRES_URL", v);
        }
        if let Some(v) = old_sb_url {
            std::env::set_var("XAVIER_SUPABASE_URL", v);
        }
        if let Some(v) = old_sb_key {
            std::env::set_var("XAVIER_SUPABASE_KEY", v);
        }
    }

    #[tokio::test]
    async fn test_detect_cloud_backend_postgres_fail_fallback() {
        let _guard = SERIAL_LOCK.lock().await;
        let old_pg = std::env::var("XAVIER_POSTGRES_URL").ok();
        let old_sb_url = std::env::var("XAVIER_SUPABASE_URL").ok();
        let old_sb_key = std::env::var("XAVIER_SUPABASE_KEY").ok();

        // Bogus URL that will fail connection test
        std::env::set_var("XAVIER_POSTGRES_URL", "postgres://nonexistent:5432/db");
        std::env::remove_var("XAVIER_SUPABASE_URL");
        std::env::remove_var("XAVIER_SUPABASE_KEY");

        let backend = detect_cloud_backend().await;
        // Should fallback to Vec since postgres connection fails
        assert_eq!(backend, MemoryBackend::Vec);

        std::env::remove_var("XAVIER_POSTGRES_URL");

        if let Some(v) = old_pg {
            std::env::set_var("XAVIER_POSTGRES_URL", v);
        }
        if let Some(v) = old_sb_url {
            std::env::set_var("XAVIER_SUPABASE_URL", v);
        }
        if let Some(v) = old_sb_key {
            std::env::set_var("XAVIER_SUPABASE_KEY", v);
        }
    }
}

#[cfg(test)]
mod space_store_tests {
    use super::*;
    use crate::workspace::config::{PlanTier, SyncPolicy};
    use ulid::Ulid;

    fn cfg(id: &str, backend: MemoryBackend) -> WorkspaceConfig {
        let mut protocol = super::super::protocol::SpaceProtocol::default();
        protocol.storage.backend = backend;
        WorkspaceConfig {
            id: id.to_string(),
            token: "t".to_string(),
            plan: PlanTier::Personal,
            memory_backend: MemoryBackend::File,
            storage_limit_bytes: None,
            request_limit: None,
            request_unit_limit: None,
            embedding_provider_mode: crate::workspace::config::EmbeddingProviderMode::BringYourOwn,
            managed_google_embeddings: false,
            sync_policy: SyncPolicy::LocalOnly,
            protocol,
            dedup: crate::settings::types::DedupSettings::default(),
        }
    }

    async fn ingest(ws: &WorkspaceState, text: &str) {
        ws.ingest_typed(
            "notes/x".to_string(),
            text.to_string(),
            serde_json::json!({}),
            None,
            Some(Vec::new()),
            false,
        )
        .await
        .expect("ingest");
    }

    fn row_count(path: &std::path::Path) -> i64 {
        let conn = rusqlite::Connection::open(path).expect("open db");
        conn.query_row("SELECT COUNT(*) FROM memory_records", [], |r| r.get(0))
            .expect("count")
    }

    async fn isolation(backend: MemoryBackend) {
        let _env = crate::settings::tests::TempEnv::new();
        std::env::set_var("XAVIER_EMBEDDING_PROVIDER_MODE", "disabled");
        let tmp = tempfile::tempdir().unwrap();
        let (ra, rb) = (tmp.path().join("a/store"), tmp.path().join("b/store"));
        let id = Ulid::new().to_string();
        let a = WorkspaceState::new_for_space(
            cfg(&id, backend),
            RuntimeConfig::default(),
            tmp.path().join("a"),
            &ra,
        )
        .await
        .expect("space a");
        let b = WorkspaceState::new_for_space(
            cfg(&id, backend),
            RuntimeConfig::default(),
            tmp.path().join("b"),
            &rb,
        )
        .await
        .expect("space b");
        ingest(&a, "same text").await;
        ingest(&a, "only in a").await;
        ingest(&b, "same text").await;
        let (da, db) = (ra.join("memory.sqlite"), rb.join("memory.sqlite"));
        assert_eq!(row_count(&da), 2, "space a rows");
        assert_eq!(row_count(&db), 1, "space b rows");
    }

    #[tokio::test]
    async fn two_sqlite_spaces_are_isolated() {
        isolation(MemoryBackend::Sqlite).await;
    }

    #[tokio::test]
    async fn two_vec_spaces_are_isolated() {
        isolation(MemoryBackend::Vec).await;
    }

    #[tokio::test]
    async fn file_space_missing_root_is_created() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("deep/er/store");
        let ws = WorkspaceState::new_for_space(
            cfg("f", MemoryBackend::File),
            RuntimeConfig::default(),
            tmp.path().join("ws"),
            &root,
        )
        .await
        .expect("file space");
        assert_eq!(ws.durable_store_backend(), "file");
        assert!(root.is_dir());
    }

    #[tokio::test]
    async fn remote_backends_are_refused_with_error() {
        let tmp = tempfile::tempdir().unwrap();
        for backend in [
            MemoryBackend::Supabase,
            MemoryBackend::Postgres,
            MemoryBackend::Fallback,
            MemoryBackend::Auto,
            MemoryBackend::Memory,
        ] {
            let res = WorkspaceState::new_for_space(
                cfg("r", backend),
                RuntimeConfig::default(),
                tmp.path().join("ws"),
                tmp.path().join("store"),
            )
            .await;
            assert!(res.is_err(), "{backend:?} must be refused");
        }
    }

    #[tokio::test]
    async fn default_path_still_uses_env_sqlite_path() {
        let _env = crate::settings::tests::TempEnv::new();
        let tmp = tempfile::tempdir().unwrap();
        let env_db = tmp.path().join("env-dir/legacy.sqlite");
        std::env::set_var("XAVIER_MEMORY_SQLITE_PATH", &env_db);
        let mut config = cfg("d", MemoryBackend::Sqlite);
        config.memory_backend = MemoryBackend::Sqlite;
        let _ws = WorkspaceState::new(config, RuntimeConfig::default(), tmp.path().join("ws"))
            .await
            .expect("default space");
        assert!(env_db.exists(), "env-based sqlite path must still be used");
        assert!(!tmp.path().join("ws/memory.sqlite").exists());
    }

    #[tokio::test]
    async fn corrupt_usage_file_does_not_block_startup() {
        let _env = crate::settings::tests::TempEnv::new();
        let tmp = tempfile::tempdir().unwrap();
        let ws_root = tmp.path().join("ws");
        tokio::fs::create_dir_all(&ws_root).await.unwrap();

        let usage_path = ws_root.join("usage.json");
        tokio::fs::write(&usage_path, b"{").await.unwrap();

        let _ws = WorkspaceState::new(
            cfg("corrupt_test", MemoryBackend::File),
            RuntimeConfig::default(),
            ws_root.clone(),
        )
        .await
        .expect("must successfully build workspace state despite corrupt usage.json");

        assert!(
            !usage_path.exists(),
            "original corrupt file must have been moved"
        );

        let mut found_corrupt = false;
        let mut entries = tokio::fs::read_dir(&ws_root).await.unwrap();
        while let Some(entry) = entries.next_entry().await.unwrap() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("usage.json.corrupt-") {
                found_corrupt = true;
                break;
            }
        }
        assert!(
            found_corrupt,
            "corrupt usage file was not moved aside correctly"
        );
    }
}

#[cfg(test)]
mod space_cache_tests {
    use super::*;

    async fn plain_manager(tmp: &tempfile::TempDir, ids: &[&str]) -> crate::espacio::SpaceManager {
        let manager = crate::espacio::SpaceManager::open(tmp.path());
        for id in ids {
            manager
                .create(
                    (*id).to_string(),
                    (*id).to_string(),
                    String::new(),
                    "owner".to_string(),
                    false,
                )
                .await
                .expect("create space");
        }
        manager
    }

    #[tokio::test]
    async fn concurrent_first_requests_share_one_build_and_cache_is_bounded() {
        let _env = crate::settings::tests::TempEnv::new();
        std::env::set_var("XAVIER_EMBEDDING_PROVIDER_MODE", "disabled");
        std::env::set_var("XAVIER_SPACE_WORKSPACE_CACHE_MAX", "2");
        let tmp = tempfile::tempdir().unwrap();
        let manager = plain_manager(&tmp, &["esp_c1", "esp_c2", "esp_c3"]).await;

        let (a, b, c) = tokio::join!(
            space_workspace_context(&manager, "esp_c1"),
            space_workspace_context(&manager, "esp_c1"),
            space_workspace_context(&manager, "esp_c1"),
        );
        let (a, b, c) = (a.unwrap(), b.unwrap(), c.unwrap());
        assert!(Arc::ptr_eq(&a.workspace, &b.workspace));
        assert!(Arc::ptr_eq(&a.workspace, &c.workspace));

        space_workspace_context(&manager, "esp_c2").await.unwrap();
        space_workspace_context(&manager, "esp_c3").await.unwrap();
        // LRU bound: the least recently used space (c1) was evicted.
        assert!(!space_workspace_is_cached("esp_c1").await);
        assert!(space_workspace_is_cached("esp_c2").await);
        assert!(space_workspace_is_cached("esp_c3").await);
        invalidate_space_workspace("esp_c2").await;
        invalidate_space_workspace("esp_c3").await;
        std::env::remove_var("XAVIER_SPACE_WORKSPACE_CACHE_MAX");
    }

    #[test]
    fn space_config_follows_the_space_protocol() {
        use crate::workspace::config::{PlanTier, SyncPolicy};
        use crate::workspace::protocol::SpaceProtocol;

        let default = config_for_space("esp_d", SpaceProtocol::default());
        assert_eq!(default.memory_backend, MemoryBackend::Vec);
        assert!(matches!(default.plan, PlanTier::Community));
        assert_eq!(default.sync_policy, SyncPolicy::LocalOnly);
        assert_eq!(default.storage_limit_bytes, None);

        let mut p = SpaceProtocol::default();
        p.storage.backend = MemoryBackend::Sqlite;
        p.limits.plan = PlanTier::Personal;
        p.limits.storage_limit_bytes = Some(4096);
        p.limits.request_limit = Some(7);
        let cfg = config_for_space("esp_p", p);
        assert_eq!(cfg.id, "esp_p");
        assert_eq!(cfg.memory_backend, MemoryBackend::Sqlite);
        assert!(matches!(cfg.plan, PlanTier::Personal));
        assert_eq!(cfg.storage_limit_bytes, Some(4096));
        assert_eq!(cfg.request_limit, Some(7));
        assert_eq!(cfg.protocol.storage.backend, MemoryBackend::Sqlite);
    }

    #[test]
    fn space_cache_cap_defaults_precedence_and_clamp() {
        let cap = |specific, budget| {
            resolve_cap(
                specific,
                budget,
                SPACE_CACHE_DEFAULT_MAX,
                1,
                SPACE_CACHE_CEILING,
            )
        };
        assert_eq!(cap(None, None), 64);
        assert_eq!(cap(Some("0"), Some("x")), 64);
        // The specific var beats the shared budget.
        assert_eq!(cap(Some("2"), Some("100")), 2);
        assert_eq!(cap(None, Some("100")), 100);
        assert_eq!(cap(None, Some("5000")), SPACE_CACHE_CEILING);
    }
}
