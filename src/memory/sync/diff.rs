//! Diff two memory store manifests → list of operations to reconcile.
//!
//! The diff algorithm compares local and remote manifests entry-by-entry
//! and produces two lists:
//!
//! - `to_push`: entries the remote is missing or has stale versions of.
//! - `to_pull`: entries we are missing or have stale versions of.

use anyhow::Result;

use super::{ChunkDiff, DiffAction, Manifest, ManifestEntry};

/// Compare two manifests and determine what to push and pull.
///
/// Returns `(to_push, to_pull)` where each is a `Vec<ManifestEntry>` describing
/// chunks that are missing or outdated on the respective side.
pub fn diff_manifests(
    local: &Manifest,
    remote: &Manifest,
) -> Result<(Vec<ManifestEntry>, Vec<ManifestEntry>)> {
    fn key(e: &ManifestEntry) -> (bool, &str, &str) {
        match e.record_path.as_deref() {
            Some(p) if !p.is_empty() => (true, e.namespace.as_str(), p),
            _ => (false, "", e.chunk_hash.as_str()),
        }
    }
    let send = |a: &ManifestEntry, b: Option<&ManifestEntry>, push: bool| match b {
        None => !a.deleted,
        Some(o) => match (a.deleted, o.deleted) {
            (true, true) => false,
            (true, false) => a.updated_at >= o.updated_at,
            (false, true) => a.updated_at > o.updated_at,
            (false, false) if a.chunk_hash == o.chunk_hash => o.revision < a.revision,
            (false, false) => (a.updated_at, a.revision, push) > (o.updated_at, o.revision, false),
        },
    };
    let lmap: std::collections::HashMap<_, _> = local.iter().map(|e| (key(e), e)).collect();
    let rmap: std::collections::HashMap<_, _> = remote.iter().map(|e| (key(e), e)).collect();
    let to_push = local
        .iter()
        .filter(|e| send(e, rmap.get(&key(e)).copied(), true))
        .cloned()
        .collect();
    let to_pull = remote
        .iter()
        .filter(|e| send(e, lmap.get(&key(e)).copied(), false))
        .cloned()
        .collect();

    Ok((to_push, to_pull))
}

/// Convert a list of manifest entries into a list of `ChunkDiff::Delete`
/// actions (for removing chunks that exist on one side but not the other).
pub fn deletions_from_diff(local: &Manifest, remote: &Manifest) -> Result<Vec<ChunkDiff>> {
    let remote_hashes: std::collections::HashSet<&str> =
        remote.iter().map(|e| e.chunk_hash.as_str()).collect();

    let mut deletes = Vec::new();
    for entry in local {
        if !remote_hashes.contains(entry.chunk_hash.as_str()) {
            deletes.push(ChunkDiff {
                chunk_hash: entry.chunk_hash.clone(),
                namespace: entry.namespace.clone(),
                action: DiffAction::Delete,
                data: None,
                timestamp: std::time::SystemTime::now(),
                record_path: entry.record_path.clone(),
            });
        }
    }
    Ok(deletes)
}

/// Build `ChunkDiff::Add` actions from manifest entries (local entry, need content).
pub fn as_push_diffs(entries: &[ManifestEntry]) -> Vec<ManifestEntry> {
    entries.to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Timestamp;

    fn make_entry(hash: &str, rev: u64, namespace: &str) -> ManifestEntry {
        ManifestEntry {
            chunk_hash: hash.to_string(),
            namespace: namespace.to_string(),
            revision: rev,
            updated_at: Timestamp::now(),
            size_bytes: 100,
            record_path: None,
            deleted: false,
        }
    }

    #[test]
    fn test_empty_manifests() {
        let local: Manifest = vec![];
        let remote: Manifest = vec![];
        let (push, pull) = diff_manifests(&local, &remote).unwrap();
        assert!(push.is_empty());
        assert!(pull.is_empty());
    }

    #[test]
    fn test_local_has_newer_entry() {
        let local = vec![make_entry("abc", 5, "episodic")];
        let remote = vec![make_entry("abc", 3, "episodic")];
        let (push, pull) = diff_manifests(&local, &remote).unwrap();
        assert_eq!(push.len(), 1, "should push newer revision");
        assert!(pull.is_empty(), "nothing to pull");
    }

    #[test]
    fn test_remote_has_newer_entry() {
        let local = vec![make_entry("abc", 2, "semantic")];
        let remote = vec![make_entry("abc", 7, "semantic")];
        let (push, pull) = diff_manifests(&local, &remote).unwrap();
        assert!(push.is_empty(), "nothing to push");
        assert_eq!(pull.len(), 1, "should pull newer revision");
    }

    #[test]
    fn test_local_only_entry() {
        let local = vec![make_entry("local-only", 1, "working")];
        let remote: Manifest = vec![];
        let (push, pull) = diff_manifests(&local, &remote).unwrap();
        assert_eq!(push.len(), 1);
        assert!(pull.is_empty());
    }

    #[test]
    fn test_remote_only_entry() {
        let local: Manifest = vec![];
        let remote = vec![make_entry("remote-only", 1, "episodic")];
        let (push, pull) = diff_manifests(&local, &remote).unwrap();
        assert!(push.is_empty());
        assert_eq!(pull.len(), 1);
    }

    #[test]
    fn test_same_hash_same_revision_no_op() {
        let local = vec![make_entry("xyz", 3, "episodic")];
        let remote = vec![make_entry("xyz", 3, "episodic")];
        let (push, pull) = diff_manifests(&local, &remote).unwrap();
        assert!(push.is_empty(), "same revision → no push");
        assert!(pull.is_empty(), "same revision → no pull");
    }
}
