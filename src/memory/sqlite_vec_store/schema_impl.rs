//! SQLite vector store schema implementation
//!
//! Provides the implementation and data structures for this module's
//! responsibilities within the Xavier cognitive memory system.
use crate::domain::cycle_breaks::w30_09::SchemaInitializer;
use anyhow::{Context, Result};
use rusqlite::{params, Connection};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use super::{vector, VecSqliteMemoryStore};

pub static REINDEX_RUNNING: AtomicBool = AtomicBool::new(false);
pub static REINDEX_TOTAL: AtomicUsize = AtomicUsize::new(0);
pub static REINDEX_PROCESSED: AtomicUsize = AtomicUsize::new(0);
pub static REINDEX_SUCCESS: AtomicUsize = AtomicUsize::new(0);
pub static REINDEX_FAILED: AtomicUsize = AtomicUsize::new(0);

pub(crate) const REINDEX_COMPLETE_SQL: &str =
    "UPDATE memory_records SET embedding = ?1, updated_at = ?2, embedding_status = 'completed', embedding_attempts = 0 WHERE id = ?3 AND embedding_status IS NOT 'quarantined'";
pub(crate) const REINDEX_RETRY_SQL: &str =
    "UPDATE memory_records SET embedding_status = ?1, embedding_attempts = ?2, updated_at = ?3 WHERE id = ?4 AND embedding_status IS NOT 'quarantined'";

struct ReindexRunningGuard;

impl Drop for ReindexRunningGuard {
    fn drop(&mut self) {
        REINDEX_RUNNING.store(false, Ordering::SeqCst);
    }
}

impl SchemaInitializer for VecSqliteMemoryStore {
    fn init_schema(&self) -> Result<()> {
        // Never build a nested Tokio runtime via `block_in_place` inside a
        // running runtime: it panics on current-thread runtimes (incl. async
        // tests) and can stall the multi-thread scheduler. Run the async init
        // on a dedicated OS thread with its own runtime instead.
        if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::scope(|s| {
                s.spawn(|| {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(|e| {
                            anyhow::anyhow!("failed to create temporary runtime: {}", e)
                        })?;
                    rt.block_on(self.init_schema_async())
                })
                .join()
                .map_err(|_| anyhow::anyhow!("schema init thread panicked"))?
            })
        } else {
            let runtime = tokio::runtime::Runtime::new()
                .map_err(|e| anyhow::anyhow!("failed to create tokio runtime: {}", e))?;
            runtime.block_on(self.init_schema_async())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReindexAction {
    None,
    Invalidated(usize),
}

impl VecSqliteMemoryStore {
    /// Init schema async.
    pub async fn init_schema_async(&self) -> Result<()> {
        let project_id = self.project_id.clone();

        self.conn_provider
            .with_conn(&project_id, move |conn| {
                // Run unified migrations
                let mut manager = crate::storage::MigrationManager::new();
                manager.add_migration(crate::storage::migrations::MigrationV1InitialSchema);
                manager.add_migration(crate::storage::migrations::MigrationV2ColumnarIndices);
                manager.add_migration(crate::storage::migrations::MigrationV3UnifiedExtensions);
                manager.add_migration(crate::storage::migrations::MigrationV4UnifiedIsolation);
                manager.add_migration(crate::storage::migrations::MigrationV5SessionTokensId);
                manager.add_migration(crate::storage::migrations::MigrationV6RecoverySystem);
                manager.add_migration(crate::storage::migrations::MigrationV7EmbeddingModelMeta);
                manager.add_migration(crate::storage::migrations::MigrationV8EntityGraphSnapshots);
                manager.add_migration(crate::storage::migrations::MigrationV9EmbeddingStatus);
                manager.add_migration(crate::storage::migrations::MigrationV10Embeddings768);
                manager.add_migration(
                    crate::storage::migrations::MigrationV11CleanupMemorySymbolLinks,
                );
                manager.add_migration(crate::storage::migrations::MigrationV12MemoryTombstones);
                manager
                    .add_migration(crate::storage::migrations::MigrationV13VectorAndEntityIndexes);
                manager.add_migration(crate::storage::migrations::MigrationV14DedupNamespaceIndex);
                manager.run_migrations(conn)?;

                // Private-row encryption: clearance_level column + job tables.
                super::at_rest::ensure_private_encryption_schema(conn)?;

                // Run automatic vector migration
                Self::migrate_embeddings_on_startup(conn)?;

                Ok(())
            })
            .await?;

        // Retrieve the old model name from the database (if any) before the change
        let project_id_c = self.project_id.clone();
        let old_model = self
            .conn_provider
            .with_conn(&project_id_c, move |conn| {
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS embedding_model_meta (
                        key TEXT PRIMARY KEY,
                        value TEXT
                    );",
                )?;
                let mut stmt =
                    conn.prepare("SELECT value FROM embedding_model_meta WHERE key = 'active'")?;
                let mut rows = stmt.query([])?;
                if let Some(row) = rows.next()? {
                    let value: String = row.get(0)?;
                    Ok(value)
                } else {
                    Ok("<none>".to_string())
                }
            })
            .await
            .unwrap_or_else(|_| "<none>".to_string());

        // Get the active model name from the environment
        let active_model = crate::embedding::EmbedderConfig::from_env()
            .active_model_name()
            .unwrap_or_else(|| "noop".to_string());

        let embedder_ready = if old_model != active_model && active_model != "noop" {
            crate::embedding::build_embedder_from_env().await.is_ok()
        } else {
            false
        };

        let active_model_c = active_model.clone();
        let project_id_c2 = self.project_id.clone();
        let reindex_action = self
            .conn_provider
            .with_conn(&project_id_c2, move |conn| {
                let rt = tokio::runtime::Handle::current();
                rt.block_on(Self::check_and_handle_embedding_model_change(
                    conn,
                    &active_model_c,
                    embedder_ready,
                ))
            })
            .await?;

        if let ReindexAction::Invalidated(n) = reindex_action {
            tracing::warn!(
                "Embedding model changed from {} to {}: invalidated {} vectors. Run POST /memory/reindex to rebuild.",
                old_model,
                active_model,
                n
            );
            if n > 0 {
                let store_clone = self.clone();
                tokio::spawn(async move {
                    match store_clone.reindex_null_embeddings_background().await {
                        Ok(count) => {
                            tracing::info!(
                                "Background reindexing processed {} records successfully.",
                                count
                            );
                        }
                        Err(e) => {
                            tracing::error!("Background reindexing failed: {}", e);
                        }
                    }
                });
            }
        }

        Ok(())
    }

    /// Reindex null embeddings background.
    pub async fn reindex_null_embeddings_background(&self) -> Result<usize> {
        self.reindex_null_embeddings_background_with_limit(None)
            .await
    }

    /// Reindex null embeddings background with limit.
    pub async fn reindex_null_embeddings_background_with_limit(
        &self,
        limit: Option<usize>,
    ) -> Result<usize> {
        REINDEX_RUNNING.store(true, Ordering::SeqCst);
        let _guard = ReindexRunningGuard;

        let embedder = match crate::embedding::build_embedder_from_env().await {
            Ok(emb) => emb,
            Err(e) => {
                tracing::error!("Failed to build embedder for background reindexing: {}", e);
                return Err(anyhow::anyhow!("Embedder build failed: {}", e));
            }
        };

        let project_id_c = self.project_id.clone();
        let records = self.conn_provider
            .with_conn(&project_id_c, move |conn| {
                // Self-heal before selecting: rows written while the embedder was
                // unavailable have embedding NULL but a stale 'completed' status,
                // and the SELECT below skips anything not pending/retry/NULL. Without
                // this reconcile those rows are permanently invisible to reindexing.
                if let Err(e) = Self::reconcile_embedding_status_conn(conn) {
                    tracing::warn!("reindex: embedding_status reconcile failed: {}", e);
                }
                let sql = if let Some(lim) = limit {
                    format!(
                        "SELECT id, workspace_id, path, content, metadata, X'' AS embedding, created_at, updated_at, revision, primary_flag, parent_id, cluster_id, level, relation, revisions, encrypted_dek, content_iv, metadata_iv, embedding_status, embedding_attempts FROM memory_records WHERE embedding IS NULL AND (embedding_status IS NULL OR embedding_status = 'pending' OR embedding_status = 'retry') LIMIT {}",
                        lim
                    )
                } else {
                    "SELECT id, workspace_id, path, content, metadata, X'' AS embedding, created_at, updated_at, revision, primary_flag, parent_id, cluster_id, level, relation, revisions, encrypted_dek, content_iv, metadata_iv, embedding_status, embedding_attempts FROM memory_records WHERE embedding IS NULL AND (embedding_status IS NULL OR embedding_status = 'pending' OR embedding_status = 'retry')".to_string()
                };
                let mut stmt = conn.prepare(&sql)?;
                let mut rows = stmt.query([])?;
                let mut records = Vec::new();
                while let Some(row) = rows.next()? {
                    records.push(Self::deserialize_record(row)?);
                }
                Ok(records)
            })
            .await?;

        let mut decrypted_records = Vec::new();
        let local_only = crate::embedding::embedder_is_local_only();
        let mut private_ids = std::collections::HashSet::<String>::new();
        for mut record in records {
            // Sealed rows were private before decryption; so is every row of an
            // encrypting space.
            let sealed = self.crypto.is_some()
                || record.encrypted_dek.as_ref().is_some_and(|d| !d.is_empty());
            if let Err(e) = super::at_rest::decrypt_for(
                self.crypto.as_ref(),
                &mut record,
                self.record_key.as_ref(),
            ) {
                tracing::warn!(
                    "Failed to decrypt record {} during background reindexing: {}",
                    record.id,
                    e
                );
                continue;
            }
            let private =
                sealed || super::at_rest::is_private_record(&record.metadata, &record.path);
            if private && !local_only {
                tracing::warn!(
                    "reindex: record {} is private and the embedding provider is not local; left pending",
                    record.id
                );
                continue;
            }
            if private {
                private_ids.insert(record.id.clone());
            }
            decrypted_records.push(record);
        }
        // Private rows use an uncached, local-only embedder.
        let private_embedder = if private_ids.is_empty() {
            None
        } else {
            crate::embedding::build_private_embedder_from_env()
                .await
                .ok()
        };

        let total_records = decrypted_records.len();
        if total_records == 0 {
            return Ok(0);
        }

        REINDEX_TOTAL.store(total_records, Ordering::SeqCst);
        REINDEX_PROCESSED.store(0, Ordering::SeqCst);
        REINDEX_SUCCESS.store(0, Ordering::SeqCst);
        REINDEX_FAILED.store(0, Ordering::SeqCst);

        tracing::info!(
            "Starting background reindexing for {} records.",
            total_records
        );

        let batch_size = 100;
        let mut processed_count = 0;
        let mut success_count = 0;
        let mut fail_count = 0;

        for chunk in decrypted_records.chunks(batch_size) {
            let mut tasks = Vec::new();
            for record in chunk {
                let embedder = if private_ids.contains(&record.id) {
                    match &private_embedder {
                        Some(e) => Arc::clone(e),
                        None => continue,
                    }
                } else {
                    Arc::clone(&embedder)
                };
                let content = record.content.clone();
                let record_id = record.id.clone();
                tasks.push(async move {
                    let res: Result<Vec<f32>, crate::embedding::EmbeddingError> =
                        tokio::time::timeout(
                            std::time::Duration::from_secs(60),
                            embedder.encode(&content),
                        )
                        .await
                        .map_err(|_| {
                            crate::embedding::EmbeddingError::Network("timeout".to_string())
                        })
                        .and_then(|r| r);

                    match res {
                        Ok(emb) => Ok((record_id, emb)),
                        Err(e) => Err((record_id, format!("{}", e))),
                    }
                });
            }

            let results = futures_util::future::join_all(tasks).await;

            let project_id_c = self.project_id.clone();
            let chunk_vec: Vec<_> = chunk.to_vec();

            let (b_success, b_fail, committed_embeddings) = self.conn_provider
                .with_conn(&project_id_c, move |conn| {
                    let tx = conn.unchecked_transaction()?;
                    let mut s_cnt = 0;
                    let mut f_cnt = 0;
                    let mut updated_embeddings: Vec<(String, String, Vec<f32>)> = Vec::new();

                    for res in results {
                        match res {
                            Ok((record_id, embedding)) => {
                                let record_to_update =
                                    chunk_vec.iter().find(|r| r.id == record_id);
                                if let Some(record) = record_to_update {
                                    let workspace_id = &record.workspace_id;
                                    let qjl_enabled = {
                                        let threshold = Self::configured_qjl_threshold();
                                        let current_vectors: usize = tx
                                            .query_row(
                                                "SELECT COUNT(*) FROM memory_embeddings WHERE workspace_id = ?",
                                                params![workspace_id],
                                                |row| row.get(0),
                                            )
                                            .unwrap_or(0);
                                        current_vectors >= threshold
                                    };

                                    let embedding_blob = if qjl_enabled {
                                        vector::serialize_embedding_qjl(&embedding)
                                    } else {
                                        vector::serialize_embedding(&embedding)
                                    };

                                    let updated = tx.execute(
                                        REINDEX_COMPLETE_SQL,
                                        params![
                                            embedding_blob,
                                            jiff::Timestamp::now().to_string(),
                                            record_id.as_str()
                                        ],
                                    )?;
                                    if updated == 0 {
                                        tracing::debug!(
                                            record_id = %record_id,
                                            "reindex skipped quarantined or missing record"
                                        );
                                        continue;
                                    }

                                    tx.execute(
                                        "DELETE FROM memory_embeddings WHERE id = ?1",
                                        params![record_id.as_str()],
                                    )?;
                                    tx.execute(
                                        "DELETE FROM memory_embeddings_768 WHERE id = ?1",
                                        params![record_id.as_str()],
                                    )?;

                                    let embedding_json =
                                        serde_json::to_string(&embedding).unwrap_or_default();
                                    let table_name = if embedding.len() == 768 {
                                        "memory_embeddings_768"
                                    } else {
                                        "memory_embeddings"
                                    };
                                    let sql = format!(
                                        "INSERT INTO {}(id, workspace_id, embedding) VALUES (?1, ?2, vec_f32(?3))",
                                        table_name
                                    );
                                    let inserted = tx.execute(
                                        &sql,
                                        params![
                                            record_id.as_str(),
                                            workspace_id.as_str(),
                                            embedding_json
                                        ],
                                    )?;
                                    if inserted == 0 {
                                        tracing::error!(
                                            "vector table insert affected 0 rows for {}",
                                            record_id
                                        );
                                        f_cnt += 1;
                                    } else {
                                        s_cnt += 1;
                                        updated_embeddings.push((
                                            workspace_id.clone(),
                                            record_id,
                                            embedding,
                                        ));
                                    }
                                } else {
                                    tracing::error!("Record {} not found in chunk", record_id);
                                    f_cnt += 1;
                                }
                            }
                            Err((record_id, err_details)) => {
                                tracing::error!(
                                    "Failed to generate embedding for record {}: {}",
                                    record_id,
                                    err_details
                                );
                                // Read current attempts from DB (not from chunk_vec, which
                                // is the stale snapshot taken at the start of this
                                // reindex call). Using `embedding_attempts + 1` in SQL
                                // guarantees we always increment correctly even when
                                // a previous reindex call already updated the count.
                                let new_attempts: u32 = tx
                                    .query_row(
                                        "SELECT embedding_attempts FROM memory_records WHERE id = ?1",
                                        params![record_id.as_str()],
                                        |row| Ok(row.get::<_, Option<u32>>(0).ok().flatten().unwrap_or(0)),
                                    )
                                    .unwrap_or(0)
                                    + 1;
                                let new_status = if new_attempts >= 5 { "failed" } else { "retry" };

                                tx.execute(
                                    REINDEX_RETRY_SQL,
                                    params![
                                        new_status,
                                        new_attempts,
                                        jiff::Timestamp::now().to_string(),
                                        record_id.as_str()
                                    ],
                                )?;
                                f_cnt += 1;
                            }
                        }
                    }

                    tx.commit()?;
                    Ok((s_cnt, f_cnt, updated_embeddings))
                })
                .await
                .unwrap_or_else(|e| {
                    tracing::error!("Failed batch transaction for reindexing chunk: {}", e);
                    (0, chunk.len(), Vec::new())
                });

            if self.mutation_tx.receiver_count() > 0 {
                for (workspace_id, id, embedding) in committed_embeddings {
                    self.emit_mutation(
                        crate::memory::store::StoreMutationEvent::EmbeddingUpdated {
                            workspace_id,
                            id,
                            embedding,
                        },
                    );
                }
            }

            success_count += b_success;
            fail_count += b_fail;

            processed_count += chunk.len();
            REINDEX_PROCESSED.store(processed_count, Ordering::SeqCst);
            REINDEX_SUCCESS.store(success_count, Ordering::SeqCst);
            REINDEX_FAILED.store(fail_count, Ordering::SeqCst);

            let prev_hundred = (processed_count - chunk.len()) / 100;
            let curr_hundred = processed_count / 100;
            if curr_hundred > prev_hundred || processed_count == total_records {
                tracing::info!(
                    "Reindexación en background: {}/{} registros procesados.",
                    processed_count,
                    total_records
                );
            }
        }

        if fail_count > 0 {
            tracing::warn!(
                "Background reindexing completed with errors. Success: {}, Failed: {}",
                success_count,
                fail_count
            );
        } else {
            tracing::info!(
                "Background reindexing completed successfully. Reindexed {} records.",
                success_count
            );
        }

        Ok(success_count)
    }

    /// Check and handle embedding model change.
    pub async fn check_and_handle_embedding_model_change(
        conn: &Connection,
        active_model: &str,
        embedder_ready: bool,
    ) -> Result<ReindexAction> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS embedding_model_meta (
                key TEXT PRIMARY KEY,
                value TEXT
            );",
        )?;
        let old_model: Option<String> = {
            let mut stmt =
                conn.prepare("SELECT value FROM embedding_model_meta WHERE key = 'active'")?;
            let mut rows = stmt.query([])?;
            if let Some(row) = rows.next()? {
                Some(row.get(0)?)
            } else {
                None
            }
        };

        if old_model.as_deref() != Some(active_model) {
            if active_model == "noop" || !embedder_ready {
                tracing::warn!(
                    "Embedding model changed to {}, but embedder is not ready/noop. Keeping existing vectors.",
                    active_model
                );
                return Ok(ReindexAction::None);
            }

            let tx = rusqlite::Transaction::new_unchecked(
                conn,
                rusqlite::TransactionBehavior::Immediate,
            )?;
            let n_rows = tx.execute(
                "UPDATE memory_records SET embedding = NULL WHERE embedding IS NOT NULL",
                [],
            )?;
            tx.execute("DELETE FROM memory_embeddings", [])?;
            tx.execute("DELETE FROM memory_embeddings_768", [])?;
            tx.execute(
                "INSERT OR REPLACE INTO embedding_model_meta (key, value) VALUES ('active', ?1)",
                params![active_model],
            )?;
            tx.commit()?;
            Ok(ReindexAction::Invalidated(n_rows))
        } else {
            Ok(ReindexAction::None)
        }
    }

    fn migrate_embeddings_on_startup(conn: &Connection) -> Result<()> {
        // 1. O(1) existence check instead of scanning both vector tables with COUNT(*).
        let has_vectors: i64 = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM memory_embeddings LIMIT 1) OR EXISTS(SELECT 1 FROM memory_embeddings_768 LIMIT 1)",
                (),
                |row| row.get(0),
            )
            .context("startup embedding migration: failed to check vector tables")?;

        if has_vectors > 0 {
            return Ok(());
        }

        // 2. Batch all legacy embedding migrations inside one transaction.
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
        let mut migrated = 0usize;
        {
            let mut select_stmt = tx
                .prepare(
                    "SELECT id, workspace_id, embedding FROM memory_records WHERE embedding IS NOT NULL",
                )
                .context("startup embedding migration: failed to prepare memory_records select")?;
            let mut insert_default = tx.prepare(
                "INSERT OR REPLACE INTO memory_embeddings (id, workspace_id, embedding) VALUES (?1, ?2, ?3)",
            )?;
            let mut insert_768 = tx.prepare(
                "INSERT OR REPLACE INTO memory_embeddings_768 (id, workspace_id, embedding) VALUES (?1, ?2, ?3)",
            )?;
            let mut select_rows = select_stmt
                .query(())
                .context("startup embedding migration: failed to query memory_records")?;

            while let Some(row) = select_rows.next()? {
                let id: String = row.get(0)?;
                let workspace_id: String = row.get(1)?;
                let embedding_blob: Vec<u8> = row.get(2)?;

                let floats = vector::deserialize_embedding(&embedding_blob);
                if floats.is_empty() {
                    continue;
                }

                let native_vec_blob = vector::serialize_embedding(&floats);
                if floats.len() == 768 {
                    insert_768.execute(params![id, workspace_id, native_vec_blob])?;
                } else {
                    insert_default.execute(params![id, workspace_id, native_vec_blob])?;
                }
                migrated += 1;
            }
        }
        tx.commit()?;

        if migrated > 0 {
            tracing::info!(
                "Migración automática de libSQL completada: {} embeddings transferidos con éxito.",
                migrated
            );
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use serial_test::serial;

    fn setup_test_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        // Create mock tables matching the schema needed for our tests
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS memory_records (
                id TEXT PRIMARY KEY,
                embedding BLOB
            );
            CREATE TABLE IF NOT EXISTS memory_embeddings (
                id TEXT PRIMARY KEY,
                workspace_id TEXT,
                embedding BLOB
            );
            CREATE TABLE IF NOT EXISTS memory_embeddings_768 (
                id TEXT PRIMARY KEY,
                workspace_id TEXT,
                embedding BLOB
            );
            CREATE TABLE IF NOT EXISTS embedding_model_meta (
                key TEXT PRIMARY KEY,
                value TEXT
            );",
        )
        .unwrap();
        conn
    }

    #[tokio::test]
    async fn test_model_change_first_time() {
        let conn = setup_test_db();

        // Insert a record with an embedding to check invalidation
        conn.execute(
            "INSERT INTO memory_records (id, embedding) VALUES ('mem_1', X'1234')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO memory_embeddings (id, workspace_id, embedding) VALUES ('mem_1', 'ws_1', X'5678')",
            []
        ).unwrap();

        // Since it's the first time, no 'active' key exists in embedding_model_meta
        let action = VecSqliteMemoryStore::check_and_handle_embedding_model_change(
            &conn,
            "test-model",
            true,
        )
        .await
        .unwrap();

        assert_eq!(action, ReindexAction::Invalidated(1));

        // Check that embedding is now NULL
        let embedding: Option<Vec<u8>> = conn
            .query_row(
                "SELECT embedding FROM memory_records WHERE id = 'mem_1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(embedding.is_none());

        // Check that memory_embeddings was cleared
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM memory_embeddings", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);

        // Check that model was saved as active
        let saved_model: String = conn
            .query_row(
                "SELECT value FROM embedding_model_meta WHERE key = 'active'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(saved_model, "test-model");
    }

    #[tokio::test]
    async fn test_model_change_same_model() {
        let conn = setup_test_db();

        // Pre-save the model
        conn.execute(
            "INSERT INTO embedding_model_meta (key, value) VALUES ('active', 'test-model')",
            [],
        )
        .unwrap();

        // Insert a record with an embedding
        conn.execute(
            "INSERT INTO memory_records (id, embedding) VALUES ('mem_1', X'1234')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO memory_embeddings (id, workspace_id, embedding) VALUES ('mem_1', 'ws_1', X'5678')",
            []
        ).unwrap();

        // Same model, should return ReindexAction::None
        let action = VecSqliteMemoryStore::check_and_handle_embedding_model_change(
            &conn,
            "test-model",
            true,
        )
        .await
        .unwrap();

        assert_eq!(action, ReindexAction::None);

        // Check that embedding was NOT nullified
        let embedding: Option<Vec<u8>> = conn
            .query_row(
                "SELECT embedding FROM memory_records WHERE id = 'mem_1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(embedding.is_some());

        // Check that memory_embeddings was NOT cleared
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM memory_embeddings", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn test_model_change_different_model() {
        let conn = setup_test_db();

        // Pre-save an old model name
        conn.execute(
            "INSERT INTO embedding_model_meta (key, value) VALUES ('active', 'old-model')",
            [],
        )
        .unwrap();

        // Insert a record with an embedding
        conn.execute(
            "INSERT INTO memory_records (id, embedding) VALUES ('mem_1', X'1234')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO memory_embeddings (id, workspace_id, embedding) VALUES ('mem_1', 'ws_1', X'5678')",
            []
        ).unwrap();

        // Different model, should invalidate and return Invalidated(1)
        let action = VecSqliteMemoryStore::check_and_handle_embedding_model_change(
            &conn,
            "test-model",
            true,
        )
        .await
        .unwrap();

        assert_eq!(action, ReindexAction::Invalidated(1));

        // Check that embedding is now NULL
        let embedding: Option<Vec<u8>> = conn
            .query_row(
                "SELECT embedding FROM memory_records WHERE id = 'mem_1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(embedding.is_none());

        // Check that memory_embeddings was cleared
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM memory_embeddings", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);

        // Check that the new model was saved
        let saved_model: String = conn
            .query_row(
                "SELECT value FROM embedding_model_meta WHERE key = 'active'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(saved_model, "test-model");
    }

    #[tokio::test]
    #[serial]
    #[allow(clippy::await_holding_lock)]
    async fn test_reindex_null_embeddings_background() {
        use crate::memory::store::MemoryStore;
        let _temp_env = crate::settings::tests::TempEnv::new();

        // Clear any stale embedding env vars from previous tests
        // NOTE: XAVIER_EMBEDDER must be cleared too — other tests (e.g. qmd offline)
        // set it to "disabled" which causes build_embedder_from_env() to return NoopEmbedder
        for key in &[
            "XAVIER_EMBEDDING_PROVIDER_MODE",
            "XAVIER_EMBEDDING_URL",
            "OPENAI_API_KEY",
            "XAVIER_EMBEDDING_MODEL",
            "XAVIER_EMBEDDER",
            "XAVIER_EMBEDDING_LOCAL_URL",
        ] {
            std::env::remove_var(key);
        }
        std::env::set_var("XAVIER_EMBEDDER", "disabled");

        // Setup a mock API server using mockito
        let mut server = mockito::Server::new_async().await;
        let mock_url = server.url();

        // Create a temporary database using VecSqliteMemoryStore
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("test_reindex.db");
        let config = crate::memory::sqlite_vec_store::VecSqliteStoreConfig {
            path: db_path,
            embedding_dimensions: 3,
        };

        let store = VecSqliteMemoryStore::new(config).await.unwrap();

        // Insert a record with NULL embedding (no env vars set yet → no auto-embedding)
        let record = crate::memory::store::MemoryRecord {
            id: "test_mem_1".to_string(),
            workspace_id: "test_ws_1".to_string(),
            path: "test/path".to_string(),
            content: "Hello world".to_string(),
            metadata: serde_json::json!({}),
            embedding: vec![],
            created_at: jiff::Timestamp::now(),
            updated_at: jiff::Timestamp::now(),
            ..Default::default()
        };

        store.put(record).await.unwrap();

        // Now set env vars and mock for the reindex step
        std::env::remove_var("XAVIER_EMBEDDER");
        std::env::set_var("XAVIER_EMBEDDING_PROVIDER_MODE", "cloud");
        std::env::set_var(
            "XAVIER_EMBEDDING_URL",
            format!("{}/v1/embeddings", mock_url),
        );
        std::env::set_var("OPENAI_API_KEY", "test-api-key");
        std::env::set_var("XAVIER_EMBEDDING_MODEL", "test-model");

        // Mock the embedding API response
        let _mock = server
            .mock("POST", "/v1/embeddings")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "data": [
                    {
                        "embedding": [0.1, 0.2, 0.3]
                    }
                ]
            }"#,
            )
            .create_async()
            .await;

        // Manually update to set embedding = NULL in the DB to simulate model change invalidation
        store.conn_provider
            .with_conn(&store.project_id, |conn| {
                conn.execute(
                    "UPDATE memory_records SET embedding = NULL, embedding_status = 'pending', embedding_attempts = 0",
                    [],
                )
                .unwrap();
                conn.execute("DELETE FROM memory_embeddings", []).unwrap();
                Ok(())
            })
            .await
            .unwrap();

        // Verify that embedding is NULL before background reindexing
        let is_null = store
            .conn_provider
            .with_conn(&store.project_id, |conn| {
                let embedding: Option<Vec<u8>> = conn
                    .query_row(
                        "SELECT embedding FROM memory_records WHERE id = 'test_mem_1'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                Ok(embedding.is_none())
            })
            .await
            .unwrap();
        assert!(is_null);

        // Re-assert env vars right before reindex
        std::env::set_var("XAVIER_EMBEDDING_PROVIDER_MODE", "cloud");
        std::env::set_var(
            "XAVIER_EMBEDDING_URL",
            format!("{}/v1/embeddings", server.url()),
        );
        std::env::set_var("OPENAI_API_KEY", "test-api-key");
        std::env::set_var("XAVIER_EMBEDDING_MODEL", "test-model");

        // Run the background reindexing
        let reindex_result = store.reindex_null_embeddings_background().await;
        if let Err(ref e) = reindex_result {
            panic!("reindex failed: {}", e);
        }
        let success_count = reindex_result.unwrap();
        assert_eq!(
            success_count, 1,
            "Expected exactly 1 record to be successfully reindexed"
        );

        // Verify that embedding was successfully updated
        let (updated_embedding, has_vector_row) = store
            .conn_provider
            .with_conn(&store.project_id, |conn| {
                let embedding_blob: Option<Vec<u8>> = conn
                    .query_row(
                        "SELECT embedding FROM memory_records WHERE id = 'test_mem_1'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();

                let count: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM memory_embeddings WHERE id = 'test_mem_1'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();

                Ok((embedding_blob, count > 0))
            })
            .await
            .unwrap();

        assert!(updated_embedding.is_some());
        assert!(has_vector_row);

        // Check if the deserialized embedding has the correct values
        let floats = vector::deserialize_embedding(&updated_embedding.unwrap());
        assert_eq!(floats, vec![0.1f32, 0.2f32, 0.3f32]);

        // Cleanup env vars
        std::env::remove_var("XAVIER_EMBEDDING_PROVIDER_MODE");
        std::env::remove_var("XAVIER_EMBEDDING_URL");
        std::env::remove_var("OPENAI_API_KEY");
        std::env::remove_var("XAVIER_EMBEDDING_MODEL");
    }

    #[tokio::test]
    #[serial]
    #[allow(clippy::await_holding_lock)]
    async fn test_reindex_null_embeddings_background_with_limit_batches() {
        use crate::memory::store::MemoryStore;
        let _temp_env = crate::settings::tests::TempEnv::new();

        for key in &[
            "XAVIER_EMBEDDING_PROVIDER_MODE",
            "XAVIER_EMBEDDING_URL",
            "OPENAI_API_KEY",
            "XAVIER_EMBEDDING_MODEL",
            "XAVIER_EMBEDDER",
            "XAVIER_EMBEDDING_LOCAL_URL",
        ] {
            std::env::remove_var(key);
        }
        std::env::set_var("XAVIER_EMBEDDER", "disabled");

        let mut server = mockito::Server::new_async().await;
        let mock_url = server.url();

        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("test_reindex_limit.db");
        let config = crate::memory::sqlite_vec_store::VecSqliteStoreConfig {
            path: db_path,
            embedding_dimensions: 3,
        };

        let store = VecSqliteMemoryStore::new(config).await.unwrap();

        // Insert 5 records with NULL embedding
        for i in 1..=5 {
            let record = crate::memory::store::MemoryRecord {
                id: format!("test_batch_mem_{}", i),
                workspace_id: "test_ws_1".to_string(),
                path: format!("test/path/{}", i),
                content: format!("Content number {}", i),
                metadata: serde_json::json!({}),
                embedding: vec![],
                created_at: jiff::Timestamp::now(),
                updated_at: jiff::Timestamp::now(),
                ..Default::default()
            };
            store.put(record).await.unwrap();
        }

        std::env::remove_var("XAVIER_EMBEDDER");
        std::env::set_var("XAVIER_EMBEDDING_PROVIDER_MODE", "cloud");
        std::env::set_var(
            "XAVIER_EMBEDDING_URL",
            format!("{}/v1/embeddings", mock_url),
        );
        std::env::set_var("OPENAI_API_KEY", "test-api-key");
        std::env::set_var("XAVIER_EMBEDDING_MODEL", "test-model");

        let _mock = server
            .mock("POST", "/v1/embeddings")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "data": [
                    {
                        "embedding": [0.1, 0.2, 0.3]
                    }
                ]
            }"#,
            )
            .expect_at_least(5)
            .create_async()
            .await;

        // Force embeddings to NULL
        store.conn_provider
            .with_conn(&store.project_id, |conn| {
                conn.execute(
                    "UPDATE memory_records SET embedding = NULL, embedding_status = 'pending', embedding_attempts = 0",
                    [],
                )
                .unwrap();
                conn.execute("DELETE FROM memory_embeddings", []).unwrap();
                Ok(())
            })
            .await
            .unwrap();

        // Batch 1: process 2 records
        let res1 = store
            .reindex_null_embeddings_background_with_limit(Some(2))
            .await
            .unwrap();
        assert_eq!(res1, 2);

        // Batch 2: process next 2 records
        let res2 = store
            .reindex_null_embeddings_background_with_limit(Some(2))
            .await
            .unwrap();
        assert_eq!(res2, 2);

        // Batch 3: process remaining 1 record
        let res3 = store
            .reindex_null_embeddings_background_with_limit(Some(2))
            .await
            .unwrap();
        assert_eq!(res3, 1);

        // Batch 4: no more records left
        let res4 = store
            .reindex_null_embeddings_background_with_limit(Some(2))
            .await
            .unwrap();
        assert_eq!(res4, 0);

        std::env::remove_var("XAVIER_EMBEDDING_PROVIDER_MODE");
        std::env::remove_var("XAVIER_EMBEDDING_URL");
        std::env::remove_var("OPENAI_API_KEY");
        std::env::remove_var("XAVIER_EMBEDDING_MODEL");
    }

    #[tokio::test]
    #[serial]
    #[allow(clippy::await_holding_lock)]
    async fn test_reindex_self_heals_stale_completed_rows_without_embedding() {
        use crate::memory::store::MemoryStore;
        let _temp_env = crate::settings::tests::TempEnv::new();

        for key in &[
            "XAVIER_EMBEDDING_PROVIDER_MODE",
            "XAVIER_EMBEDDING_URL",
            "OPENAI_API_KEY",
            "XAVIER_EMBEDDING_MODEL",
            "XAVIER_EMBEDDER",
            "XAVIER_EMBEDDING_LOCAL_URL",
        ] {
            std::env::remove_var(key);
        }
        std::env::set_var("XAVIER_EMBEDDER", "disabled");

        let mut server = mockito::Server::new_async().await;
        let mock_url = server.url();

        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("test_reindex_self_heal.db");
        let config = crate::memory::sqlite_vec_store::VecSqliteStoreConfig {
            path: db_path,
            embedding_dimensions: 3,
        };

        let store = VecSqliteMemoryStore::new(config).await.unwrap();

        for i in 1..=3 {
            let record = crate::memory::store::MemoryRecord {
                id: format!("test_stale_mem_{}", i),
                workspace_id: "test_ws_stale".to_string(),
                path: format!("test/stale/{}", i),
                content: format!("Stale content {}", i),
                metadata: serde_json::json!({}),
                embedding: vec![],
                created_at: jiff::Timestamp::now(),
                updated_at: jiff::Timestamp::now(),
                ..Default::default()
            };
            store.put(record).await.unwrap();
        }

        std::env::remove_var("XAVIER_EMBEDDER");
        std::env::set_var("XAVIER_EMBEDDING_PROVIDER_MODE", "cloud");
        std::env::set_var(
            "XAVIER_EMBEDDING_URL",
            format!("{}/v1/embeddings", mock_url),
        );
        std::env::set_var("OPENAI_API_KEY", "test-api-key");
        std::env::set_var("XAVIER_EMBEDDING_MODEL", "test-model");

        let _mock = server
            .mock("POST", "/v1/embeddings")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"
                {
                "data": [
                    {
                        "embedding": [0.1, 0.2, 0.3]
                    }
                ]
            }"#,
            )
            .expect_at_least(3)
            .create_async()
            .await;

        // Reproduce the production state that made reindexing a silent no-op:
        // rows written while the embedder was unavailable keep embedding = NULL
        // but were stamped 'completed', so the SELECT (pending/retry/NULL) missed
        // them and the run reported "Success count: 0".
        store
            .conn_provider
            .with_conn(&store.project_id, |conn| {
                conn.execute(
                    "UPDATE memory_records SET embedding = NULL, embedding_status = 'completed', embedding_attempts = 0",
                    [],
                )
                .unwrap();
                conn.execute("DELETE FROM memory_embeddings_768", [])
                    .unwrap();
                conn.execute("DELETE FROM memory_embeddings", []).unwrap();
                Ok(())
            })
            .await
            .unwrap();

        let reindexed = store
            .reindex_null_embeddings_background_with_limit(Some(10))
            .await
            .unwrap();
        assert_eq!(
            reindexed, 3,
            "stale 'completed' rows with no embedding must be re-embedded"
        );

        let statuses: Vec<(String, String)> = store
            .conn_provider
            .with_conn(&store.project_id, |conn| {
                let mut stmt =
                    conn.prepare("SELECT id, embedding_status FROM memory_records ORDER BY id")?;
                let rows = stmt
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await
            .unwrap();
        assert_eq!(statuses.len(), 3);
        assert!(statuses.iter().all(|(_, s)| s == "completed"));

        std::env::remove_var("XAVIER_EMBEDDING_PROVIDER_MODE");
        std::env::remove_var("XAVIER_EMBEDDING_URL");
        std::env::remove_var("OPENAI_API_KEY");
        std::env::remove_var("XAVIER_EMBEDDING_MODEL");
    }

    #[tokio::test]
    #[serial]
    #[allow(clippy::await_holding_lock)]
    async fn test_reindex_null_embeddings_background_with_errors() {
        use crate::memory::store::MemoryStore;
        let _temp_env = crate::settings::tests::TempEnv::new();

        for key in &[
            "XAVIER_EMBEDDING_PROVIDER_MODE",
            "XAVIER_EMBEDDING_URL",
            "OPENAI_API_KEY",
            "XAVIER_EMBEDDING_MODEL",
            "XAVIER_EMBEDDER",
            "XAVIER_EMBEDDING_LOCAL_URL",
        ] {
            std::env::remove_var(key);
        }

        let mut server = mockito::Server::new_async().await;
        let mock_url = server.url();

        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("test_reindex_err.db");
        let config = crate::memory::sqlite_vec_store::VecSqliteStoreConfig {
            path: db_path,
            embedding_dimensions: 3,
        };

        let store = VecSqliteMemoryStore::new(config).await.unwrap();

        std::env::set_var("XAVIER_EMBEDDER", "disabled");

        let record = crate::memory::store::MemoryRecord {
            id: "test_mem_err_1".to_string(),
            workspace_id: "test_ws_1".to_string(),
            path: "test/path".to_string(),
            content: "Hello world".to_string(),
            metadata: serde_json::json!({}),
            embedding: vec![],
            created_at: jiff::Timestamp::now(),
            updated_at: jiff::Timestamp::now(),
            ..Default::default()
        };

        store.put(record).await.unwrap();

        std::env::remove_var("XAVIER_EMBEDDER");
        std::env::set_var("XAVIER_EMBEDDING_PROVIDER_MODE", "cloud");
        std::env::set_var(
            "XAVIER_EMBEDDING_URL",
            format!("{}/v1/embeddings", mock_url),
        );
        std::env::set_var("OPENAI_API_KEY", "test-api-key");
        std::env::set_var("XAVIER_EMBEDDING_MODEL", "test-model");

        // Mock a 500 error from embedding endpoint to trigger failure
        let _mock = server
            .mock("POST", "/v1/embeddings")
            .with_status(500)
            .create_async()
            .await;

        store.conn_provider
            .with_conn(&store.project_id, |conn| {
                conn.execute(
                    "UPDATE memory_records SET embedding = NULL, embedding_status = 'pending', embedding_attempts = 0",
                    [],
                )
                .unwrap();
                conn.execute("DELETE FROM memory_embeddings", []).unwrap();
                Ok(())
            })
            .await
            .unwrap();

        let reindex_result = store.reindex_null_embeddings_background().await;
        let success_count = reindex_result.unwrap();
        assert_eq!(
            success_count, 0,
            "Expected 0 records to be successfully reindexed on API error"
        );

        // Verify that embedding_attempts was incremented and status set to 'retry'
        let (status, attempts): (String, u32) = store.conn_provider
            .with_conn(&store.project_id, |conn| {
                let row = conn.query_row(
                    "SELECT embedding_status, embedding_attempts FROM memory_records WHERE id = 'test_mem_err_1'",
                    [],
                    |r| Ok((r.get::<_, Option<String>>(0)?.unwrap_or_default(), r.get::<_, Option<u32>>(1)?.unwrap_or(0))),
                ).unwrap();
                Ok(row)
            })
            .await
            .unwrap();

        assert_eq!(status, "retry");
        assert_eq!(attempts, 1);

        std::env::remove_var("XAVIER_EMBEDDING_PROVIDER_MODE");
        std::env::remove_var("XAVIER_EMBEDDING_URL");
        std::env::remove_var("OPENAI_API_KEY");
        std::env::remove_var("XAVIER_EMBEDDING_MODEL");
    }

    #[tokio::test]
    #[serial]
    #[allow(clippy::await_holding_lock)]
    async fn test_dead_letter_isolation_after_max_attempts() {
        use crate::memory::store::MemoryStore;
        let _temp_env = crate::settings::tests::TempEnv::new();

        for key in &[
            "XAVIER_EMBEDDING_PROVIDER_MODE",
            "XAVIER_EMBEDDING_URL",
            "OPENAI_API_KEY",
            "XAVIER_EMBEDDING_MODEL",
            "XAVIER_EMBEDDER",
            "XAVIER_EMBEDDING_LOCAL_URL",
        ] {
            std::env::remove_var(key);
        }

        let mut server = mockito::Server::new_async().await;
        let mock_url = server.url();

        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("test_dead_letter.db");
        let config = crate::memory::sqlite_vec_store::VecSqliteStoreConfig {
            path: db_path,
            embedding_dimensions: 3,
        };

        let store = VecSqliteMemoryStore::new(config).await.unwrap();

        let record = crate::memory::store::MemoryRecord {
            id: "test_dead_letter_1".to_string(),
            workspace_id: "test_ws_1".to_string(),
            path: "test/dead_letter".to_string(),
            content: "Dead letter content".to_string(),
            metadata: serde_json::json!({}),
            embedding: vec![],
            created_at: jiff::Timestamp::now(),
            updated_at: jiff::Timestamp::now(),
            ..Default::default()
        };

        store.put(record).await.unwrap();

        std::env::set_var("XAVIER_EMBEDDING_PROVIDER_MODE", "cloud");
        std::env::set_var(
            "XAVIER_EMBEDDING_URL",
            format!("{}/v1/embeddings", mock_url),
        );
        std::env::set_var("OPENAI_API_KEY", "test-api-key");
        std::env::set_var("XAVIER_EMBEDDING_MODEL", "test-model");

        let _mock = server
            .mock("POST", "/v1/embeddings")
            .with_status(500)
            .expect(5)
            .create_async()
            .await;

        store.conn_provider
            .with_conn(&store.project_id, |conn| {
                conn.execute(
                    "UPDATE memory_records SET embedding = NULL, embedding_status = 'pending', embedding_attempts = 0",
                    [],
                )
                .unwrap();
                conn.execute("DELETE FROM memory_embeddings", []).unwrap();
                Ok(())
            })
            .await
            .unwrap();

        // Run 5 attempts to reach dead-letter 'failed' status
        for _ in 0..5 {
            let _ = store.reindex_null_embeddings_background().await;
        }

        let (status, attempts): (String, u32) = store.conn_provider
            .with_conn(&store.project_id, |conn| {
                let row = conn.query_row(
                    "SELECT embedding_status, embedding_attempts FROM memory_records WHERE id = 'test_dead_letter_1'",
                    [],
                    |r| Ok((r.get::<_, Option<String>>(0)?.unwrap_or_default(), r.get::<_, Option<u32>>(1)?.unwrap_or(0))),
                ).unwrap();
                Ok(row)
            })
            .await
            .unwrap();

        assert_eq!(status, "failed");
        assert_eq!(attempts, 5);

        // 6th run should not attempt to reindex the failed record
        let reindex_result = store.reindex_null_embeddings_background().await.unwrap();
        assert_eq!(
            reindex_result, 0,
            "Failed record must be skipped on subsequent reindex ticks"
        );

        std::env::remove_var("XAVIER_EMBEDDING_PROVIDER_MODE");
        std::env::remove_var("XAVIER_EMBEDDING_URL");
        std::env::remove_var("OPENAI_API_KEY");
        std::env::remove_var("XAVIER_EMBEDDING_MODEL");
    }

    #[tokio::test]
    async fn test_is_superset() {
        use crate::memory::sqlite_vec_store::store_impl::is_superset;
        assert!(is_superset("hello world", "hello"));
        assert!(is_superset("hello", "hello"));
        assert!(is_superset("hello", ""));
        assert!(is_superset("", ""));
        assert!(!is_superset("hello", "world"));
        assert!(!is_superset("", "hello"));
        assert!(!is_superset("abc", "bcd"));
    }

    #[tokio::test]
    async fn test_superset_merges_revisions() {
        use crate::memory::store::MemoryStore;
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("test_superset.db");
        let config = crate::memory::sqlite_vec_store::VecSqliteStoreConfig {
            path: db_path,
            embedding_dimensions: 3,
        };
        let store = VecSqliteMemoryStore::new(config).await.unwrap();

        store
            .set_dedup_settings(crate::settings::types::DedupSettings {
                enabled: true,
                threshold: 0.90,
                scope: crate::settings::types::DedupScope::PathExact,
                max_revisions: 5,
            })
            .await;

        let rec = crate::memory::store::MemoryRecord {
            id: "test_rec".to_string(),
            workspace_id: "test_ws".to_string(),
            path: "test/path".to_string(),
            content: "Initial content".to_string(),
            embedding: vec![0.1, 0.2, 0.3],
            created_at: jiff::Timestamp::now(),
            updated_at: jiff::Timestamp::now(),
            revisions: vec![crate::memory::store::MemoryRevision {
                revision: 1,
                recorded_at: jiff::Timestamp::now(),
                path: "test/path".to_string(),
                content: "Initial content".to_string(),
                metadata: serde_json::json!({}),
            }],
            ..Default::default()
        };
        store.put(rec.clone()).await.unwrap();

        let mut current_content = "Initial content".to_string();
        for i in 1..=10 {
            current_content = format!("{} and more {}", current_content, i);
            let merge_rec = crate::memory::store::MemoryRecord {
                id: format!("merge_{}", i),
                workspace_id: "test_ws".to_string(),
                path: "test/path".to_string(),
                content: current_content.clone(),
                embedding: vec![0.1, 0.2, 0.3],
                metadata: serde_json::json!({ "dedup": true }),
                ..Default::default()
            };
            store.put(merge_rec).await.unwrap();
        }

        let fetched = store.get("test_ws", "test/path").await.unwrap().unwrap();
        assert_eq!(
            fetched.revisions.len(),
            1,
            "Revisions count must remain exactly 1"
        );
        assert_eq!(fetched.content, current_content);
    }

    #[tokio::test]
    async fn test_different_merges_revisions_cap() {
        use crate::memory::store::MemoryStore;
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("test_different.db");
        let config = crate::memory::sqlite_vec_store::VecSqliteStoreConfig {
            path: db_path,
            embedding_dimensions: 3,
        };
        let store = VecSqliteMemoryStore::new(config).await.unwrap();

        store
            .set_dedup_settings(crate::settings::types::DedupSettings {
                enabled: true,
                threshold: 0.90,
                scope: crate::settings::types::DedupScope::PathExact,
                max_revisions: 5,
            })
            .await;

        let rec = crate::memory::store::MemoryRecord {
            id: "test_rec".to_string(),
            workspace_id: "test_ws".to_string(),
            path: "test/path".to_string(),
            content: "Initial content".to_string(),
            embedding: vec![0.1, 0.2, 0.3],
            created_at: jiff::Timestamp::now(),
            updated_at: jiff::Timestamp::now(),
            ..Default::default()
        };
        store.put(rec).await.unwrap();

        for i in 1..=10 {
            let merge_rec = crate::memory::store::MemoryRecord {
                id: format!("merge_{}", i),
                workspace_id: "test_ws".to_string(),
                path: "test/path".to_string(),
                content: format!("Completely different content {}", i),
                embedding: vec![0.1, 0.2, 0.3],
                metadata: serde_json::json!({ "dedup": true }),
                ..Default::default()
            };
            store.put(merge_rec).await.unwrap();
        }

        let fetched = store.get("test_ws", "test/path").await.unwrap().unwrap();
        assert!(
            fetched.revisions.len() <= 5,
            "Revisions must be capped at max_revisions (5), got {}",
            fetched.revisions.len()
        );
    }

    #[tokio::test]
    #[serial]
    #[allow(clippy::await_holding_lock)]
    async fn test_put_record_without_embedding_succeeds() {
        use crate::memory::store::MemoryStore;
        let _temp_env = crate::settings::tests::TempEnv::new();

        // Ensure embedding client is not configured.
        // Clear every embedder-related key AND set XAVIER_EMBEDDER=disabled:
        // EmbedderConfig::from_env() falls back to local Ollama when
        // XAVIER_EMBEDDING_PROVIDER_MODE is unset, so on machines running
        // Ollama the cleared-env state is still "configured" and put()
        // would auto-generate an embedding.
        for key in &[
            "XAVIER_EMBEDDING_PROVIDER_MODE",
            "XAVIER_EMBEDDING_URL",
            "OPENAI_API_KEY",
            "XAVIER_EMBEDDING_MODEL",
            "XAVIER_EMBEDDER",
            "XAVIER_EMBEDDING_LOCAL_URL",
        ] {
            std::env::remove_var(key);
        }
        std::env::set_var("XAVIER_EMBEDDER", "disabled");

        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("test_warn.db");
        let config = crate::memory::sqlite_vec_store::VecSqliteStoreConfig {
            path: db_path,
            embedding_dimensions: 3,
        };

        let store = VecSqliteMemoryStore::new(config).await.unwrap();

        let record = crate::memory::store::MemoryRecord {
            id: "test_warn_mem_1".to_string(),
            workspace_id: "test_ws_1".to_string(),
            path: "test/path".to_string(),
            content: "Hello world without embedding".to_string(),
            metadata: serde_json::json!({}),
            embedding: vec![],
            created_at: jiff::Timestamp::now(),
            updated_at: jiff::Timestamp::now(),
            ..Default::default()
        };

        let res = store.put(record).await;
        assert!(res.is_ok());

        // Verify the record is saved without embedding
        let fetched = store
            .get("test_ws_1", "test_warn_mem_1")
            .await
            .unwrap()
            .unwrap();
        assert!(fetched.embedding.is_empty());

        // Cleanup env vars
        std::env::remove_var("XAVIER_EMBEDDING_PROVIDER_MODE");
        std::env::remove_var("XAVIER_EMBEDDING_URL");
        std::env::remove_var("OPENAI_API_KEY");
        std::env::remove_var("XAVIER_EMBEDDING_MODEL");
        std::env::remove_var("XAVIER_EMBEDDER");
        std::env::remove_var("XAVIER_EMBEDDING_LOCAL_URL");
    }

    #[tokio::test]
    async fn model_change_to_noop_keeps_vectors() {
        let conn = setup_test_db();

        // Pre-save an old model name
        conn.execute(
            "INSERT INTO embedding_model_meta (key, value) VALUES ('active', 'old-model')",
            [],
        )
        .unwrap();

        // Insert a record with an embedding
        conn.execute(
            "INSERT INTO memory_records (id, embedding) VALUES ('mem_1', X'1234')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO memory_embeddings (id, workspace_id, embedding) VALUES ('mem_1', 'ws_1', X'5678')",
            []
        ).unwrap();

        // Model is "noop", should not invalidate
        let action =
            VecSqliteMemoryStore::check_and_handle_embedding_model_change(&conn, "noop", true)
                .await
                .unwrap();

        assert_eq!(action, ReindexAction::None);

        // Check that embedding is NOT NULL
        let embedding: Option<Vec<u8>> = conn
            .query_row(
                "SELECT embedding FROM memory_records WHERE id = 'mem_1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(embedding.is_some());

        // Check that memory_embeddings was NOT cleared
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM memory_embeddings", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);

        // Check that the model meta was NOT updated
        let saved_model: String = conn
            .query_row(
                "SELECT value FROM embedding_model_meta WHERE key = 'active'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(saved_model, "old-model");
    }

    #[tokio::test]
    async fn model_change_with_unbuildable_embedder_keeps_vectors_and_meta() {
        let conn = setup_test_db();

        // Pre-save an old model name
        conn.execute(
            "INSERT INTO embedding_model_meta (key, value) VALUES ('active', 'old-model')",
            [],
        )
        .unwrap();

        // Insert a record with an embedding
        conn.execute(
            "INSERT INTO memory_records (id, embedding) VALUES ('mem_1', X'1234')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO memory_embeddings (id, workspace_id, embedding) VALUES ('mem_1', 'ws_1', X'5678')",
            []
        ).unwrap();

        // Model is changed, but embedder is not ready (unbuildable)
        let action = VecSqliteMemoryStore::check_and_handle_embedding_model_change(
            &conn,
            "new-model",
            false,
        )
        .await
        .unwrap();

        assert_eq!(action, ReindexAction::None);

        // Check that embedding is NOT NULL
        let embedding: Option<Vec<u8>> = conn
            .query_row(
                "SELECT embedding FROM memory_records WHERE id = 'mem_1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(embedding.is_some());

        // Check that memory_embeddings was NOT cleared
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM memory_embeddings", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);

        // Check that the model meta was NOT updated
        let saved_model: String = conn
            .query_row(
                "SELECT value FROM embedding_model_meta WHERE key = 'active'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(saved_model, "old-model");
    }

    #[tokio::test]
    async fn model_change_to_real_model_invalidates_and_updates_meta() {
        let conn = setup_test_db();

        // Pre-save an old model name
        conn.execute(
            "INSERT INTO embedding_model_meta (key, value) VALUES ('active', 'old-model')",
            [],
        )
        .unwrap();

        // Insert a record with an embedding
        conn.execute(
            "INSERT INTO memory_records (id, embedding) VALUES ('mem_1', X'1234')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO memory_embeddings (id, workspace_id, embedding) VALUES ('mem_1', 'ws_1', X'5678')",
            []
        ).unwrap();

        // Model is changed and embedder is ready, should invalidate and update meta
        let action =
            VecSqliteMemoryStore::check_and_handle_embedding_model_change(&conn, "new-model", true)
                .await
                .unwrap();

        assert_eq!(action, ReindexAction::Invalidated(1));

        // Check that embedding is now NULL
        let embedding: Option<Vec<u8>> = conn
            .query_row(
                "SELECT embedding FROM memory_records WHERE id = 'mem_1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(embedding.is_none());

        // Check that memory_embeddings was cleared
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM memory_embeddings", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);

        // Check that the model meta WAS updated
        let saved_model: String = conn
            .query_row(
                "SELECT value FROM embedding_model_meta WHERE key = 'active'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(saved_model, "new-model");
    }

    #[tokio::test]
    async fn model_change_clears_both_vector_tables_atomically() {
        let conn = setup_test_db();
        conn.execute_batch(
            "INSERT INTO embedding_model_meta (key, value) VALUES ('active', 'old-model');
             INSERT INTO memory_records (id, embedding) VALUES ('mem_128', X'1234'), ('mem_768', X'5678');
             INSERT INTO memory_embeddings (id, workspace_id, embedding) VALUES ('mem_128', 'ws_1', X'1234');
             INSERT INTO memory_embeddings_768 (id, workspace_id, embedding) VALUES ('mem_768', 'ws_1', X'5678');",
        )
        .unwrap();

        let action =
            VecSqliteMemoryStore::check_and_handle_embedding_model_change(&conn, "new-model", true)
                .await
                .unwrap();
        assert_eq!(action, ReindexAction::Invalidated(2));

        let c128: i64 = conn
            .query_row("SELECT COUNT(*) FROM memory_embeddings", [], |r| r.get(0))
            .unwrap();
        let c768: i64 = conn
            .query_row("SELECT COUNT(*) FROM memory_embeddings_768", [], |r| {
                r.get(0)
            })
            .unwrap();
        let non_null: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM memory_records WHERE embedding IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let saved: String = conn
            .query_row(
                "SELECT value FROM embedding_model_meta WHERE key = 'active'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!((c128, c768, non_null), (0, 0, 0));
        assert_eq!(saved, "new-model");
    }

    #[tokio::test]
    async fn model_change_rolls_back_atomically_on_failure() {
        let conn = setup_test_db();
        conn.execute_batch(
            "INSERT INTO embedding_model_meta (key, value) VALUES ('active', 'old-model');
             INSERT INTO memory_records (id, embedding) VALUES ('mem_1', X'1234');
             INSERT INTO memory_embeddings (id, workspace_id, embedding) VALUES ('mem_1', 'ws_1', X'5678');
             DROP TABLE memory_embeddings_768;",
        )
        .unwrap();

        let err =
            VecSqliteMemoryStore::check_and_handle_embedding_model_change(&conn, "new-model", true)
                .await;
        assert!(err.is_err());

        let emb: Option<Vec<u8>> = conn
            .query_row(
                "SELECT embedding FROM memory_records WHERE id = 'mem_1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let c128: i64 = conn
            .query_row("SELECT COUNT(*) FROM memory_embeddings", [], |r| r.get(0))
            .unwrap();
        let saved: String = conn
            .query_row(
                "SELECT value FROM embedding_model_meta WHERE key = 'active'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(emb.is_some());
        assert_eq!(c128, 1);
        assert_eq!(saved, "old-model");
    }

    #[test]
    fn migrate_embeddings_on_startup_routes_768d_to_768_table() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE memory_records (id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, embedding BLOB);
             CREATE TABLE memory_embeddings (id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, embedding BLOB NOT NULL);
             CREATE TABLE memory_embeddings_768 (id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, embedding BLOB NOT NULL);",
        )
        .unwrap();

        conn.execute(
            "INSERT INTO memory_records (id, workspace_id, embedding) VALUES ('m768', 'ws', ?1)",
            params![vector::serialize_embedding(&vec![0.2f32; 768])],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO memory_records (id, workspace_id, embedding) VALUES ('m128', 'ws', ?1)",
            params![vector::serialize_embedding(&vec![0.3f32; 128])],
        )
        .unwrap();

        VecSqliteMemoryStore::migrate_embeddings_on_startup(&conn).unwrap();

        let c768: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM memory_embeddings_768 WHERE id = 'm768'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let c128: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM memory_embeddings WHERE id = 'm128'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let wrong_768: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM memory_embeddings WHERE id = 'm768'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!((c768, c128, wrong_768), (1, 1, 0));
    }
}
