//! Indexer - scans and indexes codebases.
//!
//! The Indexer holds the deprecated `PluginHost` for backwards compatibility;
//! it delegates to the underlying `PluginManager` when calling `parse_source`.
//! Silencing the deprecation here keeps the build log readable while we migrate
//! callers incrementally.
#![allow(deprecated)]

pub mod watcher;
pub use watcher::CodeGraphWatcher;

use crate::db::CodeGraphDB;
use crate::error::{GraphError, Result};
use crate::parser::parse_source_with_root;
use crate::plugin_host::PluginHost;
use crate::types::{CodeEdge, EdgeType, IndexStats, Language, Symbol, SymbolEmbedder, SymbolKind};
use globset::{Glob, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Semaphore;
use tracing::{debug, error, info, warn};

pub mod call_resolution;
use call_resolution::{extract_call_names, CallResolver};

/// Outcome of [`Indexer::verify_hash_parity`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ParityReport {
    /// Hash rows examined.
    pub checked: usize,
    /// Rows whose on-disk content still matches.
    pub matched: usize,
    /// Files changed on disk without a `PathChange`: hash refreshed in place.
    pub rehashed: usize,
    /// Files gone from disk: stale hash rows deleted.
    pub pruned_missing: usize,
}

/// Outcome of [`Indexer::apply_paths_with_report`].
///
/// `stats` is the graph totals after the batch. Both path lists are files whose
/// replacement did not parse; they are split by whether a retry can change
/// the outcome:
///
/// - `unparsed_paths`: **transient** failures (a panicked or cancelled parse
///   task, an I/O error other than invalid UTF-8). Their previous rows were
///   kept on purpose (stale beats missing) and the checkpoint-owning caller
///   must hold its checkpoint so the next run re-diffs them.
/// - `skipped_paths`: **final** skips, where the same bytes can never parse
///   (`GraphError::Skipped`: over the 64 MiB cap or binary content such as
///   UTF-16, and invalid UTF-8). Their previous rows were deleted and they do
///   not pin the checkpoint: retrying them cannot succeed and every later
///   `code sync --git` would re-diff an ever-growing delta. Reported so the
///   gap stays visible.
///
/// Files dropped before parsing (missing from disk, unsupported extension)
/// appear in neither list and are deleted, like before.
///
/// Both lists also cover one-hop caller rebuilds that failed to reparse: their
/// rows survive (callers are never deleted), but the incident edges of the
/// replaced symbols could not be rebuilt.
#[derive(Debug, Clone)]
pub struct PathApplyReport {
    pub stats: IndexStats,
    pub unparsed_paths: Vec<String>,
    pub skipped_paths: Vec<String>,
}

/// Kind of path-level change for [`Indexer::apply_paths`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathChangeKind {
    Added,
    Modified,
    Deleted,
    /// `from` is the previous relative path; [`PathChange::path`] is the new path.
    Renamed {
        from: String,
    },
}

/// Explicit file delta for git-driven (or caller-driven) incremental updates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathChange {
    /// Relative path within the index root (new path for renames).
    pub path: String,
    pub kind: PathChangeKind,
}

impl PathChange {
    pub fn added(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            kind: PathChangeKind::Added,
        }
    }

    pub fn modified(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            kind: PathChangeKind::Modified,
        }
    }

    pub fn deleted(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            kind: PathChangeKind::Deleted,
        }
    }

    pub fn renamed(from: impl Into<String>, to: impl Into<String>) -> Self {
        Self {
            path: to.into(),
            kind: PathChangeKind::Renamed { from: from.into() },
        }
    }
}

/// Default cap for indexed file size, extracted from tgrep's walker design
/// (`DEFAULT_MAX_FILE_SIZE`). A file admitted to the walk is read fully into
/// memory by [`parse_file`] and re-read on every incremental sync, so one
/// giant generated artifact (minified bundle, lockfile, dump) can dominate
/// indexing time and RAM. 64 MiB excludes only pathological outliers, and an
/// explicitly synced path that exceeds it is reported, never silently parsed.
pub const DEFAULT_MAX_FILE_SIZE: u64 = 64 * 1024 * 1024;

/// Prefix size (bytes) sniffed for binary content. Same 8 KiB window tgrep
/// uses: a NUL byte this early means the file is binary masquerading under a
/// text extension — skip it before paying for a full read plus a parse.
const BINARY_SNIFF_LEN: usize = 8 * 1024;

/// Extensions rejected without reading any content (tgrep `BINARY_EXTENSIONS`).
/// Defense in depth: the language filter in [`Indexer::collect_files`] already
/// drops unknown extensions, but this list states the intent explicitly and
/// short-circuits binaries before any IO beyond the directory walk.
const BINARY_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "bmp", "ico", "webp", "tiff", "tif", "psd", "mp3", "mp4", "avi",
    "mkv", "mov", "wav", "flac", "ogg", "wma", "aac", "m4a", "webm", "zip", "tar", "gz", "bz2",
    "xz", "zst", "7z", "rar", "lz4", "lzma", "cab", "exe", "dll", "so", "dylib", "obj", "o", "a",
    "lib", "pdb", "wasm", "class", "jar", "pyc", "pyo", "beam", "pdf", "doc", "docx", "xls",
    "xlsx", "ppt", "pptx", "ttf", "otf", "woff", "woff2", "eot", "bin", "dat", "db", "sqlite",
    "sqlite3",
];

/// Files skipped during the walk, with the reason. Mirrors tgrep's
/// `WalkResult` counters so an unindexed path is always explainable — a skip
/// is reported, never silent.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct WalkSkipStats {
    pub skipped_binary_ext: u64,
    pub skipped_binary_content: u64,
    pub skipped_too_large: u64,
    pub skipped_errors: u64,
    /// Paths the walker or stat failed on this walk (#4279 round 3). An
    /// incomplete walk must not read as "everything not walked was
    /// deleted": removal candidates at/under these paths are retained.
    pub error_paths: Vec<PathBuf>,
    /// True when at least one walk error carried no path, so no precise
    /// retention scope exists and all removal candidates are retained.
    pub has_pathless_error: bool,
}

impl WalkSkipStats {
    pub fn total(&self) -> u64 {
        self.skipped_binary_ext
            + self.skipped_binary_content
            + self.skipped_too_large
            + self.skipped_errors
    }
}

/// True when the first [`BINARY_SNIFF_LEN`] bytes contain a NUL byte.
/// Unreadable files return false here so they surface later with full IO
/// context instead of being misclassified as binary.
fn is_binary_content(path: &Path) -> bool {
    use std::io::Read;
    match std::fs::File::open(path) {
        Ok(mut file) => {
            let mut buf = [0u8; BINARY_SNIFF_LEN];
            match file.read(&mut buf) {
                Ok(0) => false,
                Ok(n) => buf[..n].contains(&0),
                Err(_) => false,
            }
        }
        Err(_) => false,
    }
}

pub struct Indexer {
    db: Arc<CodeGraphDB>,
    max_concurrent: usize,
    plugin_host: Arc<PluginHost>,
    embedder: Option<Arc<dyn SymbolEmbedder>>,
    /// O4 (ADR-033): project namespace segment of stable IDs.
    /// `"default"` preserves legacy byte-identical IDs.
    project_id: String,
}

impl Indexer {
    pub fn new(db: Arc<CodeGraphDB>) -> Self {
        Self {
            db,
            max_concurrent: 8,
            plugin_host: Arc::new(PluginHost::new()),
            embedder: None,
            project_id: "default".to_string(),
        }
    }

    /// O4 (US-107): namespace this indexer under a real project id
    /// (`swal/{app_id}/{instance_id}` upstream) so identical paths in
    /// different projects never collide.
    pub fn with_project_id(db: Arc<CodeGraphDB>, project_id: &str) -> Self {
        let mut this = Self::new(db);
        this.project_id = project_id.to_string();
        this
    }

    /// O4: retarget the project namespace (affects subsequently indexed symbols only).
    pub fn set_project_id(&mut self, project_id: &str) {
        self.project_id = project_id.to_string();
    }

    pub fn with_embedder(db: Arc<CodeGraphDB>, embedder: Arc<dyn SymbolEmbedder>) -> Self {
        Self {
            db,
            max_concurrent: 8,
            plugin_host: Arc::new(PluginHost::new()),
            embedder: Some(embedder),
            project_id: "default".to_string(),
        }
    }

    pub fn set_embedder(&mut self, embedder: Arc<dyn SymbolEmbedder>) {
        self.embedder = Some(embedder);
    }

    /// Index a directory.
    pub async fn index(&self, root: &Path, incremental: bool) -> Result<IndexStats> {
        let start = Instant::now();
        info!(
            "Starting {}indexing of {:?}",
            if incremental { "incremental " } else { "" },
            root
        );

        let (all_files, walk_skips) = self.collect_files(root)?;
        if walk_skips.total() > 0 {
            info!(
                "Walk skipped {} files ({} binary-ext, {} binary-content, {} too-large, {} errors)",
                walk_skips.total(),
                walk_skips.skipped_binary_ext,
                walk_skips.skipped_binary_content,
                walk_skips.skipped_too_large,
                walk_skips.skipped_errors
            );
        }
        let mut files_to_index = Vec::new();
        let mut files_to_mtime = HashMap::new();
        let mut files_to_delete = Vec::new();

        if !incremental {
            self.db.clear()?;
            files_to_index = all_files;
            for file_path in &files_to_index {
                let (rel, mtime) = get_file_info(root, file_path);
                files_to_mtime.insert(rel, mtime);
            }
        } else {
            let resolved_root = if self.project_id != "default" {
                self.project_id.clone()
            } else {
                std::fs::canonicalize(root)
                    .ok()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default()
            };
            let project_paths = self
                .db
                .get_file_paths_for_project(&resolved_root)
                .unwrap_or_default();

            let mut existing_metadata = self.db.get_all_file_metadata()?;
            existing_metadata.retain(|k, _| project_paths.contains(k));

            let mut existing_hashes = self.db.get_all_file_hashes().unwrap_or_default();
            existing_hashes.retain(|k, _| project_paths.contains(k));

            let mut current_files = std::collections::HashSet::new();
            // Hashes of mtime-touched-but-identical files only (#4279 round
            // 2): hashes of files about to be reindexed are deliberately
            // NOT persisted here. The batch transaction writes
            // `parsed_hashes` on success, so a failed parse/persist leaves
            // the OLD hash beside the OLD metadata and rows — persisting
            // the new hash early would let the next walk hash-skip the file
            // and strand stale symbols.
            let mut hash_upserts: HashMap<String, String> = HashMap::new();

            for file_path in all_files {
                let (relative_path, mtime) = get_file_info(root, &file_path);
                current_files.insert(relative_path.clone());

                if let Some(&old_mtime) = existing_metadata.get(&relative_path) {
                    if old_mtime != mtime {
                        // O4 (G3): mtime is a hint; content hash decides.
                        let content = std::fs::read(&file_path).unwrap_or_default();
                        let hash = content_hash(&content);
                        if hash_unchanged(existing_hashes.get(&relative_path), &content) {
                            hash_upserts.insert(relative_path.clone(), hash);
                            debug!(
                                "File mtime touched, content identical (hash-skip): {}",
                                relative_path
                            );
                            files_to_mtime.insert(relative_path, mtime);
                            continue;
                        }
                        debug!("File changed: {}", relative_path);
                        files_to_delete.push(relative_path.clone());
                        files_to_index.push(file_path);
                        files_to_mtime.insert(relative_path, mtime);
                    }
                } else {
                    debug!("New file: {}", relative_path);
                    files_to_index.push(file_path);
                    files_to_mtime.insert(relative_path, mtime);
                }
            }

            // Removal candidates are existing paths this walk did not
            // produce. With walk errors that absence proves nothing
            // (#4279 round 3): candidates at/under an errored path (or all
            // candidates, for a pathless error) are retained untouched —
            // not deleted, not reindexed — until a complete walk proves
            // them gone. Changed-file replacements are in `current_files`
            // and unaffected.
            let error_rel_paths: Vec<String> = walk_skips
                .error_paths
                .iter()
                .map(|path| relative_path(root, path))
                .collect();
            let mut retained_removals = 0usize;
            for path in existing_metadata.keys() {
                if !current_files.contains(path) {
                    if retained_despite_missing(
                        path,
                        &error_rel_paths,
                        walk_skips.has_pathless_error,
                    ) {
                        retained_removals += 1;
                        continue;
                    }
                    info!("File removed: {}", path);
                    files_to_delete.push(path.clone());
                }
            }
            if retained_removals > 0 {
                warn!(
                    "Walk reported {} error(s) ({} pathless); retained {} removal candidate(s) under errored paths this scan — they stay indexed until a complete walk proves them gone",
                    walk_skips.skipped_errors,
                    walk_skips.has_pathless_error,
                    retained_removals
                );
            }

            // O4: persist hashes of mtime-touched-but-identical files so
            // the next walk can hash-skip them. Hashes of files to be
            // reindexed stay unpublished until the batch transaction lands
            // (see the `hash_upserts` note above).
            self.db.batch_upsert_file_hashes(&hash_upserts)?;

            if files_to_index.is_empty() && files_to_delete.is_empty() {
                info!("No changes detected, skipping index update.");
                let mut stats = self.db.stats()?;
                stats.duration_ms = start.elapsed().as_millis() as u64;
                return Ok(stats);
            }

            // No pre-delete here (#4279 round 2): `files_to_delete`
            // (changed files about to be reindexed, plus removed-only
            // files) is handed to `parse_and_persist` and deleted inside
            // the `apply_parsed_batch` transaction — one mechanism with
            // the git path, so a persist failure (e.g. an embedding-write
            // failure, now fatal in-tx) cannot leave the scanner with a
            // committed hole where the file used to be.
        }

        info!("Found {} files to index", files_to_index.len());

        let mut stats = self
            .parse_and_persist(
                root,
                files_to_index,
                files_to_mtime,
                &files_to_delete,
                incremental,
            )
            .await?;
        stats.duration_ms = start.elapsed().as_millis() as u64;

        info!(
            "Indexed {} files, {} symbols in {}ms",
            stats.total_files, stats.total_symbols, stats.duration_ms
        );

        Ok(stats)
    }

    /// Apply an explicit path-list delta (add / update / delete / rename).
    ///
    /// Unlike [`Indexer::index`] (mtime walk), this always reindexes the given
    /// paths. Used by `xavier code sync --git`.
    ///
    /// Interruption safety (issue #4201): the whole batch is parsed **before**
    /// any row is deleted, and a file is deleted only once its replacement is
    /// already in memory. A parse error, a timeout or a crash during the parse
    /// phase leaves the previous graph untouched instead of leaving files that
    /// never come back. The checkpoint is held on retryable failures: callers
    /// use [`Indexer::apply_paths_with_report`] and hold the previous
    /// checkpoint while [`PathApplyReport::unparsed_paths`] is non-empty, so
    /// the next run re-diffs those paths. Final skips
    /// ([`PathApplyReport::skipped_paths`]) are reported, their previous rows
    /// are deleted, and they never pin it.
    ///
    /// Files the delta mentions but that never reach the parser (missing from
    /// the working tree, unsupported extension) are deleted like before: they
    /// have no replacement to wait for, so keeping their rows would leave
    /// permanent orphans an incremental walk can never repair.
    ///
    /// Edge repair:
    /// 1. Collect stable_ids for files about to be deleted/reparsed.
    /// 2. Delete **incident** edges (from or to those ids).
    /// 3. Reparse one-hop caller files that previously pointed at those ids.
    ///    Callers are reparsed but never deleted: their structural ids are
    ///    unchanged, so the upsert refreshes them in place and only the
    ///    incident edges dropped in (2) need rebuilding.
    /// 4. After persist, prune dangling edges to missing symbol ids.
    ///
    /// Structural `stable_id` (v2) excludes `start_line`, so intra-file moves
    /// keep identity; renames still change path and therefore the id.
    pub async fn apply_paths(&self, root: &Path, changes: &[PathChange]) -> Result<IndexStats> {
        Ok(self.apply_paths_with_report(root, changes).await?.stats)
    }

    /// [`Indexer::apply_paths`], also reporting the files whose replacement
    /// did not parse and therefore kept their previous rows.
    ///
    /// Deliberately a separate method instead of widening [`IndexStats`]: that
    /// type is serialized to the panel UI and built by callers that have no use
    /// for a failure list, while only checkpoint-owning callers (the git sync)
    /// need to know whether the batch was partial.
    pub async fn apply_paths_with_report(
        &self,
        root: &Path,
        changes: &[PathChange],
    ) -> Result<PathApplyReport> {
        let start = Instant::now();
        if changes.is_empty() {
            let mut stats = self.db.stats()?;
            stats.duration_ms = start.elapsed().as_millis() as u64;
            return Ok(PathApplyReport {
                stats,
                unparsed_paths: Vec::new(),
                skipped_paths: Vec::new(),
            });
        }

        let mut delete_paths: Vec<String> = Vec::new();
        let mut index_rel_paths: Vec<String> = Vec::new();
        let mut renames: Vec<(String, String)> = Vec::new();

        for change in changes {
            let path = normalize_rel_path(&change.path);
            match &change.kind {
                PathChangeKind::Added | PathChangeKind::Modified => {
                    delete_paths.push(path.clone());
                    index_rel_paths.push(path);
                }
                PathChangeKind::Deleted => {
                    delete_paths.push(path);
                }
                PathChangeKind::Renamed { from } => {
                    let from = normalize_rel_path(from);
                    delete_paths.push(from.clone());
                    delete_paths.push(path.clone());
                    index_rel_paths.push(path.clone());
                    renames.push((from, path));
                }
            }
        }

        delete_paths.sort();
        delete_paths.dedup();
        index_rel_paths.sort();
        index_rel_paths.dedup();

        // Incident-edge cleanup + one-hop caller reparsing. The caller set is
        // read from the rows still in the graph, so it must run before the
        // parse (nothing is deleted yet at this point either).
        let old_stable_ids = self.db.stable_ids_for_files(&delete_paths)?;
        let mut caller_files = self.db.files_with_edges_to(&old_stable_ids)?;
        caller_files.retain(|p| !delete_paths.contains(p) && !index_rel_paths.contains(p));
        for caller in &caller_files {
            index_rel_paths.push(caller.clone());
        }
        index_rel_paths.sort();
        index_rel_paths.dedup();

        let mut files_to_index = Vec::new();
        let mut files_to_mtime = HashMap::new();
        for rel in &index_rel_paths {
            let abs = root.join(rel);
            if !abs.is_file() {
                continue;
            }
            let ext = abs.extension().and_then(|e| e.to_str()).unwrap_or("");
            // O4/fast-path (matches parse_file): builtins first so the
            // per-file plugin discovery probe only runs for unknown extensions.
            let builtin_lang = Language::from_extension(ext);
            if builtin_lang == Language::Unknown
                && self.plugin_host.discovery().language_for_extension(ext) == Language::Unknown
            {
                continue;
            }
            let (rel_norm, mtime) = get_file_info(root, &abs);
            files_to_mtime.insert(rel_norm, mtime);
            files_to_index.push(abs);
        }

        // Parse the whole batch first: no row is deleted until every
        // replacement is in memory (#4201).
        let batch = self.parse_files(root, files_to_index, files_to_mtime).await;

        // Only transient failures keep their previous rows: stale beats
        // missing, and the old mtime/hash stay untouched so the next walk
        // retries them. Everything else in the delete set is deleted:
        // permanent skips (their bytes can never parse, so stale rows would
        // lie forever once the checkpoint advances past them) and files
        // dropped before parsing (gone from disk, unsupported extension),
        // which have no replacement to wait for.
        let transient: HashSet<String> = batch.transient_failures.iter().cloned().collect();
        let permanent: HashSet<String> = batch.permanent_failures.iter().cloned().collect();
        let kept_paths = &transient;
        // A rename source stays only while its target's failure is transient:
        // the content still exists under the old path, which is still valid.
        // If the target can never parse (or never reached the parser), the
        // source path is gone from disk and keeping its rows would be an
        // immortal orphan.
        let keep_sources: HashSet<String> = renames
            .iter()
            .filter(|(_, to)| transient.contains(to))
            .map(|(from, _)| from.clone())
            .collect();
        let effective_delete: Vec<String> = delete_paths
            .iter()
            .filter(|path| !kept_paths.contains(*path) && !keep_sources.contains(*path))
            .cloned()
            .collect();

        // Incident edges are dropped only for ids whose rows really go away;
        // kept files keep their incoming edges untouched.
        let stale_stable_ids = if effective_delete.len() == delete_paths.len() {
            old_stable_ids
        } else {
            self.db.stable_ids_for_files(&effective_delete)?
        };

        info!(
            "apply_paths: {} deletes, {} kept, {} parsed, {} caller rebuilds; failures: {} retryable, {} permanent; rename sources kept: {}",
            effective_delete.len(),
            delete_paths.len() - effective_delete.len(),
            batch.sources.len(),
            caller_files.len(),
            transient.len(),
            permanent.len(),
            keep_sources.len()
        );

        // Reported to the caller so a checkpoint never covers a retryable
        // failure, while a permanent skip is visible without pinning it.
        // Sorted for deterministic logs and tests.
        let mut unparsed_paths = batch.transient_failures.clone();
        unparsed_paths.sort();
        unparsed_paths.dedup();
        let mut skipped_paths = batch.permanent_failures.clone();
        skipped_paths.sort();
        skipped_paths.dedup();
        if !skipped_paths.is_empty() {
            warn!(
                paths = %skipped_paths.join(", "),
                "apply_paths: {} files can never parse; previous rows deleted (size cap, binary or invalid UTF-8)",
                skipped_paths.len()
            );
        }

        let mut stats = self
            .persist_parsed(root, batch, &effective_delete, &stale_stable_ids, true)
            .await?;
        let pruned = self.db.prune_dangling_edges().unwrap_or(0);
        if pruned > 0 {
            debug!("Pruned {} dangling edges after apply_paths", pruned);
        }
        // O4: re-parsed files flushed fresh hashes; sweep the rest so the
        // cache agrees with disk before the next hash-skip walk. Files kept
        // after a transient failure are skipped: refreshing their hash would
        // let the next walk hash-skip content that was never indexed.
        let parity = self.verify_hash_parity_skipping(root, kept_paths)?;
        debug!(
            "Hash parity after apply_paths: {} checked, {} matched, {} rehashed, {} pruned",
            parity.checked, parity.matched, parity.rehashed, parity.pruned_missing
        );
        stats.duration_ms = start.elapsed().as_millis() as u64;
        Ok(PathApplyReport {
            stats,
            unparsed_paths,
            skipped_paths,
        })
    }

    /// Alias for [`Indexer::apply_paths`].
    pub async fn apply_file_delta(
        &self,
        root: &Path,
        changes: &[PathChange],
    ) -> Result<IndexStats> {
        self.apply_paths(root, changes).await
    }

    /// O4: reconcile `file_hashes` with disk truth (hash parity).
    ///
    /// `index()` hash-skips and `apply_paths()` reparses, but a file can change
    /// (or vanish) on disk without any `PathChange` ever arriving. This walk
    /// makes the hash cache agree with the filesystem again: mismatches are
    /// re-hashed in place (symbols stay untouched — the next `index()` walk
    /// will see the fresh hash and skip correctly), missing files lose their
    /// stale hash row (their index rows were already pruned by
    /// [`crate::db::CodeGraphDB::batch_delete_file_data`] whenever the delete
    /// went through a tracked path).
    pub fn verify_hash_parity(&self, root: &Path) -> Result<ParityReport> {
        self.verify_hash_parity_skipping(root, &HashSet::new())
    }

    /// [`Indexer::verify_hash_parity`], excluding `skip` from the sweep.
    ///
    /// `apply_paths` passes files whose replacement failed to parse: their
    /// stored hash still describes the indexed content, and refreshing it to
    /// the unparsed bytes would make the next walk hash-skip work that was
    /// never done.
    fn verify_hash_parity_skipping(
        &self,
        root: &Path,
        skip: &HashSet<String>,
    ) -> Result<ParityReport> {
        let resolved_root = if self.project_id != "default" {
            self.project_id.clone()
        } else {
            std::fs::canonicalize(root)
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let project_paths = self
            .db
            .get_file_paths_for_project(&resolved_root)
            .unwrap_or_default();

        let mut stored = self.db.get_all_file_hashes()?;
        stored.retain(|k, _| project_paths.contains(k) && !skip.contains(k));

        let mut report = ParityReport {
            checked: stored.len(),
            ..Default::default()
        };
        let mut refreshed = HashMap::new();
        let mut pruned = Vec::new();
        for (rel, hash) in &stored {
            let abs = root.join(rel);
            match std::fs::read(&abs) {
                Ok(bytes) => {
                    if content_hash(&bytes) == *hash {
                        report.matched += 1;
                    } else {
                        refreshed.insert(rel.clone(), content_hash(&bytes));
                        report.rehashed += 1;
                    }
                }
                Err(_) => {
                    pruned.push(rel.clone());
                    report.pruned_missing += 1;
                }
            }
        }
        if !refreshed.is_empty() {
            self.db.batch_upsert_file_hashes(&refreshed)?;
        }
        if !pruned.is_empty() {
            self.db.delete_file_hash_rows(&pruned)?;
        }
        Ok(report)
    }

    /// Batch parsed into memory but not yet written.
    ///
    /// `apply_paths` parses every file of the delta **before** deleting
    /// anything (issue #4201): only files present in `sources` are handed to
    /// the delete step, so a failed or interrupted parse leaves the previous
    /// rows in place.
    async fn parse_files(
        &self,
        root: &Path,
        files_to_index: Vec<PathBuf>,
        files_to_mtime: HashMap<String, i64>,
    ) -> ParsedBatch {
        let semaphore = Arc::new(Semaphore::new(self.max_concurrent));
        let mut handles = Vec::new();

        for file_path in files_to_index {
            let sem = semaphore.clone();
            let root = root.to_path_buf();
            let rel = relative_path(&root, &file_path);
            let plugin_host = self.plugin_host.clone();
            let handle = tokio::spawn(async move {
                let _permit = sem.acquire().await.expect("semaphore should be open");
                parse_file(&root, &file_path, Some(&*plugin_host)).await
            });
            handles.push((rel, handle));
        }

        let mut batch = ParsedBatch::default();
        for (rel, handle) in handles {
            match handle.await {
                Ok(Ok(parsed)) => {
                    // mtime rows are written only for files that parsed: a
                    // failed parse keeps its old mtime so the next walk
                    // retries instead of hash-skipping unindexed content.
                    if let Some(mtime) = files_to_mtime.get(&parsed.file_path) {
                        batch.mtimes.insert(parsed.file_path.clone(), *mtime);
                    }
                    batch
                        .sources
                        .insert(parsed.file_path.clone(), parsed.source);
                    batch.symbols.extend(parsed.symbols);
                }
                Ok(Err(error)) => {
                    if is_permanent_parse_failure(&error) {
                        warn!("Skipping file for good: {}", error);
                        batch.permanent_failures.push(rel);
                    } else {
                        warn!("Failed to parse file: {}", error);
                        batch.transient_failures.push(rel);
                    }
                }
                Err(error) => {
                    // A panicked or cancelled parse task never produced a
                    // replacement; unlike a bad byte sequence it says nothing
                    // about the file, so it stays retryable.
                    error!("Task failed: {}", error);
                    batch.transient_failures.push(rel);
                }
            }
        }
        batch
    }

    /// Shared parse → edges → persist pipeline used by `index()`.
    ///
    /// `apply_paths` calls [`Indexer::parse_files`] first and then
    /// `persist_parsed` itself. `index()` hands its delete set (changed
    /// files plus removed-only files) to this pipeline, which forwards it
    /// to `persist_parsed`: the deletes land inside the
    /// `apply_parsed_batch` transaction (#4279 round 2, one mechanism with
    /// the git path). Files whose parse failed transiently are filtered
    /// out of the delete set here, so their previous rows are kept for a
    /// later retry exactly like the git path; permanent failures and
    /// removed-only files are deleted in the transaction.
    async fn parse_and_persist(
        &self,
        root: &Path,
        files_to_index: Vec<PathBuf>,
        files_to_mtime: HashMap<String, i64>,
        delete_paths: &[String],
        incremental: bool,
    ) -> Result<IndexStats> {
        let batch = self.parse_files(root, files_to_index, files_to_mtime).await;
        let effective_delete: Vec<String> = delete_paths
            .iter()
            .filter(|path| !batch.transient_failures.contains(path))
            .cloned()
            .collect();
        self.persist_parsed(root, batch, &effective_delete, &[], incremental)
            .await
    }

    /// Persist a parsed batch: incident-edge cleanup, file delete, insert.
    ///
    /// The delete runs here, after every file of the batch is already parsed,
    /// inside the single transaction of
    /// [`crate::db::CodeGraphDB::apply_parsed_batch`], so rows are never
    /// dropped without their replacement landing too (#4201, #4279).
    async fn persist_parsed(
        &self,
        root: &Path,
        batch: ParsedBatch,
        delete_paths: &[String],
        stale_stable_ids: &[String],
        incremental: bool,
    ) -> Result<IndexStats> {
        let ParsedBatch {
            sources,
            mut symbols,
            mtimes,
            // Reported by `apply_paths_with_report` before the batch lands here.
            transient_failures: _,
            permanent_failures: _,
        } = batch;

        assign_stable_ids(&mut symbols, &self.project_id);

        let all_symbols = if incremental && !symbols.is_empty() {
            let mut all = self.db.get_all_symbols()?;
            // Rows of files being deleted or replaced are dropped from the
            // snapshot so resolution sees the post-delete view, exactly like
            // the previous delete-before-parse order. Callers are reparsed but
            // never deleted, so they must be filtered too or their symbols
            // would be resolved twice.
            let deleting: HashSet<&str> = delete_paths.iter().map(String::as_str).collect();
            all.retain(|symbol| {
                !deleting.contains(symbol.file_path.as_str())
                    && !sources.contains_key(&symbol.file_path)
            });
            all.extend(symbols.clone());
            all
        } else {
            symbols.clone()
        };

        let edges = build_edges(&symbols, &all_symbols, &sources, &self.project_id);
        let edges_len = edges.len();
        let new_symbols_len = symbols.len();

        // Generate embeddings for new symbols if embedder is configured
        let mut symbol_embeddings = Vec::new();
        if let Some(ref embedder) = self.embedder {
            for symbol in &symbols {
                if let Some(ref stable_id) = symbol.stable_id {
                    let text_to_embed = format!(
                        "{} {} {}",
                        symbol.name,
                        symbol.signature.as_deref().unwrap_or(""),
                        symbol.file_path
                    );
                    if let Ok(vec) = embedder.embed(&text_to_embed).await {
                        if !vec.is_empty() {
                            symbol_embeddings.push((stable_id.clone(), vec));
                        }
                    }
                }
            }
        }

        let db = Arc::clone(&self.db);
        // O4: hash every freshly parsed file so later walks hash-skip.
        let parsed_hashes: HashMap<String, String> = sources
            .iter()
            .map(|(path, source)| (path.clone(), content_hash(source.as_bytes())))
            .collect();
        // O4: legacy ("default" project) -> current id rewrites, recorded so
        // old references keep resolving after multi-project splits. Empty for
        // the default project (legacy ids ARE the current ids there).
        let rewire_rows: Vec<(String, String, String)> = if self.project_id == "default" {
            Vec::new()
        } else {
            symbols
                .iter()
                .filter_map(|symbol| {
                    let current = symbol.stable_id.clone()?;
                    let legacy = symbol.deterministic_id("default");
                    (legacy != current).then(|| (legacy, current, self.project_id.clone()))
                })
                .collect()
        };
        let resolved_root = if self.project_id != "default" {
            Some(self.project_id.clone())
        } else {
            std::fs::canonicalize(root)
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
        };
        if let Some(ref r_root) = resolved_root {
            for symbol in &mut symbols {
                if symbol.project_root.is_none() {
                    symbol.project_root = Some(r_root.clone());
                }
            }
        }
        let delete_paths = delete_paths.to_vec();
        let stale_stable_ids = stale_stable_ids.to_vec();
        let stats = tokio::task::spawn_blocking(move || {
            // #4201 + #4279: incident edges and file rows are dropped only
            // now, with the replacement symbols already in memory, and the
            // whole batch (delete + inserts + embeddings + metadata/hash/
            // rewrite upserts) lands in ONE transaction, so a failure or
            // kill after the deletes cannot lose caller edges without
            // replacement. Embeddings are part of that transaction
            // (GPT-6.2 M1): an embedding failure now fails the persist and
            // the caller holds its checkpoint/retries, instead of being
            // swallowed after a commit that already published mtime/hash.
            let embedding_refs: Vec<(&str, &[f32])> = symbol_embeddings
                .iter()
                .map(|(id, vec)| (id.as_str(), vec.as_slice()))
                .collect();
            let removed = db.apply_parsed_batch(&crate::db::ApplyParsedBatch {
                stale_stable_ids: &stale_stable_ids,
                delete_paths: &delete_paths,
                symbols: &symbols,
                project_root: resolved_root.as_deref(),
                edges: &edges,
                embeddings: &embedding_refs,
                mtimes: &mtimes,
                hashes: &parsed_hashes,
                rewrites: &rewire_rows,
            })?;
            if removed > 0 {
                debug!(
                    "Removed {} incident edges targeting reindexed symbols",
                    removed
                );
            }
            db.checkpoint_wal()?;
            db.stats()
        })
        .await
        .map_err(|e| GraphError::Io(std::io::Error::other(e)))??;

        debug!("Flushed WAL checkpoint via wal_checkpoint(TRUNCATE) after indexer batch");

        info!(
            "Indexed batch: {} symbols, {} edges (db totals: {} files / {} symbols)",
            new_symbols_len, edges_len, stats.total_files, stats.total_symbols
        );

        Ok(stats)
    }

    /// Collect all relevant files in a directory using .gitignore/.ignore aware traversal.
    ///
    /// Walk policy (techniques extracted from tgrep, kept minimal):
    /// - binary extensions are rejected from the name alone (no IO),
    /// - files over [`DEFAULT_MAX_FILE_SIZE`] are skipped via walk metadata,
    /// - remaining candidates get an 8 KiB NUL sniff before admission.
    ///
    /// Every skip is counted in the returned [`WalkSkipStats`] so callers can
    /// report *why* a path was not indexed instead of staying silent.
    fn collect_files(&self, root: &Path) -> Result<(Vec<PathBuf>, WalkSkipStats)> {
        let excludes = build_excludes(&[
            "**/target/**",
            "**/.git/**",
            "**/node_modules/**",
            "**/dist/**",
            "**/build/**",
            "**/.next/**",
            "**/.nuxt/**",
            "**/coverage/**",
            "**/__pycache__/**",
            "**/.pytest_cache/**",
            "**/.codegraph/**",
        ]);

        let mut files = Vec::new();
        let mut skips = WalkSkipStats::default();
        let walker = WalkBuilder::new(root)
            .hidden(false)
            .git_ignore(true)
            .git_exclude(true)
            .ignore(true)
            .require_git(false)
            .parents(false)
            .git_global(false)
            .build();

        for entry in walker {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    warn!("Error walking directory: {}", error);
                    skips.skipped_errors += 1;
                    match walk_error_path(&error) {
                        Some(path) => skips.error_paths.push(path),
                        None => skips.has_pathless_error = true,
                    }
                    continue;
                }
            };
            let path = entry.path();
            // Distinguish "not a regular file" from "cannot tell" (#4279
            // round 4): `Path::is_file` follows symlinks and returns false
            // on permission errors too, silently dropping the entry so
            // incremental removal detection would delete its live rows
            // despite the round-3 retention. A gone/dangling path is a
            // genuine removal candidate (skip silently); a permission/IO
            // stat error is recorded as a walk error so retention applies.
            match std::fs::symlink_metadata(path) {
                Ok(meta) if meta.file_type().is_symlink() => match std::fs::metadata(path) {
                    Ok(target) if target.is_file() => {}
                    Ok(_) => continue,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        continue;
                    }
                    Err(error) => {
                        warn!("Cannot stat symlink target {:?}: {}", path, error);
                        skips.skipped_errors += 1;
                        skips.error_paths.push(path.to_path_buf());
                        continue;
                    }
                },
                Ok(meta) if meta.is_file() => {}
                Ok(_) => continue,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    warn!("Cannot stat {:?}: {}", path, error);
                    skips.skipped_errors += 1;
                    skips.error_paths.push(path.to_path_buf());
                    continue;
                }
            }
            if excludes.as_ref().is_some_and(|set| set.is_match(path)) {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if BINARY_EXTENSIONS.contains(&ext.as_str()) {
                skips.skipped_binary_ext += 1;
                continue;
            }
            match entry.metadata() {
                Ok(meta) if meta.len() > DEFAULT_MAX_FILE_SIZE => {
                    debug!(
                        "Skipping oversize file {:?} ({} bytes > {} MiB cap)",
                        path,
                        meta.len(),
                        DEFAULT_MAX_FILE_SIZE / (1024 * 1024)
                    );
                    skips.skipped_too_large += 1;
                    continue;
                }
                Err(error) => {
                    warn!("Cannot stat {:?}: {}", path, error);
                    skips.skipped_errors += 1;
                    skips.error_paths.push(path.to_path_buf());
                    continue;
                }
                _ => {}
            }
            if is_binary_content(path) {
                debug!("Skipping binary-content file {:?}", path);
                skips.skipped_binary_content += 1;
                continue;
            }
            let lang = Language::from_extension(&ext);
            if lang == Language::Unknown
                && self.plugin_host.discovery().language_for_extension(&ext) == Language::Unknown
            {
                continue;
            }
            files.push(path.to_path_buf());
        }

        Ok((files, skips))
    }
}

/// Files of one delta parsed into memory, before any row is touched.
///
/// `apply_paths` keeps the previous rows only of transient failures and
/// deletes the rest of its delete set (issue #4201): permanent skips and
/// paths that never reached the parser have no replacement to wait for.
#[derive(Default)]
struct ParsedBatch {
    /// Relative path → source, for every file that parsed.
    sources: HashMap<String, String>,
    symbols: Vec<Symbol>,
    /// mtime rows, only for files that parsed.
    mtimes: HashMap<String, i64>,
    /// Files whose parse failed in a way a retry can overcome (panicked or
    /// cancelled task, I/O error other than invalid UTF-8). Their previous
    /// rows were kept and the checkpoint must not advance.
    transient_failures: Vec<String>,
    /// Files that can never parse as they are (`GraphError::Skipped`: over the
    /// size cap or binary content such as UTF-16; and invalid UTF-8). Their
    /// previous rows are deleted (they are part of the delete set) and the
    /// checkpoint may advance past them.
    permanent_failures: Vec<String>,
}

/// Whether retrying a parse failure can change the outcome.
///
/// Final failures describe the bytes themselves: the size/binary guard in
/// [`parse_file`] and `read_to_string`'s UTF-8 validation return the same
/// verdict every run. Holding a checkpoint for them only grows the next
/// delta. Everything else (panics, cancellation, permission or mount errors)
/// is assumed retryable: a wrong "retry" costs one re-diff, a wrong "final"
/// loses the file from every future incremental sync.
fn is_permanent_parse_failure(error: &GraphError) -> bool {
    match error {
        GraphError::Skipped(_) => true,
        GraphError::Io(error) => error.kind() == std::io::ErrorKind::InvalidData,
        _ => false,
    }
}

struct ParsedFile {
    file_path: String,
    source: String,
    symbols: Vec<Symbol>,
}

async fn parse_file(
    root: &Path,
    file_path: &Path,
    plugin_host: Option<&PluginHost>,
) -> Result<ParsedFile> {
    let ext = file_path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let builtin_lang = Language::from_extension(ext);
    let lang = if builtin_lang != Language::Unknown {
        builtin_lang
    } else if let Some(host) = plugin_host {
        host.discovery().language_for_extension(ext)
    } else {
        Language::Unknown
    };

    // We try to parse even if lang is Unknown because a plugin might handle it by extension
    // But for now, we follow the discovery logic in PluginHost::parser_for which might return NoOp

    // Walk-independent guards: explicit path deltas (apply_paths / sync --git)
    // bypass collect_files, so the same policy is enforced here. A skip is a
    // permanent verdict on the bytes, so `parse_files` reports it separately
    // from a retryable parse failure and the sync checkpoint may advance.
    let size = std::fs::metadata(file_path).map(|m| m.len()).unwrap_or(0);
    if size > DEFAULT_MAX_FILE_SIZE {
        return Err(GraphError::Skipped(format!(
            "{} is {} bytes, over the {} MiB walk cap",
            file_path.display(),
            size,
            DEFAULT_MAX_FILE_SIZE / (1024 * 1024)
        )));
    }
    if is_binary_content(file_path) {
        return Err(GraphError::Skipped(format!(
            "{} looks binary (NUL byte in first {} bytes)",
            file_path.display(),
            BINARY_SNIFF_LEN
        )));
    }
    let source = std::fs::read_to_string(file_path).map_err(GraphError::Io)?;
    let relative_path = relative_path(root, file_path);
    // The deprecated PluginHost wraps a PluginManager; unwrap it so parse_source
    // receives the fallback-chain-aware manager. When no host is supplied we
    // fall back to the built-in native parsers.
    let manager = plugin_host.map(|host| host.manager());
    let root_str = root.to_string_lossy();
    let symbols =
        parse_source_with_root(&source, &lang, &relative_path, manager, Some(&root_str)).await?;
    if !symbols.is_empty() {
        debug!("Extracted {} symbols from {}", symbols.len(), relative_path);
    }

    Ok(ParsedFile {
        file_path: relative_path,
        source,
        symbols,
    })
}

fn assign_stable_ids(symbols: &mut [Symbol], project_id: &str) {
    for symbol in symbols {
        if symbol.stable_id.is_none() {
            symbol.stable_id = Some(symbol.deterministic_id(project_id));
        }
    }
}

/// O4 god-guard (G4): low-confidence guesses scattered across more files
/// than this are dropped instead of emitted as edges. A guess split over
/// many files is noise, not signal.
const GOD_GUARD_MAX_FILES: usize = 3;

/// Strategies strong enough to survive the god-guard: exact or narrowly
/// scoped evidence (graphify G4 phase-2 conservatism).
fn is_strong_strategy(strategy: &str) -> bool {
    matches!(
        strategy,
        "ImportMap" | "ImportMapSuffix" | "SameModule" | "UniqueName"
    )
}

fn build_edges(
    new_symbols: &[Symbol],
    all_symbols: &[Symbol],
    sources: &HashMap<String, String>,
    project_id: &str,
) -> Vec<CodeEdge> {
    let mut edges = Vec::new();

    for symbol in new_symbols {
        let symbol_id = symbol
            .stable_id
            .clone()
            .unwrap_or_else(|| symbol.deterministic_id(project_id));
        let file_node = format!("file:{}", symbol.file_path);

        edges.push(CodeEdge {
            id: None,
            from_symbol: file_node.clone(),
            to_symbol: symbol_id.clone(),
            edge_type: EdgeType::Contains,
            file_path: symbol.file_path.clone(),
            line: symbol.start_line,
            confidence: 1.0,
            metadata: None,
        });

        edges.push(CodeEdge {
            id: None,
            from_symbol: file_node.clone(),
            to_symbol: symbol_id.clone(),
            edge_type: EdgeType::Defines,
            file_path: symbol.file_path.clone(),
            line: symbol.start_line,
            confidence: 1.0,
            metadata: None,
        });

        if symbol.kind == SymbolKind::Import {
            edges.push(CodeEdge {
                id: None,
                from_symbol: file_node,
                to_symbol: format!("module:{}", symbol.name),
                edge_type: EdgeType::Imports,
                file_path: symbol.file_path.clone(),
                line: symbol.start_line,
                confidence: 0.8,
                metadata: None,
            });
        }
    }

    // Only build edges FROM new symbols
    let new_callable_symbols: Vec<&Symbol> = new_symbols
        .iter()
        .filter(|symbol| symbol.kind.is_function_like())
        .collect();

    let source_lines: HashMap<&str, Vec<&str>> = sources
        .iter()
        .map(|(k, v)| (k.as_str(), v.lines().collect()))
        .collect();

    let resolver = CallResolver::new(all_symbols, sources, project_id);

    for caller in &new_callable_symbols {
        let Some(lines) = source_lines.get(caller.file_path.as_str()) else {
            continue;
        };
        let caller_id = caller
            .stable_id
            .clone()
            .unwrap_or_else(|| caller.deterministic_id(project_id));

        let start = caller.start_line.saturating_sub(1) as usize;
        let end = caller.end_line as usize;
        let body = if start < lines.len() {
            let take_len = end.saturating_sub(start).max(1);
            let end_idx = (start + take_len).min(lines.len());
            lines[start..end_idx].join("\n")
        } else {
            String::new()
        };

        let callee_names = extract_call_names(&body);

        for name in callee_names {
            let resolved = resolver.resolve(&caller.file_path, &name);
            // O4 god-guard: drop low-confidence guesses scattered over many
            // files; strong strategies always survive.
            let low_files: HashSet<&str> = resolved
                .iter()
                .filter(|r| !is_strong_strategy(r.strategy))
                .map(|r| r.file_path.as_str())
                .collect();
            let drop_low = low_files.len() > GOD_GUARD_MAX_FILES;
            for res in resolved {
                if res.stable_id == caller_id {
                    continue;
                }
                if drop_low && !is_strong_strategy(res.strategy) {
                    continue;
                }
                edges.push(CodeEdge {
                    id: None,
                    from_symbol: caller_id.clone(),
                    to_symbol: res.stable_id.clone(),
                    edge_type: EdgeType::Calls,
                    file_path: caller.file_path.clone(),
                    line: caller.start_line,
                    confidence: res.confidence,
                    metadata: Some(serde_json::json!({
                        "callee": name,
                        "strategy": res.strategy
                    })),
                });

                edges.push(CodeEdge {
                    id: None,
                    from_symbol: caller_id.clone(),
                    to_symbol: res.stable_id,
                    edge_type: EdgeType::References,
                    file_path: caller.file_path.clone(),
                    line: caller.start_line,
                    confidence: res.confidence * 0.8,
                    metadata: Some(serde_json::json!({
                        "reference": name,
                        "strategy": res.strategy
                    })),
                });
            }
        }
    }

    edges
}

#[allow(dead_code)]
fn symbol_source_slice(source: &str, symbol: &Symbol) -> String {
    let start = symbol.start_line.saturating_sub(1) as usize;
    let end = symbol.end_line as usize;
    source
        .lines()
        .skip(start)
        .take(end.saturating_sub(start).max(1))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Heuristic check for whether `source` (a symbol body) contains a call to a
/// callable named `name`.
///
/// Uses identifier word-boundary checks instead of a raw substring test so that
/// a callee named `init` no longer matches `initialize(`, and a callee `run`
/// no longer matches `// we run(x)` inside a comment block as aggressively. The
/// call still needs to be followed by `(` (direct call) or be a method call
/// (`.name(`).
///
/// This is a heuristic improvement over the previous `source.contains("name(")`
/// approach; a fully correct call graph requires tree-sitter call-expression
/// extraction (see `build_edges` doc).
///
/// ⚠️ DEPRECATED: Use `CallResolver` with 6-strategy cascade instead.
#[allow(dead_code)]
#[deprecated(note = "Use CallResolver with 6-strategy cascade instead")]
fn contains_call(source: &str, name: &str) -> bool {
    if name.is_empty() || source.is_empty() {
        return false;
    }
    // Find every occurrence of `name(` and check the character immediately
    // before is a word boundary (non-identifier char or start of line).
    let call_needle = format!("{}(", name);
    let method_needle = format!(".{}(", name);
    if source.contains(&method_needle) {
        return true;
    }
    let bytes = source.as_bytes();
    let needle_bytes = call_needle.as_bytes();
    let _name_first = name.as_bytes()[0];
    let mut from = 0;
    while let Some(idx) = source[from..].find(&call_needle) {
        let abs = from + idx;
        let prev_ok = if abs == 0 {
            true
        } else {
            let prev = bytes[abs - 1];
            // Word boundary: previous char must not be an identifier continuation
            // (letter, digit, underscore) so `xinit(` won't match callee `init`.
            !(prev.is_ascii_alphanumeric() || prev == b'_')
        };
        // Also ensure the char before `name` isn't `.` (that's the method-call
        // branch handled separately) — avoid double counting.
        if prev_ok {
            let is_method = abs > 0 && bytes[abs - 1] == b'.';
            if !is_method {
                return true;
            }
        }
        // Avoid matching `init` as a prefix of `initialize(`: ensure the match
        // we found is the full `name(` (it is, because the needle includes `(`),
        // so no extra suffix check is needed here.
        from = abs + needle_bytes.len();
    }
    false
}

/// O4 (G3): content hash of file bytes (sha256 hex). mtime is a hint;
/// this decides whether a reindex is needed.
pub fn content_hash(content: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content);
    hex::encode(hasher.finalize())
}

/// O4: pure skip decision — reindex unless a known hash matches current content.
/// `None` (never hashed) always reindexes: conservative on first sight.
pub fn hash_unchanged(known: Option<&String>, content: &[u8]) -> bool {
    known.map(|h| h == &content_hash(content)).unwrap_or(false)
}

/// Repo-relative, forward-slash path used as the graph key.
///
/// `parse_files` and `get_file_info` must derive the same key or the mtime and
/// hash rows stop matching the symbols they describe.
fn relative_path(root: &Path, file_path: &Path) -> String {
    file_path
        .strip_prefix(root)
        .unwrap_or(file_path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// True when a removal candidate (repo-relative path absent from this
/// walk) must be retained because the walk did not prove it gone
/// (#4279 round 3): a pathless walk error retains every candidate, and
/// otherwise candidates at or under an errored path are retained. Kept
/// rows stay untouched this scan; the next complete walk deletes them if
/// they are truly gone.
fn retained_despite_missing(
    candidate: &str,
    error_rel_paths: &[String],
    has_pathless_error: bool,
) -> bool {
    if has_pathless_error {
        return true;
    }
    error_rel_paths.iter().any(|error_path| {
        // An error at the walk root relativizes to "" (or "."): nothing
        // was proven, retain everything.
        error_path.is_empty()
            || error_path == "."
            || candidate == error_path
            || candidate
                .strip_prefix(error_path.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// Best-effort path extraction from a walker error (`ignore::Error` has
/// no path accessor): unwraps the path-carrying variants recursively.
/// `None` means the error carries no path at all.
fn walk_error_path(error: &ignore::Error) -> Option<PathBuf> {
    match error {
        ignore::Error::WithPath { path, .. } => Some(path.clone()),
        ignore::Error::Loop { child, .. } => Some(child.clone()),
        ignore::Error::WithLineNumber { err, .. } | ignore::Error::WithDepth { err, .. } => {
            walk_error_path(err)
        }
        ignore::Error::Partial(errors) => errors.iter().find_map(walk_error_path),
        _ => None,
    }
}

fn get_file_info(root: &Path, file_path: &Path) -> (String, i64) {
    let rel = relative_path(root, file_path);

    let mtime = std::fs::metadata(file_path)
        .and_then(|m| m.modified())
        .map(|t| {
            t.duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64
        })
        .unwrap_or(0);

    (rel, mtime)
}

fn normalize_rel_path(path: &str) -> String {
    path.replace('\\', "/").trim_start_matches("./").to_string()
}

fn build_excludes(patterns: &[&str]) -> Option<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    let mut added = false;
    for pattern in patterns {
        match Glob::new(pattern) {
            Ok(glob) => {
                builder.add(glob);
                added = true;
            }
            Err(error) => warn!("Invalid glob pattern '{}': {}", pattern, error),
        }
    }
    added.then(|| builder.build().ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn indexes_multiple_languages_and_edges() {
        let dir = TempDir::new().expect("temp dir");
        std::fs::write(
            dir.path().join("main.rs"),
            "fn helper() {}\nfn main() { helper(); }\n",
        )
        .expect("write rust");
        std::fs::write(
            dir.path().join("app.py"),
            "import os\nclass Service:\n    def run(self):\n        return os.getcwd()\n",
        )
        .expect("write python");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db.clone());
        let parsed_python = parse_file(dir.path(), &dir.path().join("app.py"), None).await;
        println!("DEBUG PARSED PYTHON SUCCESS: {:?}", parsed_python.is_ok());
        if let Ok(ref p) = parsed_python {
            println!("DEBUG PARSED PYTHON SYMBOLS LEN: {}", p.symbols.len());
        } else {
            println!("DEBUG PARSED PYTHON ERR: {:?}", parsed_python.err());
        }
        let parsed_rust = parse_file(dir.path(), &dir.path().join("main.rs"), None).await;
        println!("DEBUG PARSED RUST SUCCESS: {:?}", parsed_rust.is_ok());
        if let Ok(ref r) = parsed_rust {
            println!("DEBUG PARSED RUST SYMBOLS LEN: {}", r.symbols.len());
        }

        let stats = indexer.index(dir.path(), false).await.expect("index");
        println!("DEBUG STATS: {:?}", stats);
        let (collected_files, _) = indexer.collect_files(dir.path()).expect("collect_files");
        println!("DEBUG COLLECTED FILES: {:?}", collected_files);

        assert_eq!(stats.total_files, 2);
        assert!(stats.total_symbols >= 5);
        assert!(stats.total_imports >= 1);
        assert!(!db.hub_nodes(1, 10).expect("hubs").is_empty());
    }

    #[test]
    fn collector_respects_gitignore_and_common_excludes() {
        let dir = TempDir::new().expect("temp dir");
        std::fs::write(dir.path().join(".gitignore"), "ignored.rs\n").expect("gitignore");
        std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").expect("main");
        std::fs::write(dir.path().join("ignored.rs"), "fn ignored() {}\n").expect("ignored");
        std::fs::create_dir(dir.path().join("target")).expect("target");
        std::fs::write(dir.path().join("target").join("skip.rs"), "fn skip() {}\n").expect("skip");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db);
        let (files, _) = indexer.collect_files(dir.path()).expect("collect");

        assert_eq!(files.len(), 1);
        assert!(files[0].ends_with("main.rs"));
    }

    #[tokio::test]
    async fn incremental_indexing_skips_unchanged_files() {
        let dir = TempDir::new().expect("temp dir");
        let file_path = dir.path().join("main.rs");
        std::fs::write(&file_path, "fn main() {}\n").expect("write rust");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db.clone());

        // First index
        let stats1 = indexer.index(dir.path(), true).await.expect("first index");
        assert_eq!(stats1.total_files, 1);
        let symbols1 = db.get_all_symbols().expect("get symbols");
        assert_eq!(symbols1.len(), 1);

        // Second index (no changes)
        let stats2 = indexer.index(dir.path(), true).await.expect("second index");
        assert_eq!(stats2.total_files, 1);
        // Duration should be low, but more importantly, we can check if it re-indexed
        // In our current implementation, new_symbols will be empty if nothing changed
        // We can check if it still has the same symbols
        let symbols2 = db.get_all_symbols().expect("get symbols");
        assert_eq!(symbols2.len(), 1);
        assert_eq!(symbols1[0].stable_id, symbols2[0].stable_id);

        // Modify file
        // Since we can't easily set mtime in a cross-platform way without extra crates,
        // and our implementation uses std::fs::metadata, let's just write and hope mtime changes
        // or just wait a bit.
        std::thread::sleep(std::time::Duration::from_secs(1));
        std::fs::write(
            &file_path,
            "fn main() { println!(\"hi\"); }\nfn other() {}\n",
        )
        .expect("write rust");

        let stats3 = indexer.index(dir.path(), true).await.expect("third index");
        assert_eq!(stats3.total_files, 1);
        let symbols3 = db.get_all_symbols().expect("get symbols");
        assert_eq!(symbols3.len(), 2); // main and other
    }

    #[tokio::test]
    async fn incremental_indexing_removes_deleted_files() {
        let dir = TempDir::new().expect("temp dir");
        let file1 = dir.path().join("main.rs");
        let file2 = dir.path().join("other.rs");
        std::fs::write(&file1, "fn main() {}\n").expect("write file1");
        std::fs::write(&file2, "fn other() {}\n").expect("write file2");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db.clone());

        indexer.index(dir.path(), true).await.expect("first index");
        assert_eq!(db.stats().expect("stats").total_files, 2);

        std::fs::remove_file(file2).expect("remove file2");
        indexer.index(dir.path(), true).await.expect("second index");

        assert_eq!(db.stats().expect("stats").total_files, 1);
        let symbols = db.get_all_symbols().expect("get symbols");
        assert!(symbols.iter().all(|s| s.file_path == "main.rs"));
    }

    #[tokio::test]
    async fn indexer_picks_up_plugin_backed_extension() {
        let dir = TempDir::new().expect("temp dir");
        std::fs::write(dir.path().join("script.rb"), "def hello; end\n").expect("write ruby");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db.clone());

        // Register a mock plugin for Ruby
        let ruby_lang = Language::Other("ruby".to_string());
        indexer
            .plugin_host
            .manager()
            .register(crate::plugin::types::PluginDescriptor {
                name: "parser-ruby".to_string(),
                version: "1.0.0".to_string(),
                command: "ruby-parser".to_string(), // Won't be called if we use a mock engine
                languages: vec![ruby_lang.clone()],
                extensions: vec!["rb".to_string()],
                capabilities: vec!["parse".to_string()],
            });

        // Use a mock engine to avoid executing a real subprocess
        // PluginManager::new uses ProcessEngine by default.
        // We can't easily swap the engine in an existing Indexer/PluginHost,
        // but for collect_files test we don't even need the engine.

        let (files, _) = indexer.collect_files(dir.path()).expect("collect");
        assert_eq!(files.len(), 1);
        assert!(files[0].ends_with("script.rb"));

        // To test full indexing, we'd need to mock the PluginEngine.
        // Since PluginManager stores engine as Arc<dyn PluginEngine>, we could theoretically
        // provide a mock one at construction.
    }

    #[tokio::test]
    async fn indexer_skips_unknown_extension_with_no_plugin() {
        let dir = TempDir::new().expect("temp dir");
        std::fs::write(dir.path().join("readme.md"), "# Hello\n").expect("write md");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db.clone());

        let (files, _) = indexer.collect_files(dir.path()).expect("collect");
        assert_eq!(files.len(), 0);
    }

    #[tokio::test]
    async fn indexer_builtin_languages_unchanged() {
        let dir = TempDir::new().expect("temp dir");
        std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").expect("write rust");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db.clone());
        let stats = indexer.index(dir.path(), false).await.expect("index");

        assert_eq!(stats.total_files, 1);
        assert!(stats.total_symbols >= 1);
        assert_eq!(stats.languages[0].lang, Language::Rust);
    }

    #[test]
    fn walk_skips_binary_extension_before_any_io() {
        let dir = TempDir::new().expect("temp dir");
        std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").expect("write rs");
        std::fs::write(dir.path().join("logo.png"), [0x89, b'P', b'N', b'G']).expect("write png");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db);
        let (files, skips) = indexer.collect_files(dir.path()).expect("collect");

        assert_eq!(files.len(), 1);
        assert!(files[0].ends_with("main.rs"));
        assert_eq!(skips.skipped_binary_ext, 1);
        assert_eq!(skips.total(), 1);
    }

    #[test]
    fn walk_skips_nul_masquerading_as_source() {
        let dir = TempDir::new().expect("temp dir");
        let mut payload = b"fn fake() {}\n".to_vec();
        payload.push(0);
        payload.extend_from_slice(b"trailing bytes");
        std::fs::write(dir.path().join("fake.rs"), payload).expect("write fake rs");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db);
        let (files, skips) = indexer.collect_files(dir.path()).expect("collect");

        assert!(files.is_empty());
        assert_eq!(skips.skipped_binary_content, 1);
    }

    #[test]
    fn walk_skips_oversize_files_without_reading_them() {
        let dir = TempDir::new().expect("temp dir");
        // Sparse grow: metadata reports the size instantly, no big write.
        let big = std::fs::File::create(dir.path().join("bundle.js")).expect("create");
        big.set_len(DEFAULT_MAX_FILE_SIZE + 1).expect("sparse grow");
        std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").expect("write rs");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db);
        let (files, skips) = indexer.collect_files(dir.path()).expect("collect");

        assert_eq!(files.len(), 1);
        assert!(files[0].ends_with("main.rs"));
        assert_eq!(skips.skipped_too_large, 1);
    }

    #[test]
    fn walk_reports_zero_skips_for_clean_tree() {
        let dir = TempDir::new().expect("temp dir");
        std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").expect("write rs");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db);
        let (files, skips) = indexer.collect_files(dir.path()).expect("collect");

        assert_eq!(files.len(), 1);
        assert_eq!(skips.total(), 0);
    }

    #[tokio::test]
    async fn parse_file_rejects_oversize_explicit_paths() {
        let dir = TempDir::new().expect("temp dir");
        let big_path = dir.path().join("huge.rs");
        let big = std::fs::File::create(&big_path).expect("create");
        big.set_len(DEFAULT_MAX_FILE_SIZE + 1).expect("sparse grow");

        let res = parse_file(dir.path(), &big_path, None).await;
        assert!(matches!(res, Err(GraphError::Skipped(_))));
    }

    #[tokio::test]
    async fn reproduce_backup_drop_and_verify_repo_completeness() {
        let parent_dir = TempDir::new().expect("temp dir");
        let repo_dir = parent_dir.path().join("repo");
        let backup_dir = repo_dir.join("src/storage/backup");
        let build_adjacent_file = repo_dir.join("src/build_helper.rs");
        let config_file = repo_dir.join(".config/settings.rs");

        std::fs::create_dir_all(&backup_dir).expect("mkdir backup");
        std::fs::create_dir_all(repo_dir.join(".config")).expect("mkdir config");

        std::fs::write(backup_dir.join("mod.rs"), "pub mod wal_streamer;\n").expect("write");
        std::fs::write(
            backup_dir.join("wal_streamer.rs"),
            "pub fn stream_wal() {}\n",
        )
        .expect("write");
        std::fs::write(build_adjacent_file, "pub fn build_tool() {}\n").expect("write");
        std::fs::write(config_file, "pub fn load_config() {}\n").expect("write");

        // Write a parent .gitignore containing "backup", "backup/", "build" above the repo
        std::fs::write(
            parent_dir.path().join(".gitignore"),
            "backup\nbackup/\nbuild\n",
        )
        .expect("parent gitignore");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db.clone());

        let (files, skips) = indexer.collect_files(&repo_dir).expect("collect");
        assert_eq!(
            files.len(),
            4,
            "Parent .gitignore must not cause repo files under backup/ or build-adjacent to be dropped"
        );
        assert_eq!(skips.total(), 0);

        let stats = indexer
            .index(&repo_dir, false)
            .await
            .expect("index repo fixture");
        assert_eq!(stats.total_files, 4);

        let symbols = db.get_all_symbols().expect("get symbols");
        let distinct_file_paths: HashSet<_> = symbols.iter().map(|s| s.file_path.clone()).collect();
        assert_eq!(
            distinct_file_paths.len() as u64,
            stats.total_files,
            "file count in == distinct file_path count in symbols"
        );
        assert!(distinct_file_paths.contains("src/storage/backup/mod.rs"));
        assert!(distinct_file_paths.contains("src/storage/backup/wal_streamer.rs"));
        assert!(distinct_file_paths.contains("src/build_helper.rs"));
        assert!(distinct_file_paths.contains(".config/settings.rs"));
    }

    #[tokio::test]
    async fn test_fixture_index_output_identity() {
        let fixture_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let db = Arc::new(CodeGraphDB::in_memory().expect("in memory db"));
        let indexer = Indexer::new(db.clone());

        let stats = indexer
            .index(&fixture_dir, false)
            .await
            .expect("indexing fixture failed");
        let edges_count = db.get_all_edges().expect("get edges").len();

        println!(
            "Fixture stats: files={}, symbols={}, edges={}",
            stats.total_files, stats.total_symbols, edges_count
        );
        // Baseline counts for the code-graph/src fixture. Measured with
        // `cargo test -p code-graph --lib test_fixture_index_output_identity
        // -- --nocapture` on branch fix/issue-4201-apply-paths-atomic; the
        // printed `Fixture stats:` line is the source of these numbers. The
        // fixture indexes code-graph/src itself (text, so `#[cfg(test)]` code
        // and locals count too), so any change to that tree moves them.
        // History: pristine origin/main 2858/16999; the #4201
        // parse-before-delete fix 2878/17193 (+20 symbols / +194 edges); the
        // checkpoint-hold fix adds PathApplyReport, apply_paths_with_report and
        // the relative_path helper for 2884/17227 (+6 / +34); this
        // final-vs-transient split adds is_permanent_parse_failure, the
        // ParsedBatch failure lists (kept set = transient failures only),
        // PathApplyReport.skipped_paths and the classification, transient,
        // permanent-skip and rename tests for 2901/17531 (+17 / +304);
        // the #4279 atomic-persist change adds ApplyParsedBatch,
        // apply_parsed_batch, the *_in_tx helpers and the atomicity tests
        // for 2927/17733 (+26 / +202, re-measured from the printed line);
        // the post-review gap fixes (embeddings in the batch tx, tighter
        // rollback tests) take it to 2936/17915 (+9 / +182, re-measured);
        // round 2 (scanner deletes deferred into the batch tx, scanner
        // regression test) takes it to 2958/18007 (+22 / +92, re-measured);
        // round 3 (incomplete-walk removal retention + walk test) takes
        // it to 2970/18102 (+12 / +95, re-measured); round 4 (symlink
        // stat-error recording + symlink walk test) takes it to
        // 2976/18153 (+6 / +51, re-measured); batched FTS deletes and the
        // fuzzy cache take it to 2993/18314 (+17 / +161, re-measured);
        // extracting compact_node_signature and cyclomatic_complexity from
        // code-graph/src/parser/mod.rs into codegraph-parser-common takes it
        // to 2984/18132 (-9 / -182, re-measured).
        // Pure-native output; incompatible PATH sidecars are rejected at
        // registration. Re-measure (never copy) if parsers or fixture sources
        // change.
        assert_eq!(stats.total_files, 37, "file count mismatch");
        assert_eq!(stats.total_symbols, 2984, "symbol count mismatch");
        assert_eq!(edges_count, 18132, "edge count mismatch");
    }

    #[tokio::test]
    async fn build_edges_uses_resolver_instead_of_contains_call() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("main.rs"),
            "mod processor;\nfn main() { processor::process_data(); }",
        )
        .unwrap();
        std::fs::write(dir.path().join("processor.rs"), "pub fn process_data() {}").unwrap();

        let db = Arc::new(CodeGraphDB::in_memory().unwrap());
        let indexer = Indexer::new(db.clone());
        indexer.index(dir.path(), false).await.unwrap();

        let edges = db.get_all_edges().unwrap();
        let call_edges: Vec<_> = edges
            .iter()
            .filter(|e| e.edge_type == EdgeType::Calls)
            .collect();

        assert!(!call_edges.is_empty(), "Should have call edges");
        // Verify at least one edge has metadata.strategy
        assert!(
            call_edges.iter().any(|e| {
                e.metadata
                    .as_ref()
                    .and_then(|m| m.get("strategy"))
                    .is_some()
            }),
            "Call edges should include strategy metadata"
        );
    }

    /// #4279 round 3: an incomplete walk (unreadable directory) must not
    /// read as "everything under it was deleted". Rows under the errored
    /// path are retained this scan; walked sibling changes still apply;
    /// once permissions are restored and the file is really deleted, the
    /// next complete walk removes the rows.
    #[cfg(unix)]
    #[tokio::test]
    async fn incomplete_walk_retains_rows_under_unreadable_dir() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().expect("temp dir");
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).expect("create sub");
        std::fs::write(sub.join("keep.rs"), "pub fn sub_fn() {}\n").expect("write keep");
        let top = dir.path().join("top.rs");
        std::fs::write(&top, "pub fn top_v1() {}\n").expect("write top");

        let db = Arc::new(CodeGraphDB::in_memory().expect("in memory db"));
        let indexer = Indexer::new(db.clone());
        indexer.index(dir.path(), true).await.expect("first index");
        assert_eq!(db.symbols_in_file("sub/keep.rs").unwrap().len(), 1);
        assert!(db
            .get_all_file_metadata()
            .unwrap()
            .contains_key("sub/keep.rs"));
        let top_old_mtime = db.get_all_file_metadata().unwrap()["top.rs"];

        // Make the subdir unreadable, then change only the sibling file
        // (with a clearly newer mtime so the walk reindexes it).
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o000))
            .expect("chmod 000 sub");
        assert!(
            std::fs::read_dir(&sub).is_err(),
            "precondition: chmod 000 subdir must be unreadable in this \
             runner — a privileged runner would let this test pass vacuously"
        );
        std::fs::write(&top, "pub fn top_v2() {}\n").expect("rewrite top");
        let future = std::time::SystemTime::UNIX_EPOCH
            + std::time::Duration::from_secs(top_old_mtime as u64 + 10);
        std::fs::File::options()
            .write(true)
            .open(&top)
            .expect("open top")
            .set_modified(future)
            .expect("set top mtime");

        let result = indexer.index(dir.path(), true).await;
        // Restore permissions before any assert/drop so cleanup works even
        // if an assertion below panics.
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755))
            .expect("restore sub perms");
        result.expect("incomplete walk must not fail the whole scan");

        let kept = db.symbols_in_file("sub/keep.rs").unwrap();
        assert_eq!(kept.len(), 1, "sub/keep.rs symbols must be retained");
        assert_eq!(kept[0].name, "sub_fn");
        assert!(db
            .get_all_file_metadata()
            .unwrap()
            .contains_key("sub/keep.rs"));
        let top_now = db.symbols_in_file("top.rs").unwrap();
        assert_eq!(top_now.len(), 1);
        assert_eq!(top_now[0].name, "top_v2", "sibling change must apply");

        // Really delete the file: the next complete walk removes its rows.
        std::fs::remove_file(sub.join("keep.rs")).expect("delete keep.rs");
        indexer.index(dir.path(), true).await.expect("third index");
        assert!(
            db.symbols_in_file("sub/keep.rs").unwrap().is_empty(),
            "sub/keep.rs rows must be gone after a complete walk"
        );
        assert!(!db
            .get_all_file_metadata()
            .unwrap()
            .contains_key("sub/keep.rs"));
    }

    /// #4279 round 4: a symlinked file whose target parent loses search
    /// permission must be retained, not deleted. `symlink_metadata` still
    /// sees the link, but following it fails with PermissionDenied — the
    /// walk records an error path for the link instead of silently
    /// skipping it via `is_file() == false`.
    #[cfg(unix)]
    #[tokio::test]
    async fn incomplete_walk_retains_symlink_rows_when_target_parent_unreadable() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().expect("temp dir");
        let outside = TempDir::new().expect("outside temp dir");
        let vault = outside.path().join("vault");
        std::fs::create_dir(&vault).expect("create vault");
        let target = vault.join("secret.rs");
        std::fs::write(&target, "pub fn linked_fn() {}\n").expect("write target");
        let link = dir.path().join("link.rs");
        std::os::unix::fs::symlink(&target, &link).expect("create symlink");

        let db = Arc::new(CodeGraphDB::in_memory().expect("in memory db"));
        let indexer = Indexer::new(db.clone());
        indexer.index(dir.path(), true).await.expect("first index");
        assert_eq!(db.symbols_in_file("link.rs").unwrap().len(), 1);
        assert!(db.get_all_file_metadata().unwrap().contains_key("link.rs"));

        std::fs::set_permissions(&vault, std::fs::Permissions::from_mode(0o000))
            .expect("chmod 000 vault");
        assert!(
            std::fs::metadata(&link).is_err(),
            "precondition: following the symlink must fail in this runner \
             — a privileged runner would let this test pass vacuously"
        );

        let result = indexer.index(dir.path(), true).await;
        std::fs::set_permissions(&vault, std::fs::Permissions::from_mode(0o755))
            .expect("restore vault perms");
        result.expect("incomplete walk must not fail the whole scan");

        let kept = db.symbols_in_file("link.rs").unwrap();
        assert_eq!(kept.len(), 1, "link.rs symbols must be retained");
        assert_eq!(kept[0].name, "linked_fn");
        assert!(db.get_all_file_metadata().unwrap().contains_key("link.rs"));

        std::fs::remove_file(&link).expect("delete symlink");
        indexer.index(dir.path(), true).await.expect("third index");
        assert!(
            db.symbols_in_file("link.rs").unwrap().is_empty(),
            "link.rs rows must be gone once the symlink is really deleted"
        );
        assert!(!db.get_all_file_metadata().unwrap().contains_key("link.rs"));
    }

    #[tokio::test]
    async fn apply_paths_adds_updates_and_deletes() {
        let dir = TempDir::new().expect("temp dir");
        let a = dir.path().join("a.rs");
        let b = dir.path().join("b.rs");
        std::fs::write(&a, "fn alpha() {}\n").expect("write a");
        std::fs::write(&b, "fn beta() {}\n").expect("write b");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db.clone());

        let stats = indexer
            .apply_paths(
                dir.path(),
                &[PathChange::added("a.rs"), PathChange::added("b.rs")],
            )
            .await
            .expect("add");
        assert_eq!(stats.total_files, 2);
        assert!(stats.total_symbols >= 2);

        std::fs::write(&a, "fn alpha() {}\nfn alpha_extra() {}\n").expect("update a");
        let stats2 = indexer
            .apply_paths(dir.path(), &[PathChange::modified("a.rs")])
            .await
            .expect("modify");
        assert_eq!(stats2.total_files, 2);
        let symbols = db.get_all_symbols().expect("symbols");
        assert!(
            symbols.iter().any(|s| s.name == "alpha_extra"),
            "expected reparsed symbol alpha_extra"
        );
        assert!(
            symbols.iter().any(|s| s.name == "beta"),
            "untouched file should remain"
        );

        std::fs::remove_file(&b).expect("remove b");
        let stats3 = indexer
            .apply_paths(dir.path(), &[PathChange::deleted("b.rs")])
            .await
            .expect("delete");
        assert_eq!(stats3.total_files, 1);
        let symbols = db.get_all_symbols().expect("symbols");
        assert!(symbols.iter().all(|s| s.file_path == "a.rs"));
    }

    /// Regression for #4201: a delta whose replacement cannot be parsed must
    /// not lose the file for good when the failure is transient. Before the
    /// fix `apply_paths` deleted first, so an interrupted parse removed the
    /// file permanently.
    ///
    /// The failure is injected through mode bits: `read_to_string` fails with
    /// PermissionDenied (transient), which no retry of the same bytes escapes
    /// until the environment changes — exactly the retryable class.
    #[cfg(unix)]
    #[tokio::test]
    async fn apply_paths_keeps_previous_rows_when_replacement_fails_transiently() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().expect("temp dir");
        let a = dir.path().join("a.rs");
        let b = dir.path().join("b.rs");
        std::fs::write(&a, "fn alpha() {}\n").expect("write a");
        std::fs::write(&b, "fn beta() {}\n").expect("write b");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db.clone());
        indexer
            .apply_paths(
                dir.path(),
                &[PathChange::added("a.rs"), PathChange::added("b.rs")],
            )
            .await
            .expect("initial");
        assert_eq!(db.stats().expect("stats").total_files, 2);
        let hashes_before = db.get_all_file_hashes().expect("hashes");

        std::fs::write(&a, "fn alpha() {}\nfn alpha_extra() {}\n").expect("update a");
        std::fs::set_permissions(&a, std::fs::Permissions::from_mode(0o000)).expect("chmod a");
        if std::fs::File::open(&a).is_ok() {
            eprintln!("skipping: mode bits are not enforced (running as root?)");
            std::fs::set_permissions(&a, std::fs::Permissions::from_mode(0o644)).expect("restore");
            return;
        }

        let report = indexer
            .apply_paths_with_report(dir.path(), &[PathChange::modified("a.rs")])
            .await
            .expect("delta");

        assert_eq!(report.unparsed_paths, vec!["a.rs".to_string()]);
        assert!(
            report.skipped_paths.is_empty(),
            "{:?}",
            report.skipped_paths
        );
        let stats = db.stats().expect("stats");
        assert_eq!(
            stats.total_files, 2,
            "transient failure must not drop the file"
        );
        let symbols = db.get_all_symbols().expect("symbols");
        assert!(
            symbols
                .iter()
                .any(|s| s.file_path == "a.rs" && s.name == "alpha"),
            "previous rows must survive a transient failure, got {symbols:?}"
        );
        assert!(
            symbols.iter().any(|s| s.file_path == "b.rs"),
            "untouched file must stay"
        );
        assert_eq!(
            db.get_all_file_hashes().expect("hashes").get("a.rs"),
            hashes_before.get("a.rs"),
            "hash row must still describe the indexed content so the next walk retries"
        );

        // Readable again: the retry lands the replacement.
        std::fs::set_permissions(&a, std::fs::Permissions::from_mode(0o644)).expect("restore a");
        let report = indexer
            .apply_paths_with_report(dir.path(), &[PathChange::modified("a.rs")])
            .await
            .expect("retry");
        assert!(
            report.unparsed_paths.is_empty(),
            "{:?}",
            report.unparsed_paths
        );
        assert!(
            db.get_all_symbols()
                .expect("symbols")
                .iter()
                .any(|s| s.name == "alpha_extra"),
            "the retried replacement must be indexed"
        );
    }

    /// A permanent skip is final: the file's previous rows are deleted (the
    /// kept set is transient failures only) and the path is reported as
    /// skipped, never as unparsed. Injected through the explicit-path seam:
    /// a file grown past [`DEFAULT_MAX_FILE_SIZE`] makes `parse_file` return
    /// `Skipped` before any read.
    #[tokio::test]
    async fn apply_paths_drops_previous_rows_when_replacement_is_permanently_skipped() {
        let dir = TempDir::new().expect("temp dir");
        let a = dir.path().join("a.rs");
        let b = dir.path().join("b.rs");
        std::fs::write(&a, "fn alpha() {}\n").expect("write a");
        std::fs::write(&b, "fn beta() {}\n").expect("write b");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db.clone());
        indexer
            .apply_paths(
                dir.path(),
                &[PathChange::added("a.rs"), PathChange::added("b.rs")],
            )
            .await
            .expect("initial");
        assert_eq!(db.stats().expect("stats").total_files, 2);

        // The replacement for a.rs can never be parsed.
        std::fs::File::create(&a)
            .expect("truncate a")
            .set_len(DEFAULT_MAX_FILE_SIZE + 1)
            .expect("sparse grow");

        let report = indexer
            .apply_paths_with_report(dir.path(), &[PathChange::modified("a.rs")])
            .await
            .expect("delta");

        assert_eq!(report.skipped_paths, vec!["a.rs".to_string()]);
        assert!(
            report.unparsed_paths.is_empty(),
            "a permanent skip must not hold a checkpoint: {:?}",
            report.unparsed_paths
        );
        let stats = db.stats().expect("stats");
        assert_eq!(stats.total_files, 1, "only the untouched file must remain");
        let symbols = db.get_all_symbols().expect("symbols");
        assert!(
            symbols.iter().all(|s| s.file_path != "a.rs"),
            "previous rows of a permanently skipped file must be deleted, got {symbols:?}"
        );
        assert!(
            symbols.iter().any(|s| s.file_path == "b.rs"),
            "untouched file must stay"
        );
        assert!(
            db.find_by_name("alpha", 1).expect("name").is_empty(),
            "the skipped file's symbols must be gone, not stale"
        );
    }

    /// Regression for #4201: the one-hop caller files are reparsed for edge
    /// repair but must never be deleted — they are not in the git diff, so the
    /// next sync could never rebuild them. Before the fix a failed parse of
    /// the changed file took the caller down with it.
    ///
    /// The changed file is skipped permanently (size cap) while the caller
    /// reparses successfully: the changed file's rows are dropped, but the
    /// caller is rebuilt, never deleted.
    #[tokio::test]
    async fn apply_paths_keeps_one_hop_caller_rows_when_reparse_fails() {
        let dir = TempDir::new().expect("temp dir");
        let lib = dir.path().join("lib.rs");
        let main = dir.path().join("main.rs");
        std::fs::write(&lib, "pub fn helper() {}\n").expect("write lib");
        std::fs::write(&main, "fn main() { helper(); }\n").expect("write main");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db.clone());
        indexer
            .index(dir.path(), false)
            .await
            .expect("initial index");
        let call_edges = db
            .get_all_edges()
            .expect("edges")
            .into_iter()
            .filter(|e| e.edge_type == EdgeType::Calls)
            .count();
        assert!(
            call_edges > 0,
            "fixture needs a call edge so main.rs is discovered as a caller"
        );

        // The changed file is skipped before any read (size cap).
        std::fs::File::create(&lib)
            .expect("truncate lib")
            .set_len(DEFAULT_MAX_FILE_SIZE + 1)
            .expect("sparse grow");

        let report = indexer
            .apply_paths_with_report(dir.path(), &[PathChange::modified("lib.rs")])
            .await
            .expect("delta");
        assert_eq!(report.skipped_paths, vec!["lib.rs".to_string()]);
        assert!(
            report.unparsed_paths.is_empty(),
            "{:?}",
            report.unparsed_paths
        );

        let symbols = db.get_all_symbols().expect("symbols");
        assert!(
            symbols.iter().all(|s| s.file_path != "lib.rs"),
            "the permanently skipped file's rows must be deleted, got {symbols:?}"
        );
        assert!(
            symbols
                .iter()
                .any(|s| s.file_path == "main.rs" && s.name == "main"),
            "caller rows must survive a failed reparse, got {symbols:?}"
        );
        assert_eq!(db.stats().expect("stats").total_files, 1);
    }

    /// HIGH 2 regression: retryability is a property of the error. Byte-level
    /// verdicts are final; task/IO failures keep the checkpoint so a later run
    /// retries. Misclassifying either way is a bug: a final skip pinned the
    /// checkpoint forever, a transient one would be silently forgotten.
    #[test]
    fn parse_failure_classification_separates_permanent_from_retryable() {
        assert!(is_permanent_parse_failure(&GraphError::Skipped(
            "over the walk cap".into()
        )));
        assert!(is_permanent_parse_failure(&GraphError::Io(
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "stream did not contain valid UTF-8",
            )
        )));
        assert!(!is_permanent_parse_failure(&GraphError::Io(
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, "EACCES")
        )));
        assert!(!is_permanent_parse_failure(&GraphError::Io(
            std::io::Error::new(std::io::ErrorKind::NotFound, "gone")
        )));
        assert!(!is_permanent_parse_failure(&GraphError::Parser(
            "parser bug".into()
        )));
    }

    /// HIGH 1 regression: files dropped before parsing (unsupported extension,
    /// missing from the working tree) are not parse failures. Counting them as
    /// "kept" left the old rows of the rename source in the graph forever,
    /// because neither the next incremental walk nor `code scan` would ever
    /// revisit a path that no longer exists in the delta.
    #[tokio::test]
    async fn apply_paths_drops_rows_when_rename_target_never_reaches_the_parser() {
        let dir = TempDir::new().expect("temp dir");
        std::fs::write(dir.path().join("a.rs"), "fn alpha() {}\n").expect("write a");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db.clone());
        indexer
            .apply_paths(dir.path(), &[PathChange::added("a.rs")])
            .await
            .expect("add");
        assert_eq!(db.stats().expect("stats").total_files, 1);

        // Rename to an extension no parser handles: the target is filtered out
        // before `parse_files`, so it is neither parsed nor failed.
        std::fs::rename(dir.path().join("a.rs"), dir.path().join("a.rs.bak")).expect("rename");
        let report = indexer
            .apply_paths_with_report(dir.path(), &[PathChange::renamed("a.rs", "a.rs.bak")])
            .await
            .expect("rename");
        assert!(
            report.unparsed_paths.is_empty(),
            "the target never parsed, it did not fail: {:?}",
            report.unparsed_paths
        );
        assert!(report.skipped_paths.is_empty());
        assert_eq!(report.stats.total_files, 0);
        assert!(
            db.find_by_file("a.rs").expect("rows").is_empty(),
            "old path rows must be deleted"
        );
        assert!(db.find_by_name("alpha", 1).expect("name").is_empty());

        // Same for a rename whose target is gone from the working tree.
        std::fs::write(dir.path().join("b.rs"), "fn beta() {}\n").expect("write b");
        indexer
            .apply_paths(dir.path(), &[PathChange::added("b.rs")])
            .await
            .expect("add b");
        std::fs::remove_file(dir.path().join("b.rs")).expect("remove b");
        let report = indexer
            .apply_paths_with_report(dir.path(), &[PathChange::renamed("b.rs", "gone.rs")])
            .await
            .expect("rename gone");
        assert_eq!(report.stats.total_files, 0);
        assert!(db.find_by_file("b.rs").expect("rows").is_empty());
    }

    /// HIGH 1, positive half: a rename source is kept while its target's
    /// failure is transient — the content still exists, only under a path
    /// that cannot be read right now. Once the target parses, the source
    /// rows go away.
    #[cfg(unix)]
    #[tokio::test]
    async fn apply_paths_keeps_rename_source_while_target_fails_transiently() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().expect("temp dir");
        std::fs::write(dir.path().join("a.rs"), "fn alpha() {}\n").expect("write a");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db.clone());
        indexer
            .apply_paths(dir.path(), &[PathChange::added("a.rs")])
            .await
            .expect("add");
        assert_eq!(db.stats().expect("stats").total_files, 1);

        std::fs::rename(dir.path().join("a.rs"), dir.path().join("b.rs")).expect("rename");
        let b = dir.path().join("b.rs");
        std::fs::set_permissions(&b, std::fs::Permissions::from_mode(0o000)).expect("chmod b");
        if std::fs::File::open(&b).is_ok() {
            eprintln!("skipping: mode bits are not enforced (running as root?)");
            std::fs::set_permissions(&b, std::fs::Permissions::from_mode(0o644)).expect("restore");
            return;
        }

        let report = indexer
            .apply_paths_with_report(dir.path(), &[PathChange::renamed("a.rs", "b.rs")])
            .await
            .expect("rename");
        assert_eq!(report.unparsed_paths, vec!["b.rs".to_string()]);
        assert!(
            report.skipped_paths.is_empty(),
            "{:?}",
            report.skipped_paths
        );
        assert!(
            db.find_by_file("a.rs")
                .expect("rows")
                .iter()
                .any(|s| s.name == "alpha"),
            "the rename source must stay while the target failure is transient"
        );
        assert_eq!(report.stats.total_files, 1);

        std::fs::set_permissions(&b, std::fs::Permissions::from_mode(0o644)).expect("restore b");
        let report = indexer
            .apply_paths_with_report(dir.path(), &[PathChange::renamed("a.rs", "b.rs")])
            .await
            .expect("rename retry");
        assert!(
            report.unparsed_paths.is_empty(),
            "{:?}",
            report.unparsed_paths
        );
        assert!(
            db.find_by_file("a.rs").expect("rows").is_empty(),
            "once the target parses, the source rows must go"
        );
        assert!(
            db.find_by_file("b.rs")
                .expect("rows")
                .iter()
                .any(|s| s.name == "alpha"),
            "the target must be indexed under its new path"
        );
    }

    /// HIGH 2 regression: invalid UTF-8 is a permanent skip. It is reported on
    /// its own list (never as a checkpoint-holding failure) and the previous
    /// rows are deleted: the kept set is transient failures only, and keeping
    /// stale rows past an advanced checkpoint would make them immortal.
    #[tokio::test]
    async fn apply_paths_reports_permanent_skip_and_drops_previous_rows() {
        let dir = TempDir::new().expect("temp dir");
        let a = dir.path().join("a.rs");
        std::fs::write(&a, "fn alpha() {}\n").expect("write a");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db.clone());
        indexer
            .apply_paths(dir.path(), &[PathChange::added("a.rs")])
            .await
            .expect("add");

        // Invalid UTF-8 with no NUL byte: passes the binary sniff and fails
        // `read_to_string` with InvalidData.
        std::fs::write(&a, b"fn alpha() {}\nfn broken() {}\n\xff\xfe").expect("break a");
        let report = indexer
            .apply_paths_with_report(dir.path(), &[PathChange::modified("a.rs")])
            .await
            .expect("delta");

        assert_eq!(report.skipped_paths, vec!["a.rs".to_string()]);
        assert!(
            report.unparsed_paths.is_empty(),
            "a permanent skip must not hold a checkpoint: {:?}",
            report.unparsed_paths
        );
        assert_eq!(report.stats.total_files, 0);
        assert!(
            db.find_by_file("a.rs").expect("rows").is_empty(),
            "previous rows must be deleted on a permanent skip"
        );
        assert!(
            db.find_by_name("alpha", 1).expect("name").is_empty(),
            "the skipped file's symbols must be gone, not stale"
        );
    }

    #[tokio::test]
    async fn verify_hash_parity_repairs_tamper_and_vanish() {
        let dir = TempDir::new().expect("temp dir");
        let a = dir.path().join("a.rs");
        let b = dir.path().join("b.rs");
        std::fs::write(&a, "fn alpha() {}\n").expect("write a");
        std::fs::write(&b, "fn beta() {}\n").expect("write b");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db.clone());
        indexer
            .apply_paths(
                dir.path(),
                &[PathChange::added("a.rs"), PathChange::added("b.rs")],
            )
            .await
            .expect("add");

        // Drift with NO PathChange: tamper a.rs, vanish b.rs from disk.
        std::fs::write(&a, "fn alpha() {}\nfn alpha_tampered() {}\n").expect("tamper a");
        std::fs::remove_file(&b).expect("vanish b");

        let report = indexer.verify_hash_parity(dir.path()).expect("parity");
        assert_eq!(report.checked, 2);
        assert_eq!(report.matched, 0);
        assert_eq!(report.rehashed, 1, "tampered file must be re-hashed");
        assert_eq!(
            report.pruned_missing, 1,
            "vanished file must lose its hash row"
        );

        let hashes = db.get_all_file_hashes().expect("hashes");
        assert_eq!(hashes.len(), 1, "only a.rs keeps a hash row");
        let on_disk = content_hash(&std::fs::read(&a).expect("read tampered a"));
        assert_eq!(hashes.get("a.rs").expect("a hash"), &on_disk);

        // Second sweep is a clean no-op: cache agrees with disk again.
        let report2 = indexer.verify_hash_parity(dir.path()).expect("parity2");
        assert_eq!(report2.matched, 1);
        assert_eq!(report2.rehashed, 0);
        assert_eq!(report2.pruned_missing, 0);
    }

    #[tokio::test]
    async fn rewire_table_maps_legacy_ids_for_custom_project() {
        let dir = TempDir::new().expect("temp dir");
        std::fs::write(dir.path().join("w.rs"), "fn widget() {}\n").expect("write");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::with_project_id(db.clone(), "proj-a");
        indexer
            .apply_paths(dir.path(), &[PathChange::added("w.rs")])
            .await
            .expect("add");

        let symbols = db.get_all_symbols().expect("symbols");
        let widget = symbols.iter().find(|s| s.name == "widget").expect("widget");
        let current = widget.stable_id.clone().expect("current id");
        // project_id feeds the v2 hash input, so custom-project ids differ
        // from legacy "default" ids by construction (asserted below).

        let legacy = widget.deterministic_id("default");
        assert_ne!(legacy, current, "fixture needs distinct legacy/current ids");
        let resolved = db
            .resolve_stable_id_rewrite(&legacy)
            .expect("resolve")
            .expect("rewrite row must exist");
        assert_eq!(resolved.0, current);
        assert_eq!(resolved.1, "proj-a");

        // Default project records nothing (legacy IS current there).
        let db2 = Arc::new(CodeGraphDB::in_memory().expect("db2"));
        let indexer2 = Indexer::new(db2.clone());
        indexer2
            .apply_paths(dir.path(), &[PathChange::added("w.rs")])
            .await
            .expect("add default");
        let symbols2 = db2.get_all_symbols().expect("symbols2");
        let widget2 = symbols2
            .iter()
            .find(|s| s.name == "widget")
            .expect("widget2");
        let legacy2 = widget2.deterministic_id("default");
        assert_eq!(
            db2.resolve_stable_id_rewrite(&legacy2).expect("resolve2"),
            None,
            "default project must not write rewrite rows"
        );
    }

    #[tokio::test]
    async fn apply_paths_keeps_structural_id_when_symbol_moves() {
        let dir = TempDir::new().expect("temp dir");
        std::fs::write(dir.path().join("m.rs"), "fn helper() {}\n").expect("write");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db.clone());
        indexer
            .apply_paths(dir.path(), &[PathChange::added("m.rs")])
            .await
            .expect("add");
        let before = db.find_by_file("m.rs").expect("syms");
        let helper = before.iter().find(|s| s.name == "helper").expect("helper");
        let id_before = helper.stable_id.clone().expect("id");

        std::fs::write(dir.path().join("m.rs"), "// pad\n// pad\nfn helper() {}\n").expect("move");
        indexer
            .apply_paths(dir.path(), &[PathChange::modified("m.rs")])
            .await
            .expect("modify");
        let after = db.find_by_file("m.rs").expect("syms");
        let helper2 = after
            .iter()
            .find(|s| s.name == "helper")
            .expect("helper after");
        assert_eq!(
            helper2.stable_id.as_deref(),
            Some(id_before.as_str()),
            "structural stable_id must survive line moves"
        );
        assert!(helper2.start_line > 1);
    }

    #[tokio::test]
    async fn apply_paths_handles_rename_and_clears_incoming() {
        let dir = TempDir::new().expect("temp dir");
        std::fs::write(dir.path().join("lib.rs"), "pub fn helper() {}\n").expect("lib");
        std::fs::write(dir.path().join("main.rs"), "fn main() { helper(); }\n").expect("main");

        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db.clone());
        indexer
            .index(dir.path(), false)
            .await
            .expect("initial index");

        let before_ids = db
            .stable_ids_for_files(&["lib.rs".to_string()])
            .expect("ids");
        assert!(!before_ids.is_empty());

        std::fs::rename(dir.path().join("lib.rs"), dir.path().join("util.rs")).expect("rename");
        indexer
            .apply_paths(dir.path(), &[PathChange::renamed("lib.rs", "util.rs")])
            .await
            .expect("rename apply");

        let symbols = db.get_all_symbols().expect("symbols");
        assert!(symbols.iter().any(|s| s.file_path == "util.rs"));
        assert!(!symbols.iter().any(|s| s.file_path == "lib.rs"));

        for id in before_ids {
            let to = db.find_edges_to(&id, None, 10).unwrap_or_default();
            assert!(
                to.is_empty(),
                "stale incoming edges to old stable_id should be cleared"
            );
        }
    }

    #[test]
    fn build_edges_10k_symbols_benchmark() {
        let mut symbols = Vec::with_capacity(10_000);
        let mut sources = HashMap::new();

        for f in 0..1000 {
            let file_path = format!("src/file_{}.rs", f);
            let mut file_source = String::new();
            for s in 0..10 {
                let sym_name = format!("func_{}_{}", f, s);
                let next_sym = format!("func_{}_{}", f, (s + 1) % 10);
                file_source.push_str(&format!(
                    "fn {}() {{\n    {}();\n    extern_call_{}();\n}}\n\n",
                    sym_name, next_sym, s
                ));
                symbols.push(Symbol {
                    name: sym_name.clone(),
                    file_path: file_path.clone(),
                    kind: SymbolKind::Function,
                    lang: Language::Rust,
                    start_line: (s * 5 + 1) as u32,
                    end_line: (s * 5 + 4) as u32,
                    stable_id: Some(format!("sym:{}:{}", file_path, sym_name)),
                    ..Default::default()
                });
            }
            sources.insert(file_path, file_source);
        }

        let start = std::time::Instant::now();
        let edges = build_edges(&symbols, &symbols, &sources, "default");
        let duration = start.elapsed();

        println!(
            "DEBUG BENCHMARK DURATION: {:.4}s, edges count: {}",
            duration.as_secs_f64(),
            edges.len()
        );
        assert!(
            duration.as_secs_f64() < 5.0,
            "build_edges took {:.2}s, expected < 5s (O(n) hash-map; original double-loop ~40s+)",
            duration.as_secs_f64()
        );
    }

    // ---- O4 (feat-cg-incremental-ids) ----

    #[test]
    fn test_default_project_keeps_legacy_ids() {
        // O4: default project must stay byte-identical to legacy IDs (ADR-033).
        let mut sym = Symbol {
            name: "main".to_string(),
            kind: SymbolKind::Function,
            lang: Language::Rust,
            file_path: "main.rs".to_string(),
            start_line: 1,
            end_line: 3,
            ..Default::default()
        };
        let mut v = vec![sym.clone()];
        assign_stable_ids(&mut v, "default");
        sym.stable_id = None;
        assert_eq!(
            v[0].stable_id.clone().unwrap(),
            sym.deterministic_id("default")
        );
    }

    #[tokio::test]
    async fn test_custom_project_namespaces_ids() {
        // O4 (US-107): same path+symbol in another project never collides.
        let dir = TempDir::new().expect("temp dir");
        std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").expect("write");
        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        Indexer::with_project_id(db.clone(), "acme")
            .index(dir.path(), false)
            .await
            .expect("index");
        let syms = db.get_all_symbols().expect("symbols");
        assert_eq!(syms.len(), 1);
        assert_eq!(
            syms[0].stable_id.clone().unwrap(),
            syms[0].deterministic_id("acme")
        );
        assert_ne!(
            syms[0].stable_id.clone().unwrap(),
            syms[0].deterministic_id("default")
        );
    }

    #[test]
    fn test_content_hash_stable_and_sensitive() {
        // O4: sha256 hex of file bytes; stable fixture for the skip path.
        assert_eq!(
            content_hash(b"fn main() {}\n"),
            content_hash(b"fn main() {}\n")
        );
        assert_ne!(
            content_hash(b"fn main() {}\n"),
            content_hash(b"fn other() {}\n")
        );
        assert_eq!(content_hash(b"").len(), 64);
    }

    #[test]
    fn test_known_hash_match_skips_reindex_decision() {
        // O4: pure decision rule — equal hash skips, anything else reindexes.
        let content = b"fn main() {}\n";
        let hash = content_hash(content);
        assert!(hash_unchanged(Some(&hash), content));
        assert!(!hash_unchanged(Some(&hash), b"fn other() {}\n"));
        assert!(!hash_unchanged(None, content));
    }

    #[tokio::test]
    async fn test_mtime_touch_without_content_change_skips_reextract() {
        // O4 (US-108): mtime is a hint, content hash decides. Rewrite with
        // identical bytes after 1s (mtime granularity) and totals, IDs and
        // the stored hash must prove the skip path ran without corruption.
        let dir = TempDir::new().expect("temp dir");
        let fp = dir.path().join("main.rs");
        std::fs::write(&fp, "fn main() {}\n").expect("write");
        let db = Arc::new(CodeGraphDB::in_memory().expect("db"));
        let indexer = Indexer::new(db.clone());
        indexer.index(dir.path(), true).await.expect("first");
        let ids1: Vec<String> = db
            .get_all_symbols()
            .expect("symbols")
            .into_iter()
            .map(|s| s.stable_id.unwrap())
            .collect();
        assert_eq!(ids1.len(), 1);

        std::thread::sleep(std::time::Duration::from_secs(1));
        std::fs::write(&fp, "fn main() {}\n").expect("rewrite identical");
        let stats2 = indexer.index(dir.path(), true).await.expect("second");
        assert_eq!(stats2.total_files, 1);
        let ids2: Vec<String> = db
            .get_all_symbols()
            .expect("symbols")
            .into_iter()
            .map(|s| s.stable_id.unwrap())
            .collect();
        assert_eq!(ids1, ids2);
        let hashes = db.get_all_file_hashes().expect("hashes");
        assert_eq!(
            hashes.get("main.rs").map(String::as_str),
            Some(content_hash(b"fn main() {}\n").as_str())
        );
    }

    fn o4_scattered_fixture(n_decoys: usize) -> (Symbol, Vec<Symbol>, HashMap<String, String>) {
        // One caller invoking `helper()`; the name is defined in N files.
        let caller = Symbol {
            name: "caller".to_string(),
            kind: SymbolKind::Function,
            lang: Language::Rust,
            file_path: "src/caller.rs".to_string(),
            start_line: 1,
            end_line: 3,
            stable_id: Some("caller-id".to_string()),
            ..Default::default()
        };
        let mut all = vec![caller.clone()];
        let mut sources = HashMap::new();
        sources.insert(
            "src/caller.rs".to_string(),
            "fn caller() {\n    helper();\n}\n".to_string(),
        );
        for i in 0..n_decoys {
            let file = format!("src/mod{}/helper.rs", i);
            all.push(Symbol {
                name: "helper".to_string(),
                kind: SymbolKind::Function,
                lang: Language::Rust,
                file_path: file.clone(),
                start_line: 1,
                end_line: 3,
                stable_id: Some(format!("helper-id-{}", i)),
                ..Default::default()
            });
            sources.insert(file, "fn helper() {}\n".to_string());
        }
        (caller, all, sources)
    }

    #[test]
    fn test_god_guard_drops_scattered_low_confidence() {
        // O4 (G4 god-guard): `helper` in 5 files, no imports — emitting 5
        // guessed Calls edges is noise, not signal. Drop them all.
        let (caller, all, sources) = o4_scattered_fixture(5);
        let edges = build_edges(&[caller], &all, &sources, "default");
        let guessed: Vec<_> = edges
            .iter()
            .filter(|e| e.edge_type == EdgeType::Calls || e.edge_type == EdgeType::References)
            .collect();
        assert!(
            guessed.is_empty(),
            "scattered low-confidence guesses must be dropped, got {guessed:?}"
        );
    }

    #[test]
    fn test_strong_strategies_survive_god_guard() {
        // O4: a same-directory definition (SameModule 0.90) is strong
        // evidence and survives even with scattered same-name decoys.
        let (caller, mut all, mut sources) = o4_scattered_fixture(3);
        all.push(Symbol {
            name: "helper".to_string(),
            kind: SymbolKind::Function,
            lang: Language::Rust,
            file_path: "src/nearby.rs".to_string(),
            start_line: 1,
            end_line: 3,
            stable_id: Some("helper-nearby".to_string()),
            ..Default::default()
        });
        // caller lives in src/ — nearby.rs shares the directory.
        let _ = &mut sources;
        let edges = build_edges(&[caller], &all, &sources, "default");
        let calls: Vec<_> = edges
            .iter()
            .filter(|e| e.edge_type == EdgeType::Calls)
            .collect();
        assert!(
            calls.iter().any(|e| e.to_symbol == "helper-nearby"),
            "SameModule hit must survive the god-guard, got {calls:?}"
        );
    }
}
