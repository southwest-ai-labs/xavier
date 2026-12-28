//! Manifest building and reconciliation for memory sync.
//!
//! A manifest is a compact snapshot of all chunks known to a store,
//! used to determine what has changed between two peers.

use anyhow::Result;
use sha2::{Digest, Sha256};

use crate::memory::store::MemoryStore;
use crate::security::clearance::{can_access, level_from_metadata, ClearanceLevel};

use super::{Manifest, ManifestEntry};

/// Build a full manifest from a MemoryStore.
///
/// Enumerates every record in every workspace and produces a compact
/// entry for each, suitable for transmission between peers.
pub async fn build_manifest(store: &dyn MemoryStore) -> Result<Manifest> {
    build_manifest_internal(store, None).await
}

/// Build a clearance-filtered manifest from a MemoryStore.
///
/// Filters each loaded record in memory against `caller_clearance` during the
/// workspace `store.list` scan so callers do not re-fetch records via `store.get`.
pub async fn build_manifest_for_clearance(
    store: &dyn MemoryStore,
    caller_clearance: ClearanceLevel,
) -> Result<Manifest> {
    build_manifest_internal(store, Some(caller_clearance)).await
}

async fn build_manifest_internal(
    store: &dyn MemoryStore,
    caller_clearance: Option<ClearanceLevel>,
) -> Result<Manifest> {
    let workspaces = store.list_workspaces().await?;
    let mut entries = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for workspace_id in &workspaces {
        let records = store.list(workspace_id).await?;
        for rec in &records {
            if let Some(caller_clearance) = caller_clearance {
                let rec_level = rec.clearance.max(level_from_metadata(&rec.metadata));
                if !can_access(caller_clearance, rec_level) {
                    continue;
                }
            }

            // Dedup by chunk_hash (sha256 of path, revision, updated_at)
            let mut hasher = Sha256::new();
            hasher.update(rec.path.as_bytes());
            hasher.update(rec.revision.to_le_bytes());
            hasher.update(rec.updated_at.as_second().to_le_bytes());
            let hash = crate::crypto::hex_encode(hasher.finalize());

            if seen.insert(hash.clone()) {
                entries.push(ManifestEntry {
                    chunk_hash: hash,
                    namespace: rec.workspace_id.clone(),
                    revision: rec.revision,
                    updated_at: rec.updated_at,
                    size_bytes: rec.content.len() as u64,
                    record_path: Some(rec.path.clone()),
                    deleted: false,
                });
            }
        }

        let tombstones = store.list_tombstones(workspace_id).await?;
        for tomb in &tombstones {
            if records
                .iter()
                .any(|r| r.path == tomb.path && r.updated_at > tomb.deleted_at)
            {
                continue;
            }
            if let Some(caller_clearance) = caller_clearance {
                let tomb_level = crate::memory::schema::normalize_metadata(
                    &tomb.path,
                    serde_json::Value::Object(serde_json::Map::new()),
                    &tomb.workspace_id,
                    None,
                )
                .map(|m| level_from_metadata(&m))
                .unwrap_or(ClearanceLevel::TopSecret);
                if !can_access(caller_clearance, tomb_level) {
                    continue;
                }
            }
            let mut hasher = Sha256::new();
            hasher.update(b"tombstone:");
            hasher.update(tomb.path.as_bytes());
            hasher.update(tomb.revision.to_le_bytes());
            hasher.update(tomb.deleted_at.as_second().to_le_bytes());
            let hash = crate::crypto::hex_encode(hasher.finalize());

            if seen.insert(hash.clone()) {
                entries.push(ManifestEntry {
                    chunk_hash: hash,
                    namespace: tomb.workspace_id.clone(),
                    revision: tomb.revision,
                    updated_at: tomb.deleted_at,
                    size_bytes: 0,
                    record_path: Some(tomb.path.clone()),
                    deleted: true,
                });
            }
        }
    }

    Ok(entries)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::memory::store::{MemoryRecord, MemoryStore};
    use std::sync::Arc;

    /// A minimal in-memory store for testing.
    pub(crate) struct TestStore {
        pub(crate) records: std::sync::Mutex<Vec<MemoryRecord>>,
    }

    #[async_trait::async_trait]
    impl MemoryStore for TestStore {
        fn backend(&self) -> crate::memory::store::MemoryBackend {
            crate::memory::store::MemoryBackend::Memory
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
        async fn health(&self) -> std::result::Result<String, anyhow::Error> {
            Ok("ok".into())
        }
        async fn put(
            &self,
            record: crate::memory::store::MemoryRecord,
        ) -> std::result::Result<(), anyhow::Error> {
            let mut records = self.records.lock().unwrap();
            // Replace existing record with same id, or append
            if let Some(pos) = records
                .iter()
                .position(|r| r.id == record.id || r.path == record.path)
            {
                records[pos] = record;
            } else {
                records.push(record);
            }
            Ok(())
        }
        async fn get(
            &self,
            _workspace_id: &str,
            id_or_path: &str,
        ) -> std::result::Result<Option<crate::memory::store::MemoryRecord>, anyhow::Error>
        {
            let records = self.records.lock().unwrap();
            Ok(records
                .iter()
                .find(|r| r.path == id_or_path || r.id == id_or_path)
                .cloned())
        }
        async fn update(
            &self,
            _record: crate::memory::store::MemoryRecord,
        ) -> std::result::Result<(), anyhow::Error> {
            Ok(())
        }
        async fn delete(
            &self,
            _workspace_id: &str,
            id_or_path: &str,
        ) -> std::result::Result<Option<crate::memory::store::MemoryRecord>, anyhow::Error>
        {
            let mut records = self.records.lock().unwrap();
            let pos = records
                .iter()
                .position(|r| r.path == id_or_path || r.id == id_or_path);
            match pos {
                Some(i) => Ok(Some(records.remove(i))),
                None => Ok(None),
            }
        }
        async fn list(
            &self,
            _workspace_id: &str,
        ) -> std::result::Result<Vec<MemoryRecord>, anyhow::Error> {
            let records = self.records.lock().unwrap();
            Ok(records.clone())
        }
        async fn list_workspaces(&self) -> std::result::Result<Vec<String>, anyhow::Error> {
            let records = self.records.lock().unwrap();
            let mut seen = std::collections::HashSet::new();
            let mut ids = Vec::new();
            for rec in records.iter() {
                if seen.insert(rec.workspace_id.clone()) {
                    ids.push(rec.workspace_id.clone());
                }
            }
            Ok(ids)
        }
        async fn search(
            &self,
            _workspace_id: &str,
            _query: &str,
            _filters: Option<&crate::memory::schema::MemoryQueryFilters>,
        ) -> std::result::Result<Vec<MemoryRecord>, anyhow::Error> {
            Ok(Vec::new())
        }
        async fn load_workspace_state(
            &self,
            _workspace_id: &str,
        ) -> std::result::Result<crate::memory::store::DurableWorkspaceState, anyhow::Error>
        {
            anyhow::bail!("not implemented")
        }
        async fn save_beliefs(
            &self,
            _workspace_id: &str,
            _beliefs: Vec<crate::domain::memory::belief::BeliefEdge>,
        ) -> std::result::Result<(), anyhow::Error> {
            Ok(())
        }
        async fn save_session_token(
            &self,
            _workspace_id: &str,
            _token: crate::memory::store::SessionTokenRecord,
        ) -> std::result::Result<(), anyhow::Error> {
            Ok(())
        }
        async fn is_session_token_valid(
            &self,
            _workspace_id: &str,
            _token: &str,
        ) -> std::result::Result<bool, anyhow::Error> {
            Ok(false)
        }
        async fn save_checkpoint(
            &self,
            _workspace_id: &str,
            _checkpoint: crate::checkpoint::Checkpoint,
        ) -> std::result::Result<(), anyhow::Error> {
            Ok(())
        }
        async fn load_checkpoint(
            &self,
            _workspace_id: &str,
            _task_id: &str,
            _name: &str,
        ) -> std::result::Result<Option<crate::checkpoint::Checkpoint>, anyhow::Error> {
            Ok(None)
        }
        async fn list_checkpoints(
            &self,
            _workspace_id: &str,
            _task_id: &str,
        ) -> std::result::Result<Vec<crate::checkpoint::Checkpoint>, anyhow::Error> {
            Ok(Vec::new())
        }
        async fn delete_checkpoint(
            &self,
            _workspace_id: &str,
            _task_id: &str,
            _name: &str,
        ) -> std::result::Result<(), anyhow::Error> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn test_build_manifest_empty_store() {
        let store = Arc::new(TestStore {
            records: std::sync::Mutex::new(Vec::new()),
        });
        let manifest = build_manifest(&*store).await.unwrap();
        assert!(manifest.is_empty(), "empty store → empty manifest");
    }

    #[tokio::test]
    async fn test_build_manifest_with_records() {
        use jiff::Timestamp;

        let store = Arc::new(TestStore {
            records: std::sync::Mutex::new(vec![MemoryRecord {
                id: "rec1".into(),
                workspace_id: "default".into(),
                path: "/memories/test".into(),
                content: "hello world".into(),
                metadata: serde_json::Value::Null,
                embedding: vec![],
                created_at: Timestamp::now(),
                updated_at: Timestamp::now(),
                revision: 1,
                primary: false,
                parent_id: None,
                cluster_id: None,
                level: Default::default(),
                relation: None,
                clearance: Default::default(),
                revisions: vec![],
                encrypted_dek: None,
                content_iv: None,
                metadata_iv: None,
                score: 0.0,
                deleted_at: None,
                embedding_status: "ok".into(),
                embedding_attempts: 0,
            }]),
        });
        let manifest = build_manifest(&*store).await.unwrap();
        assert_eq!(manifest.len(), 1, "one record → one manifest entry");
        assert_eq!(manifest[0].namespace, "default");
    }

    /// Counting in-memory store that filters `list` by workspace and records
    /// `get`, `list`, and `list_workspaces` call counts.
    pub(crate) struct CountingStore {
        records: std::sync::Mutex<Vec<MemoryRecord>>,
        get_calls: std::sync::atomic::AtomicUsize,
        list_calls: std::sync::atomic::AtomicUsize,
        list_workspaces_calls: std::sync::atomic::AtomicUsize,
    }

    impl CountingStore {
        pub(crate) fn new(records: Vec<MemoryRecord>) -> Self {
            Self {
                records: std::sync::Mutex::new(records),
                get_calls: std::sync::atomic::AtomicUsize::new(0),
                list_calls: std::sync::atomic::AtomicUsize::new(0),
                list_workspaces_calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        pub(crate) fn reset_counts(&self) {
            use std::sync::atomic::Ordering;
            self.get_calls.store(0, Ordering::SeqCst);
            self.list_calls.store(0, Ordering::SeqCst);
            self.list_workspaces_calls.store(0, Ordering::SeqCst);
        }

        pub(crate) fn get_calls(&self) -> usize {
            self.get_calls.load(std::sync::atomic::Ordering::SeqCst)
        }

        pub(crate) fn list_calls(&self) -> usize {
            self.list_calls.load(std::sync::atomic::Ordering::SeqCst)
        }

        pub(crate) fn list_workspaces_calls(&self) -> usize {
            self.list_workspaces_calls
                .load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl MemoryStore for CountingStore {
        fn backend(&self) -> crate::memory::store::MemoryBackend {
            crate::memory::store::MemoryBackend::Memory
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
        async fn health(&self) -> std::result::Result<String, anyhow::Error> {
            Ok("ok".into())
        }
        async fn put(&self, record: MemoryRecord) -> std::result::Result<(), anyhow::Error> {
            self.records.lock().unwrap().push(record);
            Ok(())
        }
        async fn get(
            &self,
            workspace_id: &str,
            id_or_path: &str,
        ) -> std::result::Result<Option<MemoryRecord>, anyhow::Error> {
            self.get_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let records = self.records.lock().unwrap();
            Ok(records
                .iter()
                .find(|r| {
                    r.workspace_id == workspace_id && (r.path == id_or_path || r.id == id_or_path)
                })
                .cloned())
        }
        async fn update(&self, _record: MemoryRecord) -> std::result::Result<(), anyhow::Error> {
            Ok(())
        }
        async fn delete(
            &self,
            _workspace_id: &str,
            _id_or_path: &str,
        ) -> std::result::Result<Option<MemoryRecord>, anyhow::Error> {
            Ok(None)
        }
        async fn list(
            &self,
            workspace_id: &str,
        ) -> std::result::Result<Vec<MemoryRecord>, anyhow::Error> {
            self.list_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let records = self.records.lock().unwrap();
            Ok(records
                .iter()
                .filter(|r| r.workspace_id == workspace_id)
                .cloned()
                .collect())
        }
        async fn list_workspaces(&self) -> std::result::Result<Vec<String>, anyhow::Error> {
            self.list_workspaces_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let records = self.records.lock().unwrap();
            let mut seen = std::collections::HashSet::new();
            let mut ids = Vec::new();
            for rec in records.iter() {
                if seen.insert(rec.workspace_id.clone()) {
                    ids.push(rec.workspace_id.clone());
                }
            }
            Ok(ids)
        }
        async fn search(
            &self,
            _workspace_id: &str,
            _query: &str,
            _filters: Option<&crate::memory::schema::MemoryQueryFilters>,
        ) -> std::result::Result<Vec<MemoryRecord>, anyhow::Error> {
            Ok(Vec::new())
        }
        async fn load_workspace_state(
            &self,
            _workspace_id: &str,
        ) -> std::result::Result<crate::memory::store::DurableWorkspaceState, anyhow::Error>
        {
            anyhow::bail!("not implemented")
        }
        async fn save_beliefs(
            &self,
            _workspace_id: &str,
            _beliefs: Vec<crate::domain::memory::belief::BeliefEdge>,
        ) -> std::result::Result<(), anyhow::Error> {
            Ok(())
        }
        async fn save_session_token(
            &self,
            _workspace_id: &str,
            _token: crate::memory::store::SessionTokenRecord,
        ) -> std::result::Result<(), anyhow::Error> {
            Ok(())
        }
        async fn is_session_token_valid(
            &self,
            _workspace_id: &str,
            _token: &str,
        ) -> std::result::Result<bool, anyhow::Error> {
            Ok(false)
        }
        async fn save_checkpoint(
            &self,
            _workspace_id: &str,
            _checkpoint: crate::checkpoint::Checkpoint,
        ) -> std::result::Result<(), anyhow::Error> {
            Ok(())
        }
        async fn load_checkpoint(
            &self,
            _workspace_id: &str,
            _task_id: &str,
            _name: &str,
        ) -> std::result::Result<Option<crate::checkpoint::Checkpoint>, anyhow::Error> {
            Ok(None)
        }
        async fn list_checkpoints(
            &self,
            _workspace_id: &str,
            _task_id: &str,
        ) -> std::result::Result<Vec<crate::checkpoint::Checkpoint>, anyhow::Error> {
            Ok(Vec::new())
        }
        async fn delete_checkpoint(
            &self,
            _workspace_id: &str,
            _task_id: &str,
            _name: &str,
        ) -> std::result::Result<(), anyhow::Error> {
            Ok(())
        }
    }

    pub(crate) fn make_clearance_record(
        id: &str,
        workspace_id: &str,
        path: &str,
        clearance: ClearanceLevel,
        metadata: serde_json::Value,
    ) -> MemoryRecord {
        let now = jiff::Timestamp::from_second(1_700_000_000).unwrap();
        MemoryRecord {
            id: id.into(),
            workspace_id: workspace_id.into(),
            path: path.into(),
            content: format!("content for {id}"),
            metadata,
            embedding: vec![],
            created_at: now,
            updated_at: now,
            revision: 1,
            primary: false,
            parent_id: None,
            cluster_id: None,
            level: Default::default(),
            relation: None,
            clearance,
            revisions: vec![],
            encrypted_dek: None,
            content_iv: None,
            metadata_iv: None,
            score: 0.0,
            deleted_at: None,
            embedding_status: "ok".into(),
            embedding_attempts: 0,
        }
    }

    #[tokio::test]
    async fn test_build_manifest_for_clearance_filters_field_and_metadata_with_zero_gets() {
        let store = Arc::new(CountingStore::new(vec![
            make_clearance_record(
                "r-unclass",
                "ws-alpha",
                "/memories/unclassified",
                ClearanceLevel::Unclassified,
                serde_json::json!({ "clearance": "unclassified" }),
            ),
            make_clearance_record(
                "r-default-internal",
                "ws-alpha",
                "/memories/default-internal",
                ClearanceLevel::Unclassified,
                serde_json::Value::Null,
            ),
            make_clearance_record(
                "r-field-confidential",
                "ws-beta",
                "/memories/field-confidential",
                ClearanceLevel::Confidential,
                serde_json::json!({ "clearance": "unclassified" }),
            ),
            make_clearance_record(
                "r-meta-secret",
                "ws-beta",
                "/memories/meta-secret",
                ClearanceLevel::Unclassified,
                serde_json::json!({ "clearance": "secret" }),
            ),
            make_clearance_record(
                "r-meta-typo-topsecret",
                "ws-gamma",
                "/memories/meta-typo",
                ClearanceLevel::Unclassified,
                serde_json::json!({ "clearance": "unknown_level" }),
            ),
        ]));

        let cases = [
            (ClearanceLevel::Unclassified, vec!["/memories/unclassified"]),
            (
                ClearanceLevel::Internal,
                vec!["/memories/unclassified", "/memories/default-internal"],
            ),
            (
                ClearanceLevel::Confidential,
                vec![
                    "/memories/unclassified",
                    "/memories/default-internal",
                    "/memories/field-confidential",
                ],
            ),
            (
                ClearanceLevel::Secret,
                vec![
                    "/memories/unclassified",
                    "/memories/default-internal",
                    "/memories/field-confidential",
                    "/memories/meta-secret",
                ],
            ),
            (
                ClearanceLevel::TopSecret,
                vec![
                    "/memories/unclassified",
                    "/memories/default-internal",
                    "/memories/field-confidential",
                    "/memories/meta-secret",
                    "/memories/meta-typo",
                ],
            ),
        ];

        for (caller_clearance, expected_paths) in cases {
            store.reset_counts();
            let filtered = build_manifest_for_clearance(&*store, caller_clearance)
                .await
                .unwrap();

            assert_eq!(
                store.get_calls(),
                0,
                "build_manifest_for_clearance must never call store.get"
            );
            assert_eq!(store.list_workspaces_calls(), 1);
            assert_eq!(store.list_calls(), 3, "expected 1 list call per workspace");

            let actual_paths: Vec<&str> = filtered
                .iter()
                .filter_map(|e| e.record_path.as_deref())
                .collect();
            assert_eq!(
                actual_paths, expected_paths,
                "unexpected entries for clearance {caller_clearance:?}"
            );

            // Verify byte-for-byte JSON parity against baseline build_manifest + store.get loop.
            let full = build_manifest(&*store).await.unwrap();
            let mut baseline = Vec::new();
            for entry in full {
                if let Some(ref path) = entry.record_path {
                    if let Some(rec) = store.get(&entry.namespace, path).await.unwrap() {
                        let rec_level = rec.clearance.max(level_from_metadata(&rec.metadata));
                        if can_access(caller_clearance, rec_level) {
                            baseline.push(entry);
                        }
                    }
                }
            }
            assert_eq!(
                serde_json::to_string(&filtered).unwrap(),
                serde_json::to_string(&baseline).unwrap(),
                "JSON payload mismatch for clearance {caller_clearance:?}"
            );
        }
    }

    struct CountingProxyStore<S> {
        inner: S,
        get_calls: std::sync::atomic::AtomicUsize,
        list_calls: std::sync::atomic::AtomicUsize,
        list_workspaces_calls: std::sync::atomic::AtomicUsize,
    }

    impl<S> CountingProxyStore<S> {
        fn new(inner: S) -> Self {
            Self {
                inner,
                get_calls: std::sync::atomic::AtomicUsize::new(0),
                list_calls: std::sync::atomic::AtomicUsize::new(0),
                list_workspaces_calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn reset_counts(&self) {
            use std::sync::atomic::Ordering;
            self.get_calls.store(0, Ordering::SeqCst);
            self.list_calls.store(0, Ordering::SeqCst);
            self.list_workspaces_calls.store(0, Ordering::SeqCst);
        }
    }

    #[async_trait::async_trait]
    impl<S: MemoryStore + 'static> MemoryStore for CountingProxyStore<S> {
        fn backend(&self) -> crate::memory::store::MemoryBackend {
            self.inner.backend()
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
        async fn health(&self) -> std::result::Result<String, anyhow::Error> {
            self.inner.health().await
        }
        async fn put(&self, record: MemoryRecord) -> std::result::Result<(), anyhow::Error> {
            self.inner.put(record).await
        }
        async fn get(
            &self,
            workspace_id: &str,
            id_or_path: &str,
        ) -> std::result::Result<Option<MemoryRecord>, anyhow::Error> {
            self.get_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.get(workspace_id, id_or_path).await
        }
        async fn update(&self, record: MemoryRecord) -> std::result::Result<(), anyhow::Error> {
            self.inner.update(record).await
        }
        async fn delete(
            &self,
            workspace_id: &str,
            id_or_path: &str,
        ) -> std::result::Result<Option<MemoryRecord>, anyhow::Error> {
            self.inner.delete(workspace_id, id_or_path).await
        }
        async fn list(
            &self,
            workspace_id: &str,
        ) -> std::result::Result<Vec<MemoryRecord>, anyhow::Error> {
            self.list_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.list(workspace_id).await
        }
        async fn list_workspaces(&self) -> std::result::Result<Vec<String>, anyhow::Error> {
            self.list_workspaces_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.list_workspaces().await
        }
        async fn search(
            &self,
            workspace_id: &str,
            query: &str,
            filters: Option<&crate::memory::schema::MemoryQueryFilters>,
        ) -> std::result::Result<Vec<MemoryRecord>, anyhow::Error> {
            self.inner.search(workspace_id, query, filters).await
        }
        async fn load_workspace_state(
            &self,
            workspace_id: &str,
        ) -> std::result::Result<crate::memory::store::DurableWorkspaceState, anyhow::Error>
        {
            self.inner.load_workspace_state(workspace_id).await
        }
        async fn save_beliefs(
            &self,
            workspace_id: &str,
            beliefs: Vec<crate::domain::memory::belief::BeliefEdge>,
        ) -> std::result::Result<(), anyhow::Error> {
            self.inner.save_beliefs(workspace_id, beliefs).await
        }
        async fn save_session_token(
            &self,
            workspace_id: &str,
            token: crate::memory::store::SessionTokenRecord,
        ) -> std::result::Result<(), anyhow::Error> {
            self.inner.save_session_token(workspace_id, token).await
        }
        async fn is_session_token_valid(
            &self,
            workspace_id: &str,
            token: &str,
        ) -> std::result::Result<bool, anyhow::Error> {
            self.inner.is_session_token_valid(workspace_id, token).await
        }
        async fn save_checkpoint(
            &self,
            workspace_id: &str,
            checkpoint: crate::checkpoint::Checkpoint,
        ) -> std::result::Result<(), anyhow::Error> {
            self.inner.save_checkpoint(workspace_id, checkpoint).await
        }
        async fn load_checkpoint(
            &self,
            workspace_id: &str,
            task_id: &str,
            name: &str,
        ) -> std::result::Result<Option<crate::checkpoint::Checkpoint>, anyhow::Error> {
            self.inner
                .load_checkpoint(workspace_id, task_id, name)
                .await
        }
        async fn list_checkpoints(
            &self,
            workspace_id: &str,
            task_id: &str,
        ) -> std::result::Result<Vec<crate::checkpoint::Checkpoint>, anyhow::Error> {
            self.inner.list_checkpoints(workspace_id, task_id).await
        }
        async fn delete_checkpoint(
            &self,
            workspace_id: &str,
            task_id: &str,
            name: &str,
        ) -> std::result::Result<(), anyhow::Error> {
            self.inner
                .delete_checkpoint(workspace_id, task_id, name)
                .await
        }
    }

    #[tokio::test]
    #[ignore = "manual benchmark: run with --ignored --nocapture"]
    async fn bench_manifest_clearance_sqlite_encrypted() {
        use crate::memory::sqlite_store::{SqliteMemoryStore, SqliteStoreConfig};
        use std::sync::atomic::Ordering;
        use std::time::Instant;

        let dir = tempfile::tempdir().unwrap();
        let config = SqliteStoreConfig {
            path: dir.path().join("bench_manifest.db"),
        };
        let sqlite = SqliteMemoryStore::new_in_memory(config).await.unwrap();
        let store = CountingProxyStore::new(sqlite);

        let workspaces = 5usize;
        let per_workspace = 200usize;
        let levels = [
            ("unclassified", ClearanceLevel::Unclassified),
            ("internal", ClearanceLevel::Internal),
            ("confidential", ClearanceLevel::Confidential),
            ("secret", ClearanceLevel::Secret),
            ("top_secret", ClearanceLevel::TopSecret),
        ];

        for w in 0..workspaces {
            let ws = format!("ws-{w}");
            for i in 0..per_workspace {
                let (meta_lvl, field_lvl) = levels[(w * per_workspace + i) % levels.len()];
                let rec = make_clearance_record(
                    &format!("rec-{w}-{i}"),
                    &ws,
                    &format!("/memories/{w}/item-{i}"),
                    field_lvl,
                    serde_json::json!({ "clearance": meta_lvl, "idx": i }),
                );
                store.put(rec).await.unwrap();
            }
        }

        let caller = ClearanceLevel::Confidential;
        let iterations = 10usize;
        let mut baseline_ms = Vec::with_capacity(iterations);
        let mut postfix_ms = Vec::with_capacity(iterations);
        let mut baseline_counts = (0usize, 0usize, 0usize);
        let mut postfix_counts = (0usize, 0usize, 0usize);

        for iter in 0..iterations {
            store.reset_counts();
            let t0 = Instant::now();
            let full = build_manifest(&store).await.unwrap();
            let mut baseline = Vec::new();
            for entry in full {
                if let Some(ref path) = entry.record_path {
                    if let Some(rec) = store.get(&entry.namespace, path).await.unwrap() {
                        let rec_level = rec.clearance.max(level_from_metadata(&rec.metadata));
                        if can_access(caller, rec_level) {
                            baseline.push(entry);
                        }
                    }
                }
            }
            baseline_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            if iter == 0 {
                baseline_counts = (
                    store.list_workspaces_calls.load(Ordering::SeqCst),
                    store.list_calls.load(Ordering::SeqCst),
                    store.get_calls.load(Ordering::SeqCst),
                );
            }

            store.reset_counts();
            let t1 = Instant::now();
            let postfix = build_manifest_for_clearance(&store, caller).await.unwrap();
            postfix_ms.push(t1.elapsed().as_secs_f64() * 1000.0);
            if iter == 0 {
                postfix_counts = (
                    store.list_workspaces_calls.load(Ordering::SeqCst),
                    store.list_calls.load(Ordering::SeqCst),
                    store.get_calls.load(Ordering::SeqCst),
                );
                assert_eq!(
                    serde_json::to_string(&postfix).unwrap(),
                    serde_json::to_string(&baseline).unwrap(),
                    "baseline and post-fix payloads must match byte for byte"
                );
            }
        }

        baseline_ms.sort_by(|a, b| a.total_cmp(b));
        postfix_ms.sort_by(|a, b| a.total_cmp(b));
        let p50 = |v: &[f64]| v[v.len() / 2];
        let p95 = |v: &[f64]| v[((v.len() * 95) / 100).min(v.len() - 1)];

        println!(
            "BENCH_RESULT workspaces={} records={} encryption_at_rest={}",
            workspaces,
            workspaces * per_workspace,
            crate::security::get_security_service()
                .get_config()
                .encryption_at_rest_enabled
        );
        println!(
            "BASELINE p50={:.2}ms p95={:.2}ms list_workspaces={} list={} get={}",
            p50(&baseline_ms),
            p95(&baseline_ms),
            baseline_counts.0,
            baseline_counts.1,
            baseline_counts.2
        );
        println!(
            "POSTFIX  p50={:.2}ms p95={:.2}ms list_workspaces={} list={} get={}",
            p50(&postfix_ms),
            p95(&postfix_ms),
            postfix_counts.0,
            postfix_counts.1,
            postfix_counts.2
        );

        assert_eq!(postfix_counts, (1, workspaces, 0));
        assert_eq!(baseline_counts, (1, workspaces, workspaces * per_workspace));
    }
}
