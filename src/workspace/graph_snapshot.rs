//! Saves the entity graph snapshot in the background.
//!
//! The snapshot holds the whole graph, so writing it on every change made a
//! single delete take seconds. Changes are counted here and one write covers
//! all of them. A process that dies first loses nothing: loading a snapshot
//! brings it up to date with the stored memories (see [`reconcile`]).

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::Mutex;

use crate::memory::entity_graph::{EntityGraph, SharedEntityGraph};
use crate::memory::qmd_memory::QmdMemory;
use crate::memory::store::MemoryStore;

/// How long changes are collected before one write.
pub(super) const SAVE_DELAY: Duration = Duration::from_secs(60);

/// Clock difference allowed between a memory and the snapshot.
const SAVED_AT_MARGIN: jiff::SignedDuration = jiff::SignedDuration::from_secs(60);

pub(super) struct GraphSnapshotSaver {
    graph: SharedEntityGraph,
    store: Arc<dyn MemoryStore>,
    workspace_id: String,
    delay: Duration,
    changes: AtomicU64,
    saved: AtomicU64,
    scheduled: AtomicBool,
    write_lock: Mutex<()>,
}

impl GraphSnapshotSaver {
    pub(super) fn new(
        graph: SharedEntityGraph,
        store: Arc<dyn MemoryStore>,
        workspace_id: String,
        delay: Duration,
    ) -> Arc<Self> {
        Arc::new(Self {
            graph,
            store,
            workspace_id,
            delay,
            changes: AtomicU64::new(0),
            saved: AtomicU64::new(0),
            scheduled: AtomicBool::new(false),
            write_lock: Mutex::new(()),
        })
    }

    /// Record a change of the graph and make sure a write follows.
    pub(super) fn mark_changed(self: &Arc<Self>) {
        self.changes.fetch_add(1, Ordering::SeqCst);
        if self.scheduled.swap(true, Ordering::SeqCst) {
            return;
        }
        let delay = self.delay;
        // Weak: a closed workspace must not keep its store open.
        let saver = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let Some(saver) = saver.upgrade() else {
                return;
            };
            // Cleared before the write: a change made during it schedules another.
            saver.scheduled.store(false, Ordering::SeqCst);
            if let Err(error) = saver.flush().await {
                tracing::warn!(%error, "failed to save entity graph snapshot");
            }
        });
    }

    /// Write the snapshot now if it is out of date. Returns whether it wrote.
    pub(super) async fn flush(&self) -> Result<bool> {
        let _guard = self.write_lock.lock().await;
        let changes = self.changes.load(Ordering::SeqCst);
        if changes == self.saved.load(Ordering::SeqCst) {
            return Ok(false);
        }
        let graph = Arc::clone(&self.graph);
        let json = tokio::task::spawn_blocking(move || graph.export_snapshot_blocking()).await??;
        self.store
            .save_entity_graph_snapshot(&self.workspace_id, &json)
            .await?;
        self.saved.store(changes, Ordering::SeqCst);
        Ok(true)
    }
}

/// Bring a loaded graph up to date with the stored memories: forget those that
/// were deleted and index those written after the snapshot. Returns whether the
/// graph changed.
pub(super) async fn reconcile(graph: &EntityGraph, memory: &QmdMemory) -> Result<bool> {
    // An unloaded pool looks empty and would erase the graph.
    memory.ensure_loaded().await?;
    // Read before the pool: a memory added meanwhile is not taken for deleted.
    let known = graph.memory_ids().await;
    let since = graph
        .saved_at()
        .await
        .and_then(|saved_at| saved_at.checked_sub(SAVED_AT_MARGIN).ok());
    let (deleted, written) = memory
        .with_documents(|docs| {
            let live: HashSet<&str> = docs
                .iter()
                .flat_map(|doc| [doc.id.as_deref(), Some(doc.path.as_str())])
                .flatten()
                .collect();
            let deleted: HashSet<String> = known
                .into_iter()
                .filter(|id| !live.contains(id.as_str()))
                .collect();
            let written: Vec<_> = docs
                .iter()
                .filter(|doc| {
                    let updated_at = doc
                        .metadata
                        .get("updated_at")
                        .and_then(|value| value.as_str())
                        .and_then(|value| value.parse::<jiff::Timestamp>().ok());
                    matches!((updated_at, since), (Some(at), Some(since)) if at >= since)
                })
                .map(|doc| {
                    (
                        doc.id.clone().unwrap_or_else(|| doc.path.clone()),
                        doc.content.clone(),
                        doc.metadata.clone(),
                    )
                })
                .collect();
            (deleted, written)
        })
        .await;

    let changed = !deleted.is_empty() || !written.is_empty();
    if changed {
        tracing::info!(
            deleted = deleted.len(),
            written = written.len(),
            "entity graph snapshot was behind the stored memories"
        );
    }
    graph.remove_memories(&deleted).await;
    for (id, content, metadata) in written {
        graph.upsert_memory(&id, &content, Some(&metadata)).await?;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::store::InMemoryMemoryStore;

    fn saver(delay: Duration) -> (Arc<GraphSnapshotSaver>, Arc<InMemoryMemoryStore>) {
        let store = Arc::new(InMemoryMemoryStore::new());
        let saver = GraphSnapshotSaver::new(
            Arc::new(EntityGraph::new()),
            Arc::clone(&store) as Arc<dyn MemoryStore>,
            "ws".to_string(),
            delay,
        );
        (saver, store)
    }

    async fn saved(store: &InMemoryMemoryStore) -> Option<String> {
        store.load_entity_graph_snapshot("ws").await.unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn many_changes_are_written_once_after_the_delay() {
        let (saver, store) = saver(Duration::from_secs(60));
        for i in 0..20 {
            saver
                .graph
                .upsert_memory(&format!("m{i}"), "Alice works at Acme", None)
                .await
                .unwrap();
            saver.mark_changed();
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
        assert!(saved(&store).await.is_none(), "written before the delay");

        tokio::time::sleep(Duration::from_secs(31)).await;
        // The write runs on a blocking thread, outside the paused clock.
        while saver.saved.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        assert!(saved(&store).await.unwrap().contains("m19"));
        assert_eq!(saver.saved.load(Ordering::SeqCst), 20);
        assert!(!saver.flush().await.unwrap(), "nothing left to write");
    }

    #[tokio::test]
    async fn a_closed_workspace_leaves_no_pending_task_holding_its_store() {
        let (saver, store) = saver(Duration::from_secs(3600));
        saver.mark_changed();
        drop(saver);
        assert_eq!(Arc::strong_count(&store), 1);
    }

    #[tokio::test]
    async fn reconcile_forgets_deleted_memories_and_indexes_new_ones() {
        let graph = Arc::new(EntityGraph::new());
        for id in ["kept", "deleted"] {
            graph
                .upsert_memory(id, &format!("Alice works at Acme{id}"), None)
                .await
                .unwrap();
        }
        let snapshot = tokio::task::spawn_blocking(move || graph.export_snapshot_blocking())
            .await
            .unwrap()
            .unwrap();
        let restored = EntityGraph::new();
        restored.import_json(&snapshot).await.unwrap();

        let doc = |id: &str, content: &str, updated_at: String| {
            crate::memory::qmd_memory::MemoryDocument {
                id: Some(id.to_string()),
                path: format!("notes/{id}"),
                content: content.to_string(),
                metadata: serde_json::json!({ "updated_at": updated_at }),
                ..Default::default()
            }
        };
        let old = "2020-01-01T00:00:00Z".to_string();
        let memory = QmdMemory::new(Arc::new(tokio::sync::RwLock::new(vec![
            doc("kept", "Alice works at Acmekept", old.clone()),
            doc("before", "Dave works at Umbrella", old),
            doc(
                "new",
                "Carol works at Globex",
                jiff::Timestamp::now().to_string(),
            ),
        ])));

        assert!(reconcile(&restored, &memory).await.unwrap());
        let ids = restored.memory_ids().await;
        assert!(ids.contains("kept") && ids.contains("new"), "{ids:?}");
        assert!(!ids.contains("deleted"), "{ids:?}");
        assert!(
            !ids.contains("before"),
            "unchanged memories are not reindexed"
        );
    }
}
