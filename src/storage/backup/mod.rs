//! SQLite Write-Ahead Logging (WAL) continuous replication and recovery module.
//!
//! Provides continuous database replication, periodic full snapshotting,
//! incremental WAL segment streaming, and point-in-time recovery for Issue #1445.

use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Result};

pub mod wal_streamer;

pub use wal_streamer::{
    wal_path_for_db, BackupManifest, RecoveryReport, SnapshotMetadata, WalSegmentMetadata,
    WalStreamer, WalStreamerConfig,
};

/// Formats a relative path for cross-platform backup manifests using POSIX `/` separators.
pub(crate) fn format_posix_relative_path(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(segment) => Some(segment.to_string_lossy().replace('\\', "/")),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Validates and normalizes a manifest-relative path containing `/` or `\` separators.
///
/// Rejects empty strings, leading separators, empty segments, `.` or `..` traversal,
/// NUL bytes, and Windows drive prefixes (such as `C:` or `C:\foo`).
pub(crate) fn normalize_relative_manifest_path(raw: &str) -> Result<PathBuf> {
    if raw.is_empty() || raw.starts_with('/') || raw.starts_with('\\') {
        bail!("Corrupted backup: invalid file path in manifest: {raw}");
    }

    let raw_bytes = raw.as_bytes();
    if raw_bytes.len() >= 2 && raw_bytes[0].is_ascii_alphabetic() && raw_bytes[1] == b':' {
        bail!("Corrupted backup: invalid file path in manifest: {raw}");
    }

    let mut normalized = PathBuf::new();
    for segment in raw.split(['/', '\\']) {
        if segment.is_empty() || segment == "." || segment == ".." || segment.contains('\0') {
            bail!("Corrupted backup: invalid file path in manifest: {raw}");
        }
        let seg_bytes = segment.as_bytes();
        if seg_bytes.len() >= 2 && seg_bytes[0].is_ascii_alphabetic() && seg_bytes[1] == b':' {
            bail!("Corrupted backup: invalid file path in manifest: {raw}");
        }
        normalized.push(segment);
    }

    if normalized.as_os_str().is_empty() {
        bail!("Corrupted backup: invalid file path in manifest: {raw}");
    }

    Ok(normalized)
}
