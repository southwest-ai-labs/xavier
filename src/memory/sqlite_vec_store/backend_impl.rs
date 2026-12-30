//! SQLite vector store backend implementation
//!
//! Provides the implementation and data structures for this module's
//! responsibilities within the Xavier cognitive memory system.
use crate::memory::schema::MemoryQueryFilters;
use crate::memory::sqlite_store::TABLE_MEMORIES;
use crate::memory::store::{
    record_matches_filters, GraphHopPath, GraphHopResult, HybridSearchMode, HybridSearchResult,
    MemoryRecord, MemoryStore,
};
use anyhow::{Context, Result};
use rusqlite::params;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{fts, graph, search, utils, FusionSource, VecSqliteMemoryStore};

/// Slow hybrid search leg entry recorded in the global ring buffer.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SlowQuery {
    pub store: String,
    pub leg: &'static str,
    pub ms: u64,
    pub rows: usize,
}

static SLOW_QUERY_RING: Mutex<VecDeque<SlowQuery>> = Mutex::new(VecDeque::new());

/// Threshold in milliseconds above which a search leg is classified as slow.
pub const SLOW_QUERY_THRESHOLD_MS: u64 = 500;
/// Maximum entries retained in the bounded slow query ring.
pub const SLOW_QUERY_RING_CAPACITY: usize = 64;

/// Record a hybrid search leg into the slow query ring if duration exceeds threshold.
pub fn record_slow_query(store: String, leg: &'static str, duration: Duration, rows: usize) {
    let ms = duration.as_millis() as u64;
    if ms >= SLOW_QUERY_THRESHOLD_MS {
        tracing::warn!(store = %store, leg = %leg, ms = ms, rows = rows, "slow hybrid search leg detected");
        if let Ok(mut ring) = SLOW_QUERY_RING.lock() {
            if ring.len() >= SLOW_QUERY_RING_CAPACITY {
                ring.pop_front();
            }
            ring.push_back(SlowQuery {
                store,
                leg,
                ms,
                rows,
            });
        }
    }
}

/// Escape a literal substring for a SQLite `LIKE ... ESCAPE '\'` pattern.
fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// Retrieve a snapshot of recent slow hybrid search queries.
pub fn slow_query_snapshot() -> Vec<SlowQuery> {
    SLOW_QUERY_RING
        .lock()
        .map(|ring| ring.iter().cloned().collect())
        .unwrap_or_default()
}

impl VecSqliteMemoryStore {
    #[expect(dead_code, reason = "Metodo de backend usado via Backend trait")]
    /// Upsert vector.
    pub(crate) async fn upsert_vector(
        &self,
        memory_id: &str,
        workspace_id: &str,
        embedding: &[f32],
    ) -> Result<()> {
        let memory_id = memory_id.to_string();
        let workspace_id = workspace_id.to_string();
        let embedding_json =
            serde_json::to_string(embedding).context("failed to serialize embedding")?;
        let table_name = if embedding.len() == 768 {
            "memory_embeddings_768"
        } else {
            "memory_embeddings"
        };
        let sql = format!(
            "INSERT OR REPLACE INTO {}(id, workspace_id, embedding) VALUES (?1, ?2, vec_f32(?3))",
            table_name
        );

        self.conn_provider
            .with_conn(&self.project_id, move |conn| {
                conn.execute(&sql, params![memory_id, workspace_id, embedding_json])
                    .context("failed to upsert vector row")?;
                Ok(())
            })
            .await
    }

    /// Perform hybrid search.
    pub(crate) async fn perform_hybrid_search(
        &self,
        workspace_id: &str,
        query: &str,
        mode: HybridSearchMode,
        filters: Option<&MemoryQueryFilters>,
        limit: usize,
        embedding: Option<Vec<f32>>,
    ) -> Result<Vec<HybridSearchResult>> {
        let trimmed_query = query.trim().to_string();
        let candidate_limit = Self::candidate_limit(limit);
        let include_vector = matches!(mode, HybridSearchMode::Vector | HybridSearchMode::Both);
        let include_text = matches!(mode, HybridSearchMode::Text | HybridSearchMode::Both);

        let workspace_id_c = workspace_id.to_string();
        let filters_c = filters.cloned();
        let trimmed_query_c = trimmed_query.clone();
        let project_id_c = self.project_id.clone();
        // Resolved once per query: decrypts rows inside the SQL closure.
        let node_key = self.read_record_key();
        let crypto = self.crypto.clone();

        let scored = self.conn_provider.with_conn(&self.project_id, move |conn| {
            let mut internal_scored: HashMap<String, HybridSearchResult> = HashMap::new();

            let dataset_size = {
                conn.query_row(
                    &format!(
                        "SELECT COUNT(*) FROM {} WHERE workspace_id = ?",
                        TABLE_MEMORIES
                    ),
                    params![workspace_id_c],
                    |row| row.get::<_, i64>(0)
                ).unwrap_or(0).max(0) as usize
            };
            let rrf_k = Self::dynamic_rrf_k(dataset_size);

            if include_vector {
                let t0 = Instant::now();
                let mut vec_rows = 0usize;
                if let Some(emb) = &embedding {
                    let embedding_json = serde_json::to_string(emb).unwrap_or_default();
                    let table_name = if emb.len() == 768 {
                        "memory_embeddings_768"
                    } else {
                        "memory_embeddings"
                    };
                    // Two-phase vector retrieval: rank compact vector rows by workspace index
                    // first, then join `memory_records` only for top candidates and omit the
                    // unused `m.embedding` BLOB to avoid scanning full records before LIMIT.
                    let prefilter_limit = candidate_limit.saturating_mul(2).max(candidate_limit);
                    let vector_sql = format!(
                        r#"
                        WITH top_k AS (
                            SELECT id,
                                   CAST(vec_distance_cosine(embedding, vec_f32(?1)) AS REAL) AS distance
                            FROM {}
                            WHERE workspace_id = ?2
                            ORDER BY distance ASC
                            LIMIT ?3
                        )
                        SELECT m.id, m.workspace_id, m.path, m.content, m.metadata, X'' AS embedding,
                               m.created_at, m.updated_at, m.revision, m.primary_flag,
                               m.parent_id, m.cluster_id, m.level, m.relation, m.revisions,
                               m.encrypted_dek, m.content_iv, m.metadata_iv,
                               top_k.distance
                        FROM top_k
                        JOIN memory_records m ON m.id = top_k.id AND m.workspace_id = ?2
                        WHERE m.embedding_status IS NOT 'quarantined'
                        ORDER BY top_k.distance ASC
                        LIMIT ?4
                    "#,
                        table_name
                    );

                    let vec_res: anyhow::Result<()> = (|| {
                        let mut stmt = conn.prepare(&vector_sql)?;
                        let mut rows = stmt
                            .query(params![
                                embedding_json,
                                workspace_id_c,
                                prefilter_limit as i64,
                                candidate_limit as i64
                            ])?;
                        let mut rank = 0usize;
                        while let Some(row) = rows.next()? {
                            vec_rows += 1;
                            let distance = match row.get::<_, rusqlite::types::Value>(18)? {
                                rusqlite::types::Value::Real(v) => v as f32,
                                rusqlite::types::Value::Integer(v) => v as f32,
                                _ => 0.0,
                            };
                            let similarity = 1.0 - distance;
                            let mut record = Self::deserialize_record(row)?;
                            let _ = super::at_rest::decrypt_for(
                                crypto.as_ref(),
                                &mut record,
                                node_key.as_ref(),
                            );
                            if Self::row_matches_filters(
                                &workspace_id_c,
                                &record,
                                filters_c.as_ref(),
                            ) {
                                rank += 1;
                                search::merge_rrf_result(
                                    &mut internal_scored,
                                    FusionSource::Vector,
                                    rrf_k,
                                    rank,
                                    Some(similarity),
                                    record,
                                );
                            }
                        }
                        Ok(())
                    })();
                    if let Err(e) = vec_res {
                        tracing::warn!(
                            "sqlite-vec vector search failed; continuing with FTS+KG legs: {}",
                            e
                        );
                        crate::domain::cycle_breaks::w30_04::SYSTEM_ALERTS.push_alert(
                            "WARN",
                            &format!(
                                "sqlite-vec vector search failed, continuing with FTS+KG: {e}"
                            ),
                            "memory_search",
                        );
                    }
                }
                record_slow_query(project_id_c.clone(), "vector", t0.elapsed(), vec_rows);
            }

            if include_text && !trimmed_query_c.is_empty() {
                let t0 = Instant::now();
                let mut fts_rows = 0usize;
                if let Some(fts_query) = fts::build_fts_query(&trimmed_query_c) {
                    let fts_sql = r#"
                        SELECT m.id, m.workspace_id, m.path, m.content, m.metadata, X'' AS embedding,
                               m.created_at, m.updated_at, m.revision, m.primary_flag,
                               m.parent_id, m.cluster_id, m.level, m.relation, m.revisions,
                               m.encrypted_dek, m.content_iv, m.metadata_iv, CAST(bm25(memory_fts, 1.0, 0.8) AS REAL) AS rank
                        FROM memory_fts f
                        JOIN memory_records m ON m.id = f.id AND m.workspace_id = ?
                        WHERE f.memory_fts MATCH ?
                          AND m.embedding_status IS NOT 'quarantined'
                        ORDER BY rank
                        LIMIT ?
                    "#;

                    let mut stmt = conn.prepare(fts_sql)?;
                    let mut rows = stmt
                        .query(params![workspace_id_c, fts_query, candidate_limit as i64])?;
                    let mut rank = 0usize;
                    while let Some(row) = rows.next()? {
                        fts_rows += 1;
                        let bm25_score = match row.get::<_, rusqlite::types::Value>(18)? {
                            rusqlite::types::Value::Real(v) => Some(v as f32),
                            rusqlite::types::Value::Integer(v) => Some(v as f32),
                            _ => None,
                        };
                        let mut record = Self::deserialize_record(row)?;
                        let _ = super::at_rest::decrypt_for(
                            crypto.as_ref(),
                            &mut record,
                            node_key.as_ref(),
                        );
                        if Self::row_matches_filters(&workspace_id_c, &record, filters_c.as_ref()) {
                            rank += 1;
                            search::merge_rrf_result(
                                &mut internal_scored,
                                FusionSource::Fts,
                                rrf_k,
                                rank,
                                bm25_score,
                                record,
                            );
                        }
                    }
                }
                record_slow_query(project_id_c.clone(), "fts", t0.elapsed(), fts_rows);

                let t0 = Instant::now();
                let mut kg_rows = 0usize;
                let entity_terms = utils::search_tokens(&trimmed_query_c);
                if !entity_terms.is_empty() {
                    let mut kg_rank = 0usize;
                    let like_clauses = vec!["e.name LIKE ?"; entity_terms.len()].join(" OR ");
                    let kg_sql = format!(
                        "SELECT DISTINCT m.id, m.workspace_id, m.path, m.content, m.metadata, X'' AS embedding, \
                                m.created_at, m.updated_at, m.revision, m.primary_flag, \
                                m.parent_id, m.cluster_id, m.level, m.relation, m.revisions, \
                                m.encrypted_dek, m.content_iv, m.metadata_iv \
                         FROM entities e \
                         JOIN memory_entities me ON me.entity_id = e.id AND me.workspace_id = ? \
                         JOIN memory_records m ON m.id = me.memory_id AND m.workspace_id = ? \
                         WHERE e.workspace_id = ? AND ({like_clauses}) AND m.embedding_status IS NOT 'quarantined' \
                         ORDER BY m.updated_at DESC LIMIT {candidate_limit}"
                    );
                    let mut bind_params: Vec<String> = Vec::with_capacity(3 + entity_terms.len());
                    bind_params.push(workspace_id_c.clone());
                    bind_params.push(workspace_id_c.clone());
                    bind_params.push(workspace_id_c.clone());
                    for term in &entity_terms {
                        bind_params.push(format!("%{term}%"));
                    }
                    let mut stmt = conn.prepare(&kg_sql)?;
                    let mut rows = stmt.query(rusqlite::params_from_iter(bind_params.iter()))?;
                    while let Some(row) = rows.next()? {
                        kg_rows += 1;
                        let mut record = Self::deserialize_record(row)?;
                        let _ = super::at_rest::decrypt_for(
                            crypto.as_ref(),
                            &mut record,
                            node_key.as_ref(),
                        );
                        if Self::row_matches_filters(&workspace_id_c, &record, filters_c.as_ref()) {
                            kg_rank += 1;
                            search::merge_rrf_result(
                                &mut internal_scored,
                                FusionSource::Kg,
                                rrf_k,
                                kg_rank,
                                None,
                                record,
                            );
                        }
                    }
                }
                record_slow_query(project_id_c.clone(), "kg", t0.elapsed(), kg_rows);
            }
            Ok(internal_scored)
        }).await?;

        let mut results: Vec<_> = scored.into_values().collect();
        results.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        if results.is_empty() && include_text && !trimmed_query.is_empty() {
            // Streaming fallback (#4149): push the substring prefilter
            // into SQL, but never a LIMIT. The previous bounded version
            // applied `LIMIT candidate_limit` before decryption and
            // filtering, so newest rows the post-decrypt predicate later
            // rejects (filter mismatch, decrypted non-match) filled the
            // candidate window and older valid matches were silently
            // dropped. Stream rows in `updated_at DESC` order instead,
            // apply the exact per-record predicate `filter_records`
            // uses (`matches_query` + `record_matches_filters`) after
            // decryption, and stop as soon as `limit` real matches are
            // collected. Peak memory stays O(limit): rejected rows are
            // dropped one at a time. The SQL `LIKE` is only a candidate
            // prefilter — for rows written through the store it is a
            // superset of `matches_query` (metadata is stored in its
            // canonical serde_json string form; encrypted rows, whose
            // plaintext cannot match at rest, are always candidates) —
            // the Rust predicate below decides.
            let workspace_id_c = workspace_id.to_string();
            let pattern = format!("%{}%", escape_like(&trimmed_query));
            let node_key = self.read_record_key();
            let crypto = self.crypto.clone();
            let filters_c = filters.cloned();
            let query_c = trimmed_query.clone();
            let matched = if limit == 0 {
                Vec::new()
            } else {
                self.conn_provider
                    .with_conn(&self.project_id, move |conn| {
                        let mut stmt = conn.prepare(&format!(
                            "SELECT id, workspace_id, path, content, metadata, embedding, created_at, updated_at, revision, primary_flag, parent_id, cluster_id, level, relation, revisions, encrypted_dek, content_iv, metadata_iv \
                             FROM {} WHERE workspace_id = ? AND embedding_status IS NOT 'quarantined' AND (encrypted_dek IS NOT NULL OR path LIKE ? ESCAPE '\\' OR content LIKE ? ESCAPE '\\' OR metadata LIKE ? ESCAPE '\\') \
                             ORDER BY updated_at DESC",
                            TABLE_MEMORIES
                        ))?;
                        let mut rows = stmt.query(params![
                            workspace_id_c,
                            pattern,
                            pattern,
                            pattern
                        ])?;
                        let mut matched = Vec::new();
                        while let Some(row) = rows.next()? {
                            let mut record = Self::deserialize_record(row)?;
                            let _ = super::at_rest::decrypt_for(
                                crypto.as_ref(),
                                &mut record,
                                node_key.as_ref(),
                            );
                            if record.matches_query(&query_c)
                                && record_matches_filters(
                                    &record,
                                    &workspace_id_c,
                                    filters_c.as_ref(),
                                )
                            {
                                matched.push(record);
                                if matched.len() >= limit {
                                    break;
                                }
                            }
                        }
                        Ok(matched)
                    })
                    .await?
            };
            return Ok(matched
                .into_iter()
                .enumerate()
                .map(|(idx, record)| HybridSearchResult {
                    record,
                    score: 1.0 / (Self::configured_rrf_k() as f32 + (idx + 1) as f32),
                    vector_score: 0.0,
                    lexical_score: 0.0,
                    kg_score: 0.0,
                    bm25: None,
                    vector_similarity: None,
                })
                .collect());
        }

        results.truncate(limit);
        Ok(results)
    }

    /// Attach to every path the newest memories that mention its entity.
    ///
    /// Encrypted rows cannot be matched in SQL, so candidates are decrypted
    /// here. One pass serves all paths: each row is decrypted at most once,
    /// and the scan stops when every entity has its hits.
    fn fill_graph_memory_hits(
        conn: &rusqlite::Connection,
        workspace_id: &str,
        source_id: &str,
        paths: &mut [GraphHopPath],
        crypto: Option<&super::at_rest::SpaceCrypto>,
        record_key: Option<&[u8; 32]>,
    ) -> Result<()> {
        const HITS_PER_ENTITY: usize = 3;
        let mut wanted: HashMap<String, Vec<MemoryRecord>> = paths
            .iter()
            .map(|p| (p.entity_name.to_lowercase(), Vec::new()))
            .collect();
        if wanted.is_empty() {
            return Ok(());
        }

        let mut stmt = conn.prepare(&format!(
            "SELECT id, workspace_id, path, content, metadata, embedding, created_at, updated_at, revision, primary_flag, parent_id, cluster_id, level, relation, revisions, encrypted_dek, content_iv, metadata_iv
             FROM {TABLE_MEMORIES}
             WHERE workspace_id = ? AND id <> ?
               AND embedding_status IS NOT 'quarantined'
             ORDER BY updated_at DESC"
        ))?;
        let mut rows = stmt.query(params![workspace_id, source_id])?;
        while let Some(row) = rows.next()? {
            let Ok(mut record) = Self::deserialize_record(row) else {
                continue;
            };
            let _ = super::at_rest::decrypt_for(crypto, &mut record, record_key);
            let content = record.content.to_lowercase();
            for (name, hits) in wanted.iter_mut() {
                if hits.len() < HITS_PER_ENTITY && content.contains(name.as_str()) {
                    hits.push(record.clone());
                }
            }
            if wanted.values().all(|hits| hits.len() >= HITS_PER_ENTITY) {
                break;
            }
        }
        for path in paths {
            if let Some(hits) = wanted.get(&path.entity_name.to_lowercase()) {
                path.memory_hits.clone_from(hits);
            }
        }
        Ok(())
    }

    /// Perform graph hops.
    pub(crate) async fn perform_graph_hops(
        &self,
        workspace_id: &str,
        path_or_id: &str,
        max_hops: usize,
        query: &str,
    ) -> Result<GraphHopResult> {
        let source = self
            .get(workspace_id, path_or_id)
            .await?
            .with_context(|| format!("memory not found for graph traversal: {path_or_id}"))?;

        let workspace_id_c = workspace_id.to_string();
        let query_c = query.to_string();
        let source_c = source.clone();
        let crypto = self.crypto.clone();
        let record_key = self.read_record_key();

        let paths = self.conn_provider.with_conn(&self.project_id, move |conn| {
            let seed_ids = graph::resolve_graph_seed_entities(conn, &workspace_id_c, &source_c, &query_c)?;

            if seed_ids.is_empty() {
                return Ok(Vec::new());
            }

            let sql_params = vec!["?"; seed_ids.len()].join(", ");
            let sql = format!(
                r#"
                WITH RECURSIVE graph_walk(root_id, current_id, current_name, depth, entity_path, relation_path) AS (
                    SELECT e.id, e.id, e.name, 0, e.name, ''
                    FROM entities e
                    WHERE e.id IN ({sql_params})
                      AND e.workspace_id = ?
                    UNION ALL
                    SELECT
                        graph_walk.root_id,
                        r.target_id,
                        target.name,
                        graph_walk.depth + 1,
                        graph_walk.entity_path || ' -> ' || target.name,
                        CASE
                            WHEN graph_walk.relation_path = '' THEN r.relation_type
                            ELSE graph_walk.relation_path || ' -> ' || r.relation_type
                        END
                    FROM graph_walk
                    JOIN relations r ON r.source_id = graph_walk.current_id
                                    AND r.workspace_id = ?
                    JOIN entities target ON target.id = r.target_id
                                        AND target.workspace_id = ?
                    WHERE graph_walk.depth < ?
                      AND instr(graph_walk.entity_path, target.name) = 0
                )
                SELECT current_id, current_name, depth, entity_path, relation_path
                FROM graph_walk
                WHERE depth > 0
                ORDER BY depth, entity_path
                "#
            );

            let mut stmt = conn.prepare(&sql)?;

            let mut params_vec: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
            for id in seed_ids {
                params_vec.push(Box::new(id));
            }
            params_vec.push(Box::new(workspace_id_c.clone()));
            params_vec.push(Box::new(workspace_id_c.clone()));
            params_vec.push(Box::new(workspace_id_c.clone()));
            params_vec.push(Box::new(max_hops as i64));

            let mut rows = stmt.query(rusqlite::params_from_iter(params_vec))?;
            let mut paths = Vec::new();

            while let Some(row) = rows.next()? {
                let entity_id: String = row.get(0)?;
                let entity_name: String = row.get(1)?;
                let depth = row.get::<_, i64>(2)?.max(0) as usize;
                let entity_path: String = row.get(3)?;
                let relation_path: String = row.get(4)?;

                paths.push(GraphHopPath {
                    entity_id,
                    entity_name,
                    depth,
                    entity_path,
                    relation_path,
                    memory_hits: Vec::new(),
                });
            }
            drop(rows);
            Self::fill_graph_memory_hits(
                conn,
                &workspace_id_c,
                &source_c.id,
                &mut paths,
                crypto.as_ref(),
                record_key.as_ref(),
            )?;
            Ok(paths)
        }).await?;

        Ok(GraphHopResult {
            source,
            hops: max_hops,
            query: query.to_string(),
            paths,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_limit_scaling() {
        assert_eq!(VecSqliteMemoryStore::candidate_limit(0), 5);
        assert_eq!(VecSqliteMemoryStore::candidate_limit(5), 25);
        assert_eq!(VecSqliteMemoryStore::candidate_limit(50), 250);
        assert_eq!(VecSqliteMemoryStore::candidate_limit(200), 1000);
    }

    #[test]
    fn slow_query_ring_records_leg_and_store() {
        record_slow_query(
            "test_store".to_string(),
            "vector",
            Duration::from_millis(501),
            10,
        );
        let snapshot = slow_query_snapshot();
        assert!(snapshot
            .iter()
            .any(|q| q.store == "test_store" && q.leg == "vector" && q.ms >= 500 && q.rows == 10));
    }

    #[test]
    fn ring_is_bounded_to_64() {
        for i in 0..70 {
            record_slow_query(format!("store_{i}"), "fts", Duration::from_millis(600), i);
        }
        let snapshot = slow_query_snapshot();
        assert!(snapshot.len() <= 64);
    }

    #[test]
    fn fast_legs_are_not_recorded() {
        let initial_len = slow_query_snapshot().len();
        record_slow_query(
            "fast_store".to_string(),
            "kg",
            Duration::from_millis(499),
            5,
        );
        assert_eq!(slow_query_snapshot().len(), initial_len);
    }
    // ---- #4149: bounded memory in workspace queries and batch deletes ----

    fn mesh_record(id: &str, workspace_id: &str) -> crate::memory::store::MemoryRecord {
        crate::memory::store::MemoryRecord {
            id: id.to_string(),
            workspace_id: workspace_id.to_string(),
            path: format!("mesh4149/{id}"),
            content: format!("content {id}"),
            embedding: vec![0.1; 8],
            embedding_status: "completed".to_string(),
            ..Default::default()
        }
    }

    async fn mesh_vec_store(
        dir: &tempfile::TempDir,
        tag: &str,
    ) -> crate::memory::sqlite_vec_store::VecSqliteMemoryStore {
        crate::memory::sqlite_vec_store::VecSqliteMemoryStore::new(
            crate::memory::sqlite_vec_store::VecSqliteStoreConfig {
                path: dir.path().join(format!("{tag}.sqlite3")),
                embedding_dimensions: 8,
            },
        )
        .await
        .expect("vec store in tempdir")
    }

    #[tokio::test]
    async fn mesh_delete_many_default_impl_chunks_over_500() {
        let store = crate::memory::store::InMemoryMemoryStore::default();
        let ws = "mesh-del-many";
        let mut ids = Vec::new();
        for i in 0..1200 {
            let id = format!("bulk-{i:04}");
            store.put(mesh_record(&id, ws)).await.unwrap();
            ids.push(id);
        }
        assert_eq!(store.delete_many(ws, &[]).await.unwrap(), 0);

        // Duplicates and unknown ids do not inflate the count.
        let mut batch = ids.clone();
        batch.push(ids[0].clone());
        batch.push("never-existed".to_string());
        let deleted = store.delete_many(ws, &batch).await.unwrap();
        assert_eq!(deleted, 1200);
        assert!(store.list(ws).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn mesh_delete_many_vec_store_beyond_one_chunk() {
        let dir = tempfile::tempdir().unwrap();
        let store = mesh_vec_store(&dir, "delmany").await;
        let ws = "mesh-del-vec";

        let mut ids = Vec::new();
        for i in 0..600 {
            let id = format!("vec-{i:04}");
            store.put(mesh_record(&id, ws)).await.unwrap();
            ids.push(id);
        }
        // Parent + child, deleted through the same batch: the child must go
        // with its parent, exactly as the old per-id `delete` behaved.
        let mut parent = mesh_record("vec-parent", ws);
        parent.content = "parent".into();
        store.put(parent).await.unwrap();
        let mut child = mesh_record("vec-child", ws);
        child.parent_id = Some("vec-parent".to_string());
        store.put(child).await.unwrap();
        ids.push("vec-parent".to_string());

        let deleted = store.delete_many(ws, &ids).await.unwrap();
        assert_eq!(deleted, 601, "600 bulk records + the parent");
        assert!(store.list(ws).await.unwrap().is_empty());
        assert!(store.get(ws, "vec-child").await.unwrap().is_none());
    }

    /// The retention sweep must delete exactly the same set as the old
    /// one-id-at-a-time loop: backdated rows (plus the fresh child of a
    /// backdated parent, removed with its parent) and nothing else.
    #[tokio::test]
    async fn mesh_retention_sweep_deletes_same_set_as_per_id_loop() {
        use crate::memory::repo_retention::sweep_repo_store;
        use std::collections::HashSet;

        let dir = tempfile::tempdir().unwrap();
        let store = mesh_vec_store(&dir, "sweep").await;
        let ws = "mesh-sweep";

        let old_ids = ["old-1", "old-2", "old-3"];
        for id in old_ids {
            store.put(mesh_record(id, ws)).await.unwrap();
        }
        let mut fresh = mesh_record("fresh-1", ws);
        fresh.content = "keep me".into();
        store.put(fresh).await.unwrap();
        let mut child = mesh_record("fresh-child-of-old", ws);
        child.parent_id = Some("old-1".to_string());
        store.put(child).await.unwrap();

        let old_date = (jiff::Timestamp::now() - jiff::Span::new().hours(10 * 24)).to_string();
        store
            .conn_provider
            .with_conn(store.connection_project_id(), move |conn| {
                let _ = conn.execute(
                    "UPDATE memory_records SET created_at = ? WHERE id IN ('old-1', 'old-2', 'old-3')",
                    rusqlite::params![old_date],
                )?;
                Ok::<(), anyhow::Error>(())
            })
            .await
            .unwrap();

        // Expected set under the old semantics: every id `delete` would have
        // been called with (the backdated rows) plus dependents of those
        // rows (the child). Fresh rows of live parents survive.
        let before: HashSet<String> = store
            .list(ws)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        let expected_deleted: HashSet<String> = ["old-1", "old-2", "old-3", "fresh-child-of-old"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let expected_remaining: HashSet<String> =
            before.difference(&expected_deleted).cloned().collect();
        assert_eq!(expected_remaining, HashSet::from(["fresh-1".to_string()]));

        let deleted = sweep_repo_store(&store, ws, Some(5), jiff::Timestamp::now())
            .await
            .unwrap();
        assert_eq!(deleted, 3, "sweep reports the targeted rows it deleted");

        let remaining: HashSet<String> = store
            .list(ws)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(remaining, expected_remaining);
    }

    /// The TGD prune path now batches through `delete_many`; the deleted
    /// set must be unchanged: low-utility, old, observable, never-read
    /// candidates only. The observed candidate and the fresh record stay.
    #[tokio::test]
    async fn mesh_tgd_prune_deletes_same_set_via_delete_many() {
        use crate::memory::access::RECORDER;
        use crate::memory::tgd::{TgdPruneConfig, TgdUtilityPruner};
        use std::collections::HashSet;

        RECORDER.reset();
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("prune.sqlite3");
        // Pre-seed an elapsed observation clock (INSERT OR IGNORE at opens).
        {
            let started = jiff::Timestamp::now() - jiff::Span::new().hours(45 * 24);
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS maintenance_meta (\
                    key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT NOT NULL);",
            )
            .unwrap();
            conn.execute(
                "INSERT OR IGNORE INTO maintenance_meta (key, value, updated_at) VALUES (?1, ?2, ?3)",
                rusqlite::params![
                    crate::memory::access::OBSERVATION_STARTED_AT_KEY,
                    started.to_string(),
                    started.to_string()
                ],
            )
            .unwrap();
        }
        let store = mesh_vec_store(&dir, "prune").await;
        let ws = "mesh-prune";

        let old = jiff::Timestamp::now() - jiff::Span::new().hours(60 * 24);
        let candidate = |id: &str| {
            let mut r = mesh_record(id, ws);
            r.path = format!("session/cron_{id}");
            r.created_at = old;
            r.updated_at = old;
            r
        };
        for id in ["cand-0", "cand-1", "cand-2", "read-me"] {
            store.put(candidate(id)).await.unwrap();
        }
        // Fresh, high-value record: never a candidate.
        store.put(mesh_record("keeper", ws)).await.unwrap();
        // Evidence of use shields exactly `read-me`.
        store
            .record_accesses(ws, &[("read-me".to_string(), 7u64)])
            .await
            .unwrap();

        let pruner = TgdUtilityPruner::new(TgdPruneConfig {
            utility_threshold: 0.3,
            min_age_days: 7.0,
            safety_retention_floor: 0,
        });
        let summary = pruner.prune_memories(&store, ws).await.unwrap();

        let expected: HashSet<String> = ["cand-0", "cand-1", "cand-2"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let got: HashSet<String> = summary.pruned_ids.iter().cloned().collect();
        assert_eq!(got, expected, "prune deleted set must be unchanged");
        assert_eq!(summary.pruned_count, 3);

        let remaining: HashSet<String> = store
            .list(ws)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(
            remaining,
            HashSet::from(["read-me".to_string(), "keeper".to_string()])
        );
        RECORDER.reset();
    }

    /// ~20k synthetic records in a tempdir store: a hybrid search whose
    /// legs all miss must be served by the bounded fallback, so peak RSS
    /// growth over the baseline stays under the bound. The baseline is
    /// taken after a raw SQL scan of the same table (faults the same
    /// pages a `LIKE` scan touches, without going through the fallback
    /// code path — a fallback warmup would itself mask a regression) and
    /// each filler row carries 16 KiB so deserializing the whole
    /// workspace creates a new heap peak far above it. Reintroducing
    /// the old `list()` fallback blows past the bound.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn mesh_hybrid_search_memory_bounded_with_20k_records() {
        use crate::memory::store::HybridSearchMode;

        fn vm_hwm_kb() -> u64 {
            let status = std::fs::read_to_string("/proc/self/status").unwrap();
            status
                .lines()
                .find(|line| line.starts_with("VmHWM:"))
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|v| v.parse().ok())
                .unwrap_or(0)
        }

        let dir = tempfile::tempdir().unwrap();
        let store = mesh_vec_store(&dir, "bound20k").await;
        let ws = "mesh-bound20k";
        let filler = "x".repeat(16 * 1024);
        let needle_content = format!(
            "{} zzqxneedle {}",
            "y".repeat(8 * 1024),
            "z".repeat(8 * 1024)
        );

        store
            .conn_provider
            .with_conn(store.connection_project_id(), move |conn| {
                let tx = conn.unchecked_transaction()?;
                {
                    let mut stmt = tx.prepare(
                        "INSERT INTO memory_records \
                         (id, workspace_id, path, content, metadata, embedding, created_at, updated_at, revision, primary_flag, level) \
                         VALUES (?1, ?2, ?3, ?4, '{}', X'', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 1, 1, 'raw')",
                    )?;
                    for i in 0..20_000 {
                        let (id, content) = if i == 19_999 {
                            ("needle-1".to_string(), needle_content.clone())
                        } else {
                            (format!("filler-{i:05}"), filler.clone())
                        };
                        stmt.execute(rusqlite::params![
                            id,
                            ws,
                            format!("bulk/{id}"),
                            content
                        ])?;
                    }
                }
                tx.commit()?;
                Ok::<(), anyhow::Error>(())
            })
            .await
            .unwrap();

        // Warm the page cache with a raw scan (not the fallback path),
        // then take the baseline peak before the measured query.
        store
            .conn_provider
            .with_conn(store.connection_project_id(), |conn| {
                let count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM memory_records WHERE content LIKE '%zzqabsenttoken%'",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(count, 0);
                Ok::<(), anyhow::Error>(())
            })
            .await
            .unwrap();
        let baseline_kb = vm_hwm_kb();

        let hits = store
            .hybrid_search(ws, "zzqxneedle", HybridSearchMode::Both, None, 5)
            .await
            .unwrap();
        let growth_kb = vm_hwm_kb().saturating_sub(baseline_kb);

        assert!(
            hits.iter().any(|hit| hit.record.id == "needle-1"),
            "bounded fallback must still find the needle row, got {:?}",
            hits.iter().map(|h| h.record.id.clone()).collect::<Vec<_>>()
        );
        assert!(
            growth_kb < 64 * 1024,
            "hybrid search peak RSS growth {growth_kb} KiB over baseline \
             exceeds the 64 MiB bound for a 20k-record workspace"
        );
    }

    /// Regression (#4149 follow-up): the fallback pushed
    /// `LIMIT candidate_limit` into SQL before `filter_records` ran, so
    /// newest SQL-matching rows that the Rust filter later rejects filled
    /// the candidate window and valid older matches were silently dropped.
    /// The fallback must stream past rejected rows and stop only after
    /// `limit` real matches, in `updated_at DESC` order. The valid rows
    /// match only through Unicode metadata — the exact predicate
    /// `matches_query` + `record_matches_filters` sees after
    /// deserialization — so SQL prefiltering must not narrow that away.
    /// Raw inserts bypass the Rust-layer FTS/KG writers, forcing the
    /// fallback path, as in the RSS test above.
    #[tokio::test]
    async fn mesh_hybrid_fallback_streams_past_filtered_rows_to_older_unicode_metadata_matches() {
        use crate::memory::store::HybridSearchMode;

        let dir = tempfile::tempdir().unwrap();
        let store = mesh_vec_store(&dir, "fallback-filter-limit").await;
        let ws = "mesh-fallback-filter-limit";
        // limit=3 below => the pre-fix SQL candidate_limit was 15.
        let query = "ZZQMetaÑandú";
        let metadata = r#"{"tag":"ZZQMetaÑandú"}"#;

        store
            .conn_provider
            .with_conn(store.connection_project_id(), move |conn| {
                let tx = conn.unchecked_transaction()?;
                {
                    let mut stmt = tx.prepare(
                        "INSERT INTO memory_records \
                         (id, workspace_id, path, content, metadata, embedding, created_at, updated_at, revision, primary_flag, level) \
                         VALUES (?1, ?2, ?3, ?4, ?5, X'', '2026-01-01T00:00:00Z', ?6, 1, 1, ?7)",
                    )?;
                    // 20 newest rows: SQL-match the query in content, but
                    // level=raw, so the levels filter rejects every one.
                    for i in 0..20 {
                        stmt.execute(rusqlite::params![
                            format!("filler-{i:02}"),
                            ws,
                            format!("bulk/filler-{i:02}"),
                            format!("{query} filler {i}"),
                            "{}",
                            "2026-01-03T00:00:00Z",
                            "raw",
                        ])?;
                    }
                    // 4 older valid rows: match only via Unicode metadata,
                    // level=processed. Distinct updated_at pins DESC order;
                    // valid-3 must be cut by the post-filter limit, not read.
                    for idx in 0..4 {
                        let hour = 3 - idx;
                        stmt.execute(rusqlite::params![
                            format!("valid-{idx}"),
                            ws,
                            format!("bulk/valid-{idx}"),
                            "plain content without the token",
                            metadata,
                            format!("2026-01-01T0{hour}:00:00Z"),
                            "processed",
                        ])?;
                    }
                }
                tx.commit()?;
                Ok::<(), anyhow::Error>(())
            })
            .await
            .unwrap();

        let filters = crate::memory::schema::MemoryQueryFilters {
            levels: Some(vec![crate::memory::schema::MemoryLevel::Processed]),
            ..Default::default()
        };
        let hits = store
            .hybrid_search(ws, query, HybridSearchMode::Text, Some(&filters), 3)
            .await
            .unwrap();
        let ids: Vec<&str> = hits.iter().map(|hit| hit.record.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["valid-0", "valid-1", "valid-2"],
            "fallback must stream past filtered newest rows to older \
             Unicode/metadata matches and stop after limit matches"
        );
    }
}
