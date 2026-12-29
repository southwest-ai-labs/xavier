//! Synchronized `MemoryStore` facade backed by [`QmdMemory`].
//!
//! Maintenance modules (`DecayManager`, `TgdUtilityPruner`, nightly TGD) keep
//! their `&dyn MemoryStore` interface while every write (`put`, `update`,
//! `delete`, `delete_many`, `set_embedding`) is mirrored into `QmdMemory`.

use std::any::Any as StdAny;
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;

use crate::checkpoint::Checkpoint;
use crate::domain::memory::belief::BeliefEdge;
use crate::memory::access::AccessStats;
use crate::memory::hierarchy::MemoryHierarchyNode;
use crate::memory::qmd_memory::QmdMemory;
use crate::memory::schema::MemoryQueryFilters;
use crate::memory::store::{
    DurableWorkspaceState, HybridSearchMode, HybridSearchResult, MemoryBackend, MemoryRecord,
    MemoryStore, SessionTokenRecord,
};

/// `MemoryStore` adapter that mirrors mutations into its owning [`QmdMemory`].
#[derive(Clone)]
pub struct CoordinatedMemoryStore {
    memory: QmdMemory,
    inner: Arc<dyn MemoryStore>,
}

impl CoordinatedMemoryStore {
    pub(crate) fn new(memory: QmdMemory, inner: Arc<dyn MemoryStore>) -> Self {
        Self { memory, inner }
    }

    async fn upsert_if_matching(
        &self,
        ws: &str,
        doc: crate::memory::qmd_memory::MemoryDocument,
    ) -> Result<()> {
        if ws == self.memory.workspace_id() {
            self.memory.index_upsert(doc).await?;
        }
        Ok(())
    }
}

macro_rules! impl_coordinated_memory_store {
    ($(async fn $name:ident(&self $(, $arg:ident : $ty:ty)*) -> $ret:ty;)*) => {
        #[async_trait]
        impl MemoryStore for CoordinatedMemoryStore {
            fn backend(&self) -> MemoryBackend { self.inner.backend() }
            fn as_any(&self) -> &dyn StdAny { self }

            async fn put(&self, record: MemoryRecord) -> Result<()> {
                let (ws, doc) = (record.workspace_id.clone(), record.to_document());
                self.inner.put(record).await?;
                self.upsert_if_matching(&ws, doc).await
            }

            async fn put_without_embedding(&self, record: MemoryRecord) -> Result<()> {
                let (ws, doc) = (record.workspace_id.clone(), record.to_document());
                self.inner.put_without_embedding(record).await?;
                self.upsert_if_matching(&ws, doc).await
            }

            async fn set_embedding(&self, ws: &str, id: &str, emb: Vec<f32>) -> Result<()> {
                self.inner.set_embedding(ws, id, emb).await?;
                if ws == self.memory.workspace_id() {
                    if let Ok(Some(rec)) = self.inner.get(ws, id).await {
                        self.memory.index_upsert(rec.to_document()).await?;
                    } else {
                        self.memory.invalidate_cache().await;
                    }
                }
                Ok(())
            }

            async fn update(&self, record: MemoryRecord) -> Result<()> {
                let (ws, doc) = (record.workspace_id.clone(), record.to_document());
                self.inner.update(record).await?;
                self.upsert_if_matching(&ws, doc).await
            }

            async fn delete(&self, ws: &str, id: &str) -> Result<Option<MemoryRecord>> {
                let removed = self.inner.delete(ws, id).await?;
                if ws == self.memory.workspace_id() {
                    let evicted = match removed.as_ref() {
                        Some(rec) => self.memory.index_remove_deleted(std::slice::from_ref(&rec.id)).await?,
                        None => 0,
                    };
                    if evicted == 0 {
                        let _ = self.memory.index_remove(id).await?;
                    }
                }
                Ok(removed)
            }

            async fn delete_many(&self, ws: &str, ids: &[String]) -> Result<usize> {
                let deleted = self.inner.delete_many(ws, ids).await?;
                if ws == self.memory.workspace_id() && !ids.is_empty() {
                    self.memory.index_remove_deleted(ids).await?;
                }
                Ok(deleted)
            }

            $(
                async fn $name(&self $(, $arg: $ty)*) -> $ret {
                    self.inner.$name($($arg),*).await
                }
            )*
        }
    };
}

impl_coordinated_memory_store! {
    async fn health(&self) -> Result<String>;
    async fn compact(&self) -> Result<()>;
    async fn db_size(&self) -> Result<Option<u64>>;
    async fn get(&self, ws: &str, id: &str) -> Result<Option<MemoryRecord>>;
    async fn list(&self, ws: &str) -> Result<Vec<MemoryRecord>>;
    async fn search(&self, ws: &str, q: &str, f: Option<&MemoryQueryFilters>) -> Result<Vec<MemoryRecord>>;
    async fn hybrid_search(&self, ws: &str, q: &str, m: HybridSearchMode, f: Option<&MemoryQueryFilters>, lim: usize) -> Result<Vec<HybridSearchResult>>;
    async fn load_workspace_state(&self, ws: &str) -> Result<DurableWorkspaceState>;
    async fn save_beliefs(&self, ws: &str, beliefs: Vec<BeliefEdge>) -> Result<()>;
    async fn save_session_token(&self, ws: &str, token: SessionTokenRecord) -> Result<()>;
    async fn is_session_token_valid(&self, ws: &str, token: &str) -> Result<bool>;
    async fn save_checkpoint(&self, ws: &str, cp: Checkpoint) -> Result<()>;
    async fn load_checkpoint(&self, ws: &str, tid: &str, name: &str) -> Result<Option<Checkpoint>>;
    async fn list_checkpoints(&self, ws: &str, tid: &str) -> Result<Vec<Checkpoint>>;
    async fn delete_checkpoint(&self, ws: &str, tid: &str, name: &str) -> Result<()>;
    async fn cleanup_orphans(&self) -> Result<usize>;
    async fn list_workspaces(&self) -> Result<Vec<String>>;
    async fn ls(&self, ws: &str, path: &str) -> Result<Vec<MemoryHierarchyNode>>;
    async fn ensure_access_instrumentation(&self) -> Result<()>;
    async fn record_accesses(&self, ws: &str, entries: &[(String, u64)]) -> Result<usize>;
    async fn load_access_stats(&self, ws: &str) -> Result<Vec<(String, AccessStats)>>;
    async fn read_maintenance_meta(&self, key: &str) -> Result<Option<jiff::Timestamp>>;
}

#[cfg(test)]
mod tests {
    use std::{path::Path, sync::Arc};

    use async_trait::async_trait;
    use jiff::{Span, Timestamp};
    use serde_json::json;
    use serial_test::serial;
    use tokio::sync::RwLock as AsyncRwLock;

    use crate::domain::cycle_breaks::w30_06::SemanticCompactor;
    use crate::memory::{
        access::{OBSERVATION_STARTED_AT_KEY, RECORDER},
        decay::DecayManager,
        manager::{MemoryAction, MemoryManager, MemoryManagerConfig},
        qmd_memory::{MemoryDocument, QmdMemory},
        sqlite_vec_store::{VecSqliteMemoryStore, VecSqliteStoreConfig},
        store::MemoryStore,
    };

    async fn open_qmd(db: &Path, ws: &str) -> (Arc<QmdMemory>, VecSqliteMemoryStore) {
        let cfg = VecSqliteStoreConfig {
            path: db.to_path_buf(),
            embedding_dimensions: 4,
        };
        let store = VecSqliteMemoryStore::new(cfg).await.expect("open store");
        store.ensure_access_instrumentation().await.unwrap();
        let qmd = Arc::new(QmdMemory::new_with_workspace(
            Arc::new(AsyncRwLock::new(Vec::new())),
            ws,
        ));
        qmd.set_store(Arc::new(store.clone())).await;
        qmd.init().await.unwrap();
        (qmd, store)
    }

    fn doc(id: &str, text: &str, meta: serde_json::Value, emb: Vec<f32>) -> MemoryDocument {
        MemoryDocument {
            id: Some(id.into()),
            path: format!("notes/{id}.md"),
            content: text.into(),
            metadata: meta,
            content_vector: (!emb.is_empty()).then(|| emb.clone()),
            embedding: emb,
            ..Default::default()
        }
    }

    async fn hits(qmd: &QmdMemory, q: &str) -> usize {
        qmd.search_with_cache(q, 10).await.unwrap().documents.len()
    }

    fn days_ago(d: i64) -> String {
        Timestamp::now()
            .checked_sub(Span::new().hours(d * 24))
            .unwrap()
            .to_string()
    }

    async fn seed_tgd(db: &Path, ws: &str, tok: &str) -> (Arc<QmdMemory>, MemoryManager) {
        let started = days_ago(45);
        let conn = rusqlite::Connection::open(db).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS maintenance_meta (\
             key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT NOT NULL);",
        )
        .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO maintenance_meta (key,value,updated_at) VALUES (?1,?2,?3)",
            rusqlite::params![OBSERVATION_STARTED_AT_KEY, started, started],
        )
        .unwrap();
        drop(conn);

        let (qmd, store) = open_qmd(db, ws).await;
        let old = days_ago(60);
        let stale_meta =
            json!({"kind": "note", "utility_score": 0.1, "created_at": old, "updated_at": old});
        qmd.add(doc(
            "stale-1",
            &format!("stale {tok}"),
            stale_meta,
            vec![0.1; 4],
        ))
        .await
        .unwrap();
        for i in 0..5 {
            qmd.add(doc(
                &format!("k-{i}"),
                &format!("keep {i}"),
                json!({"kind": "note"}),
                vec![0.5; 4],
            ))
            .await
            .unwrap();
        }
        store
            .record_accesses(ws, &[("k-0".into(), 3)])
            .await
            .unwrap();
        (Arc::clone(&qmd), MemoryManager::new(qmd, None))
    }

    #[tokio::test]
    async fn decay_via_coordinated_store_evicts_pruned_rows_before_and_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("decay.sqlite3");
        let ws = "ws-decay-sync";
        let (qmd, store) = open_qmd(&db, ws).await;

        let eph_meta = json!({"kind": "note", "memory_priority": "ephemeral", "last_accessed_at": days_ago(10)});
        let mut eph = doc("p1", "ephemeralsentinelalpha", eph_meta, vec![]);
        eph.score = 0.5;
        qmd.add(eph).await.unwrap();

        let med_meta =
            json!({"kind": "note", "memory_priority": "medium", "last_accessed_at": days_ago(45)});
        let mut med = doc("u1", "mediumkeepbeta", med_meta, vec![]);
        med.score = 0.8;
        qmd.add(med).await.unwrap();

        assert_eq!(hits(&qmd, "ephemeralsentinelalpha").await, 1);
        let coord = qmd.coordinated_store().await.unwrap();
        let report = DecayManager::with_defaults()
            .decay_workspace_memories(&*coord, ws)
            .await
            .unwrap();
        assert_eq!((report.pruned_count, report.decayed_count), (1, 1));
        assert_eq!(hits(&qmd, "ephemeralsentinelalpha").await, 0);
        assert!(store.get(ws, "p1").await.unwrap().is_none());
        assert!(qmd.get("u1").await.unwrap().unwrap().score < 0.8);

        drop((coord, qmd, store));
        let (reopened, _) = open_qmd(&db, ws).await;
        assert_eq!(hits(&reopened, "ephemeralsentinelalpha").await, 0);
    }

    #[tokio::test]
    #[serial]
    async fn gc_pass3_and_nightly_consolidate_evict_pruned_rows_before_and_after_restart() {
        RECORDER.reset();
        let dir = tempfile::tempdir().unwrap();

        let gc_db = dir.path().join("gc.sqlite3");
        let (gc_qmd, gc_mgr) = seed_tgd(&gc_db, "ws-gc-sync", "gcprunetoken").await;
        assert_eq!(hits(&gc_qmd, "gcprunetoken").await, 1);
        assert_eq!(
            gc_mgr.garbage_collect().await.unwrap().low_utility_pruned,
            1
        );
        assert_eq!(hits(&gc_qmd, "gcprunetoken").await, 0);
        drop((gc_mgr, gc_qmd));
        let (gc_reopened, _) = open_qmd(&gc_db, "ws-gc-sync").await;
        assert_eq!(hits(&gc_reopened, "gcprunetoken").await, 0);

        RECORDER.reset();
        let nc_db = dir.path().join("nightly.sqlite3");
        let (nc_qmd, nc_mgr) = seed_tgd(&nc_db, "ws-nightly-sync", "nightlyprunetoken").await;
        assert_eq!(hits(&nc_qmd, "nightlyprunetoken").await, 1);
        nc_mgr.nightly_consolidate().await.unwrap();
        assert_eq!(hits(&nc_qmd, "nightlyprunetoken").await, 0);
        drop((nc_mgr, nc_qmd));
        let (nc_reopened, _) = open_qmd(&nc_db, "ws-nightly-sync").await;
        assert_eq!(hits(&nc_reopened, "nightlyprunetoken").await, 0);
        RECORDER.reset();
    }

    struct StubCompactor(&'static str);

    #[async_trait]
    impl SemanticCompactor for StubCompactor {
        async fn compact_document(&self, _prompt: &str) -> Option<String> {
            Some(self.0.to_string())
        }
    }

    #[tokio::test]
    async fn compact_semantically_and_update_action_clear_stale_embeddings() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("embed_inv.sqlite3");
        let ws = "ws-embed-inv";
        let (qmd, store) = open_qmd(&db, ws).await;
        let cfg = MemoryManagerConfig {
            compression_threshold_bytes: 50,
            ..Default::default()
        };
        let mgr = MemoryManager::with_config(Arc::clone(&qmd), None, cfg);
        let v = vec![0.25, 0.5, 0.75, 1.0];
        let seed = [
            (
                "d-compact",
                "Verbose original memory content exceeding fifty bytes easily.",
            ),
            ("d-action", "Short original note"),
            ("d-meta", "Unchanged body"),
        ];
        for (id, body) in seed {
            qmd.add(doc(id, body, json!({"kind": "note"}), v.clone()))
                .await
                .unwrap();
        }

        let compacted = mgr
            .compact_semantically(&StubCompactor("Dense summary"))
            .await
            .unwrap();
        assert_eq!(compacted.documents_affected, 1);
        let actions = vec![
            MemoryAction::Update {
                doc_id: "d-action".into(),
                new_content: "Updated note body".into(),
            },
            MemoryAction::Curate {
                doc_id: "d-meta".into(),
            },
        ];
        assert_eq!(mgr.execute_actions(actions).await.unwrap(), 2);

        for id in ["d-compact", "d-action"] {
            let live = qmd.get(id).await.unwrap().unwrap();
            assert!(live.embedding.is_empty() && live.content_vector.is_none());
            let rec = store.get(ws, id).await.unwrap().unwrap();
            assert!(rec.embedding.is_empty() && rec.embedding_status == "pending");
        }
        assert_eq!(qmd.get("d-meta").await.unwrap().unwrap().embedding, v);

        drop((mgr, qmd, store));
        let (reopened, rstore) = open_qmd(&db, ws).await;
        for id in ["d-compact", "d-action"] {
            let live = reopened.get(id).await.unwrap().unwrap();
            assert!(live.embedding.is_empty());
            let rec = rstore.get(ws, id).await.unwrap().unwrap();
            assert!(rec.embedding.is_empty() && rec.embedding_status == "pending");
        }
        assert_eq!(reopened.get("d-meta").await.unwrap().unwrap().embedding, v);
    }
}
