//! Hermes Sessions Importer
//!
//! Scans ~/.hermes/sessions/ for SQLite session databases and imports session history into MemoryStore.

use anyhow::Result;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tracing::{info, warn};

use crate::embedding::Embedder;
use crate::memory::ingest_cursor;
use crate::memory::schema::MemoryLevel;
use crate::memory::store::{stable_key, MemoryRecord, MemoryStore};
use std::sync::Arc;

/// Size and mtime of a file as last ingested.
///
/// The importer skips a file whose fingerprint is unchanged, so a scan of an
/// idle corpus costs one `stat` per file and no store access at all. This is
/// what keeps the background ingestion loop off the store: deciding whether to
/// re-read a file must not require reading it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFingerprint {
    /// Whole seconds of the modification time. Second resolution is
    /// deliberate: nanoseconds would miss a rewrite that lands in the same
    /// tick, and a false miss is recovered by `force`.
    pub mtime_secs: i64,
    pub len: u64,
}

/// What one ingestion pass did.
#[derive(Debug, Default, Clone, Copy)]
pub struct IngestStats {
    /// Files whose fingerprint was unchanged and were therefore skipped.
    pub skipped: usize,
    /// Files that were read.
    pub read: usize,
    /// Records returned to the caller.
    pub records: usize,
    /// Records that were skipped because they already existed with identical content and metadata.
    pub unchanged_records: usize,
    /// `store.get()` calls issued. Non-zero only for re-read files.
    pub store_reads: usize,
    /// Whether this pass skipped any file as unchanged.
    pub had_skips: bool,
}

/// Cursor state. Persisted when a cursor path is configured; without one it
/// is process-local and a restart costs one full pass, never a missed import.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct CursorState {
    /// Fingerprint of each file as last ingested, keyed by path.
    /// `HashMap<PathBuf, _>` serialises as a JSON object.
    seen: HashMap<PathBuf, FileFingerprint>,
}

pub struct HermesImporter {
    /// Explicit directory override. `None` means "resolve from the environment
    /// on every pass", so a directory that appears after daemon start (or an
    /// env var fixed later) is picked up without a restart.
    sessions_dir: Option<PathBuf>,
    embedder: Option<Arc<dyn Embedder>>,
    /// Fingerprint of each file as last ingested, keyed by path.
    seen: std::sync::Mutex<HashMap<PathBuf, FileFingerprint>>,
    /// Where the cursor is saved after each successful pass. `None` = memory only.
    cursor_path: Option<PathBuf>,
}

impl HermesImporter {
    pub fn new() -> Self {
        Self {
            sessions_dir: None,
            embedder: None,
            seen: std::sync::Mutex::new(HashMap::new()),
            cursor_path: None,
        }
    }

    pub fn with_dir<P: AsRef<Path>>(path: P) -> Self {
        Self {
            sessions_dir: Some(path.as_ref().to_path_buf()),
            embedder: None,
            seen: std::sync::Mutex::new(HashMap::new()),
            cursor_path: None,
        }
    }

    /// Persist the cursor at `path` and restore it now. A missing, corrupt
    /// or foreign-version file means a full first pass.
    pub fn with_cursor_path<P: AsRef<Path>>(mut self, path: P) -> Self {
        let path = path.as_ref().to_path_buf();
        if let Some(loaded) = ingest_cursor::load::<CursorState>(&path) {
            if let Ok(mut seen) = self.seen.lock() {
                *seen = loaded.seen;
            }
        }
        self.cursor_path = Some(path);
        self
    }

    pub fn with_embedder(mut self, embedder: Arc<dyn Embedder>) -> Self {
        self.embedder = Some(embedder);
        self
    }

    /// Directory scanned by this pass: the explicit override, else resolved
    /// afresh from the environment.
    fn current_dir(&self) -> PathBuf {
        self.sessions_dir
            .clone()
            .unwrap_or_else(Self::resolve_sessions_dir)
    }

    fn resolve_sessions_dir() -> PathBuf {
        Self::resolve_sessions_dir_with(|key| std::env::var(key).ok())
    }

    fn resolve_sessions_dir_with<F>(mut get_env: F) -> PathBuf
    where
        F: FnMut(&str) -> Option<String>,
    {
        use crate::utils::home::{missing_home_warning, non_empty_env, resolve_home_dir_with};

        if let Some(dir) = non_empty_env(&mut get_env, "HERMES_SESSIONS_DIR") {
            return PathBuf::from(dir);
        }
        if let Some(home) = resolve_home_dir_with(&mut get_env) {
            return home.join(".hermes").join("sessions");
        }
        warn!(
            "{}",
            missing_home_warning(
                "Hermes sessions",
                &["HERMES_SESSIONS_DIR"],
                ".hermes/sessions",
            )
        );
        PathBuf::from(".hermes/sessions")
    }

    /// Import every session file, always reading every one.
    ///
    /// This is what the `/index` handlers call: they report `indexed_count` to
    /// the caller, so skipping an unchanged file would under-report. Use
    /// [`Self::sync`] for the periodic background pass.
    pub async fn import_all(&self, store: &dyn MemoryStore) -> Result<Vec<MemoryRecord>> {
        self.import_all_with(store, true)
            .await
            .map(|(records, _)| records)
    }

    /// Periodic pass: skips files whose size and mtime are unchanged.
    ///
    /// This is what the background ingestion loop calls. Deciding whether a file
    /// changed costs one `stat`; the previous code instead opened every file
    /// and asked the store about every message inside it, so an idle corpus was
    /// as expensive to rescan as a full re-import.
    pub async fn sync(&self, store: &dyn MemoryStore) -> Result<IngestStats> {
        self.import_all_with(store, false)
            .await
            .map(|(_records, stats)| stats)
    }

    /// Import, optionally ignoring the fingerprint cache.
    ///
    /// `force` exists because a fingerprint can be wrong: `rsync -t`, `tar`
    /// extraction and `mv` all preserve an old mtime, and a file rewritten
    /// that way would otherwise be skipped forever. Nothing here reconciles
    /// that automatically.
    pub async fn import_all_with(
        &self,
        store: &dyn MemoryStore,
        force: bool,
    ) -> Result<(Vec<MemoryRecord>, IngestStats)> {
        let sessions_dir = self.current_dir();
        info!(
            "🔍 HermesImporter scanning directory: {:?} (force={})",
            sessions_dir, force
        );
        let mut stats = IngestStats::default();
        let mut imported_records = Vec::new();

        if !sessions_dir.exists() {
            info!(
                "Hermes sessions dir {:?} does not exist. Skipping.",
                sessions_dir
            );
            stats.records = 0;
            return Ok((imported_records, stats));
        }

        let mut read_dir = tokio::fs::read_dir(&sessions_dir).await?;
        while let Ok(Some(entry)) = read_dir.next_entry().await {
            let path = entry.path();
            if path.is_file() {
                let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
                let is_db = ext == "db"
                    || ext == "sqlite"
                    || ext == "sqlite3"
                    || path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .contains("session");
                if ext != "json" && !is_db {
                    continue;
                }

                // One stat, then decide. Skipping here is the whole point: the
                // old path opened the file and asked the store about every
                // message inside it, which is what made an idle corpus as
                // expensive as a full re-import.
                let fingerprint = match file_fingerprint(&path).await {
                    Ok(f) => f,
                    Err(e) => {
                        warn!("Failed to stat Hermes session file {:?}: {}", path, e);
                        continue;
                    }
                };
                if !force && self.is_unchanged(&path, fingerprint) {
                    stats.skipped += 1;
                    continue;
                }

                // NOTE: `remember` deliberately runs AFTER a successful import.
                // Marking the file as seen before reading it meant a single
                // failure — an unreadable file, or one `store.put` erroring
                // halfway through the message loop — left the file permanently
                // marked as ingested. Hermes `request_dump_*.json` files never
                // change, so their fingerprint never moved and the skipped
                // remainder was never retried: the rest of the transcript was
                // lost silently, until someone cleared `seen` by hand or the
                // process restarted.
                let outcome = if ext == "json" {
                    self.import_json_file(&path, store, &mut stats).await
                } else {
                    self.import_db_file(&path, store, &mut stats).await
                };
                match outcome {
                    Ok(mut records) => {
                        // Every record in the file is stored, so it is now safe
                        // to skip it while its fingerprint holds.
                        self.remember(&path, fingerprint);
                        stats.read += 1;
                        imported_records.append(&mut records);
                    }
                    Err(e) => warn!(
                        "Failed to import Hermes session file {:?}: {} — NOT marked as seen, it will be retried",
                        path, e
                    ),
                }
            }
        }

        stats.records = imported_records.len();
        stats.had_skips = stats.skipped > 0;
        // Save only after the pass folded its results back: a failed read or
        // store write never reaches `seen`, so it is never persisted as done.
        // A save error costs a full pass after restart, not data.
        if let Some(path) = self.cursor_path.as_deref() {
            let snapshot = self
                .seen
                .lock()
                .map(|s| CursorState { seen: s.clone() })
                .ok();
            if let Some(snapshot) = snapshot {
                if let Err(e) = ingest_cursor::save(path, &snapshot) {
                    warn!("Could not persist Hermes ingest cursor: {}", e);
                }
            }
        }
        info!(
            "✅ HermesImporter: {} read, {} skipped, {} records",
            stats.read, stats.skipped, stats.records
        );
        Ok((imported_records, stats))
    }

    /// Re-read every file regardless of its fingerprint, and return the stats.
    ///
    /// The reconciliation escape hatch: `rsync -t`, `tar` and `mv` all
    /// preserve an old mtime, so a file rewritten that way would otherwise be
    /// skipped by [`Self::sync`] forever. Nothing reconciles that
    /// automatically.
    pub async fn force_reindex(&self, store: &dyn MemoryStore) -> Result<IngestStats> {
        self.import_all_with(store, true)
            .await
            .map(|(_records, stats)| stats)
    }

    fn is_unchanged(&self, path: &Path, fingerprint: FileFingerprint) -> bool {
        self.seen
            .lock()
            .ok()
            .and_then(|seen| seen.get(path).copied())
            == Some(fingerprint)
    }

    fn remember(&self, path: &Path, fingerprint: FileFingerprint) {
        if let Ok(mut seen) = self.seen.lock() {
            seen.insert(path.to_path_buf(), fingerprint);
        }
    }

    async fn import_db_file(
        &self,
        db_path: &Path,
        store: &dyn MemoryStore,
        stats: &mut IngestStats,
    ) -> Result<Vec<MemoryRecord>> {
        let db_path_buf = db_path.to_path_buf();
        let session_id = db_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string();

        let records = tokio::task::spawn_blocking(move || -> Result<Vec<(String, String, String)>> {
            let conn = Connection::open_with_flags(&db_path_buf, OpenFlags::SQLITE_OPEN_READ_ONLY)?;

            // Query tables
            let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type='table'")?;
            let tables: Vec<String> = stmt
                .query_map([], |row| row.get(0))?
                .filter_map(|r| r.ok())
                .collect();

            let mut items = Vec::new();

            if tables.contains(&"messages".to_string()) {
                let query = "SELECT id, role, content FROM messages WHERE content IS NOT NULL AND content != ''";
                if let Ok(mut msg_stmt) = conn.prepare(query) {
                    let rows = msg_stmt.query_map([], |row| {
                        let id: String = row.get(0).unwrap_or_else(|_| uuid::Uuid::new_v4().to_string());
                        let role: String = row.get(1).unwrap_or_else(|_| "user".to_string());
                        let content: String = row.get(2).unwrap_or_default();
                        Ok((id, role, content))
                    });
                    if let Ok(mapped) = rows {
                        for r in mapped.flatten() {
                            items.push(r);
                        }
                    }
                }
            } else if tables.contains(&"history".to_string()) {
                let query = "SELECT id, role, content FROM history WHERE content IS NOT NULL AND content != ''";
                if let Ok(mut msg_stmt) = conn.prepare(query) {
                    let rows = msg_stmt.query_map([], |row| {
                        let id: String = row.get(0).unwrap_or_else(|_| uuid::Uuid::new_v4().to_string());
                        let role: String = row.get(1).unwrap_or_else(|_| "user".to_string());
                        let content: String = row.get(2).unwrap_or_default();
                        Ok((id, role, content))
                    });
                    if let Ok(mapped) = rows {
                        for r in mapped.flatten() {
                            items.push(r);
                        }
                    }
                }
            } else {
                // Fallback inspect any table with text/content columns
                for table in tables {
                    if table.starts_with("sqlite_") { continue; }
                    let safe_table = table.replace('"', "\"\"");
                    let query = format!("SELECT rowid, content FROM \"{}\" WHERE content IS NOT NULL LIMIT 500", safe_table);
                    if let Ok(mut msg_stmt) = conn.prepare(&query) {
                        let rows = msg_stmt.query_map([], |row| {
                            let rowid: i64 = row.get(0).unwrap_or(0);
                            let content: String = row.get(1).unwrap_or_default();
                            Ok((rowid.to_string(), "unknown".to_string(), content))
                        });
                        if let Ok(mapped) = rows {
                            for r in mapped.flatten() {
                                items.push(r);
                            }
                        }
                    }
                }
            }

            Ok(items)
        }).await??;

        let mut final_records = Vec::new();
        for (item_id, role, content) in records {
            let record_path = format!("hermes/sessions/{}/{}", session_id, item_id);
            let workspace_id = format!("hermes:{}", session_id);
            let record_id = stable_key("memory", &[&workspace_id, &record_path]);

            let metadata = json!({
                "provenance": "session_import",
                "source_tool": "hermes",
                "source": "hermes_sessions",
                "session_id": session_id,
                "role": role,
                "item_id": item_id,
            });

            // Incremental skip (stability): identical content already stored
            // reuses the existing record without re-embedding. Fail-open:
            // on store error fall through to the normal embed+put path.
            stats.store_reads += 1;
            if let Ok(Some(existing)) = store.get(&workspace_id, &record_id).await {
                if existing.content == content && existing.metadata == metadata {
                    stats.unchanged_records += 1;
                    final_records.push(existing);
                    continue;
                }
            }

            let mut record = MemoryRecord {
                id: record_id,
                workspace_id: workspace_id.clone(),
                path: record_path.clone(),
                content: content.clone(),
                metadata,
                embedding: vec![],
                created_at: jiff::Timestamp::now(),
                updated_at: jiff::Timestamp::now(),
                revision: 1,
                primary: true,
                parent_id: None,
                cluster_id: None,
                level: MemoryLevel::Raw,
                relation: None,
                score: 0.0,
                deleted_at: None,
                clearance: Default::default(),
                revisions: vec![],
                encrypted_dek: None,
                content_iv: None,
                metadata_iv: None,
                ..Default::default()
            };

            if let Some(embedder) = &self.embedder {
                if let Ok(emb) = embedder.encode(&content).await {
                    record.embedding = emb;
                }
            }

            store.put(record.clone()).await?;
            final_records.push(record);
        }

        Ok(final_records)
    }

    async fn import_json_file(
        &self,
        json_path: &Path,
        store: &dyn MemoryStore,
        stats: &mut IngestStats,
    ) -> Result<Vec<MemoryRecord>> {
        let content = tokio::fs::read_to_string(json_path).await?;
        let val: serde_json::Value = serde_json::from_str(&content)?;

        let session_id = val
            .get("session_id")
            .and_then(|s| s.as_str())
            .unwrap_or_else(|| {
                json_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("unknown")
            })
            .to_string();

        let model = val
            .pointer("/request/body/model")
            .and_then(|m| m.as_str())
            .unwrap_or("hermes-unknown");

        let mut final_records = Vec::new();

        if let Some(messages) = val
            .pointer("/request/body/messages")
            .and_then(|m| m.as_array())
        {
            for (idx, msg) in messages.iter().enumerate() {
                let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("user");
                let msg_content = msg.get("content").and_then(|c| c.as_str()).unwrap_or("");
                if msg_content.trim().is_empty() {
                    continue;
                }

                let record_path = format!("hermes/sessions/{}/{}", session_id, idx);
                let workspace_id = "agent:hermes".to_string();
                let record_id = stable_key("memory", &[&workspace_id, &record_path]);

                let metadata = json!({
                    "provenance": "session_import",
                    "source_tool": "hermes",
                    "source_app": "hermes",
                    "agent_id": "hermes",
                    "session_id": session_id,
                    "role": role,
                    "model": model,
                    "turn_index": idx,
                    "importer_version": env!("CARGO_PKG_VERSION"),
                });

                // Incremental skip (stability): identical content already
                // stored reuses the existing record without re-embedding.
                stats.store_reads += 1;
                if let Ok(Some(existing)) = store.get(&workspace_id, &record_id).await {
                    if existing.content == msg_content && existing.metadata == metadata {
                        stats.unchanged_records += 1;
                        final_records.push(existing);
                        continue;
                    }
                }

                let mut record = MemoryRecord {
                    id: record_id,
                    workspace_id: workspace_id.clone(),
                    path: record_path.clone(),
                    content: msg_content.to_string(),
                    metadata,
                    embedding: vec![],
                    created_at: jiff::Timestamp::now(),
                    updated_at: jiff::Timestamp::now(),
                    revision: 1,
                    primary: true,
                    parent_id: None,
                    cluster_id: None,
                    level: MemoryLevel::Raw,
                    relation: None,
                    score: 0.0,
                    deleted_at: None,
                    clearance: Default::default(),
                    revisions: vec![],
                    encrypted_dek: None,
                    content_iv: None,
                    metadata_iv: None,
                    ..Default::default()
                };

                if let Some(embedder) = &self.embedder {
                    if let Ok(emb) = embedder.encode(msg_content).await {
                        record.embedding = emb;
                    }
                }

                store.put(record.clone()).await?;
                final_records.push(record);
            }
        }

        Ok(final_records)
    }
}

async fn file_fingerprint(path: &Path) -> Result<FileFingerprint> {
    let meta = tokio::fs::metadata(path).await?;
    let mtime_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Ok(FileFingerprint {
        mtime_secs,
        len: meta.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embedding::{Embedder, EmbeddingError};
    use crate::memory::store::InMemoryMemoryStore;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_hermes_importer() -> Result<()> {
        let dir = tempdir()?;
        let db_path = dir.path().join("session1.db");

        // Create a test sqlite db with messages table
        {
            let conn = Connection::open(&db_path)?;
            conn.execute(
                "CREATE TABLE messages (id TEXT PRIMARY KEY, role TEXT, content TEXT)",
                [],
            )?;
            conn.execute(
                "INSERT INTO messages (id, role, content) VALUES ('msg1', 'user', 'Hello Hermes')",
                [],
            )?;
            conn.execute(
                "INSERT INTO messages (id, role, content) VALUES ('msg2', 'assistant', 'Hello User')",
                [],
            )?;
        }

        let store = InMemoryMemoryStore::new();
        let importer = HermesImporter::with_dir(dir.path());
        let records = importer.import_all(&store).await?;

        assert_eq!(records.len(), 2);
        assert_eq!(records[0].path, "hermes/sessions/session1/msg1");
        assert_eq!(records[0].content, "Hello Hermes");

        Ok(())
    }

    /// Counting embedder: records every encode call for the incremental-skip test.
    struct CountingEmbedder {
        calls: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl Embedder for CountingEmbedder {
        async fn encode(&self, _text: &str) -> Result<Vec<f32>, EmbeddingError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(vec![0.5; 8])
        }

        fn dimension(&self) -> usize {
            8
        }
    }

    /// Stability regression: a second identical import must not re-encode.
    #[tokio::test]
    async fn test_hermes_importer_second_pass_no_reencode() -> Result<()> {
        let dir = tempdir()?;
        let db_path = dir.path().join("session1.db");

        {
            let conn = Connection::open(&db_path)?;
            conn.execute(
                "CREATE TABLE messages (id TEXT PRIMARY KEY, role TEXT, content TEXT)",
                [],
            )?;
            conn.execute(
                "INSERT INTO messages (id, role, content) VALUES ('msg1', 'user', 'Hello Hermes')",
                [],
            )?;
            conn.execute(
                "INSERT INTO messages (id, role, content) VALUES ('msg2', 'assistant', 'Hello User')",
                [],
            )?;
        }

        let store = InMemoryMemoryStore::new();
        let embedder = Arc::new(CountingEmbedder {
            calls: AtomicUsize::new(0),
        });
        let importer = HermesImporter::with_dir(dir.path()).with_embedder(embedder.clone());

        let first = importer.import_all(&store).await?;
        assert_eq!(first.len(), 2);
        assert_eq!(embedder.calls.load(Ordering::SeqCst), 2);

        // Second identical pass: all records hit the incremental skip.
        let second = importer.import_all(&store).await?;
        assert_eq!(second.len(), 2);
        assert_eq!(
            embedder.calls.load(Ordering::SeqCst),
            2,
            "second identical import must not call encode again"
        );

        Ok(())
    }

    fn write_json_fixture(dir: &std::path::Path, user_text: &str) -> Result<()> {
        let val = serde_json::json!({
            "session_id": "json-session-1",
            "request": {
                "body": {
                    "model": "hermes-test",
                    "messages": [
                        {"role": "user", "content": user_text},
                        {"role": "assistant", "content": "Acknowledged."}
                    ]
                }
            }
        });
        std::fs::write(
            dir.join("json-session-1.json"),
            serde_json::to_string(&val)?,
        )?;
        Ok(())
    }

    /// Stability S1.01: the JSON import path must also skip identical content.
    #[tokio::test]
    async fn test_hermes_json_second_pass_no_reencode() -> Result<()> {
        let dir = tempdir()?;
        write_json_fixture(dir.path(), "Hello JSON Hermes")?;

        let store = InMemoryMemoryStore::new();
        let embedder = Arc::new(CountingEmbedder {
            calls: AtomicUsize::new(0),
        });
        let importer = HermesImporter::with_dir(dir.path()).with_embedder(embedder.clone());

        let first = importer.import_all(&store).await?;
        assert_eq!(first.len(), 2);
        assert_eq!(embedder.calls.load(Ordering::SeqCst), 2);

        let second = importer.import_all(&store).await?;
        assert_eq!(second.len(), 2);
        assert_eq!(
            embedder.calls.load(Ordering::SeqCst),
            2,
            "second identical JSON import must not call encode again"
        );

        Ok(())
    }

    /// Stability S1.01: changed content must re-embed exactly once and update the store.
    #[tokio::test]
    async fn test_hermes_changed_content_reembeds() -> Result<()> {
        let dir = tempdir()?;
        let db_path = dir.path().join("session1.db");

        {
            let conn = Connection::open(&db_path)?;
            conn.execute(
                "CREATE TABLE messages (id TEXT PRIMARY KEY, role TEXT, content TEXT)",
                [],
            )?;
            conn.execute(
                "INSERT INTO messages (id, role, content) VALUES ('msg1', 'user', 'Hello Hermes')",
                [],
            )?;
            conn.execute(
                "INSERT INTO messages (id, role, content) VALUES ('msg2', 'assistant', 'Hello User')",
                [],
            )?;
        }

        let store = InMemoryMemoryStore::new();
        let embedder = Arc::new(CountingEmbedder {
            calls: AtomicUsize::new(0),
        });
        let importer = HermesImporter::with_dir(dir.path()).with_embedder(embedder.clone());

        let first = importer.import_all(&store).await?;
        assert_eq!(first.len(), 2);
        assert_eq!(embedder.calls.load(Ordering::SeqCst), 2);

        // Mutate one message, re-import: exactly one re-encode expected.
        {
            let conn = Connection::open(&db_path)?;
            conn.execute(
                "UPDATE messages SET content = 'Hello Hermes EDITED' WHERE id = 'msg1'",
                [],
            )?;
        }
        let second = importer.import_all(&store).await?;
        assert_eq!(second.len(), 2);
        assert_eq!(
            embedder.calls.load(Ordering::SeqCst),
            3,
            "exactly one changed record must re-encode"
        );

        let stored = store
            .get("hermes:session1", &second[0].id)
            .await?
            .expect("record must exist");
        assert_eq!(stored.content, "Hello Hermes EDITED");

        Ok(())
    }

    /// Writes `n` json session files shaped like a Hermes transcript.
    fn write_json_sessions(dir: &Path, n: usize) -> Result<()> {
        for i in 0..n {
            let body = serde_json::json!({
                "session_id": format!("s{i}"),
                "request": { "body": { "model": "m", "messages": [
                    { "role": "user", "content": format!("msg a {i}") },
                    { "role": "assistant", "content": format!("msg b {i}") },
                ]}}
            });
            std::fs::write(
                dir.join(format!("s{i}.json")),
                serde_json::to_string(&body)?,
            )?;
        }
        Ok(())
    }

    /// Regression for the busy-loop: a second pass over an unchanged corpus
    /// must not touch the store at all.
    ///
    /// Before the fix this issued one `get()` per message per file, so a
    /// 40-file corpus cost 80 reads on every 600 s cycle -- measured on the live
    /// node at 402 000 reads/s with 1706 files. `get()` is what reads pages from
    /// `vec-store.sqlite3`, so it, not re-embedding, was the dominant cost.
    #[tokio::test]
    async fn unchanged_corpus_is_not_queried_again() -> Result<()> {
        let dir = tempdir()?;
        write_json_sessions(dir.path(), 40)?;

        let store = InMemoryMemoryStore::new();
        let importer = HermesImporter::with_dir(dir.path());

        let first = importer.sync(&store).await?;
        assert_eq!(first.records, 80, "first pass ingests every message");
        assert_eq!(first.skipped, 0);
        assert_eq!(first.store_reads, 80);

        let second = importer.sync(&store).await?;
        assert_eq!(second.skipped, 40, "every unchanged file is skipped");
        assert_eq!(
            second.store_reads, 0,
            "an unchanged corpus must not query the store at all; got {} get() calls",
            second.store_reads
        );

        Ok(())
    }

    /// A file whose content changed must be re-read, even at the same message
    /// count.
    #[tokio::test]
    async fn changed_file_is_reread() -> Result<()> {
        let dir = tempdir()?;
        write_json_sessions(dir.path(), 2)?;

        let store = InMemoryMemoryStore::new();
        let importer = HermesImporter::with_dir(dir.path());
        importer.sync(&store).await?;

        let body = serde_json::json!({
            "session_id": "s0",
            "request": { "body": { "model": "m", "messages": [
                { "role": "user", "content": "brand new content that is longer" },
            ]}}
        });
        std::fs::write(dir.path().join("s0.json"), serde_json::to_string(&body)?)?;

        let stats = importer.sync(&store).await?;
        assert_eq!(stats.read, 1, "only the changed file is re-read");
        assert_eq!(stats.skipped, 1, "the untouched file is skipped");
        assert!(stats.store_reads > 0, "the changed file is queried");

        Ok(())
    }

    /// `import_all` is the explicit path: it always reads, so a caller asking
    /// "how much did you index" gets the whole corpus even on a warm cache.
    #[tokio::test]
    async fn import_all_always_reads_everything() -> Result<()> {
        let dir = tempdir()?;
        write_json_sessions(dir.path(), 4)?;

        let store = InMemoryMemoryStore::new();
        let importer = HermesImporter::with_dir(dir.path());

        let first = importer.import_all(&store).await?;
        assert_eq!(first.len(), 8);

        let second = importer.import_all(&store).await?;
        assert_eq!(
            second.len(),
            8,
            "an explicit re-index must still report every record"
        );

        Ok(())
    }

    /// The reconciliation safety net: `force_reindex` re-reads regardless of
    /// the fingerprint, which is what an operator runs after an `rsync -t` or
    /// a restore that preserved stale mtimes.
    #[tokio::test]
    async fn force_reindex_rereads_even_when_unchanged() -> Result<()> {
        let dir = tempdir()?;
        write_json_sessions(dir.path(), 3)?;

        let store = InMemoryMemoryStore::new();
        let importer = HermesImporter::with_dir(dir.path());
        importer.sync(&store).await?;

        let stats = importer.force_reindex(&store).await?;
        assert_eq!(stats.skipped, 0, "force skips nothing");
        assert_eq!(stats.read, 3, "force re-reads every file");
        assert!(
            stats.store_reads > 0,
            "force must actually query the store, otherwise the counter proves nothing"
        );

        Ok(())
    }

    fn cursor_file(dir: &Path) -> PathBuf {
        dir.join("ingest-cursors").join("hermes.json")
    }

    /// Restart replay: a fresh instance on the same cursor file reads only
    /// what changed since the previous instance's last successful pass.
    #[tokio::test]
    async fn restart_replays_only_changed() -> Result<()> {
        let dir = tempdir()?;
        write_json_sessions(dir.path(), 3)?;
        let cursor = cursor_file(dir.path());
        let store = InMemoryMemoryStore::new();

        let first = HermesImporter::with_dir(dir.path()).with_cursor_path(&cursor);
        let stats = first.sync(&store).await?;
        assert_eq!(stats.read, 3);
        drop(first);

        let second = HermesImporter::with_dir(dir.path()).with_cursor_path(&cursor);
        let stats = second.sync(&store).await?;
        assert_eq!(stats.read, 0, "restart must not re-read unchanged files");
        assert_eq!(stats.skipped, 3);
        assert_eq!(stats.store_reads, 0);
        Ok(())
    }

    /// Corrupt or foreign-version cursor: full pass, no panic.
    #[tokio::test]
    async fn corrupt_cursor_means_full_pass() -> Result<()> {
        let dir = tempdir()?;
        write_json_sessions(dir.path(), 3)?;
        let cursor = cursor_file(dir.path());
        std::fs::create_dir_all(cursor.parent().unwrap())?;

        for garbage in ["{truncated", r#"{"version":999,"state":{}}"#, ""] {
            std::fs::write(&cursor, garbage)?;
            let store = InMemoryMemoryStore::new();
            let importer = HermesImporter::with_dir(dir.path()).with_cursor_path(&cursor);
            let stats = importer.sync(&store).await?;
            assert_eq!(
                stats.read, 3,
                "garbage cursor {:?} must mean a full pass",
                garbage
            );
        }
        Ok(())
    }

    /// A pass with a failing file must not persist it as seen. After restart
    /// the failed file is retried, and only it.
    #[tokio::test]
    async fn failed_pass_is_not_persisted() -> Result<()> {
        let dir = tempdir()?;
        write_json_sessions(dir.path(), 2)?;
        // Broken JSON: the stat succeeds but the parse fails, so the file is
        // never marked as seen and must never reach the cursor file.
        std::fs::write(dir.path().join("broken.json"), "{not valid json")?;
        let cursor = cursor_file(dir.path());
        let store = InMemoryMemoryStore::new();

        let first = HermesImporter::with_dir(dir.path()).with_cursor_path(&cursor);
        let stats = first.sync(&store).await?;
        assert_eq!(stats.read, 2);
        drop(first);

        let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&cursor)?)?;
        let seen = saved["state"]["seen"]
            .as_object()
            .expect("cursor must hold a seen map");
        assert_eq!(seen.len(), 2, "only the successful files are persisted");
        assert!(
            seen.keys().all(|k| !k.contains("broken")),
            "the failed file must not be persisted as seen"
        );

        // Fix the file; the restart replays only it.
        let body = serde_json::json!({
            "session_id": "s-fixed",
            "request": { "body": { "model": "m", "messages": [
                { "role": "user", "content": "fixed content here" },
            ]}}
        });
        std::fs::write(
            dir.path().join("broken.json"),
            serde_json::to_string(&body)?,
        )?;

        let second = HermesImporter::with_dir(dir.path()).with_cursor_path(&cursor);
        let stats = second.sync(&store).await?;
        assert_eq!(stats.read, 1, "only the failed file is retried");
        assert_eq!(stats.skipped, 2);
        Ok(())
    }

    /// A file whose content changed is re-read after restart, even though the
    /// cursor was restored from disk.
    #[tokio::test]
    async fn changed_file_is_reread_after_restart() -> Result<()> {
        let dir = tempdir()?;
        write_json_sessions(dir.path(), 2)?;
        let cursor = cursor_file(dir.path());
        let store = InMemoryMemoryStore::new();

        let first = HermesImporter::with_dir(dir.path()).with_cursor_path(&cursor);
        first.sync(&store).await?;
        drop(first);

        // Longer content guarantees a new fingerprint (len differs) even
        // within the same mtime second.
        let body = serde_json::json!({
            "session_id": "s0",
            "request": { "body": { "model": "m", "messages": [
                { "role": "user", "content": "brand new content that is much longer than before" },
            ]}}
        });
        std::fs::write(dir.path().join("s0.json"), serde_json::to_string(&body)?)?;

        let second = HermesImporter::with_dir(dir.path()).with_cursor_path(&cursor);
        let stats = second.sync(&store).await?;
        assert_eq!(stats.read, 1, "only the changed file is re-read");
        assert_eq!(stats.skipped, 1, "the untouched file is skipped");
        assert!(stats.store_reads > 0, "the changed file is queried");
        Ok(())
    }

    struct WriteCountingStore {
        inner: InMemoryMemoryStore,
        writes: AtomicUsize,
    }

    impl WriteCountingStore {
        fn new() -> Self {
            Self {
                inner: InMemoryMemoryStore::new(),
                writes: AtomicUsize::new(0),
            }
        }

        fn writes(&self) -> usize {
            self.writes.load(Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl MemoryStore for WriteCountingStore {
        fn backend(&self) -> crate::memory::store::MemoryBackend {
            self.inner.backend()
        }

        fn as_any(&self) -> &dyn std::any::Any {
            self
        }

        async fn health(&self) -> Result<String> {
            self.inner.health().await
        }

        async fn put(&self, record: MemoryRecord) -> Result<()> {
            self.writes.fetch_add(1, Ordering::SeqCst);
            self.inner.put(record).await
        }

        async fn get(&self, workspace_id: &str, id_or_path: &str) -> Result<Option<MemoryRecord>> {
            self.inner.get(workspace_id, id_or_path).await
        }

        async fn update(&self, record: MemoryRecord) -> Result<()> {
            self.writes.fetch_add(1, Ordering::SeqCst);
            self.inner.update(record).await
        }

        async fn delete(
            &self,
            workspace_id: &str,
            id_or_path: &str,
        ) -> Result<Option<MemoryRecord>> {
            self.inner.delete(workspace_id, id_or_path).await
        }

        async fn list(&self, workspace_id: &str) -> Result<Vec<MemoryRecord>> {
            self.inner.list(workspace_id).await
        }

        async fn search(
            &self,
            workspace_id: &str,
            query: &str,
            filters: Option<&crate::memory::schema::MemoryQueryFilters>,
        ) -> Result<Vec<MemoryRecord>> {
            self.inner.search(workspace_id, query, filters).await
        }

        async fn load_workspace_state(
            &self,
            workspace_id: &str,
        ) -> Result<crate::memory::store::DurableWorkspaceState> {
            self.inner.load_workspace_state(workspace_id).await
        }

        async fn save_beliefs(
            &self,
            workspace_id: &str,
            beliefs: Vec<crate::domain::memory::belief::BeliefEdge>,
        ) -> Result<()> {
            self.inner.save_beliefs(workspace_id, beliefs).await
        }

        async fn save_session_token(
            &self,
            workspace_id: &str,
            token: crate::memory::store::SessionTokenRecord,
        ) -> Result<()> {
            self.inner.save_session_token(workspace_id, token).await
        }

        async fn is_session_token_valid(&self, workspace_id: &str, token: &str) -> Result<bool> {
            self.inner.is_session_token_valid(workspace_id, token).await
        }

        async fn save_checkpoint(
            &self,
            workspace_id: &str,
            checkpoint: crate::checkpoint::Checkpoint,
        ) -> Result<()> {
            self.inner.save_checkpoint(workspace_id, checkpoint).await
        }

        async fn load_checkpoint(
            &self,
            workspace_id: &str,
            task_id: &str,
            name: &str,
        ) -> Result<Option<crate::checkpoint::Checkpoint>> {
            self.inner
                .load_checkpoint(workspace_id, task_id, name)
                .await
        }

        async fn list_checkpoints(
            &self,
            workspace_id: &str,
            task_id: &str,
        ) -> Result<Vec<crate::checkpoint::Checkpoint>> {
            self.inner.list_checkpoints(workspace_id, task_id).await
        }

        async fn delete_checkpoint(
            &self,
            workspace_id: &str,
            task_id: &str,
            name: &str,
        ) -> Result<()> {
            self.inner
                .delete_checkpoint(workspace_id, task_id, name)
                .await
        }
    }

    #[tokio::test]
    async fn test_hermes_second_pass_zero_writes_and_changed_rewritten() -> Result<()> {
        let dir = tempdir()?;
        let db_path = dir.path().join("session_test.db");

        {
            let conn = Connection::open(&db_path)?;
            conn.execute(
                "CREATE TABLE messages (id TEXT PRIMARY KEY, role TEXT, content TEXT)",
                [],
            )?;
            conn.execute(
                "INSERT INTO messages (id, role, content) VALUES ('msg1', 'user', 'First question')",
                [],
            )?;
            conn.execute(
                "INSERT INTO messages (id, role, content) VALUES ('msg2', 'assistant', 'First answer')",
                [],
            )?;
        }

        let store = WriteCountingStore::new();
        let importer = HermesImporter::with_dir(dir.path());

        // First pass: imports 2 records, 2 writes
        let (records_pass1, _stats1) = importer.import_all_with(&store, true).await?;
        assert_eq!(records_pass1.len(), 2);
        assert_eq!(store.writes(), 2, "first pass must write both records");

        let rec1_before = store
            .get("hermes:session_test", &records_pass1[0].id)
            .await?
            .expect("msg1 must exist");
        let rec2_before = store
            .get("hermes:session_test", &records_pass1[1].id)
            .await?
            .expect("msg2 must exist");

        // Second pass with force=true (or cursor cleared): identical content must perform 0 writes
        let (records_pass2, _stats2) = importer.import_all_with(&store, true).await?;
        assert_eq!(records_pass2.len(), 2);
        assert_eq!(
            store.writes(),
            2,
            "second pass over identical records must perform 0 additional writes"
        );

        let rec1_after = store
            .get("hermes:session_test", &records_pass1[0].id)
            .await?
            .expect("msg1 must exist");
        let rec2_after = store
            .get("hermes:session_test", &records_pass1[1].id)
            .await?
            .expect("msg2 must exist");
        assert_eq!(rec1_before.updated_at, rec1_after.updated_at);
        assert_eq!(rec1_before.revision, rec1_after.revision);
        assert_eq!(rec2_before.updated_at, rec2_after.updated_at);
        assert_eq!(rec2_before.revision, rec2_after.revision);

        // Modify one message in the sqlite session fixture
        {
            let conn = Connection::open(&db_path)?;
            conn.execute(
                "UPDATE messages SET content = 'First answer MODIFIED' WHERE id = 'msg2'",
                [],
            )?;
        }

        // Third pass with force=true: exactly the changed record is written (1 write)
        let (records_pass3, _stats3) = importer.import_all_with(&store, true).await?;
        assert_eq!(records_pass3.len(), 2);
        assert_eq!(
            store.writes(),
            3,
            "third pass with one changed message must perform exactly 1 write"
        );

        let rec1_third = store
            .get("hermes:session_test", &records_pass1[0].id)
            .await?
            .expect("msg1 must exist");
        let rec2_third = store
            .get("hermes:session_test", &records_pass1[1].id)
            .await?
            .expect("msg2 must exist");
        assert_eq!(rec1_third.content, "First question");
        assert_eq!(rec1_third.updated_at, rec1_before.updated_at);
        assert_eq!(rec2_third.content, "First answer MODIFIED");

        Ok(())
    }

    #[test]
    fn resolve_sessions_dir_uses_cross_platform_home_and_override() {
        use crate::utils::home::{env_from, path_env_parts};
        let tmp = tempdir().unwrap();
        let sessions = tmp.path().join(".hermes/sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let (h, drv, name) = path_env_parts(tmp.path());
        let res = |e: &[(&str, &str)]| HermesImporter::resolve_sessions_dir_with(env_from(e));

        assert_eq!(res(&[("HOME", h)]), sessions);
        assert_eq!(res(&[("USERPROFILE", h)]), sessions);
        assert_eq!(res(&[("HOMEDRIVE", drv), ("HOMEPATH", name)]), sessions);
        assert_eq!(
            res(&[("HERMES_SESSIONS_DIR", "/x"), ("HOME", h)]),
            PathBuf::from("/x")
        );
        assert_eq!(res(&[]), PathBuf::from(".hermes/sessions"));
    }
}
