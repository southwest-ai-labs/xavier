//! SQLite backend for Xavier memory store.
//!
//! Provides a persistent, ACID-compliant storage layer using SQLite.

use std::{any::Any, path::PathBuf, sync::Arc};

use anyhow::Result;
use async_trait::async_trait;
use jiff::Timestamp;
use rusqlite::params;
use tokio::fs;

use crate::checkpoint::Checkpoint;
use crate::domain::memory::belief::BeliefEdge;
use crate::memory::connection_provider::{ConnectionProvider, GlobalConnectionProvider};
use crate::memory::schema::{MemoryLevel, MemoryQueryFilters};
use crate::memory::store::{
    filter_records, revisioned_record, stable_key, DurableWorkspaceState, MemoryBackend,
    MemoryRecord, MemoryStore, SessionTokenRecord,
};
use crate::settings::XavierSettings;

const DB_FILENAME: &str = "xavier_memory.db";
pub(crate) const TABLE_MEMORIES: &str = "memory_records";
pub(crate) const TABLE_BELIEFS: &str = "belief_states";
pub(crate) const TABLE_SESSION_TOKENS: &str = "session_tokens";
pub(crate) const TABLE_CHECKPOINTS: &str = "checkpoint_records";
pub(crate) const TABLE_PANEL_BOOKMARKS: &str = "panel_bookmarks";
pub(crate) const TABLE_PANEL_WIDGETS: &str = "panel_widgets";
pub(crate) const TABLE_PANEL_GRAPHS: &str = "panel_graphs";
pub(crate) const TABLE_NOTIFICATIONS: &str = "notifications";

struct SessionTokenRow {
    token: String,
    created_at: Timestamp,
    expires_at: Timestamp,
}

impl From<SessionTokenRow> for SessionTokenRecord {
    fn from(value: SessionTokenRow) -> Self {
        Self {
            token: value.token,
            created_at: value.created_at,
            expires_at: value.expires_at,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SqliteStoreConfig {
    pub path: PathBuf,
}

impl SqliteStoreConfig {
    /// From env.
    pub fn from_env() -> Self {
        let settings = XavierSettings::current();
        Self {
            path: std::env::var("XAVIER_MEMORY_SQLITE_PATH")
                .map(PathBuf::from)
                .unwrap_or_else(|_| {
                    if settings.memory.sqlite_path.trim().is_empty() {
                        PathBuf::from(&settings.memory.data_dir).join(DB_FILENAME)
                    } else {
                        PathBuf::from(&settings.memory.sqlite_path)
                    }
                }),
        }
    }

    fn detail(&self) -> String {
        self.path.display().to_string()
    }
}

#[derive(Clone)]
pub struct SqliteMemoryStore {
    config: SqliteStoreConfig,
    project_id: String,
    conn_provider: Arc<dyn ConnectionProvider>,
}

impl SqliteMemoryStore {
    /// From env.
    pub async fn from_env() -> Result<Self> {
        Self::new(SqliteStoreConfig::from_env()).await
    }

    /// New with default global provider.
    pub async fn new(config: SqliteStoreConfig) -> Result<Self> {
        Self::new_with_provider(config, Arc::new(GlobalConnectionProvider::new())).await
    }

    /// New with isolated in-memory connection provider for test isolation.
    pub async fn new_in_memory(config: SqliteStoreConfig) -> Result<Self> {
        Self::new_with_provider(
            config,
            Arc::new(crate::memory::connection_provider::InMemoryProvider::new()),
        )
        .await
    }

    /// New with injectable connection provider.
    pub async fn new_with_provider(
        config: SqliteStoreConfig,
        conn_provider: Arc<dyn ConnectionProvider>,
    ) -> Result<Self> {
        if let Some(parent) = config.path.parent() {
            fs::create_dir_all(parent).await?;
        }

        let project_id = format!("memory_{}", ulid::Ulid::new().to_string());
        conn_provider.connect_with_path(&project_id, config.path.clone())?;

        let store = Self {
            config,
            project_id,
            conn_provider: conn_provider.clone(),
        };

        // Initialize schema via migration manager
        let project_id_c = store.project_id.clone();
        conn_provider
            .with_conn(&project_id_c, move |conn| {
                let mut manager = crate::storage::MigrationManager::new();
                manager.add_migration(crate::storage::migrations::MigrationV1InitialSchema);
                manager.add_migration(crate::storage::migrations::MigrationV2ColumnarIndices);
                manager.add_migration(crate::storage::migrations::MigrationV3UnifiedExtensions);
                manager.add_migration(crate::storage::migrations::MigrationV4UnifiedIsolation);
                manager.add_migration(crate::storage::migrations::MigrationV5SessionTokensId);
                manager.add_migration(crate::storage::migrations::MigrationV8EntityGraphSnapshots);
                manager.add_migration(
                    crate::storage::migrations::MigrationV11CleanupMemorySymbolLinks,
                );
                manager.run_migrations(conn)
            })
            .await?;

        Ok(store)
    }

    fn serialize_embedding(embedding: &[f32]) -> Vec<u8> {
        embedding.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn deserialize_embedding(data: &[u8]) -> Vec<f32> {
        data.as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect()
    }

    fn row_key(workspace_id: &str, memory_id: &str) -> String {
        stable_key("sqlite_mem", &[workspace_id, memory_id])
    }

    fn table_exists(conn: &rusqlite::Connection, table: &str) -> rusqlite::Result<bool> {
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    fn delete_ids_tx(
        tx: &rusqlite::Transaction<'_>,
        workspace_id: &str,
        ids: &[String],
    ) -> Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }

        let has_embeddings_768 = Self::table_exists(tx, "memory_embeddings_768")?;
        let mut deleted = 0usize;

        for chunk in ids.chunks(crate::memory::store::DELETE_MANY_CHUNK_SIZE) {
            let in_params = |extra: &[&str], items: &[String]| -> Vec<rusqlite::types::Value> {
                extra
                    .iter()
                    .map(|v| rusqlite::types::Value::Text((*v).to_string()))
                    .chain(items.iter().cloned().map(rusqlite::types::Value::Text))
                    .collect()
            };
            let chunk_placeholders = vec!["?"; chunk.len()].join(",");
            let owned_ids: Vec<String> = tx
                .prepare(&format!(
                    "SELECT id FROM {TABLE_MEMORIES} WHERE workspace_id = ? AND id IN ({chunk_placeholders})"
                ))?
                .query_map(
                    rusqlite::params_from_iter(in_params(&[workspace_id], chunk)),
                    |row| row.get::<_, String>(0),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if owned_ids.is_empty() {
                continue;
            }

            let placeholders = vec!["?"; owned_ids.len()].join(",");
            let owned_params = |extra: &[&str]| in_params(extra, &owned_ids);

            // Remove dependent rows for targets and their children first to satisfy foreign keys.
            tx.execute(
                &format!(
                    "DELETE FROM memory_entities WHERE workspace_id = ? AND memory_id IN ({placeholders})"
                ),
                rusqlite::params_from_iter(owned_params(&[workspace_id])),
            )?;
            tx.execute(
                &format!(
                    "DELETE FROM memory_entities WHERE workspace_id = ? AND memory_id IN \
                     (SELECT id FROM {TABLE_MEMORIES} WHERE workspace_id = ? AND parent_id IN ({placeholders}))"
                ),
                rusqlite::params_from_iter(owned_params(&[workspace_id, workspace_id])),
            )?;

            for table in ["memory_embeddings", "memory_embeddings_768"] {
                if table == "memory_embeddings_768" && !has_embeddings_768 {
                    continue;
                }
                tx.execute(
                    &format!(
                        "DELETE FROM {table} WHERE workspace_id = ? AND id IN ({placeholders})"
                    ),
                    rusqlite::params_from_iter(owned_params(&[workspace_id])),
                )?;
                tx.execute(
                    &format!(
                        "DELETE FROM {table} WHERE workspace_id = ? AND id IN \
                         (SELECT id FROM {TABLE_MEMORIES} WHERE workspace_id = ? AND parent_id IN ({placeholders}))"
                    ),
                    rusqlite::params_from_iter(owned_params(&[workspace_id, workspace_id])),
                )?;
            }

            tx.execute(
                &format!("DELETE FROM memory_fts WHERE id IN ({placeholders})"),
                rusqlite::params_from_iter(owned_params(&[])),
            )?;
            tx.execute(
                &format!(
                    "DELETE FROM memory_fts WHERE id IN \
                     (SELECT id FROM {TABLE_MEMORIES} WHERE workspace_id = ? AND parent_id IN ({placeholders}))"
                ),
                rusqlite::params_from_iter(owned_params(&[workspace_id])),
            )?;

            // Remove child memories before parent rows.
            tx.execute(
                &format!(
                    "DELETE FROM {TABLE_MEMORIES} WHERE workspace_id = ? AND parent_id IN ({placeholders})"
                ),
                rusqlite::params_from_iter(owned_params(&[workspace_id])),
            )?;
            deleted += tx.execute(
                &format!(
                    "DELETE FROM {TABLE_MEMORIES} WHERE workspace_id = ? AND id IN ({placeholders})"
                ),
                rusqlite::params_from_iter(owned_params(&[workspace_id])),
            )?;
        }

        Ok(deleted)
    }

    fn deserialize_record(row: &rusqlite::Row) -> rusqlite::Result<MemoryRecord> {
        let metadata_str: String = row.get(4)?;
        let embedding_blob: Vec<u8> = row.get(5)?;

        // Note: Decryption is handled in MemoryStore implementation if needed.
        // We store encrypted content directly in MemoryRecord during raw fetch.
        Ok(MemoryRecord {
            id: row.get(0)?,
            workspace_id: row.get(1)?,
            path: row.get(2)?,
            content: row.get(3)?,
            metadata: serde_json::from_str(&metadata_str).unwrap_or_default(),
            embedding: Self::deserialize_embedding(&embedding_blob),
            created_at: row
                .get::<_, String>(6)?
                .parse::<Timestamp>()
                .unwrap_or_else(|_| Timestamp::now()),
            updated_at: row
                .get::<_, String>(7)?
                .parse::<Timestamp>()
                .unwrap_or_else(|_| Timestamp::now()),
            revision: row.get(8)?,
            primary: row.get::<_, i32>(9)? != 0,
            parent_id: row.get(10)?,
            cluster_id: row.get(11)?,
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
            encrypted_dek: row.get(15)?,
            content_iv: row.get(16)?,
            metadata_iv: row.get(17)?,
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
}

impl SqliteMemoryStore {
    /// Decrypt record.
    pub(crate) fn decrypt_record(record: &mut MemoryRecord) -> Result<()> {
        if let Some(encrypted_dek) = &record.encrypted_dek {
            let security = crate::security::get_security_service();
            let mgr = security.get_key_manager()?;
            let kek = security.get_kek()?;

            let dek = mgr
                .decrypt_dek(encrypted_dek, &kek)
                .map_err(|e| anyhow::anyhow!("DEK decryption failed: {}", e))?;

            if let Some(content_iv) = &record.content_iv {
                let ciphertext = crate::utils::crypto::hex_decode(&record.content)?;
                let nonce: [u8; 12] = content_iv
                    .as_slice()
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("Invalid content IV"))?;
                let plaintext =
                    crate::crypto::encryption::decrypt_data(&ciphertext, dek.as_bytes(), &nonce)
                        .map_err(|e| anyhow::anyhow!("Content decryption failed: {}", e))?;
                record.content = String::from_utf8(plaintext)?;
            }

            if let Some(metadata_iv) = &record.metadata_iv {
                if let Some(encrypted_metadata_hex) =
                    record.metadata.get("encrypted").and_then(|v| v.as_str())
                {
                    let ciphertext = crate::utils::crypto::hex_decode(encrypted_metadata_hex)?;
                    let nonce: [u8; 12] = metadata_iv
                        .as_slice()
                        .try_into()
                        .map_err(|_| anyhow::anyhow!("Invalid metadata IV"))?;
                    let plaintext = crate::crypto::encryption::decrypt_data(
                        &ciphertext,
                        dek.as_bytes(),
                        &nonce,
                    )
                    .map_err(|e| anyhow::anyhow!("Metadata decryption failed: {}", e))?;
                    record.metadata = serde_json::from_slice(&plaintext)?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn build_filtered_query(
        workspace_id: &str,
        filters: Option<&MemoryQueryFilters>,
        query: Option<&str>,
        limit: Option<usize>,
        exclude_quarantined: bool,
    ) -> Option<(String, Vec<rusqlite::types::Value>)> {
        if let Some(fws) = filters.and_then(|f| f.workspace_id.as_deref()) {
            if fws != workspace_id {
                return None;
            }
        }

        let mut clauses = vec!["workspace_id = ?".to_string()];
        if exclude_quarantined {
            clauses.push("embedding_status IS NOT 'quarantined'".to_string());
        }
        let mut params = vec![rusqlite::types::Value::Text(workspace_id.to_string())];

        if let Some(filters) = filters {
            if let Some(levels) = &filters.levels {
                if levels.is_empty() {
                    return None;
                }
                let placeholders: Vec<&str> = levels.iter().map(|_| "?").collect();
                clauses.push(format!("level IN ({})", placeholders.join(", ")));
                for l in levels {
                    params.push(rusqlite::types::Value::Text(l.as_str().to_string()));
                }
            }

            if let Some(cluster_ids) = &filters.cluster_ids {
                if cluster_ids.is_empty() {
                    return None;
                }
                let placeholders: Vec<&str> = cluster_ids.iter().map(|_| "?").collect();
                clauses.push(format!("cluster_id IN ({})", placeholders.join(", ")));
                for c in cluster_ids {
                    params.push(rusqlite::types::Value::Text(c.clone()));
                }
            }

            if let Some(prefix) = &filters.path_prefix {
                clauses.push("path LIKE ? || '%'".to_string());
                params.push(rusqlite::types::Value::Text(prefix.clone()));
            }

            if let Some(org_id) = &filters.org_id {
                clauses.push("(encrypted_dek IS NOT NULL OR json_extract(metadata, '$.namespace.org_id') = ? OR json_extract(metadata, '$.org_id') = ?)".to_string());
                params.push(rusqlite::types::Value::Text(org_id.clone()));
                params.push(rusqlite::types::Value::Text(org_id.clone()));
            }

            if let Some(user_id) = &filters.user_id {
                clauses.push("(encrypted_dek IS NOT NULL OR json_extract(metadata, '$.namespace.user_id') = ? OR json_extract(metadata, '$.user_id') = ?)".to_string());
                params.push(rusqlite::types::Value::Text(user_id.clone()));
                params.push(rusqlite::types::Value::Text(user_id.clone()));
            }

            if let Some(agent_id) = &filters.agent_id {
                clauses.push("(encrypted_dek IS NOT NULL OR json_extract(metadata, '$.namespace.agent_id') = ? OR json_extract(metadata, '$.agent_id') = ?)".to_string());
                params.push(rusqlite::types::Value::Text(agent_id.clone()));
                params.push(rusqlite::types::Value::Text(agent_id.clone()));
            }

            if let Some(session_id) = &filters.session_id {
                clauses.push("(encrypted_dek IS NOT NULL OR json_extract(metadata, '$.namespace.session_id') = ? OR json_extract(metadata, '$.session_id') = ?)".to_string());
                params.push(rusqlite::types::Value::Text(session_id.clone()));
                params.push(rusqlite::types::Value::Text(session_id.clone()));
            }

            if let Some(project) = &filters.project {
                clauses.push("(encrypted_dek IS NOT NULL OR json_extract(metadata, '$.namespace.project') = ? OR json_extract(metadata, '$.project') = ?)".to_string());
                params.push(rusqlite::types::Value::Text(project.clone()));
                params.push(rusqlite::types::Value::Text(project.clone()));
            }

            if let Some(scope) = &filters.scope {
                clauses.push("(encrypted_dek IS NOT NULL OR json_extract(metadata, '$.namespace.scope') = ? OR json_extract(metadata, '$.scope') = ?)".to_string());
                params.push(rusqlite::types::Value::Text(scope.clone()));
                params.push(rusqlite::types::Value::Text(scope.clone()));
            }

            if let Some(source_app) = &filters.source_app {
                clauses.push("(encrypted_dek IS NOT NULL OR json_extract(metadata, '$.provenance.source_app') = ? OR json_extract(metadata, '$.source_app') = ?)".to_string());
                params.push(rusqlite::types::Value::Text(source_app.clone()));
                params.push(rusqlite::types::Value::Text(source_app.clone()));
            }

            if let Some(after) = &filters.recorded_after {
                clauses.push("(encrypted_dek IS NOT NULL OR created_at >= ? OR json_extract(metadata, '$.provenance.recorded_at') >= ? OR json_extract(metadata, '$.recorded_at') >= ?)".to_string());
                params.push(rusqlite::types::Value::Text(after.clone()));
                params.push(rusqlite::types::Value::Text(after.clone()));
                params.push(rusqlite::types::Value::Text(after.clone()));
            }

            if let Some(before) = &filters.recorded_before {
                clauses.push("(encrypted_dek IS NOT NULL OR created_at <= ? OR json_extract(metadata, '$.provenance.recorded_at') <= ? OR json_extract(metadata, '$.recorded_at') <= ?)".to_string());
                params.push(rusqlite::types::Value::Text(before.clone()));
                params.push(rusqlite::types::Value::Text(before.clone()));
                params.push(rusqlite::types::Value::Text(before.clone()));
            }

            if let Some(after) = &filters.observed_after {
                clauses.push("(encrypted_dek IS NOT NULL OR json_extract(metadata, '$.provenance.observed_at') >= ? OR json_extract(metadata, '$.observed_at') >= ?)".to_string());
                params.push(rusqlite::types::Value::Text(after.clone()));
                params.push(rusqlite::types::Value::Text(after.clone()));
            }

            if let Some(before) = &filters.observed_before {
                clauses.push("(encrypted_dek IS NOT NULL OR json_extract(metadata, '$.provenance.observed_at') <= ? OR json_extract(metadata, '$.observed_at') <= ?)".to_string());
                params.push(rusqlite::types::Value::Text(before.clone()));
                params.push(rusqlite::types::Value::Text(before.clone()));
            }
        }

        if let Some(q) = query {
            let trimmed = q.trim();
            if !trimmed.is_empty() {
                clauses.push("(encrypted_dek IS NOT NULL OR path LIKE '%' || ? || '%' OR content LIKE '%' || ? || '%' OR metadata LIKE '%' || ? || '%')".to_string());
                params.push(rusqlite::types::Value::Text(trimmed.to_string()));
                params.push(rusqlite::types::Value::Text(trimmed.to_string()));
                params.push(rusqlite::types::Value::Text(trimmed.to_string()));
            }
        }

        let mut sql = format!(
            "SELECT id, workspace_id, path, content, metadata, embedding, created_at, updated_at, revision, primary_flag, parent_id, cluster_id, level, relation, revisions, encrypted_dek, content_iv, metadata_iv FROM {} WHERE {}",
            TABLE_MEMORIES,
            clauses.join(" AND ")
        );

        sql.push_str(" ORDER BY created_at DESC");

        if let Some(limit) = limit {
            sql.push_str(" LIMIT ?");
            params.push(rusqlite::types::Value::Integer(limit as i64));
        }

        Some((sql, params))
    }
}

#[async_trait]
impl MemoryStore for SqliteMemoryStore {
    fn backend(&self) -> MemoryBackend {
        MemoryBackend::Sqlite
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    async fn compact(&self) -> Result<()> {
        let project_id = self.project_id.clone();
        self.conn_provider
            .with_conn(&project_id, move |conn| {
                conn.execute_batch("VACUUM;")?;
                Ok(())
            })
            .await
    }

    async fn db_size(&self) -> Result<Option<u64>> {
        if self.config.path.exists() {
            if let Ok(metadata) = std::fs::metadata(&self.config.path) {
                return Ok(Some(metadata.len()));
            }
        }
        Ok(None)
    }

    async fn health(&self) -> Result<String> {
        let detail = self.config.detail();
        self.conn_provider
            .with_conn(&self.project_id, move |conn| {
                conn.query_row("SELECT 1", [], |_row| Ok(()))?;
                Ok(format!("sqlite {}", detail))
            })
            .await
    }

    async fn put(&self, record: MemoryRecord) -> Result<()> {
        let mut record = record;
        let security = crate::security::get_security_service();
        if security.get_config().encryption_at_rest_enabled {
            let mgr = security.get_key_manager()?;
            let kek = security.get_kek()?;

            // Get or create salt for this workspace
            let workspace_id = record.workspace_id.clone();
            let project_id = self.project_id.clone();
            let _salt_bytes = self.conn_provider
                .with_conn(&project_id, move |conn| {
                    let mut stmt = conn.prepare(
                        "SELECT salt FROM encryption_metadata WHERE workspace_id = ?",
                    )?;
                    match stmt.query_row([&workspace_id], |row| row.get::<_, Vec<u8>>(0)) {
                        Ok(salt) => Ok(salt),
                        Err(rusqlite::Error::QueryReturnedNoRows) => {
                            let new_salt = crate::crypto::keys::KeySalt::generate();
                            let salt_vec = new_salt.as_bytes().to_vec();
                            conn.execute(
                                "INSERT INTO encryption_metadata (id, workspace_id, salt, created_at) VALUES (?, ?, ?, ?)",
                                params![ulid::Ulid::new().to_string(), workspace_id, salt_vec, Timestamp::now().to_string()],
                            )?;
                            Ok(salt_vec)
                        }
                        Err(e) => Err(anyhow::anyhow!("Database error: {}", e)),
                    }
                })
                .await?;

            // Generate DEK
            let dek = mgr.generate_dek();
            let encrypted_dek = mgr
                .encrypt_dek(&dek, &kek)
                .map_err(|e| anyhow::anyhow!("DEK encryption failed: {}", e))?;

            // Encrypt content
            let content_nonce = crate::crypto::encryption::NonceBytes::generate();
            let encrypted_content = crate::crypto::encryption::encrypt_data(
                record.content.as_bytes(),
                dek.as_bytes(),
                &content_nonce,
            )
            .map_err(|e| anyhow::anyhow!("Content encryption failed: {}", e))?;

            // Encrypt metadata
            let metadata_nonce = crate::crypto::encryption::NonceBytes::generate();
            let metadata_json = serde_json::to_string(&record.metadata)?;
            let encrypted_metadata = crate::crypto::encryption::encrypt_data(
                metadata_json.as_bytes(),
                dek.as_bytes(),
                &metadata_nonce,
            )
            .map_err(|e| anyhow::anyhow!("Metadata encryption failed: {}", e))?;

            record.content = crate::utils::crypto::hex_encode(&encrypted_content.ciphertext);
            record.metadata = serde_json::json!({
                "encrypted": crate::utils::crypto::hex_encode(&encrypted_metadata.ciphertext)
            });
            record.encrypted_dek = Some(encrypted_dek);
            record.content_iv = Some(content_nonce.as_bytes().to_vec());
            record.metadata_iv = Some(metadata_nonce.as_bytes().to_vec());
        }

        self.conn_provider.with_conn(&self.project_id, move |conn| {
            conn.execute(
                &format!(
                    "INSERT OR REPLACE INTO {} (id, workspace_id, path, content, metadata, embedding, encrypted_dek, content_iv, metadata_iv, created_at, updated_at, revision, primary_flag, parent_id, cluster_id, level, relation, revisions) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
                    TABLE_MEMORIES
                ),
                params![
                    record.id,
                    record.workspace_id,
                    record.path,
                    record.content,
                    serde_json::to_string(&record.metadata).unwrap_or_default(),
                    Self::serialize_embedding(&record.embedding),
                    record.encrypted_dek,
                    record.content_iv,
                    record.metadata_iv,
                    record.created_at.to_string(),
                    record.updated_at.to_string(),
                    record.revision,
                    record.primary as i32,
                    record.parent_id,
                    record.cluster_id,
                    record.level.as_str(),
                    serde_json::to_string(&record.relation).unwrap_or_default(),
                    serde_json::to_string(&record.revisions).unwrap_or_default(),
                ],
            )?;
            Ok(())
        }).await
    }

    async fn get(&self, workspace_id: &str, id_or_path: &str) -> Result<Option<MemoryRecord>> {
        let workspace_id = workspace_id.to_string();
        let id_or_path = id_or_path.to_string();

        let record = self.conn_provider.with_conn(&self.project_id, move |conn| {
            let mut id_stmt = conn.prepare(&format!(
                "SELECT id, workspace_id, path, content, metadata, embedding, created_at, updated_at, revision, primary_flag, parent_id, cluster_id, level, relation, revisions, encrypted_dek, content_iv, metadata_iv FROM {} WHERE workspace_id = ? AND id = ? LIMIT 1",
                TABLE_MEMORIES
            ))?;

            // Try by workspace_id + raw id first.
            {
                let mut rows = id_stmt.query(params![&workspace_id, &id_or_path])?;
                if let Some(row) = rows.next()? {
                    return Ok(Some(Self::deserialize_record(row)?));
                }
            }

            // Fallback: read-only compatibility for legacy hashed row_key rows.
            let legacy_key = Self::row_key(&workspace_id, &id_or_path);
            {
                let mut rows = id_stmt.query(params![&workspace_id, &legacy_key])?;
                if let Some(row) = rows.next()? {
                    return Ok(Some(Self::deserialize_record(row)?));
                }
            }
            drop(id_stmt);

            // Fallback: try by workspace_id + path.
            let mut path_stmt = conn.prepare(&format!(
                "SELECT id, workspace_id, path, content, metadata, embedding, created_at, updated_at, revision, primary_flag, parent_id, cluster_id, level, relation, revisions, encrypted_dek, content_iv, metadata_iv FROM {} WHERE workspace_id = ? AND path = ? LIMIT 1",
                TABLE_MEMORIES
            ))?;

            let mut rows = path_stmt.query(params![workspace_id, id_or_path])?;
            if let Some(row) = rows.next()? {
                Ok(Some(Self::deserialize_record(row)?))
            } else {
                Ok(None)
            }
        }).await?;

        if let Some(mut record) = record {
            Self::decrypt_record(&mut record)?;
            Ok(Some(record))
        } else {
            Ok(None)
        }
    }

    async fn update(&self, record: MemoryRecord) -> Result<()> {
        let record = if let Some(existing) = self.get(&record.workspace_id, &record.id).await? {
            revisioned_record(existing, record)
        } else if let Some(existing) = self.get(&record.workspace_id, &record.path).await? {
            revisioned_record(existing, record)
        } else {
            record
        };
        self.put(record).await
    }

    async fn delete(&self, workspace_id: &str, id_or_path: &str) -> Result<Option<MemoryRecord>> {
        let Some(record) = self.get(workspace_id, id_or_path).await? else {
            return Ok(None);
        };
        let workspace_id = workspace_id.to_string();
        let record_id = record.id.clone();

        let deleted = self
            .conn_provider
            .with_conn(&self.project_id, move |conn| {
                let tx = conn.unchecked_transaction()?;
                let deleted =
                    Self::delete_ids_tx(&tx, &workspace_id, std::slice::from_ref(&record_id))?;
                tx.commit()?;
                Ok(deleted)
            })
            .await?;

        Ok((deleted > 0).then_some(record))
    }

    async fn delete_many(&self, workspace_id: &str, ids: &[String]) -> Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        let workspace_id = workspace_id.to_string();
        let ids = ids.to_vec();

        self.conn_provider
            .with_conn(&self.project_id, move |conn| {
                let tx = conn.unchecked_transaction()?;
                let deleted = Self::delete_ids_tx(&tx, &workspace_id, &ids)?;
                tx.commit()?;
                Ok(deleted)
            })
            .await
    }

    async fn list(&self, workspace_id: &str) -> Result<Vec<MemoryRecord>> {
        let workspace_id = workspace_id.to_string();
        let records = self.conn_provider.with_conn(&self.project_id, move |conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT id, workspace_id, path, content, metadata, embedding, created_at, updated_at, revision, primary_flag, parent_id, cluster_id, level, relation, revisions, encrypted_dek, content_iv, metadata_iv FROM {} WHERE workspace_id = ?",
                TABLE_MEMORIES
            ))?;

            let mut rows = stmt.query([workspace_id])?;
            let mut records = Vec::new();
            while let Some(row) = rows.next()? {
                if let Ok(record) = Self::deserialize_record(row) {
                    records.push(record);
                }
            }
            Ok(records)
        }).await?;

        let mut results = Vec::with_capacity(records.len());
        for mut record in records {
            Self::decrypt_record(&mut record)?;
            results.push(record);
        }
        Ok(results)
    }

    async fn list_filtered(
        &self,
        workspace_id: &str,
        filters: &MemoryQueryFilters,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }

        // See `VecSqliteMemoryStore::list_filtered`: metadata filters cannot be
        // enforced in SQL for at-rest-encrypted rows, so pushing LIMIT down
        // would truncate the candidate window to the newest rows and drop real
        // matches. Stream + decrypt + match, stop after `limit` matches.
        let post_decrypt_match = crate::memory::store::filters_require_post_decrypt_match(filters);
        let sql_limit = if post_decrypt_match {
            None
        } else {
            Some(limit)
        };

        let (sql, query_params) =
            match Self::build_filtered_query(workspace_id, Some(filters), None, sql_limit, false) {
                Some(q) => q,
                None => return Ok(Vec::new()),
            };

        if post_decrypt_match {
            let filters_owned = filters.clone();
            let workspace_owned = workspace_id.to_string();
            let records = self
                .conn_provider
                .with_conn(&self.project_id, move |conn| {
                    let mut stmt = conn.prepare(&sql)?;
                    let mut rows = stmt.query(rusqlite::params_from_iter(&query_params))?;
                    let mut out: Vec<MemoryRecord> = Vec::new();
                    while let Some(row) = rows.next()? {
                        if let Ok(mut record) = Self::deserialize_record(row) {
                            Self::decrypt_record(&mut record)?;
                            if crate::memory::store::record_matches_filters(
                                &record,
                                &workspace_owned,
                                Some(&filters_owned),
                            ) {
                                out.push(record);
                                if out.len() >= limit {
                                    break;
                                }
                            }
                        }
                    }
                    Ok(out)
                })
                .await?;
            return Ok(records);
        }

        let records = self
            .conn_provider
            .with_conn(&self.project_id, move |conn| {
                let mut stmt = conn.prepare(&sql)?;
                let mut rows = stmt.query(rusqlite::params_from_iter(&query_params))?;
                let mut records = Vec::new();
                while let Some(row) = rows.next()? {
                    if let Ok(record) = Self::deserialize_record(row) {
                        records.push(record);
                    }
                }
                Ok(records)
            })
            .await?;

        let mut results = Vec::with_capacity(records.len());
        for mut record in records {
            Self::decrypt_record(&mut record)?;
            results.push(record);
        }

        Ok(filter_records(results, workspace_id, "", Some(filters))?
            .into_iter()
            .take(limit)
            .collect())
    }

    async fn list_workspaces(&self) -> Result<Vec<String>> {
        let records = self
            .conn_provider
            .with_conn(&self.project_id, |conn| {
                let mut stmt = conn.prepare(&format!(
                    "SELECT DISTINCT workspace_id FROM {}",
                    TABLE_MEMORIES
                ))?;
                let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
                let mut ids = Vec::new();
                for row in rows {
                    ids.push(row?);
                }
                Ok(ids)
            })
            .await?;
        Ok(records)
    }

    async fn search(
        &self,
        workspace_id: &str,
        query: &str,
        filters: Option<&MemoryQueryFilters>,
    ) -> Result<Vec<MemoryRecord>> {
        let (sql, query_params) =
            match Self::build_filtered_query(workspace_id, filters, Some(query), None, false) {
                Some(q) => q,
                None => return Ok(Vec::new()),
            };

        let records = self
            .conn_provider
            .with_conn(&self.project_id, move |conn| {
                let mut stmt = conn.prepare(&sql)?;
                let mut rows = stmt.query(rusqlite::params_from_iter(&query_params))?;
                let mut records = Vec::new();
                while let Some(row) = rows.next()? {
                    if let Ok(record) = Self::deserialize_record(row) {
                        records.push(record);
                    }
                }
                Ok(records)
            })
            .await?;

        let mut results = Vec::with_capacity(records.len());
        for mut record in records {
            Self::decrypt_record(&mut record)?;
            results.push(record);
        }

        filter_records(results, workspace_id, query, filters)
    }

    async fn load_workspace_state(&self, workspace_id: &str) -> Result<DurableWorkspaceState> {
        let workspace_id_c = workspace_id.to_string();

        self.conn_provider.with_conn(&self.project_id, move |conn| {
            // Load memories
            let mut memories = Vec::new();
            {
                let mut stmt = conn.prepare(&format!(
                    "SELECT id, workspace_id, path, content, metadata, embedding, created_at, updated_at, revision, primary_flag, parent_id, cluster_id, level, relation, revisions, encrypted_dek, content_iv, metadata_iv FROM {} WHERE workspace_id = ?",
                    TABLE_MEMORIES
                ))?;
                let mut rows = stmt.query([&workspace_id_c])?;
                while let Some(row) = rows.next()? {
                    if let Ok(record) = Self::deserialize_record(row) {
                        memories.push(record);
                    }
                }
            }

            // Load beliefs
            let beliefs = {
                let belief_key = stable_key("belief_row", &[&workspace_id_c]);
                let mut stmt = conn.prepare(&format!(
                    "SELECT beliefs FROM {} WHERE id = ?",
                    TABLE_BELIEFS
                ))?;
                stmt.query_row([&belief_key], |row| {
                    let val = row.get_ref(0)?;
                    match val {
                        rusqlite::types::ValueRef::Text(b) => {
                            let s = std::str::from_utf8(b).unwrap_or("");
                            Ok(serde_json::from_str(s).unwrap_or_default())
                        }
                        rusqlite::types::ValueRef::Blob(b) => {
                            Ok(crate::utils::compression::decompress_payload(b).unwrap_or_default())
                        }
                        _ => Ok(Vec::new()),
                    }
                })
                .unwrap_or_default()
            };

            // Load session tokens (filter expired)
            let now = Timestamp::now();
            let session_tokens = {
                let mut stmt = conn.prepare(&format!(
                    "SELECT id, workspace_id, token, created_at, expires_at FROM {} WHERE workspace_id = ?",
                    TABLE_SESSION_TOKENS
                ))?;
                let mut rows = stmt.query([&workspace_id_c])?;
                let mut tokens = Vec::new();
                while let Some(row) = rows.next()? {
                    let token_row = SessionTokenRow {
                        token: row.get(2)?,
                        created_at: row
                            .get::<_, String>(3)?
                            .parse::<Timestamp>()
                            .unwrap_or_else(|_| Timestamp::now()),
                        expires_at: row
                            .get::<_, String>(4)?
                            .parse::<Timestamp>()
                            .unwrap_or_else(|_| Timestamp::now()),
                    };
                    if token_row.expires_at > now {
                        tokens.push(SessionTokenRecord::from(token_row));
                    }
                }
                tokens
            };

            // Load checkpoints
            let checkpoints = {
                let mut stmt = conn.prepare(&format!(
                    "SELECT task_id, name, data FROM {} WHERE workspace_id = ?",
                    TABLE_CHECKPOINTS
                ))?;
                let mut rows = stmt.query([&workspace_id_c])?;
                let mut checkpoints = Vec::new();
                while let Some(row) = rows.next()? {
                    let data = match row.get_ref(2)? {
                        rusqlite::types::ValueRef::Text(b) => {
                            let s = std::str::from_utf8(b).unwrap_or("");
                            serde_json::from_str(s).unwrap_or_default()
                        }
                        rusqlite::types::ValueRef::Blob(b) => {
                            crate::utils::compression::decompress_payload(b).unwrap_or_default()
                        }
                        _ => serde_json::Value::Null,
                    };
                    checkpoints.push(Checkpoint {
                        task_id: row.get(0)?,
                        name: row.get(1)?,
                        data,
                    });
                }
                checkpoints
            };

            Ok(DurableWorkspaceState {
                memories,
                beliefs,
                session_tokens,
                checkpoints,
                entity_graph_snapshot: None,
            })
        }).await
    }

    async fn save_beliefs(&self, workspace_id: &str, beliefs: Vec<BeliefEdge>) -> Result<()> {
        let workspace_id = workspace_id.to_string();
        let belief_key = stable_key("belief_row", &[&workspace_id]);
        let beliefs_blob = crate::utils::compression::compress_payload(&beliefs)?;

        self.conn_provider.with_conn(&self.project_id, move |conn| {
            conn.execute(
                &format!(
                    "INSERT OR REPLACE INTO {} (id, workspace_id, beliefs, updated_at) VALUES (?, ?, ?, ?)",
                    TABLE_BELIEFS
                ),
                params![belief_key, workspace_id, beliefs_blob, Timestamp::now().to_string()],
            )?;
            Ok(())
        }).await
    }

    async fn save_session_token(
        &self,
        workspace_id: &str,
        token: SessionTokenRecord,
    ) -> Result<()> {
        let workspace_id = workspace_id.to_string();
        let token_key = stable_key("session_token_row", &[&workspace_id, &token.token]);
        let token_val = token.token;
        let created_at = token.created_at.to_string();
        let expires_at = token.expires_at.to_string();

        self.conn_provider.with_conn(&self.project_id, move |conn| {
            // Delete expired tokens first
            conn.execute(
                &format!(
                    "DELETE FROM {} WHERE workspace_id = ? AND expires_at <= ?",
                    TABLE_SESSION_TOKENS
                ),
                params![workspace_id, Timestamp::now().to_string()],
            )?;

            // Insert new token
            conn.execute(
                &format!(
                    "INSERT OR REPLACE INTO {} (id, workspace_id, token, created_at, expires_at) VALUES (?, ?, ?, ?, ?)",
                    TABLE_SESSION_TOKENS
                ),
                params![
                    token_key,
                    workspace_id,
                    token_val,
                    created_at,
                    expires_at,
                ],
            )?;
            Ok(())
        }).await
    }

    async fn is_session_token_valid(&self, workspace_id: &str, token: &str) -> Result<bool> {
        let workspace_id = workspace_id.to_string();
        let token = token.to_string();

        self.conn_provider
            .with_conn(&self.project_id, move |conn| {
                let token_key = stable_key("session_token_row", &[&workspace_id, &token]);
                let now = Timestamp::now().to_string();

                let count: i32 = conn.query_row(
                    &format!(
                        "SELECT COUNT(*) FROM {} WHERE id = ? AND expires_at > ?",
                        TABLE_SESSION_TOKENS
                    ),
                    params![token_key, now],
                    |row| row.get(0),
                )?;

                Ok(count > 0)
            })
            .await
    }

    async fn save_checkpoint(&self, workspace_id: &str, checkpoint: Checkpoint) -> Result<()> {
        let workspace_id = workspace_id.to_string();
        let checkpoint_key = stable_key(
            "checkpoint_row",
            &[&workspace_id, &checkpoint.task_id, &checkpoint.name],
        );
        let task_id = checkpoint.task_id;
        let name = checkpoint.name;
        let data_blob = crate::utils::compression::compress_payload(&checkpoint.data)?;

        self.conn_provider.with_conn(&self.project_id, move |conn| {
            conn.execute(
                &format!(
                    "INSERT OR REPLACE INTO {} (id, workspace_id, task_id, name, data) VALUES (?, ?, ?, ?, ?)",
                    TABLE_CHECKPOINTS
                ),
                params![checkpoint_key, workspace_id, task_id, name, data_blob],
            )?;
            Ok(())
        }).await
    }

    async fn load_checkpoint(
        &self,
        workspace_id: &str,
        task_id: &str,
        name: &str,
    ) -> Result<Option<Checkpoint>> {
        let workspace_id = workspace_id.to_string();
        let task_id = task_id.to_string();
        let name = name.to_string();

        self.conn_provider
            .with_conn(&self.project_id, move |conn| {
                let mut stmt = conn.prepare(&format!(
                    "SELECT data FROM {} WHERE workspace_id = ? AND task_id = ? AND name = ?",
                    TABLE_CHECKPOINTS
                ))?;

                match stmt.query_row(params![workspace_id, task_id, name], |row| {
                    let val = row.get_ref(0)?;
                    match val {
                        rusqlite::types::ValueRef::Text(b) => {
                            let s = std::str::from_utf8(b).unwrap_or("");
                            Ok(serde_json::from_str(s).unwrap_or_default())
                        }
                        rusqlite::types::ValueRef::Blob(b) => Ok(
                            crate::utils::compression::decompress_payload(b).unwrap_or_default(),
                        ),
                        _ => Ok(serde_json::Value::Null),
                    }
                }) {
                    Ok(data) => Ok(Some(Checkpoint {
                        task_id,
                        name,
                        data,
                    })),
                    Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                    Err(e) => Err(anyhow::anyhow!("SQLite query failed: {}", e)),
                }
            })
            .await
    }

    async fn list_checkpoints(&self, workspace_id: &str, task_id: &str) -> Result<Vec<Checkpoint>> {
        let workspace_id = workspace_id.to_string();
        let task_id = task_id.to_string();

        self.conn_provider
            .with_conn(&self.project_id, move |conn| {
                let mut stmt = conn.prepare(&format!(
                    "SELECT task_id, name, data FROM {} WHERE workspace_id = ? AND task_id = ?",
                    TABLE_CHECKPOINTS
                ))?;

                let mut rows = stmt.query(params![workspace_id, task_id])?;
                let mut checkpoints = Vec::new();
                while let Some(row) = rows.next()? {
                    let data = match row.get_ref(2)? {
                        rusqlite::types::ValueRef::Text(b) => {
                            let s = std::str::from_utf8(b).unwrap_or("");
                            serde_json::from_str(s).unwrap_or_default()
                        }
                        rusqlite::types::ValueRef::Blob(b) => {
                            crate::utils::compression::decompress_payload(b).unwrap_or_default()
                        }
                        _ => serde_json::Value::Null,
                    };
                    checkpoints.push(Checkpoint {
                        task_id: row.get(0)?,
                        name: row.get(1)?,
                        data,
                    });
                }
                Ok(checkpoints)
            })
            .await
    }

    async fn delete_checkpoint(&self, workspace_id: &str, task_id: &str, name: &str) -> Result<()> {
        let workspace_id = workspace_id.to_string();
        let task_id = task_id.to_string();
        let name = name.to_string();

        self.conn_provider
            .with_conn(&self.project_id, move |conn| {
                let checkpoint_key =
                    stable_key("checkpoint_row", &[&workspace_id, &task_id, &name]);
                conn.execute(
                    &format!("DELETE FROM {} WHERE id = ?", TABLE_CHECKPOINTS),
                    [&checkpoint_key],
                )?;
                Ok(())
            })
            .await
    }

    async fn load_entity_graph_snapshot(&self, workspace_id: &str) -> Result<Option<String>> {
        let workspace_id = workspace_id.to_string();
        self.conn_provider
            .with_conn(&self.project_id, move |conn| {
                let mut stmt =
                    conn.prepare("SELECT data FROM entity_graph_snapshots WHERE workspace_id = ?")?;
                match stmt.query_row([&workspace_id], |row| row.get::<_, String>(0)) {
                    Ok(data) => Ok(Some(data)),
                    Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                    Err(e) => Err(anyhow::anyhow!("SQLite query failed: {}", e)),
                }
            })
            .await
    }

    async fn save_entity_graph_snapshot(&self, workspace_id: &str, data: &str) -> Result<()> {
        let workspace_id = workspace_id.to_string();
        let data = data.to_string();
        let now = Timestamp::now().to_string();
        self.conn_provider
            .with_conn(&self.project_id, move |conn| {
                conn.execute(
                    "INSERT OR REPLACE INTO entity_graph_snapshots (workspace_id, data, updated_at) VALUES (?, ?, ?)",
                    params![workspace_id, data, now],
                )?;
                Ok(())
            })
            .await
    }
}

impl SqliteMemoryStore {
    /// Migrate legacy flat paths to hierarchy paths (prefix with `src/` if path has no slash)
    /// and backfill parent directory paths in the store.
    pub async fn migrate_paths_hierarchy(&self) -> Result<usize> {
        let project_id = self.project_id.clone();
        self.conn_provider
            .with_conn(&project_id, move |conn| {
                let tx = conn.unchecked_transaction()?;

                let updated_count = tx.execute(
                    &format!(
                        "UPDATE {} SET path = 'src/' || path WHERE path NOT LIKE '%/%' AND path != ''",
                        TABLE_MEMORIES
                    ),
                    [],
                )?;

                tx.commit()?;
                Ok(updated_count)
            })
            .await
    }

    /// List distinct memory record paths matching a given hierarchy prefix.
    pub async fn list_hierarchy(&self, prefix: &str) -> Result<Vec<String>> {
        let prefix = prefix.to_string();
        let project_id = self.project_id.clone();

        self.conn_provider
            .with_conn(&project_id, move |conn| {
                let mut stmt = conn.prepare(&format!(
                    "SELECT DISTINCT path FROM {} WHERE path LIKE ? || '%' ORDER BY path ASC",
                    TABLE_MEMORIES
                ))?;

                let rows = stmt.query_map([&prefix], |row| row.get::<_, String>(0))?;
                let mut paths = Vec::new();
                for row in rows {
                    paths.push(row?);
                }
                Ok(paths)
            })
            .await
    }

    /// Retrieve path hierarchy statistics, including total memory record count
    /// and distribution counts by directory prefix.
    pub async fn get_hierarchy_stats(&self) -> Result<serde_json::Value> {
        let project_id = self.project_id.clone();

        self.conn_provider
            .with_conn(&project_id, move |conn| {
                let total: usize = conn.query_row(
                    &format!("SELECT COUNT(*) FROM {}", TABLE_MEMORIES),
                    [],
                    |row| row.get(0),
                )?;

                let mut stmt = conn.prepare(&format!(
                    "SELECT path FROM {} WHERE path LIKE '%/%'",
                    TABLE_MEMORIES
                ))?;

                let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
                let mut prefix_counts: std::collections::BTreeMap<String, usize> =
                    std::collections::BTreeMap::new();

                for path_res in rows {
                    let path = path_res?;
                    let parts: Vec<&str> = path.split('/').collect();
                    if parts.len() > 1 {
                        let mut current_prefix = String::new();
                        for dir in &parts[..parts.len() - 1] {
                            current_prefix.push_str(dir);
                            current_prefix.push('/');
                            *prefix_counts.entry(current_prefix.clone()).or_insert(0) += 1;
                        }
                    }
                }

                let mut by_prefix_map = serde_json::Map::new();
                for (k, v) in prefix_counts {
                    by_prefix_map.insert(k, serde_json::Value::Number(v.into()));
                }

                Ok(serde_json::json!({
                    "total": total,
                    "by_prefix": by_prefix_map,
                }))
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_path_hierarchy_preserved() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test_hierarchy.db");
        let config = SqliteStoreConfig { path: db_path };
        let store = SqliteMemoryStore::new_in_memory(config).await.unwrap();

        let rec1 = MemoryRecord {
            id: "rec1".to_string(),
            workspace_id: "ws_test".to_string(),
            path: "src/agents/foo.rs".to_string(),
            content: "agent foo content".to_string(),
            ..Default::default()
        };
        let rec2 = MemoryRecord {
            id: "rec2".to_string(),
            workspace_id: "ws_test".to_string(),
            path: "src/agents/bar.rs".to_string(),
            content: "agent bar content".to_string(),
            ..Default::default()
        };
        let rec3 = MemoryRecord {
            id: "rec3".to_string(),
            workspace_id: "ws_test".to_string(),
            path: "src/memory/store.rs".to_string(),
            content: "memory store content".to_string(),
            ..Default::default()
        };

        store.put(rec1).await.unwrap();
        store.put(rec2).await.unwrap();
        store.put(rec3).await.unwrap();

        let agent_paths = store.list_hierarchy("src/agents/").await.unwrap();
        assert_eq!(agent_paths.len(), 2);
        assert_eq!(agent_paths[0], "src/agents/bar.rs");
        assert_eq!(agent_paths[1], "src/agents/foo.rs");

        let src_paths = store.list_hierarchy("src/").await.unwrap();
        assert_eq!(src_paths.len(), 3);

        let stats = store.get_hierarchy_stats().await.unwrap();
        assert_eq!(stats["total"], 3);
        assert_eq!(stats["by_prefix"]["src/"], 3);
        assert_eq!(stats["by_prefix"]["src/agents/"], 2);
        assert_eq!(stats["by_prefix"]["src/memory/"], 1);
    }

    #[tokio::test]
    async fn test_migrate_paths_hierarchy() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test_migrate.db");
        let config = SqliteStoreConfig { path: db_path };
        let store = SqliteMemoryStore::new_in_memory(config).await.unwrap();

        let flat_rec = MemoryRecord {
            id: "flat1".to_string(),
            workspace_id: "ws_test".to_string(),
            path: "foo.rs".to_string(),
            content: "flat path content".to_string(),
            ..Default::default()
        };
        let nested_rec = MemoryRecord {
            id: "nested1".to_string(),
            workspace_id: "ws_test".to_string(),
            path: "src/bar.rs".to_string(),
            content: "nested path content".to_string(),
            ..Default::default()
        };

        store.put(flat_rec).await.unwrap();
        store.put(nested_rec).await.unwrap();

        let updated = store.migrate_paths_hierarchy().await.unwrap();
        assert_eq!(updated, 1);

        let fetched_flat = store.get("ws_test", "src/foo.rs").await.unwrap().unwrap();
        assert_eq!(fetched_flat.id, "flat1");
        assert_eq!(fetched_flat.path, "src/foo.rs");

        let fetched_nested = store.get("ws_test", "src/bar.rs").await.unwrap().unwrap();
        assert_eq!(fetched_nested.id, "nested1");
        assert_eq!(fetched_nested.path, "src/bar.rs");
    }

    #[tokio::test]
    async fn test_list_filtered_sql_limit_and_ordering() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test_limit.db");
        let config = SqliteStoreConfig { path: db_path };
        let store = SqliteMemoryStore::new_in_memory(config).await.unwrap();

        let base_time = Timestamp::now();
        // Insert 10 records with incremental created_at timestamps
        for i in 0..10 {
            let rec = MemoryRecord {
                id: format!("rec_{}", i),
                workspace_id: "ws_limit_test".to_string(),
                path: format!("item_{}.rs", i),
                content: format!("content {}", i),
                created_at: base_time
                    .checked_add(jiff::Span::new().seconds(i as i64 * 10))
                    .unwrap(),
                level: if i % 2 == 0 {
                    MemoryLevel::Raw
                } else {
                    MemoryLevel::Processed
                },
                cluster_id: Some(format!("cluster_{}", i % 3)),
                ..Default::default()
            };
            store.put(rec).await.unwrap();
        }

        let empty_filters = MemoryQueryFilters::default();

        // 1. Verify SQL generation includes LIMIT and ORDER BY created_at DESC
        let (sql, params) = SqliteMemoryStore::build_filtered_query(
            "ws_limit_test",
            Some(&empty_filters),
            None,
            Some(3),
            false,
        )
        .unwrap();
        assert!(sql.contains("LIMIT ?"), "SQL must contain LIMIT ?");
        assert!(
            sql.contains("ORDER BY created_at DESC"),
            "SQL must contain ORDER BY created_at DESC"
        );
        assert_eq!(params.last(), Some(&rusqlite::types::Value::Integer(3)));

        // 2. Test list_filtered returns exactly limit records in descending created_at order
        let results = store
            .list_filtered("ws_limit_test", &empty_filters, 3)
            .await
            .unwrap();
        assert_eq!(results.len(), 3, "Should return exactly 3 records");
        assert_eq!(results[0].id, "rec_9", "Most recent should be rec_9");
        assert_eq!(results[1].id, "rec_8");
        assert_eq!(results[2].id, "rec_7");

        // 3. Test list_filtered with level filter pushdown
        let level_filter = MemoryQueryFilters {
            levels: Some(vec![MemoryLevel::Processed]),
            ..Default::default()
        };
        let (sql_level, _) = SqliteMemoryStore::build_filtered_query(
            "ws_limit_test",
            Some(&level_filter),
            None,
            Some(2),
            false,
        )
        .unwrap();
        assert!(sql_level.contains("level IN (?)"));

        let processed_results = store
            .list_filtered("ws_limit_test", &level_filter, 2)
            .await
            .unwrap();
        assert_eq!(processed_results.len(), 2);
        assert_eq!(processed_results[0].id, "rec_9");
        assert_eq!(processed_results[1].id, "rec_7");

        // 4. Verify EXPLAIN QUERY PLAN demonstrates SQL limitation and query plan validity
        let plan_check_sql = sql.clone();
        store
            .conn_provider
            .with_conn(&store.project_id, move |conn| {
                let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {}", plan_check_sql))?;
                let mut plan_rows = stmt.query(rusqlite::params_from_iter(&params))?;
                let mut has_plan = false;
                while let Some(row) = plan_rows.next()? {
                    let detail: String = row.get(3)?;
                    assert!(!detail.is_empty());
                    has_plan = true;
                }
                assert!(has_plan, "Query plan should be produced");
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn open_test_store(path: &std::path::Path) -> SqliteMemoryStore {
        let cfg = SqliteStoreConfig {
            path: path.to_path_buf(),
        };
        SqliteMemoryStore::new_in_memory(cfg).await.unwrap()
    }

    async fn seed_memories(
        store: &SqliteMemoryStore,
        ws: &str,
        rows: &[(&str, &str, &str, Option<&str>)],
        with_768: bool,
    ) {
        for &(id, path, content, parent) in rows {
            let rec = MemoryRecord {
                id: id.into(),
                workspace_id: ws.into(),
                path: path.into(),
                content: content.into(),
                parent_id: parent.map(str::to_string),
                ..Default::default()
            };
            store.put(rec).await.unwrap();
        }
        let ws = ws.to_string();
        let owned: Vec<(String, String, String)> = rows
            .iter()
            .map(|&(id, p, c, _)| (id.into(), p.into(), c.into()))
            .collect();
        store
            .conn_provider
            .with_conn(&store.project_id, move |conn| {
                if with_768 {
                    conn.execute_batch(
                        "CREATE TABLE IF NOT EXISTS memory_embeddings_768 \
                         (id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, embedding BLOB NOT NULL);",
                    )?;
                }
                let ent_id = format!("ent_{ws}");
                conn.execute(
                    "INSERT INTO entities (id, name, entity_type, workspace_id) VALUES (?1, 'E', 'concept', ?2)",
                    params![&ent_id, &ws],
                )?;
                for (id, path, content) in owned {
                    conn.execute(
                        "INSERT INTO memory_entities (id, workspace_id, memory_id, entity_id, relation_type) VALUES (?1, ?2, ?3, ?4, 'mentions')",
                        params![format!("me_{ws}_{id}"), &ws, &id, &ent_id],
                    )?;
                    conn.execute(
                        "INSERT INTO memory_embeddings (id, workspace_id, embedding) VALUES (?1, ?2, X'0000803F')",
                        params![&id, &ws],
                    )?;
                    if with_768 {
                        conn.execute(
                            "INSERT INTO memory_embeddings_768 (id, workspace_id, embedding) VALUES (?1, ?2, X'0000803F')",
                            params![&id, &ws],
                        )?;
                    }
                    conn.execute(
                        "INSERT INTO memory_fts (id, path, content, code_tokens) VALUES (?1, ?2, ?3, '')",
                        params![&id, &path, &content],
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn index_counts(s: &SqliteMemoryStore, ws: &str, with_768: bool) -> (i64, i64, i64, i64) {
        let ws = ws.to_string();
        s.conn_provider
            .with_conn(&s.project_id, move |conn| {
                let q =
                    |sql: &str, p: &[&dyn rusqlite::ToSql]| conn.query_row(sql, p, |r| r.get(0));
                let e = q(
                    "SELECT COUNT(*) FROM memory_entities WHERE workspace_id = ?1",
                    &[&ws],
                )?;
                let v = q(
                    "SELECT COUNT(*) FROM memory_embeddings WHERE workspace_id = ?1",
                    &[&ws],
                )?;
                let v768 = if with_768 {
                    q(
                        "SELECT COUNT(*) FROM memory_embeddings_768 WHERE workspace_id = ?1",
                        &[&ws],
                    )?
                } else {
                    0
                };
                Ok((e, v, v768, q("SELECT COUNT(*) FROM memory_fts", &[])?))
            })
            .await
            .unwrap()
    }

    async fn fts_search_ids(store: &SqliteMemoryStore, ws: &str, term: &str) -> Vec<String> {
        let (ws, term) = (ws.to_string(), term.to_string());
        store
            .conn_provider
            .with_conn(&store.project_id, move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT f.id FROM memory_fts f \
                     JOIN memory_records m ON m.id = f.id \
                     WHERE f.memory_fts MATCH ?1 AND m.workspace_id = ?2",
                )?;
                let rows = stmt.query_map(params![term, ws], |r| r.get::<_, String>(0))?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap()
    }

    async fn sorted_ids(store: &SqliteMemoryStore, ws: &str) -> Vec<String> {
        let mut ids: Vec<String> = store
            .list(ws)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        ids.sort();
        ids
    }

    async fn get_id(store: &SqliteMemoryStore, ws: &str, key: &str) -> Option<String> {
        store.get(ws, key).await.unwrap().map(|r| r.id)
    }

    #[tokio::test]
    async fn test_sqlite_store_get_and_transactional_delete_persists_across_reopen() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("sqlite_store_reopen.db");
        let ws = "ws_repro";
        let store = open_test_store(&db_path).await;

        seed_memories(
            &store,
            ws,
            &[
                ("p_path", "notes/p_path.md", "alpha_token", None),
                ("c_path", "notes/c_path.md", "alpha_child", Some("p_path")),
                ("p_id", "notes/p_id.md", "beta_token", None),
                ("c_id", "notes/c_id.md", "beta_child", Some("p_id")),
                ("keep", "notes/keep.md", "gamma_token", None),
            ],
            false,
        )
        .await;

        // Seed a legacy hashed row (read-only fallback, never auto-migrated).
        let legacy_key = SqliteMemoryStore::row_key(ws, "legacy_logical_id");
        let legacy_insert = legacy_key.clone();
        store
            .conn_provider
            .with_conn(&store.project_id, move |conn| {
                conn.execute(
                    "INSERT INTO memory_records (id, workspace_id, path, content, metadata, embedding, created_at, updated_at, revision, primary_flag, level) \
                     VALUES (?1, ?2, 'notes/legacy.md', 'legacy delta_token', '{}', X'', ?3, ?3, 1, 1, 'raw')",
                    params![legacy_insert, ws, Timestamp::now().to_string()],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        assert_eq!(get_id(&store, ws, "p_id").await.as_deref(), Some("p_id"));
        assert_eq!(
            get_id(&store, ws, "notes/p_path.md").await.as_deref(),
            Some("p_path")
        );
        assert_eq!(
            get_id(&store, ws, "legacy_logical_id").await.as_deref(),
            Some(legacy_key.as_str())
        );
        assert!(store.delete(ws, "missing").await.unwrap().is_none());

        // Delete by path and by raw id; repeated deletes return Ok(None).
        assert_eq!(
            store
                .delete(ws, "notes/p_path.md")
                .await
                .unwrap()
                .unwrap()
                .id,
            "p_path"
        );
        assert!(store.delete(ws, "notes/p_path.md").await.unwrap().is_none());
        assert_eq!(store.delete(ws, "p_id").await.unwrap().unwrap().id, "p_id");
        assert!(store.delete(ws, "p_id").await.unwrap().is_none());

        let mut expected = vec!["keep".to_string(), legacy_key.clone()];
        expected.sort();
        let mut initial = Some(store);
        for _ in 0..2 {
            let s = match initial.take() {
                Some(s) => s,
                None => open_test_store(&db_path).await,
            };
            for gone in ["p_path", "c_path", "p_id", "c_id"] {
                assert!(get_id(&s, ws, gone).await.is_none());
            }
            assert_eq!(get_id(&s, ws, "keep").await.as_deref(), Some("keep"));
            assert_eq!(
                get_id(&s, ws, "legacy_logical_id").await.as_deref(),
                Some(legacy_key.as_str())
            );
            assert_eq!(sorted_ids(&s, ws).await, expected);
            assert!(s.search(ws, "alpha_token", None).await.unwrap().is_empty());
            assert!(s.search(ws, "beta_token", None).await.unwrap().is_empty());
            assert_eq!(s.search(ws, "gamma_token", None).await.unwrap().len(), 1);
            assert_eq!(index_counts(&s, ws, false).await, (1, 1, 0, 1));
        }
    }

    #[tokio::test]
    async fn test_sqlite_store_delete_many_transactional_with_optional_embeddings_768() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("sqlite_store_delete_many.db");
        let ws = "ws_bulk";
        let store = open_test_store(&db_path).await;

        seed_memories(
            &store,
            ws,
            &[
                ("p1", "bulk/p1.md", "bulk parent one", None),
                ("c1", "bulk/c1.md", "bulk child one", Some("p1")),
                ("p2", "bulk/p2.md", "bulk parent two", None),
                ("keep", "bulk/keep.md", "bulk survivor", None),
            ],
            true,
        )
        .await;

        assert_eq!(store.delete_many(ws, &[]).await.unwrap(), 0);
        let ids = vec!["p1".into(), "p2".into(), "missing".into()];
        assert_eq!(store.delete_many(ws, &ids).await.unwrap(), 2);
        drop(store);

        let reopened = open_test_store(&db_path).await;
        assert_eq!(sorted_ids(&reopened, ws).await, vec!["keep".to_string()]);
        assert_eq!(index_counts(&reopened, ws, true).await, (1, 1, 1, 1));
    }

    #[tokio::test]
    async fn test_sqlite_store_delete_many_preserves_other_workspace_fts_and_search() {
        let dir = tempdir().unwrap();
        let store = open_test_store(&dir.path().join("sqlite_store_cross_ws.db")).await;

        seed_memories(
            &store,
            "ws_a",
            &[("a_id", "a/doc.md", "alpha_only_token", None)],
            false,
        )
        .await;
        seed_memories(
            &store,
            "ws_b",
            &[("b_id", "b/doc.md", "bravo_only_token", None)],
            false,
        )
        .await;

        assert_eq!(
            store.delete_many("ws_a", &["b_id".into()]).await.unwrap(),
            0
        );
        assert_eq!(
            store
                .delete_many("ws_a", &["a_id".into(), "b_id".into()])
                .await
                .unwrap(),
            1
        );

        assert!(store.get("ws_a", "a_id").await.unwrap().is_none());
        assert!(fts_search_ids(&store, "ws_a", "alpha_only_token")
            .await
            .is_empty());

        assert_eq!(store.get("ws_b", "b_id").await.unwrap().unwrap().id, "b_id");
        assert_eq!(
            store
                .search("ws_b", "bravo_only_token", None)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            fts_search_ids(&store, "ws_b", "bravo_only_token").await,
            vec!["b_id".to_string()]
        );
        assert_eq!(index_counts(&store, "ws_b", false).await, (1, 1, 0, 1));
    }
}
