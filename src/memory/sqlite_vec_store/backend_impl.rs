//! SQLite vector store backend implementation
//!
//! Provides the implementation and data structures for this module's
//! responsibilities within the Xavier cognitive memory system.
use crate::memory::schema::MemoryQueryFilters;
use crate::memory::sqlite_store::TABLE_MEMORIES;
use crate::memory::store::{
    filter_records, GraphHopPath, GraphHopResult, HybridSearchMode, HybridSearchResult, MemoryStore,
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
                    let vector_sql = format!(
                        r#"
                        SELECT m.id, m.workspace_id, m.path, m.content, m.metadata, m.embedding,
                               m.created_at, m.updated_at, m.revision, m.primary_flag,
                               m.parent_id, m.cluster_id, m.level, m.relation, m.revisions,
                               m.encrypted_dek, m.content_iv, m.metadata_iv,
                               CAST(vec_distance_cosine(e.embedding, vec_f32(?1)) AS REAL) AS distance
                        FROM {} e
                        JOIN memory_records m ON m.id = e.id AND m.workspace_id = ?2
                        WHERE e.workspace_id = ?2
                        ORDER BY distance ASC
                        LIMIT ?3
                    "#,
                        table_name
                    );

                    let vec_res: anyhow::Result<()> = (|| {
                        let mut stmt = conn.prepare(&vector_sql)?;
                        let mut rows = stmt
                            .query(params![
                                embedding_json,
                                workspace_id_c,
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
                        SELECT m.id, m.workspace_id, m.path, m.content, m.metadata, m.embedding,
                               m.created_at, m.updated_at, m.revision, m.primary_flag,
                               m.parent_id, m.cluster_id, m.level, m.relation, m.revisions,
                               m.encrypted_dek, m.content_iv, m.metadata_iv, CAST(bm25(memory_fts, 1.0, 0.8) AS REAL) AS rank
                        FROM memory_fts f
                        JOIN memory_records m ON m.id = f.id AND m.workspace_id = ?
                        WHERE f.memory_fts MATCH ?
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
                        "SELECT DISTINCT m.id, m.workspace_id, m.path, m.content, m.metadata, m.embedding, \
                                m.created_at, m.updated_at, m.revision, m.primary_flag, \
                                m.parent_id, m.cluster_id, m.level, m.relation, m.revisions, \
                                m.encrypted_dek, m.content_iv, m.metadata_iv \
                         FROM entities e \
                         JOIN memory_entities me ON me.entity_id = e.id AND me.workspace_id = ? \
                         JOIN memory_records m ON m.id = me.memory_id AND m.workspace_id = ? \
                         WHERE e.workspace_id = ? AND ({like_clauses})"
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
            let memories = self.list(workspace_id).await?;
            return Ok(
                filter_records(memories, workspace_id, &trimmed_query, filters)?
                    .into_iter()
                    .take(limit)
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
                    .collect(),
            );
        }

        results.truncate(limit);
        Ok(results)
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
        let record_key = self.record_key;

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

                let mut hit_stmt = conn.prepare(&format!(
                    "SELECT id, workspace_id, path, content, metadata, embedding, created_at, updated_at, revision, primary_flag, parent_id, cluster_id, level, relation, revisions, encrypted_dek, content_iv, metadata_iv
                     FROM {}
                     WHERE workspace_id = ?
                       AND content LIKE '%' || ? || '%'
                     ORDER BY updated_at DESC
                     LIMIT 3",
                    TABLE_MEMORIES
                ))?;
                let mut hit_rows = hit_stmt
                    .query(params![workspace_id_c, entity_name.clone()])?;
                let mut memory_hits = Vec::new();
                while let Some(hit_row) = hit_rows.next()? {
                    if let Ok(mut record) = Self::deserialize_record(hit_row) {
                        // Best effort: hits stay listed even if the node key is missing.
                        let _ = super::at_rest::decrypt_for(crypto.as_ref(), &mut record, record_key.as_ref());
                        if record.id != source_c.id {
                            memory_hits.push(record);
                        }
                    }
                }

                paths.push(GraphHopPath {
                    entity_id,
                    entity_name,
                    depth,
                    entity_path,
                    relation_path,
                    memory_hits,
                });
            }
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
}
