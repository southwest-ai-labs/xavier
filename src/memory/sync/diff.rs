//! Diff two memory store manifests → list of operations to reconcile.
//!
//! The diff algorithm compares local and remote manifests entry-by-entry
//! and produces two lists:
//!
//! - `to_push`: entries the remote is missing or has stale versions of.
//! - `to_pull`: entries we are missing or have stale versions of.

use anyhow::Result;

use super::{Manifest, ManifestEntry};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum EntryKey<'a> {
    Path(&'a str, &'a str),
    Hash(&'a str),
}

fn entry_key(entry: &ManifestEntry) -> EntryKey<'_> {
    match entry.record_path.as_deref() {
        Some(path) if !path.is_empty() => EntryKey::Path(&entry.namespace, path),
        _ => EntryKey::Hash(&entry.chunk_hash),
    }
}

fn should_transfer(ours: &ManifestEntry, theirs: Option<&ManifestEntry>, is_push: bool) -> bool {
    match theirs {
        None => !ours.deleted,
        Some(other) => match (ours.deleted, other.deleted) {
            (true, true) => false,
            (true, false) => ours.updated_at >= other.updated_at,
            (false, true) => ours.updated_at > other.updated_at,
            (false, false) => {
                if ours.chunk_hash == other.chunk_hash {
                    other.revision < ours.revision
                } else {
                    ours.updated_at > other.updated_at
                        || (ours.updated_at == other.updated_at
                            && (ours.revision > other.revision
                                || (is_push && ours.revision == other.revision)))
                }
            }
        },
    }
}

/// Compare two manifests and determine what to push and pull.
///
/// Returns `(to_push, to_pull)` where each is a `Vec<ManifestEntry>` describing
/// chunks (or tombstones) that are missing or outdated on the respective side.
pub fn diff_manifests(
    local: &Manifest,
    remote: &Manifest,
) -> Result<(Vec<ManifestEntry>, Vec<ManifestEntry>)> {
    let local_by_key: std::collections::HashMap<EntryKey<'_>, &ManifestEntry> =
        local.iter().map(|e| (entry_key(e), e)).collect();
    let remote_by_key: std::collections::HashMap<EntryKey<'_>, &ManifestEntry> =
        remote.iter().map(|e| (entry_key(e), e)).collect();

    let to_push = local
        .iter()
        .filter(|e| should_transfer(e, remote_by_key.get(&entry_key(e)).copied(), true))
        .cloned()
        .collect();
    let to_pull = remote
        .iter()
        .filter(|e| should_transfer(e, local_by_key.get(&entry_key(e)).copied(), false))
        .cloned()
        .collect();

    Ok((to_push, to_pull))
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
