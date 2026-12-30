//! Audit logging for SQLite vector store
//!
//! Provides the implementation and data structures for this module's
//! responsibilities within the Xavier cognitive memory system.
use crate::domain::cycle_breaks::w30_07::RealtimeEvent;
use crate::memory::store::MemoryRecord;
use anyhow::Result;
use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};

use super::VecSqliteMemoryStore;

impl VecSqliteMemoryStore {
    /// Append timeline event.
    pub(crate) fn append_timeline_event(
        &self,
        conn: &Connection,
        workspace_id: &str,
        record: &MemoryRecord,
    ) -> Result<()> {
        if !Self::audit_chain_enabled() {
            return Ok(());
        }

        let (next_sequence, previous_event_id, previous_hash): (
            i64,
            Option<String>,
            Option<String>,
        ) = match conn.query_row(
            "SELECT sequence, id, curr_hash FROM timeline_events WHERE workspace_id = ? ORDER BY sequence DESC, id DESC LIMIT 1",
            params![workspace_id],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, Option<String>>(2)?)),
        ) {
            Ok((seq, id, hash)) => (seq.checked_add(1).ok_or_else(|| anyhow::anyhow!("timeline sequence overflow"))?, id, hash),
            Err(rusqlite::Error::QueryReturnedNoRows) => (1, None, None),
            Err(err) => return Err(err.into()),
        };

        let event_id = ulid::Ulid::new().to_string();
        let timestamp = jiff::Timestamp::now().to_string();
        let agent_id = record
            .metadata
            .get("_audit")
            .and_then(|value| value.get("agent_id"))
            .and_then(|value| value.as_str())
            .or_else(|| {
                record
                    .metadata
                    .get("agent_id")
                    .and_then(|value| value.as_str())
            })
            .unwrap_or("unknown")
            .to_string();

        let operation = if record.revision > 1 {
            "update"
        } else {
            "create"
        };
        let content_hash = crate::crypto::hex_encode(Sha256::digest(record.content.as_bytes()));
        let curr_hash = crate::crypto::hex_encode(Sha256::digest(
            format!(
                "{}:{}:{}:{}:{}",
                previous_hash.unwrap_or_default(),
                event_id,
                timestamp,
                operation,
                content_hash
            )
            .as_bytes(),
        ));

        conn.execute(
            "INSERT INTO timeline_events (id, workspace_id, memory_id, sequence, timestamp, operation, summary, details, agent_id, prev_hash, curr_hash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                event_id.clone(),
                workspace_id.to_string(),
                record.id.clone(),
                next_sequence,
                timestamp.clone(),
                operation,
                format!("{} {}", operation, record.path),
                serde_json::to_string(&record.metadata).unwrap_or_default(),
                agent_id.clone(),
                previous_event_id,
                curr_hash
            ],
        )?;

        // Broadcast event if channel exists
        if let Some(tx) = self.event_tx_ref() {
            let _ = tx.send(RealtimeEvent {
                workspace_id: workspace_id.to_string(),
                event_id: event_id.clone(),
                agent_id: agent_id.clone(),
                project_id: None,
                event_type: "timeline_event".to_string(),
                timestamp: timestamp.clone(),
                payload: serde_json::json!({
                    "id": event_id,
                    "memory_id": record.id.clone(),
                    "operation": operation,
                    "timestamp": timestamp,
                    "path": record.path,
                }),
            });
        }

        Ok(())
    }

    /// Perform list timeline events.
    pub(crate) async fn perform_list_timeline_events(
        &self,
        workspace_id: &str,
        since: &str,
    ) -> Result<Vec<RealtimeEvent>> {
        let workspace_id = workspace_id.to_string();
        let since = since.to_string();

        self.conn_provider.with_conn(&self.project_id, move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id, memory_id, sequence, timestamp, operation, summary, details, agent_id FROM timeline_events
                 WHERE workspace_id = ? AND timestamp > ? ORDER BY sequence ASC",
            )?;

            let mut rows = stmt.query(params![workspace_id, since])?;
            let mut events = Vec::new();
            while let Some(row) = rows.next()? {
                let event_id: String = row.get(0)?;
                let agent_id: String = row.get(7)?;
                let timestamp: String = row.get(3)?;
                let details_str: String = row.get(6)?;
                events.push(RealtimeEvent {
                    workspace_id: workspace_id.to_string(),
                    event_id: event_id.clone(),
                    agent_id,
                    project_id: None,
                    event_type: "timeline_event".to_string(),
                    timestamp,
                    payload: serde_json::json!({
                        "id": event_id,
                        "memory_id": row.get::<_, String>(1)?,
                        "sequence": row.get::<_, i64>(2)?,
                        "timestamp": row.get::<_, String>(3)?,
                        "operation": row.get::<_, String>(4)?,
                        "summary": row.get::<_, Option<String>>(5)?,
                        "details": serde_json::from_str::<serde_json::Value>(&details_str).unwrap_or_default(),
                        "agent_id": row.get::<_, String>(7)?,
                    }),
                });
            }
            Ok(events)
        }).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::sqlite_vec_store::VecSqliteStoreConfig;

    fn sample_record(id: &str, workspace_id: &str, revision: u64) -> MemoryRecord {
        MemoryRecord {
            id: id.to_string(),
            workspace_id: workspace_id.to_string(),
            path: format!("notes/{id}"),
            content: format!("audit content for {id} rev {revision}"),
            metadata: serde_json::json!({ "agent_id": "test-agent" }),
            revision,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn timeline_audit_query_uses_composite_index_without_temp_btree() {
        let temp = tempfile::tempdir().unwrap();
        let store = VecSqliteMemoryStore::new(VecSqliteStoreConfig {
            path: temp.path().join("audit_plan.sqlite3"),
            embedding_dimensions: 768,
        })
        .await
        .unwrap();

        let plan: String = store
            .conn_provider
            .with_conn(&store.project_id, |conn| {
                let mut stmt = conn.prepare(
                    "EXPLAIN QUERY PLAN SELECT sequence, id, curr_hash FROM timeline_events WHERE workspace_id = ? ORDER BY sequence DESC, id DESC LIMIT 1",
                )?;
                let details: Vec<String> = stmt
                    .query_map(params!["ws-plan"], |row| row.get::<_, String>(3))?
                    .collect::<std::result::Result<_, _>>()?;
                Ok(details.join(" | "))
            })
            .await
            .unwrap();

        assert!(
            plan.contains("SEARCH timeline_events USING INDEX idx_timeline_workspace_seq"),
            "expected composite index scan, got: {plan}"
        );
        assert!(
            !plan.contains("TEMP B-TREE"),
            "expected no TEMP B-TREE sort, got: {plan}"
        );
    }

    #[tokio::test]
    async fn append_timeline_event_preserves_consecutive_sequences_and_hash_chain() {
        let temp = tempfile::tempdir().unwrap();
        let store = VecSqliteMemoryStore::new(VecSqliteStoreConfig {
            path: temp.path().join("audit_chain.sqlite3"),
            embedding_dimensions: 768,
        })
        .await
        .unwrap();

        let store_clone = store.clone();
        store
            .conn_provider
            .with_conn(&store.project_id, move |conn| {
                store_clone.append_timeline_event(
                    conn,
                    "ws-chain",
                    &sample_record("m1", "ws-chain", 1),
                )?;
                store_clone.append_timeline_event(
                    conn,
                    "ws-chain",
                    &sample_record("m2", "ws-chain", 2),
                )?;
                store_clone.append_timeline_event(
                    conn,
                    "ws-chain",
                    &sample_record("m3", "ws-chain", 3),
                )?;
                store_clone.append_timeline_event(
                    conn,
                    "ws-other",
                    &sample_record("o1", "ws-other", 1),
                )?;
                Ok(())
            })
            .await
            .unwrap();

        let rows: Vec<(i64, String, Option<String>, String)> = store
            .conn_provider
            .with_conn(&store.project_id, |conn| {
                let mut stmt = conn.prepare(
                    "SELECT sequence, id, prev_hash, curr_hash FROM timeline_events WHERE workspace_id = ? ORDER BY sequence ASC",
                )?;
                let collected = stmt
                    .query_map(params!["ws-chain"], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, Option<String>>(2)?,
                            row.get::<_, String>(3)?,
                        ))
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                Ok(collected)
            })
            .await
            .unwrap();

        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].0, 1);
        assert_eq!(rows[1].0, 2);
        assert_eq!(rows[2].0, 3);
        assert_eq!(rows[0].2, None);
        assert_eq!(rows[1].2.as_deref(), Some(rows[0].1.as_str()));
        assert_eq!(rows[2].2.as_deref(), Some(rows[1].1.as_str()));
        assert!(rows
            .iter()
            .all(|row| row.3.bytes().all(|b| b.is_ascii_hexdigit())));
        assert_eq!(rows[0].3.len(), 64);
        assert_eq!(rows[1].3.len(), 64);
        assert_eq!(rows[2].3.len(), 64);
        assert_ne!(rows[0].3, rows[1].3);
        assert_ne!(rows[1].3, rows[2].3);

        let other_seq: (i64, Option<String>) = store
            .conn_provider
            .with_conn(&store.project_id, |conn| {
                Ok(conn.query_row(
                    "SELECT sequence, prev_hash FROM timeline_events WHERE workspace_id = 'ws-other'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(other_seq, (1, None));

        // Older schemas repaired by migrations allow NULL hashes.
        let writer = store.clone();
        store
            .conn_provider
            .with_conn(&store.project_id, move |conn| {
                conn.execute_batch(
                    "ALTER TABLE timeline_events DROP COLUMN curr_hash;
                ALTER TABLE timeline_events ADD COLUMN curr_hash TEXT DEFAULT '';
                UPDATE timeline_events SET curr_hash = NULL WHERE workspace_id = 'ws-other';",
                )?;
                writer.append_timeline_event(
                    conn,
                    "ws-other",
                    &sample_record("o2", "ws-other", 2),
                )?;
                let linked: bool = conn.query_row(
                    "SELECT prev_hash = (SELECT id FROM timeline_events WHERE memory_id = 'o1')
                 FROM timeline_events WHERE memory_id = 'o2' AND sequence = 2",
                    [],
                    |row| row.get(0),
                )?;
                assert!(linked);
                conn.execute(
                    "UPDATE timeline_events SET sequence = ? WHERE memory_id = 'o2'",
                    [i64::MAX],
                )?;
                assert!(writer
                    .append_timeline_event(conn, "ws-other", &sample_record("o3", "ws-other", 1))
                    .is_err());
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    #[ignore = "benchmark: run with --ignored --nocapture"]
    async fn bench_append_timeline_event_50k_rows_tempdir() {
        const SEED_ROWS: i64 = 50_000;
        const ITERS: usize = 100;

        let temp = tempfile::tempdir().unwrap();
        let store = VecSqliteMemoryStore::new(VecSqliteStoreConfig {
            path: temp.path().join("audit_bench.sqlite3"),
            embedding_dimensions: 768,
        })
        .await
        .unwrap();

        let store_clone = store.clone();
        let avg_ms = store
            .conn_provider
            .with_conn(&store.project_id, move |conn| {
                conn.execute_batch("BEGIN IMMEDIATE;")?;
                {
                    let mut stmt = conn.prepare(
                        "INSERT INTO timeline_events (id, workspace_id, memory_id, sequence, timestamp, operation, summary, details, agent_id, prev_hash, curr_hash)
                         VALUES (?1, 'ws-bench', ?2, ?3, '2026-12-30T00:00:00Z', 'create', 'seed', '{}', 'bench', NULL, ?4)",
                    )?;
                    for seq in 1..=SEED_ROWS {
                        let id = format!("seed-{seq:06}");
                        let hash = format!("{seq:064x}");
                        stmt.execute(params![id, format!("mem-{seq}"), seq, hash])?;
                    }
                }
                conn.execute_batch("COMMIT;")?;

                let start = std::time::Instant::now();
                for i in 0..ITERS {
                    let rec = sample_record(&format!("event-{i}"), "ws-bench", 1);
                    store_clone.append_timeline_event(conn, "ws-bench", &rec)?;
                }
                let elapsed = start.elapsed();
                let last: i64 = conn.query_row(
                    "SELECT MAX(sequence) FROM timeline_events WHERE workspace_id = 'ws-bench'",
                    [], |row| row.get(0),
                )?;
                assert_eq!(last, SEED_ROWS + ITERS as i64);
                Ok(elapsed.as_secs_f64() * 1000.0 / ITERS as f64)
            })
            .await
            .unwrap();
        println!("[10WH-TIMELINE] 50k rows x {ITERS} appends: {avg_ms:.4} ms/append");
    }
}
