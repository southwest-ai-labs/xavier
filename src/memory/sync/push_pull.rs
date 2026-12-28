//! Push and pull logic for memory sync.
//!
//! Provides functions to:
//! - Collect local changes since a timestamp
//! - Push changes to a remote peer
//! - Pull changes from a remote peer (with timestamp filtering)

use std::time::SystemTime;

use anyhow::Result;

use crate::memory::store::MemoryStore;
use crate::security::clearance::{can_access, level_from_metadata, ClearanceLevel};

use super::merge::{chunk_hash, serialise_chunk};
use super::{ChunkDiff, DiffAction};

/// Collect all chunks in a workspace that have been modified since `since`.
///
/// Returns a vec of `ChunkDiff` (Add/Update actions with data).
pub async fn collect_changes_since(
    store: &dyn MemoryStore,
    workspace_id: &str,
    since: SystemTime,
) -> Result<Vec<ChunkDiff>> {
    collect_changes_since_with_clearance(store, workspace_id, since, ClearanceLevel::TopSecret)
        .await
}

/// Collect chunks in a workspace modified since `since` whose effective
/// clearance (`rec.clearance.max(level_from_metadata(&rec.metadata))`) is
/// within `max_clearance`.
pub async fn collect_changes_since_with_clearance(
    store: &dyn MemoryStore,
    workspace_id: &str,
    since: SystemTime,
    max_clearance: ClearanceLevel,
) -> Result<Vec<ChunkDiff>> {
    let records = store.list(workspace_id).await?;
    let since_ts = jiff::Timestamp::try_from(since).unwrap_or(jiff::Timestamp::UNIX_EPOCH);

    let mut diffs = Vec::new();
    for rec in &records {
        if rec.updated_at > since_ts {
            let level = rec.clearance.max(level_from_metadata(&rec.metadata));
            if !can_access(max_clearance, level) {
                continue;
            }
            let hash = chunk_hash(rec);
            let data = serialise_chunk(rec)?;
            let timestamp = std::time::SystemTime::try_from(rec.updated_at)?;
            diffs.push(ChunkDiff {
                chunk_hash: hash,
                namespace: workspace_id.to_string(),
                action: DiffAction::Update,
                data: Some(data),
                timestamp,
                record_path: Some(rec.path.clone()),
            });
        }
    }
    Ok(diffs)
}

/// Convert manifest entries into serialised ChunkDiffs for transmission to a peer.
///
/// Fetches each entry's record from the store by scanning the workspace.
pub async fn entries_as_push_diffs(
    store: &dyn MemoryStore,
    entries: &[super::ManifestEntry],
) -> Result<Vec<ChunkDiff>> {
    let mut diffs = Vec::new();
    for entry in entries {
        if entry.deleted {
            diffs.push(ChunkDiff {
                chunk_hash: entry.chunk_hash.clone(),
                namespace: entry.namespace.clone(),
                action: DiffAction::Delete,
                data: None,
                timestamp: std::time::SystemTime::try_from(entry.updated_at)
                    .unwrap_or_else(|_| std::time::SystemTime::now()),
                record_path: entry.record_path.clone(),
            });
            continue;
        }
        // Fetch records from store for this namespace
        let records = store.list(&entry.namespace).await?;
        let matched: Vec<_> = records
            .iter()
            .filter(|r| chunk_hash(r) == entry.chunk_hash)
            .collect();

        if let Some(rec) = matched.first() {
            let data = serialise_chunk(rec)?;
            diffs.push(ChunkDiff {
                chunk_hash: entry.chunk_hash.clone(),
                namespace: entry.namespace.clone(),
                action: DiffAction::Update,
                data: Some(data),
                timestamp: std::time::SystemTime::try_from(rec.updated_at)?,
                record_path: Some(rec.path.clone()),
            });
        } else {
            // Record not found locally — push as Delete
            diffs.push(ChunkDiff {
                chunk_hash: entry.chunk_hash.clone(),
                namespace: entry.namespace.clone(),
                action: DiffAction::Delete,
                data: None,
                timestamp: std::time::SystemTime::now(),
                record_path: entry.record_path.clone(),
            });
        }
    }
    Ok(diffs)
}

/// Serialise a workspace's entire record set as a list of ChunkDiffs.
///
/// Used for full-store sync (initial sync, or when manifests diverge too far).
pub async fn collect_all_chunks(
    store: &dyn MemoryStore,
    workspace_id: &str,
) -> Result<Vec<ChunkDiff>> {
    let records = store.list(workspace_id).await?;
    let mut diffs = Vec::new();
    for rec in &records {
        let hash = chunk_hash(rec);
        let data = serialise_chunk(rec)?;
        let timestamp = std::time::SystemTime::try_from(rec.updated_at)?;
        diffs.push(ChunkDiff {
            chunk_hash: hash,
            namespace: workspace_id.to_string(),
            action: DiffAction::Update,
            data: Some(data),
            timestamp,
            record_path: Some(rec.path.clone()),
        });
    }
    Ok(diffs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::store::MemoryRecord;
    use crate::memory::sync::manifest::tests::TestStore;
    use jiff::Timestamp;
    use std::sync::Arc;

    fn make_record(
        id: &str,
        workspace: &str,
        content: &str,
        updated_at: Timestamp,
        revision: u64,
    ) -> MemoryRecord {
        MemoryRecord {
            id: id.to_string(),
            workspace_id: workspace.to_string(),
            path: format!("test/{}", id),
            content: content.to_string(),
            metadata: serde_json::Value::Null,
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
    async fn test_no_changes_since_future() {
        let store = Arc::new(TestStore {
            records: std::sync::Mutex::new(Vec::new()),
        });
        let future = SystemTime::now() + std::time::Duration::from_secs(3600);
        let diffs = collect_changes_since(&*store, "episodic", future)
            .await
            .unwrap();
        assert!(diffs.is_empty());
    }

    #[tokio::test]
    async fn test_collect_changes_since() {
        let store = Arc::new(TestStore {
            records: std::sync::Mutex::new(Vec::new()),
        });
        let now = Timestamp::now();
        let rec = make_record("c1", "episodic", "some content", now, 1);

        // Must use `store.put()` to make it available via `list()`
        store.put(rec).await.unwrap();

        let hour_ago = now.checked_sub(jiff::Span::new().hours(1)).unwrap();
        let since = std::time::SystemTime::UNIX_EPOCH
            + std::time::Duration::from_secs(hour_ago.as_second() as u64);
        let diffs = collect_changes_since(&*store, "episodic", since)
            .await
            .unwrap();
        assert_eq!(diffs.len(), 1, "should find 1 changed chunk");
    }

    #[tokio::test]
    async fn test_collect_changes_since_with_clearance_filters_by_field_and_metadata() {
        let store = Arc::new(TestStore {
            records: std::sync::Mutex::new(Vec::new()),
        });
        let now = Timestamp::now();

        let mut r_unclassified = make_record("unclass", "default", "public info", now, 1);
        r_unclassified.clearance = ClearanceLevel::Unclassified;
        r_unclassified.metadata = serde_json::json!({ "clearance": "unclassified" });

        let mut r_internal = make_record("internal", "default", "internal info", now, 1);
        r_internal.clearance = ClearanceLevel::Internal;
        r_internal.metadata = serde_json::json!({ "clearance": "internal" });

        let mut r_confidential = make_record("conf", "default", "conf info", now, 1);
        r_confidential.clearance = ClearanceLevel::Confidential;
        r_confidential.metadata = serde_json::json!({ "clearance": "confidential" });

        let mut r_secret = make_record("secret", "default", "secret info", now, 1);
        r_secret.clearance = ClearanceLevel::Secret;
        r_secret.metadata = serde_json::json!({ "clearance": "secret" });

        let mut r_top_secret = make_record("top", "default", "top secret info", now, 1);
        r_top_secret.clearance = ClearanceLevel::TopSecret;

        // Metadata elevates effective clearance even when rec.clearance is lower.
        let mut r_meta_secret = make_record("meta_secret", "default", "meta secret", now, 1);
        r_meta_secret.clearance = ClearanceLevel::Internal;
        r_meta_secret.metadata = serde_json::json!({ "clearance": "secret" });

        for rec in [
            r_unclassified,
            r_internal,
            r_confidential,
            r_secret,
            r_top_secret,
            r_meta_secret,
        ] {
            store.put(rec).await.unwrap();
        }

        let since = SystemTime::UNIX_EPOCH;

        // Confidential caller sees Unclassified, Internal, Confidential only.
        let conf_diffs = collect_changes_since_with_clearance(
            &*store,
            "default",
            since,
            ClearanceLevel::Confidential,
        )
        .await
        .unwrap();
        let conf_paths: Vec<_> = conf_diffs
            .iter()
            .filter_map(|d| d.record_path.as_deref())
            .collect();
        assert_eq!(conf_paths.len(), 3);
        assert!(conf_paths.contains(&"test/unclass"));
        assert!(conf_paths.contains(&"test/internal"));
        assert!(conf_paths.contains(&"test/conf"));
        assert!(!conf_paths.contains(&"test/secret"));
        assert!(!conf_paths.contains(&"test/top"));
        assert!(!conf_paths.contains(&"test/meta_secret"));

        // Unclassified caller sees only explicitly Unclassified records.
        let unclass_diffs = collect_changes_since_with_clearance(
            &*store,
            "default",
            since,
            ClearanceLevel::Unclassified,
        )
        .await
        .unwrap();
        let unclass_paths: Vec<_> = unclass_diffs
            .iter()
            .filter_map(|d| d.record_path.as_deref())
            .collect();
        assert_eq!(unclass_paths, vec!["test/unclass"]);

        // TopSecret caller sees all 6 records.
        let admin_diffs = collect_changes_since_with_clearance(
            &*store,
            "default",
            since,
            ClearanceLevel::TopSecret,
        )
        .await
        .unwrap();
        assert_eq!(admin_diffs.len(), 6);
    }
}
