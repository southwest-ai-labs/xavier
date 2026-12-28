//! LWW (Last Writer Wins) merge resolver for memory chunks.
//!
//! Conflict resolution rules:
//! 1. Higher `updated_at` timestamp wins.
//! 2. Same timestamp → higher `node_id` (lexicographic) wins.
//! 3. Delete always wins over Add/Update (tombstone semantics).

use anyhow::Result;
use sha2::{Digest, Sha256};

use crate::memory::store::{MemoryRecord, MemoryStore};
use crate::security::clearance::{check_write_clearance, level_from_metadata, ClearanceLevel};

use super::{ChunkDiff, DiffAction};

/// Apply a set of incoming ChunkDiffs to the local store using LWW resolution.
///
/// `conflicts` is incremented for each chunk where both sides had data
/// and the local revision was overridden.
pub async fn apply_changes_received(
    store: &dyn MemoryStore,
    diffs: &[ChunkDiff],
    conflicts: &mut u64,
) -> Result<()> {
    for diff in diffs {
        match diff.action {
            DiffAction::Add | DiffAction::Update => {
                let data = match &diff.data {
                    Some(d) => d,
                    None => continue,
                };
                // Deserialise the chunk data into a MemoryRecord
                let incoming: MemoryRecord = match serde_json::from_slice(data) {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::warn!(
                            "apply_changes_received: cannot deserialise chunk {}: {e}",
                            diff.chunk_hash
                        );
                        continue;
                    }
                };

                // Check if we already have this record
                let existing = store.get(&incoming.workspace_id, &incoming.path).await?;

                match existing {
                    None => {
                        let dominated_by_tombstone = store
                            .list_tombstones(&incoming.workspace_id)
                            .await?
                            .iter()
                            .any(|t| {
                                t.path == incoming.path && t.deleted_at >= incoming.updated_at
                            });
                        if !dominated_by_tombstone {
                            // No local record (and no newer/equal tombstone) → accept incoming
                            store.put(incoming).await?;
                        }
                    }
                    Some(local) => {
                        // LWW: keep the newer one
                        if incoming.updated_at > local.updated_at {
                            *conflicts += 1;
                            // Reuse the local row id so `put`'s INSERT OR REPLACE
                            // updates in place instead of inserting a duplicate
                            // (same pattern as SSP canonical paths).
                            let mut incoming = incoming;
                            incoming.id = local.id;
                            store.put(incoming).await?;
                        } else if incoming.updated_at == local.updated_at {
                            // Same timestamp → tie-break by node_id hash
                            let local_node = lww_node_id(&local);
                            let incoming_node = lww_node_id(&incoming);
                            if incoming_node > local_node {
                                *conflicts += 1;
                                let mut incoming = incoming;
                                incoming.id = local.id;
                                store.put(incoming).await?;
                            }
                        }
                        // else local is newer → keep it (no-op)
                    }
                }
            }
            DiffAction::Delete => {
                // Delete always wins (tombstone)
                let workspace_id = &diff.namespace;
                // Use the actual record path/id, not the chunk_hash.
                // chunk_hash is a SHA-256 hash which is meaningless as a path.
                let path = match &diff.record_path {
                    Some(p) => p.as_str(),
                    None => {
                        tracing::warn!(
                            "apply_changes_received: delete diff for chunk {} has no record_path, skipping",
                            diff.chunk_hash
                        );
                        continue;
                    }
                };
                store.delete(workspace_id, path).await?;
            }
        }
    }
    Ok(())
}

/// Validate every incoming record against the caller's write ceiling before a
/// single record is applied.
///
/// The whole batch is refused on the first violation: a batch applied record by
/// record would leave the store holding some records the caller was allowed to
/// write and some it was not. The metadata is normalized exactly like the
/// single-record write path, and the typed `clearance` field is compared too;
/// the effective level is the higher of the two, so neither can be used to
/// smuggle a record above the ceiling. A record that cannot be parsed or
/// normalized is treated as the highest level (fail closed) instead of being
/// silently skipped.
/// Helper to verify that a record path stays within the receiving workspace boundary.
///
/// Rejects empty paths, absolute paths, and any path component containing directory traversal (`..`).
fn is_path_inside_workspace(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return false;
    }
    let p = std::path::Path::new(trimmed);
    if p.is_absolute() {
        return false;
    }
    for component in p.components() {
        match component {
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => return false,
            _ => {}
        }
    }
    !trimmed.starts_with('/')
        && !trimmed.starts_with('\\')
        && !trimmed.split('/').any(|s| s == "..")
        && !trimmed.split('\\').any(|s| s == "..")
}

/// Validate every incoming record against the caller's write ceiling before a
/// single record is applied.
///
/// The whole batch is refused on the first violation: a batch applied record by
/// record would leave the store holding some records the caller was allowed to
/// write and some it was not. The metadata is normalized exactly like the
/// single-record write path, and the typed `clearance` field is compared too;
/// the effective level is the higher of the two, so neither can be used to
/// smuggle a record above the ceiling. A record that cannot be parsed or
/// normalized is treated as the highest level (fail closed) instead of being
/// silently skipped.
///
/// For Delete diffs, validation verifies that the delete names a path inside the
/// receiving workspace and does not target a record above the caller's ceiling.
pub fn validate_changes_received(
    diffs: &[ChunkDiff],
    ceiling: ClearanceLevel,
) -> Result<(), &'static str> {
    for diff in diffs {
        match diff.action {
            DiffAction::Add | DiffAction::Update => {
                let Some(data) = &diff.data else {
                    continue;
                };
                let Ok(incoming) = serde_json::from_slice::<MemoryRecord>(data) else {
                    return Err("Memory clearance exceeds caller clearance");
                };
                let metadata_level = match crate::memory::schema::normalize_metadata(
                    &incoming.path,
                    incoming.metadata.clone(),
                    &incoming.workspace_id,
                    None,
                ) {
                    Ok(normalized) => level_from_metadata(&normalized),
                    // An unnormalizable payload is not trusted: treat it as the top level.
                    Err(_) => ClearanceLevel::TopSecret,
                };
                let effective = metadata_level.max(incoming.clearance);
                check_write_clearance(effective, ceiling)?;
            }
            DiffAction::Delete => {
                if diff.namespace.trim().is_empty() {
                    return Err("Delete path outside workspace");
                }
                let path = match &diff.record_path {
                    Some(p) if is_path_inside_workspace(p) => p.as_str(),
                    _ => return Err("Delete path outside workspace"),
                };

                let effective = if let Some(data) = &diff.data {
                    let Ok(incoming) = serde_json::from_slice::<MemoryRecord>(data) else {
                        return Err("Memory clearance exceeds caller clearance");
                    };
                    if !is_path_inside_workspace(&incoming.path) {
                        return Err("Delete path outside workspace");
                    }
                    let metadata_level = match crate::memory::schema::normalize_metadata(
                        &incoming.path,
                        incoming.metadata.clone(),
                        &incoming.workspace_id,
                        None,
                    ) {
                        Ok(normalized) => level_from_metadata(&normalized),
                        Err(_) => ClearanceLevel::TopSecret,
                    };
                    metadata_level.max(incoming.clearance)
                } else {
                    match crate::memory::schema::normalize_metadata(
                        path,
                        serde_json::Value::Object(serde_json::Map::new()),
                        &diff.namespace,
                        None,
                    ) {
                        Ok(normalized) => level_from_metadata(&normalized),
                        Err(_) => ClearanceLevel::TopSecret,
                    }
                };
                check_write_clearance(effective, ceiling)?;
            }
        }
    }
    Ok(())
}

/// Derive a stable lexicographic node id from a MemoryRecord's metadata.
fn lww_node_id(record: &MemoryRecord) -> String {
    // Use the record's id as a proxy for node_id.
    // In production, each peer attaches its node_id to metadata upon creation.
    record
        .metadata
        .get("node_id")
        .and_then(|v| v.as_str())
        .unwrap_or(&record.id)
        .to_string()
}

/// Serialise a MemoryRecord into bytes for transport.
pub fn serialise_chunk(record: &MemoryRecord) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(record)?)
}

/// Deserialise a chunk payload into a MemoryRecord.
pub fn deserialise_chunk(data: &[u8]) -> Result<MemoryRecord> {
    Ok(serde_json::from_slice(data)?)
}

/// Extract the manifest-relevant hash for a record.
pub fn chunk_hash(record: &MemoryRecord) -> String {
    let mut hasher = Sha256::new();
    hasher.update(record.path.as_bytes());
    hasher.update(record.revision.to_le_bytes());
    hasher.update(record.updated_at.as_second().to_le_bytes());
    crate::crypto::hex_encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::store::MemoryRecord;
    use jiff::Timestamp;
    use std::sync::Arc;

    // Reuse TestStore from manifest.rs
    use crate::memory::sync::manifest::tests as manifest_tests;

    fn make_record(
        id: &str,
        workspace_id: &str,
        content: &str,
        updated_at: Timestamp,
        revision: u64,
        node_id: &str,
    ) -> MemoryRecord {
        let mut meta = serde_json::Map::new();
        meta.insert(
            "node_id".to_string(),
            serde_json::Value::String(node_id.to_string()),
        );
        MemoryRecord {
            id: id.to_string(),
            workspace_id: workspace_id.to_string(),
            path: format!("test/{}", id),
            content: content.to_string(),
            metadata: serde_json::Value::Object(meta),
            embedding: Vec::new(),
            created_at: updated_at,
            updated_at,
            revision,
            primary: true,
            parent_id: None,
            cluster_id: None,
            level: crate::memory::schema::MemoryLevel::Raw,
            relation: None,
            clearance: crate::security::clearance::ClearanceLevel::Unclassified,
            revisions: Vec::new(),
            encrypted_dek: None,
            content_iv: None,
            metadata_iv: None,
            score: 0.0,
            deleted_at: None,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn test_apply_empty_diffs() {
        let store = Arc::new(manifest_tests::TestStore {
            records: std::sync::Mutex::new(Vec::new()),
        });
        let mut conflicts = 0;
        apply_changes_received(&*store, &[], &mut conflicts)
            .await
            .unwrap();
        assert_eq!(conflicts, 0);
    }

    #[tokio::test]
    async fn test_lww_newer_timestamp_wins() {
        let store = Arc::new(manifest_tests::TestStore {
            records: std::sync::Mutex::new(Vec::new()),
        });
        // Put a record with old timestamp
        let old = make_record(
            "r1",
            "episodic",
            "old content",
            Timestamp::now(),
            1,
            "node_a",
        );
        store.put(old).await.unwrap();

        // Incoming record has newer timestamp
        let newer = make_record(
            "r1",
            "episodic",
            "new content",
            Timestamp::now()
                .checked_add(jiff::Span::new().seconds(10))
                .unwrap(),
            2,
            "node_b",
        );
        let serialized = serialise_chunk(&newer).unwrap();
        let diff = ChunkDiff {
            chunk_hash: chunk_hash(&newer),
            namespace: "episodic".to_string(),
            action: DiffAction::Update,
            data: Some(serialized),
            timestamp: std::time::SystemTime::now(),
            record_path: None,
        };

        let mut conflicts = 0;
        apply_changes_received(&*store, &[diff], &mut conflicts)
            .await
            .unwrap();
        assert_eq!(conflicts, 1, "older local was overridden → conflict");

        let fetched = store
            .get("episodic", "test/r1")
            .await
            .unwrap()
            .expect("record should exist");
        assert_eq!(fetched.content, "new content", "newer content should win");
    }

    #[tokio::test]
    async fn test_lww_same_timestamp_higher_node_id_wins() {
        let store = Arc::new(manifest_tests::TestStore {
            records: std::sync::Mutex::new(Vec::new()),
        });
        let now = Timestamp::now();
        let local = make_record("r2", "semantic", "from node_a", now, 1, "A");
        store.put(local).await.unwrap();

        let incoming = make_record("r2", "semantic", "from node_b", now, 1, "B");
        let serialized = serialise_chunk(&incoming).unwrap();
        let diff = ChunkDiff {
            chunk_hash: chunk_hash(&incoming),
            namespace: "semantic".to_string(),
            action: DiffAction::Update,
            data: Some(serialized),
            timestamp: std::time::SystemTime::now(),
            record_path: None,
        };

        let mut conflicts = 0;
        apply_changes_received(&*store, &[diff], &mut conflicts)
            .await
            .unwrap();
        assert_eq!(conflicts, 1);

        let fetched = store
            .get("semantic", "test/r2")
            .await
            .unwrap()
            .expect("record should exist");
        assert_eq!(
            fetched.content, "from node_b",
            "B > A lexicographically → B wins"
        );
    }

    #[tokio::test]
    async fn test_delete_propagation() {
        let store = Arc::new(manifest_tests::TestStore {
            records: std::sync::Mutex::new(Vec::new()),
        });
        let rec = make_record(
            "del1",
            "working",
            "to delete",
            Timestamp::now(),
            1,
            "node_a",
        );
        store.put(rec).await.unwrap();

        let diff = ChunkDiff {
            chunk_hash: "some_hash".to_string(),
            namespace: "working".to_string(),
            action: DiffAction::Delete,
            data: None,
            timestamp: std::time::SystemTime::now(),
            record_path: Some("test/del1".to_string()),
        };

        let mut conflicts = 0;
        apply_changes_received(&*store, &[diff], &mut conflicts)
            .await
            .unwrap();

        let fetched = store.get("working", "test/del1").await.unwrap();
        assert!(fetched.is_none(), "record should be deleted");
    }

    #[tokio::test]
    async fn test_delete_skipped_without_record_path() {
        let store = Arc::new(manifest_tests::TestStore {
            records: std::sync::Mutex::new(Vec::new()),
        });
        let rec = make_record(
            "del2",
            "working",
            "should survive",
            Timestamp::now(),
            1,
            "node_a",
        );
        store.put(rec).await.unwrap();

        // Delete diff WITHOUT record_path — should be skipped, not crash
        let diff = ChunkDiff {
            chunk_hash: "some_hash".to_string(),
            namespace: "working".to_string(),
            action: DiffAction::Delete,
            data: None,
            timestamp: std::time::SystemTime::now(),
            record_path: None,
        };

        let mut conflicts = 0;
        apply_changes_received(&*store, &[diff], &mut conflicts)
            .await
            .unwrap();

        // Record should survive because we skipped the delete (no path info)
        let fetched = store.get("working", "test/del2").await.unwrap();
        assert!(
            fetched.is_some(),
            "record should survive when delete has no record_path"
        );
    }

    #[tokio::test]
    async fn test_delete_only_affects_target_record() {
        let store = Arc::new(manifest_tests::TestStore {
            records: std::sync::Mutex::new(Vec::new()),
        });
        // Put two records in the same workspace
        let rec1 = make_record(
            "keep",
            "workspace1",
            "keep this",
            Timestamp::now(),
            1,
            "node_a",
        );
        let rec2 = make_record(
            "remove",
            "workspace1",
            "remove this",
            Timestamp::now(),
            1,
            "node_a",
        );
        store.put(rec1).await.unwrap();
        store.put(rec2).await.unwrap();

        // Delete only rec2
        let diff = ChunkDiff {
            chunk_hash: "hash_for_rec2".to_string(),
            namespace: "workspace1".to_string(),
            action: DiffAction::Delete,
            data: None,
            timestamp: std::time::SystemTime::now(),
            record_path: Some("test/remove".to_string()),
        };

        let mut conflicts = 0;
        apply_changes_received(&*store, &[diff], &mut conflicts)
            .await
            .unwrap();

        // rec1 should survive
        let kept = store.get("workspace1", "test/keep").await.unwrap();
        assert!(kept.is_some(), "unrelated record should not be deleted");
        assert_eq!(kept.unwrap().content, "keep this");

        // rec2 should be gone
        let removed = store.get("workspace1", "test/remove").await.unwrap();
        assert!(removed.is_none(), "target record should be deleted");
    }

    #[tokio::test]
    async fn test_delete_nonexistent_record_is_noop() {
        let store = Arc::new(manifest_tests::TestStore {
            records: std::sync::Mutex::new(Vec::new()),
        });
        // Delete a record that doesn't exist — should not error
        let diff = ChunkDiff {
            chunk_hash: "hash".to_string(),
            namespace: "empty_ws".to_string(),
            action: DiffAction::Delete,
            data: None,
            timestamp: std::time::SystemTime::now(),
            record_path: Some("nonexistent/path".to_string()),
        };

        let mut conflicts = 0;
        apply_changes_received(&*store, &[diff], &mut conflicts)
            .await
            .unwrap();
        // No panic, no error — just a no-op delete
    }

    #[tokio::test]
    async fn test_mixed_add_and_delete() {
        let store = Arc::new(manifest_tests::TestStore {
            records: std::sync::Mutex::new(Vec::new()),
        });
        // Put a record to delete
        let old = make_record("gone", "ws", "delete me", Timestamp::now(), 1, "node_a");
        store.put(old).await.unwrap();

        // Create an Add diff for a new record
        let new_rec = make_record(
            "new_one",
            "ws",
            "brand new",
            Timestamp::now()
                .checked_add(jiff::Span::new().seconds(5))
                .unwrap(),
            1,
            "node_b",
        );
        let serialized = serialise_chunk(&new_rec).unwrap();

        let diffs = vec![
            ChunkDiff {
                chunk_hash: "hash_gone".to_string(),
                namespace: "ws".to_string(),
                action: DiffAction::Delete,
                data: None,
                timestamp: std::time::SystemTime::now(),
                record_path: Some("test/gone".to_string()),
            },
            ChunkDiff {
                chunk_hash: chunk_hash(&new_rec),
                namespace: "ws".to_string(),
                action: DiffAction::Add,
                data: Some(serialized),
                timestamp: std::time::SystemTime::now(),
                record_path: None,
            },
        ];

        let mut conflicts = 0;
        apply_changes_received(&*store, &diffs, &mut conflicts)
            .await
            .unwrap();

        assert!(
            store.get("ws", "test/gone").await.unwrap().is_none(),
            "old record deleted"
        );
        assert_eq!(
            store
                .get("ws", "test/new_one")
                .await
                .unwrap()
                .unwrap()
                .content,
            "brand new",
            "new record added"
        );
    }

    #[test]
    fn delete_diff_outside_workspace_is_rejected() {
        // Path traversal with parent directory
        let diff_traversal = ChunkDiff {
            chunk_hash: "hash_trav".to_string(),
            namespace: "workspace1".to_string(),
            action: DiffAction::Delete,
            data: None,
            timestamp: std::time::SystemTime::now(),
            record_path: Some("../outside/record.md".to_string()),
        };
        assert!(
            validate_changes_received(&[diff_traversal], ClearanceLevel::TopSecret).is_err(),
            "parent traversal path must be rejected"
        );

        // Path traversal embedded in subpath
        let diff_embedded_trav = ChunkDiff {
            chunk_hash: "hash_emb".to_string(),
            namespace: "workspace1".to_string(),
            action: DiffAction::Delete,
            data: None,
            timestamp: std::time::SystemTime::now(),
            record_path: Some("docs/../../escaped.md".to_string()),
        };
        assert!(
            validate_changes_received(&[diff_embedded_trav], ClearanceLevel::TopSecret).is_err(),
            "embedded traversal path must be rejected"
        );

        // Absolute path
        let diff_abs = ChunkDiff {
            chunk_hash: "hash_abs".to_string(),
            namespace: "workspace1".to_string(),
            action: DiffAction::Delete,
            data: None,
            timestamp: std::time::SystemTime::now(),
            record_path: Some("/etc/passwd".to_string()),
        };
        assert!(
            validate_changes_received(&[diff_abs], ClearanceLevel::TopSecret).is_err(),
            "absolute path must be rejected"
        );

        // Missing record path (None)
        let diff_none = ChunkDiff {
            chunk_hash: "hash_none".to_string(),
            namespace: "workspace1".to_string(),
            action: DiffAction::Delete,
            data: None,
            timestamp: std::time::SystemTime::now(),
            record_path: None,
        };
        assert!(
            validate_changes_received(&[diff_none], ClearanceLevel::TopSecret).is_err(),
            "missing record path on delete must be rejected"
        );

        // Empty record path
        let diff_empty = ChunkDiff {
            chunk_hash: "hash_empty".to_string(),
            namespace: "workspace1".to_string(),
            action: DiffAction::Delete,
            data: None,
            timestamp: std::time::SystemTime::now(),
            record_path: Some("   ".to_string()),
        };
        assert!(
            validate_changes_received(&[diff_empty], ClearanceLevel::TopSecret).is_err(),
            "empty record path on delete must be rejected"
        );

        // Empty namespace
        let diff_empty_ns = ChunkDiff {
            chunk_hash: "hash_empty_ns".to_string(),
            namespace: "   ".to_string(),
            action: DiffAction::Delete,
            data: None,
            timestamp: std::time::SystemTime::now(),
            record_path: Some("valid/path".to_string()),
        };
        assert!(
            validate_changes_received(&[diff_empty_ns], ClearanceLevel::TopSecret).is_err(),
            "empty namespace on delete must be rejected"
        );

        // Valid inside workspace path
        let diff_valid = ChunkDiff {
            chunk_hash: "hash_valid".to_string(),
            namespace: "workspace1".to_string(),
            action: DiffAction::Delete,
            data: None,
            timestamp: std::time::SystemTime::now(),
            record_path: Some("docs/valid_file.md".to_string()),
        };
        assert!(
            validate_changes_received(&[diff_valid], ClearanceLevel::TopSecret).is_ok(),
            "valid path inside workspace must be accepted"
        );
    }

    #[test]
    fn delete_diff_above_ceiling_is_rejected() {
        // 1. Delete diff with segment path requiring TopSecret clearance
        let diff_top_secret = ChunkDiff {
            chunk_hash: "hash_ts".to_string(),
            namespace: "workspace1".to_string(),
            action: DiffAction::Delete,
            data: None,
            timestamp: std::time::SystemTime::now(),
            record_path: Some("segments/seg-admin/secret_plan.md".to_string()),
        };
        assert!(
            validate_changes_received(
                std::slice::from_ref(&diff_top_secret),
                ClearanceLevel::Confidential
            )
            .is_err(),
            "delete targeting seg-admin TopSecret record must be rejected for Confidential caller"
        );
        assert!(
            validate_changes_received(
                std::slice::from_ref(&diff_top_secret),
                ClearanceLevel::Internal
            )
            .is_err(),
            "delete targeting seg-admin TopSecret record must be rejected for Internal caller"
        );
        assert!(
            validate_changes_received(
                std::slice::from_ref(&diff_top_secret),
                ClearanceLevel::TopSecret
            )
            .is_ok(),
            "delete targeting seg-admin TopSecret record must be accepted for TopSecret caller"
        );

        // 2. Delete diff with attached record data having Secret clearance
        let mut rec = make_record(
            "sec1",
            "workspace1",
            "content",
            Timestamp::now(),
            1,
            "node_a",
        );
        rec.clearance = ClearanceLevel::Secret;
        let serialized = serialise_chunk(&rec).expect("serialise_chunk");
        let diff_secret = ChunkDiff {
            chunk_hash: "hash_sec".to_string(),
            namespace: "workspace1".to_string(),
            action: DiffAction::Delete,
            data: Some(serialized),
            timestamp: std::time::SystemTime::now(),
            record_path: Some("test/sec1".to_string()),
        };
        assert!(
            validate_changes_received(std::slice::from_ref(&diff_secret), ClearanceLevel::Internal)
                .is_err(),
            "delete targeting Secret record must be rejected for Internal caller"
        );
        assert!(
            validate_changes_received(std::slice::from_ref(&diff_secret), ClearanceLevel::Secret)
                .is_ok(),
            "delete targeting Secret record must be accepted for Secret caller"
        );

        // 3. Normal path with default clearance (Internal) rejected for Unclassified caller
        let diff_internal = ChunkDiff {
            chunk_hash: "hash_internal".to_string(),
            namespace: "workspace1".to_string(),
            action: DiffAction::Delete,
            data: None,
            timestamp: std::time::SystemTime::now(),
            record_path: Some("docs/note.md".to_string()),
        };
        assert!(
            validate_changes_received(
                std::slice::from_ref(&diff_internal),
                ClearanceLevel::Unclassified
            )
            .is_err(),
            "delete targeting default Internal record must be rejected for Unclassified caller"
        );
        assert!(
            validate_changes_received(
                std::slice::from_ref(&diff_internal),
                ClearanceLevel::Internal
            )
            .is_ok(),
            "delete targeting default Internal record must be accepted for Internal caller"
        );
    }
}
