//! SQLite backend with libSQL vector search for Xavier memory store.
//!
//! Uses native approximate nearest neighbor search via libSQL
//! for semantic similarity matching on memory embeddings.

use std::collections::HashSet;
use std::sync::Arc;

use anyhow::Result;
use rusqlite::params;
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;

use crate::codebase::connection_manager::PoolProfile;
use crate::memory::connection_provider::{ConnectionProvider, GlobalConnectionProvider};
use crate::memory::schema::{MemoryLevel, MemoryQueryFilters};
use crate::memory::sqlite_store::TABLE_MEMORIES;
use crate::memory::store::{
    stable_key, HybridSearchMode, HybridSearchResult, MemoryRecord, MemoryStore as _,
    StoreMutationEvent,
};

pub mod at_rest;
pub mod audit;
pub mod backend_impl;
pub mod config;
pub mod db;
pub mod fts;
pub mod graph;
pub mod memory_access_impl;
pub mod schema_impl;
pub mod search;
pub mod store_impl;
pub mod types;
pub mod utils;
pub mod vector;

pub use config::*;
pub use types::*;
pub use vector::{
    cosine_distance_f32, cosine_distance_i8, cosine_distance_qjl, cosine_similarity_f32,
    cosine_similarity_i8, dequantize_scalar_i8, deserialize_embedding,
    evaluate_quantization_metrics, quantize_scalar_i8, serialize_embedding,
    serialize_embedding_qjl, QuantizationMetricsReport,
};

/// Vector-enabled SQLite memory store using libSQL for HNSW-like similarity search.
#[derive(Clone)]
pub struct VecSqliteMemoryStore {
    pub(crate) project_id: String,
    pub(crate) config: VecSqliteStoreConfig,
    pub(crate) conn_provider: Arc<dyn ConnectionProvider>,
    pub(crate) event_tx:
        Option<broadcast::Sender<crate::domain::cycle_breaks::w30_07::RealtimeEvent>>,
    pub(crate) dedup_config:
        std::sync::Arc<tokio::sync::RwLock<crate::settings::types::DedupSettings>>,
    /// Key binding of an encrypted space's store. `None` = default/legacy
    /// store behaviour (node-level at-rest encryption).
    pub(crate) crypto: Option<at_rest::SpaceCrypto>,
    /// Record key of a per-repo store (XAV-REPO T8), bound before the schema
    /// is initialised. `None` = node record key (global store behaviour).
    pub(crate) record_key: Option<[u8; 32]>,
    /// Repo whose code graph this store links against (repo stores only).
    pub(crate) repo_root: Option<std::path::PathBuf>,
    /// Post-commit mutation broadcast channel for live cache subscribers (e.g. QmdMemory).
    pub(crate) mutation_tx: broadcast::Sender<StoreMutationEvent>,
}

/// ConnectionManager project_id for a vec-store file path.
///
/// Must stay in sync with [`VecSqliteMemoryStore::new`] so panel / vacuum /
/// other callers hit the same pool (and migrations) as memory operations.
pub fn project_id_for_path(path: &std::path::Path) -> String {
    let digest = crate::crypto::hex_encode(Sha256::digest(path.to_string_lossy().as_bytes()));
    format!("vec_store_{}", &digest[..12])
}

impl VecSqliteMemoryStore {
    /// From env.
    pub async fn from_env() -> Result<Self> {
        let store = Self::new(VecSqliteStoreConfig::from_env()).await?;
        let settings = crate::settings::XavierSettings::current();
        *store.dedup_config.write().await = settings.memory.dedup.clone();
        Ok(store)
    }

    /// Bind this store to an encrypted space: every record is sealed with that
    /// space's data key (AD binds the space id) and read back through the same
    /// key ring. Must be applied before the store serves any request.
    #[must_use]
    pub fn with_space_crypto(mut self, crypto: at_rest::SpaceCrypto) -> Self {
        self.crypto = Some(crypto);
        self
    }

    /// Whether this store seals its records under a per-space key.
    pub fn is_space_encrypted(&self) -> bool {
        self.crypto.is_some()
    }

    /// Set event tx.
    pub fn set_event_tx(
        &mut self,
        tx: broadcast::Sender<crate::domain::cycle_breaks::w30_07::RealtimeEvent>,
    ) {
        self.event_tx = Some(tx);
    }

    /// Get a reference to the event broadcast sender if available
    pub fn event_tx_ref(
        &self,
    ) -> Option<&broadcast::Sender<crate::domain::cycle_breaks::w30_07::RealtimeEvent>> {
        self.event_tx.as_ref()
    }

    /// Key the read helpers use for rows of this store. A space store opens
    /// rows with its own key (`None`); a repo store its bound record key; the
    /// global store resolves the node record key.
    pub(crate) fn read_record_key(&self) -> Option<[u8; 32]> {
        if self.crypto.is_some() {
            None
        } else {
            self.record_key.or_else(at_rest::resolve_record_key)
        }
    }

    /// ConnectionManager pool id for this store instance.
    pub fn connection_project_id(&self) -> &str {
        &self.project_id
    }

    /// Emit a post-commit store mutation event if any live subscriber is attached.
    pub(crate) fn emit_mutation(&self, event: StoreMutationEvent) {
        if self.mutation_tx.receiver_count() > 0 {
            let _ = self.mutation_tx.send(event);
        }
    }

    /// New with default global provider.
    pub async fn new(config: VecSqliteStoreConfig) -> Result<Self> {
        Self::new_with_provider(config, Arc::new(GlobalConnectionProvider::new())).await
    }

    /// New with injectable connection provider.
    pub async fn new_with_provider(
        config: VecSqliteStoreConfig,
        conn_provider: Arc<dyn ConnectionProvider>,
    ) -> Result<Self> {
        Self::new_with_profile(config, conn_provider, PoolProfile::Default).await
    }

    /// New with an injectable connection provider and an explicit pool profile.
    ///
    /// [`PoolProfile::Default`] is exactly [`VecSqliteMemoryStore::new_with_provider`].
    /// Per-repo stores pass [`PoolProfile::RepoStore`] (XAV-REPO T7).
    pub async fn new_with_profile(
        config: VecSqliteStoreConfig,
        conn_provider: Arc<dyn ConnectionProvider>,
        profile: PoolProfile,
    ) -> Result<Self> {
        Self::new_bound(config, conn_provider, profile, None).await
    }

    /// Open a per-repo store bound to its record key (XAV-REPO T8). The key is
    /// set before the schema is initialised, so no background task can read
    /// the rows with the node key.
    pub async fn new_with_record_key(
        config: VecSqliteStoreConfig,
        conn_provider: Arc<dyn ConnectionProvider>,
        profile: PoolProfile,
        record_key: [u8; 32],
    ) -> Result<Self> {
        Self::new_bound(config, conn_provider, profile, Some(record_key)).await
    }

    async fn new_bound(
        config: VecSqliteStoreConfig,
        conn_provider: Arc<dyn ConnectionProvider>,
        profile: PoolProfile,
        record_key: Option<[u8; 32]>,
    ) -> Result<Self> {
        db::ensure_dir(&config.path).await?;
        vector::register_sqlite_vec_extension()?;

        let project_id = project_id_for_path(&config.path);
        conn_provider.connect_with_path_profile(&project_id, config.path.clone(), profile)?;

        // A repo store lives at <repo>/.xavier/<file>; it links against <repo>'s graph.
        let repo_root = if profile == PoolProfile::RepoStore {
            config
                .path
                .parent()
                .and_then(|p| p.parent())
                .map(|p| p.to_path_buf())
        } else {
            None
        };
        let (mutation_tx, _) = broadcast::channel(1024);
        let store = Self {
            project_id,
            config,
            conn_provider,
            event_tx: None,
            dedup_config: std::sync::Arc::new(tokio::sync::RwLock::new(
                crate::settings::types::DedupSettings::default(),
            )),
            crypto: None,
            record_key,
            repo_root,
            mutation_tx,
        };

        // Initialize schema
        store.init_schema_async().await?;

        // Phase 1 access instrumentation: create `memory_access` /
        // `maintenance_meta` and seed `observation_started_at`. Idempotent —
        // the clock is INSERT OR IGNORE, so restarts never reset it.
        store.ensure_access_instrumentation().await?;

        Ok(store)
    }

    /// Register sqlite vec extension.
    pub fn register_sqlite_vec_extension() -> Result<()> {
        vector::register_sqlite_vec_extension()
    }

    /// Configured qjl threshold.
    pub(crate) fn configured_qjl_threshold() -> usize {
        utils::configured_qjl_threshold()
    }

    #[expect(dead_code, reason = "Helper para construir row key usado desde traits")]
    /// Row key.
    pub(crate) fn row_key(workspace_id: &str, memory_id: &str) -> String {
        stable_key("sqlite_mem", &[workspace_id, memory_id])
    }

    /// Deserialize record.
    pub(crate) fn deserialize_record(row: &rusqlite::Row) -> Result<MemoryRecord> {
        let metadata_str: String = row.get(4).unwrap_or_else(|_| "{}".to_string());
        // Null embeddings are valid (e.g. after model change invalidation / pending reindex).
        let embedding_blob: Vec<u8> = row.get::<_, Option<Vec<u8>>>(5)?.unwrap_or_default();

        Ok(MemoryRecord {
            id: row.get(0)?,
            workspace_id: row.get(1)?,
            path: row.get(2)?,
            content: row.get(3)?,
            metadata: serde_json::from_str(&metadata_str).unwrap_or_default(),
            embedding: if embedding_blob.is_empty() {
                Vec::new()
            } else {
                vector::deserialize_embedding(&embedding_blob)
            },
            created_at: row
                .get::<_, String>(6)?
                .parse::<jiff::Timestamp>()
                .unwrap_or_else(|_| jiff::Timestamp::now()),
            updated_at: row
                .get::<_, String>(7)?
                .parse::<jiff::Timestamp>()
                .unwrap_or_else(|_| jiff::Timestamp::now()),
            revision: row.get(8)?,
            primary: row.get::<_, i32>(9)? != 0,
            parent_id: row.get::<_, Option<String>>(10)?,
            cluster_id: row.get::<_, Option<String>>(11)?,
            level: MemoryLevel::parse(&row.get::<_, String>(12)?),
            relation: row
                .get::<_, Option<String>>(13)?
                .and_then(|s| serde_json::from_str(&s).ok()),
            clearance: serde_json::from_str::<serde_json::Value>(&metadata_str)
                .ok()
                .and_then(|v| v.get("clearance").cloned())
                .and_then(|v| {
                    v.as_str()
                        .map(crate::security::clearance::ClearanceLevel::from)
                })
                .unwrap_or_default(),
            revisions: row
                .get::<_, Option<String>>(14)?
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default(),
            encrypted_dek: row.get(15).ok(),
            content_iv: row.get(16).ok(),
            metadata_iv: row.get(17).ok(),
            embedding_status: row
                .get::<_, Option<String>>(18)
                .ok()
                .flatten()
                .unwrap_or_else(|| "pending".to_string()),
            embedding_attempts: row.get::<_, Option<u32>>(19).ok().flatten().unwrap_or(0),
            score: 0.0,
            deleted_at: None,
        })
    }

    /// Candidate limit.
    pub(crate) fn candidate_limit(limit: usize) -> usize {
        limit.max(1).saturating_mul(5)
    }

    /// Configured rrf k.
    pub(crate) fn configured_rrf_k() -> usize {
        utils::configured_rrf_k()
    }

    /// Dynamic rrf k.
    pub(crate) fn dynamic_rrf_k(dataset_size: usize) -> usize {
        utils::dynamic_rrf_k(dataset_size)
    }

    /// Entity extraction enabled.
    pub(crate) fn entity_extraction_enabled() -> bool {
        utils::entity_extraction_enabled()
    }

    /// Audit chain enabled.
    pub(crate) fn audit_chain_enabled() -> bool {
        utils::audit_chain_enabled()
    }

    /// Row matches filters.
    pub(crate) fn row_matches_filters(
        workspace_id: &str,
        record: &MemoryRecord,
        filters: Option<&MemoryQueryFilters>,
    ) -> bool {
        filters.is_none_or(|filters| {
            crate::memory::schema::resolve_metadata(
                &record.path,
                &record.metadata,
                workspace_id,
                None,
            )
            .map(|resolved| {
                filters
                    .workspace_id
                    .as_deref()
                    .is_none_or(|value| resolved.namespace.workspace_id.as_deref() == Some(value))
                    && filters
                        .project
                        .as_deref()
                        .is_none_or(|value| resolved.namespace.project.as_deref() == Some(value))
                    && filters
                        .scope
                        .as_deref()
                        .is_none_or(|value| resolved.namespace.scope.as_deref() == Some(value))
                    && filters
                        .session_id
                        .as_deref()
                        .is_none_or(|value| resolved.namespace.session_id.as_deref() == Some(value))
            })
            .unwrap_or(false)
        })
    }

    #[expect(dead_code, reason = "Metodo de store usado via MemoryStore trait")]
    /// Load record by id.
    pub(crate) async fn load_record_by_id(
        &self,
        workspace_id: &str,
        memory_id: &str,
    ) -> Result<Option<MemoryRecord>> {
        let workspace_id = workspace_id.to_string();
        let memory_id = memory_id.to_string();

        self.conn_provider.with_conn(&self.project_id, move |conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT id, workspace_id, path, content, metadata, embedding, created_at, updated_at, revision, primary_flag, parent_id, cluster_id, level, relation, revisions, encrypted_dek, content_iv, metadata_iv FROM {} WHERE id = ? AND workspace_id = ?",
                TABLE_MEMORIES
            ))?;

            let mut rows = stmt.query(params![memory_id, workspace_id])?;
            if let Some(row) = rows.next()? {
                let record = Self::deserialize_record(row)?;
                Ok(Some(record))
            } else {
                Ok(None)
            }
        }).await
    }

    #[expect(dead_code, reason = "Metodo de store usado via MemoryStore trait")]
    /// Sync memory entities.
    pub(crate) async fn sync_memory_entities(
        &self,
        workspace_id: &str,
        record: &MemoryRecord,
    ) -> Result<()> {
        let workspace_id = workspace_id.to_string();
        let record = record.clone();
        self.conn_provider
            .with_conn(&self.project_id, move |conn| {
                graph::sync_memory_entities(conn, &workspace_id, &record)
            })
            .await
    }

    #[expect(dead_code, reason = "Metodo de store usado via MemoryStore trait")]
    /// Resolve graph seed entities.
    pub(crate) async fn resolve_graph_seed_entities(
        &self,
        workspace_id: &str,
        source: &MemoryRecord,
        query: &str,
    ) -> Result<HashSet<String>> {
        let workspace_id = workspace_id.to_string();
        let source = source.clone();
        let query = query.to_string();
        self.conn_provider
            .with_conn(&self.project_id, move |conn| {
                graph::resolve_graph_seed_entities(conn, &workspace_id, &source, &query)
            })
            .await
    }

    /// Hybrid search with embedding.
    pub async fn hybrid_search_with_embedding(
        &self,
        workspace_id: &str,
        query: &str,
        embedding: Vec<f32>,
        filters: Option<&MemoryQueryFilters>,
        limit: usize,
    ) -> Result<Vec<HybridSearchResult>> {
        self.perform_hybrid_search(
            workspace_id,
            query,
            HybridSearchMode::Both,
            filters,
            limit,
            Some(embedding),
        )
        .await
    }

    /// Health probe reporting embedding integrity statistics.
    pub async fn embedding_integrity_stats(&self) -> Result<EmbeddingIntegrityStats> {
        let project_id = self.project_id.clone();
        self.conn_provider
            .with_conn(&project_id, move |conn| {
                Self::embedding_integrity_stats_conn(conn)
            })
            .await
    }

    /// Synchronous helper to calculate embedding integrity statistics.
    pub fn embedding_integrity_stats_conn(
        conn: &rusqlite::Connection,
    ) -> Result<EmbeddingIntegrityStats> {
        let total: usize =
            conn.query_row("SELECT COUNT(*) FROM memory_records", [], |row| row.get(0))?;

        let completed_real: usize = conn.query_row(
            "SELECT COUNT(*) FROM memory_records WHERE embedding_status = 'completed' AND embedding IS NOT NULL AND length(embedding) > 100",
            [],
            |row| row.get(0),
        )?;

        let completed_without_vector: usize = conn.query_row(
            "SELECT COUNT(*) FROM memory_records WHERE embedding_status = 'completed' AND (embedding IS NULL OR length(embedding) <= 100)",
            [],
            |row| row.get(0),
        )?;

        let pending: usize = conn.query_row(
            "SELECT COUNT(*) FROM memory_records WHERE (embedding_status = 'pending' OR embedding_status IS NULL)",
            [],
            |row| row.get(0),
        )?;

        let retry: usize = conn.query_row(
            "SELECT COUNT(*) FROM memory_records WHERE embedding_status = 'retry'",
            [],
            |row| row.get(0),
        )?;

        Ok(EmbeddingIntegrityStats {
            total,
            completed_real,
            completed_without_vector,
            pending,
            retry,
        })
    }
}
