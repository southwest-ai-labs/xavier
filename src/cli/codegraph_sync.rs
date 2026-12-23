//! Git-driven CodeGraph incremental sync.
//!
//! Pipeline: `git diff --name-status` → path deltas → [`Indexer::apply_paths`]
//! → soft-dump `.xavier/codegraph.json` → checkpoint HEAD.
//!
//! Checkpoint file: `.xavier/codegraph-sync-commit`

use anyhow::{anyhow, bail, Context, Result};
use code_graph::db::CodeGraphDB;
use code_graph::indexer::{Indexer, PathChange, PathChangeKind};
use code_graph::query::QueryEngine;
use code_graph::types::IndexStats;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tracing::info;

use crate::cli::code_dump::{perform_dump, DUMP_SOFT_SKIP_SYMBOLS};
use crate::cli::state::CodeGraphState;

pub const SYNC_CHECKPOINT_FILE: &str = "codegraph-sync-commit";
const SYNC_LOCK_FILE: &str = "codegraph-sync.lock";

#[derive(Debug, Clone, Default)]
pub struct GitSyncOptions {
    pub workspace: PathBuf,
    pub base: Option<String>,
    pub staged: bool,
    /// Soft-upsert symbol summaries into Xavier memory (HTTP).
    pub with_memory: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct GitSyncResult {
    pub status: String,
    pub mode: String,
    pub base: String,
    pub head: String,
    pub changed_paths: usize,
    pub changes: Vec<String>,
    pub indexed_files: u64,
    pub indexed_symbols: u64,
    pub indexed_imports: u64,
    pub duration_ms: u64,
    pub dump_path: Option<String>,
    pub checkpoint: String,
    /// Files of the delta whose replacement failed transiently this run
    /// (panicked/cancelled task, an I/O error other than invalid UTF-8). Their
    /// previous rows were kept and the checkpoint was left untouched, so the
    /// next `code sync --git` re-diffs them. Absent when every file parsed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unparsed_files: Option<usize>,
    /// Files that can never parse as they are (over the 64 MiB cap, binary
    /// content, invalid UTF-8). Their previous rows were deleted and they are
    /// reported here, but the checkpoint advanced past them: retrying them
    /// cannot succeed. Absent when there were none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped_files: Option<usize>,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_upserts: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dump_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dump_skipped: Option<String>,
}

/// Run git-driven sync against the workspace CodeGraph DB (local, no HTTP).
pub async fn sync_codegraph_from_git(opts: GitSyncOptions) -> Result<GitSyncResult> {
    let workspace = std::path::absolute(&opts.workspace).unwrap_or(opts.workspace.clone());
    let repo_root = find_git_root(&workspace)
        .ok_or_else(|| anyhow!("No hay repositorio git en {}", workspace.display()))?;

    let head = git_rev_parse(&repo_root, "HEAD")?;
    // XAV-01: the repo's own graph, never the daemon's shared default one
    // (`XAVIER_CODE_GRAPH_DB_PATH` / `<data dir>/code_graph.db`).
    let canonical_root = repo_root
        .canonicalize()
        .unwrap_or_else(|_| repo_root.clone());
    let db_path = xavier::codebase::repo_identity::code_graph_db_path_for_root(&canonical_root);
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let db = Arc::new(
        CodeGraphDB::new(&db_path)
            .with_context(|| format!("No se pudo abrir CodeGraph DB en {}", db_path.display()))?,
    );
    let indexer = Arc::new(Indexer::new(Arc::clone(&db)));
    let query = Arc::new(QueryEngine::new(Arc::clone(&db)));
    let state = CodeGraphState {
        db: Arc::clone(&db),
        indexer: Arc::clone(&indexer),
        query,
    };

    let result = sync_codegraph_with_state(&state, &repo_root, &opts).await?;
    // Ensure head/checkpoint reflect the local HEAD we resolved up-front.
    let _ = head;
    Ok(result)
}

/// Programmatic entry point: checks if git HEAD differs from `.xavier/codegraph-sync-commit`.
/// If HEAD has changed (or on first sync), triggers incremental git-driven sync automatically.
/// Fails open (returns Ok(None)) if the workspace is not a git repository or git fails.
pub async fn check_and_sync_if_head_changed(workspace: &Path) -> Result<Option<GitSyncResult>> {
    let workspace = std::path::absolute(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let Some(repo_root) = find_git_root(&workspace) else {
        tracing::debug!(workspace = %workspace.display(), "Workspace is not a git repository; skipping auto-sync");
        return Ok(None);
    };

    let current_head = match git_rev_parse(&repo_root, "HEAD") {
        Ok(head) => head,
        Err(e) => {
            tracing::debug!(repo = %repo_root.display(), "Failed to resolve git HEAD: {e}; skipping auto-sync");
            return Ok(None);
        }
    };

    let last_checkpoint = read_checkpoint(&repo_root);
    if last_checkpoint.as_deref() == Some(&current_head) {
        tracing::debug!(head = %current_head, "CodeGraph already up to date with git HEAD");
        return Ok(None);
    }

    // One indexer per repo at a time: several MCP servers may share a checkout.
    let Some(_lock) = try_sync_lock(&repo_root)? else {
        tracing::debug!(repo = %repo_root.display(), "Another process is syncing this CodeGraph");
        return Ok(None);
    };
    let last_checkpoint = read_checkpoint(&repo_root);
    if last_checkpoint.as_deref() == Some(&current_head) {
        return Ok(None);
    }

    tracing::info!(
        previous = ?last_checkpoint,
        current = %current_head,
        "Git HEAD changed; triggering CodeGraph auto-sync"
    );

    let opts = GitSyncOptions {
        workspace: repo_root.clone(),
        base: last_checkpoint,
        staged: false,
        with_memory: false,
    };

    let sync_result = sync_codegraph_from_git(opts).await?;
    Ok(Some(sync_result))
}

/// Apply path deltas using an already-open [`CodeGraphState`] (CLI local or HTTP).
pub async fn sync_codegraph_with_state(
    state: &CodeGraphState,
    workspace: &Path,
    opts: &GitSyncOptions,
) -> Result<GitSyncResult> {
    let workspace = std::path::absolute(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let repo_root = find_git_root(&workspace)
        .ok_or_else(|| anyhow!("No hay repositorio git en {}", workspace.display()))?;

    let head = git_rev_parse(&repo_root, "HEAD")?;
    let stats_before = state.db.stats()?;
    let empty_graph = stats_before.total_symbols == 0 || stats_before.total_files == 0;
    // Files whose replacement failed in a way a retry can fix. Non-empty means
    // the delta is partial and the checkpoint must not cover it.
    let mut unparsed_paths: Vec<String> = Vec::new();
    // Files that can never parse as they are. Their previous rows are deleted
    // and they are reported, but they never pin the checkpoint: retrying them
    // cannot succeed.
    let mut skipped_paths: Vec<String> = Vec::new();

    let (mode, base_label, changes, stats) = if empty_graph {
        info!(
            "CodeGraph vacío — escaneo completo de {}",
            repo_root.display()
        );
        let stats = state.indexer.index(&repo_root, true).await?;
        (
            "full_scan".to_string(),
            "empty".to_string(),
            Vec::<PathChange>::new(),
            stats,
        )
    } else {
        let base = resolve_base_commit(&repo_root, opts.base.as_deref(), opts.staged)?;
        let changes = git_name_status(&repo_root, &base, opts.staged)?;
        let stats = if changes.is_empty() {
            let mut s = state.db.stats()?;
            s.duration_ms = 0;
            s
        } else {
            let report = state
                .indexer
                .apply_paths_with_report(&repo_root, &changes)
                .await?;
            unparsed_paths = report.unparsed_paths;
            skipped_paths = report.skipped_paths;
            report.stats
        };
        ("git_delta".to_string(), base, changes, stats)
    };

    // Soft-dump: skip huge graphs by default (HTTP sync was hanging ~minutes on
    // pretty JSON of 60k symbols). Dump still available via `xavier code dump`.
    let (dump_path, dump_error, dump_skipped, status) =
        if stats.total_symbols > DUMP_SOFT_SKIP_SYMBOLS {
            let reason = format!(
                "omitido: {} símbolos > umbral {} (usa `xavier code dump`)",
                stats.total_symbols, DUMP_SOFT_SKIP_SYMBOLS
            );
            tracing::info!("{}", reason);
            (None, None, Some(reason), "ok".to_string())
        } else {
            match tokio::time::timeout(
                std::time::Duration::from_secs(45),
                perform_dump(state, repo_root.to_str().unwrap_or(".")),
            )
            .await
            {
                Ok(Ok(p)) => (Some(p), None, None, "ok".to_string()),
                Ok(Err(e)) => {
                    tracing::warn!("Soft-dump CodeGraph falló: {}", e);
                    (None, Some(e.to_string()), None, "degraded".to_string())
                }
                Err(_) => {
                    let msg = "Soft-dump CodeGraph timeout (45s)".to_string();
                    tracing::warn!("{}", msg);
                    (None, Some(msg), None, "degraded".to_string())
                }
            }
        };
    // A batch with retryable failures keeps the previous checkpoint (and
    // writes none when there was none): apply_paths kept the stale rows, and
    // `resolve_base_commit` reads this file, so the next `code sync --git`
    // diffs from the same base and retries those paths. Writing HEAD here
    // would hide them until a full `code scan`.
    //
    // Permanent skips do not hold it: their bytes fail the same way on every
    // run, so pinning the checkpoint would re-diff an ever-growing delta while
    // promising a retry that cannot happen. They are reported instead.
    if unparsed_paths.is_empty() {
        write_checkpoint(&repo_root, &head)?;
    } else {
        tracing::warn!(
            head = %head,
            unparsed = unparsed_paths.len(),
            paths = %unparsed_paths.join(", "),
            "Sync parcial: checkpoint no avanzado; el próximo `code sync --git` reintenta esos archivos"
        );
    }
    if !skipped_paths.is_empty() {
        tracing::warn!(
            head = %head,
            skipped = skipped_paths.len(),
            paths = %skipped_paths.join(", "),
            "Archivos omitidos permanentemente (tamaño, binario o UTF-8 inválido): filas previas eliminadas, checkpoint avanzado"
        );
    }

    let change_labels: Vec<String> = changes.iter().map(format_change).collect();
    let memory_upserts = if opts.with_memory {
        match upsert_symbol_memories(&repo_root, state, &changes).await {
            Ok(n) => Some(n),
            Err(e) => {
                tracing::warn!("Memory bridge (symbol chunks) falló: {}", e);
                Some(0)
            }
        }
    } else {
        None
    };

    let mut message = format_sync_message(&stats, empty_graph);
    if !unparsed_paths.is_empty() {
        message = format!(
            "{} · {} archivos sin re-parsear; checkpoint sin avanzar (se reintentan en el próximo sync)",
            message,
            unparsed_paths.len()
        );
    }
    if !skipped_paths.is_empty() {
        message = format!(
            "{} · {} archivos omitidos permanentemente (tamaño, binario o UTF-8 inválido; filas previas eliminadas)",
            message,
            skipped_paths.len()
        );
    }

    Ok(GitSyncResult {
        status,
        mode,
        base: base_label,
        head,
        changed_paths: change_labels.len(),
        changes: change_labels,
        indexed_files: stats.total_files,
        indexed_symbols: stats.total_symbols,
        indexed_imports: stats.total_imports,
        duration_ms: stats.duration_ms,
        dump_path: dump_path.map(|p| p.display().to_string()),
        checkpoint: checkpoint_path(&repo_root).display().to_string(),
        unparsed_files: (!unparsed_paths.is_empty()).then_some(unparsed_paths.len()),
        skipped_files: (!skipped_paths.is_empty()).then_some(skipped_paths.len()),
        message,
        memory_upserts,
        dump_error,
        dump_skipped,
    })
}

const MEMORY_SYMBOL_CAP: usize = 80;

/// Soft-upsert short symbol cards into Xavier memory for changed files.
async fn upsert_symbol_memories(
    repo_root: &Path,
    state: &CodeGraphState,
    changes: &[PathChange],
) -> Result<usize> {
    use crate::cli::commands::enums::CLI_HTTP_CLIENT;
    use crate::cli::config::{require_xavier_token, resolve_base_url};

    let token = require_xavier_token()?;
    let base_url = resolve_base_url();
    let client = CLI_HTTP_CLIENT.clone();
    let repo_name = repo_root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("repo");

    let mut paths: Vec<String> = Vec::new();
    for c in changes {
        match &c.kind {
            PathChangeKind::Added | PathChangeKind::Modified => {
                paths.push(c.path.replace('\\', "/"));
            }
            PathChangeKind::Renamed { .. } => {
                paths.push(c.path.replace('\\', "/"));
            }
            PathChangeKind::Deleted => {}
        }
    }
    paths.sort();
    paths.dedup();

    let mut upserts = 0usize;
    for path in paths {
        let symbols = state.db.find_by_file(&path).unwrap_or_default();
        for sym in symbols
            .into_iter()
            .take(MEMORY_SYMBOL_CAP.saturating_sub(upserts))
        {
            let stable = sym
                .stable_id
                .clone()
                .unwrap_or_else(|| sym.deterministic_id("default"));
            let mem_path = format!("code/{}/{}", repo_name, &stable[..16.min(stable.len())]);
            let content = format!(
                "symbol={} kind={:?} file={} lines={}-{} parent={} signature={}\nstable_id={}",
                sym.name,
                sym.kind,
                sym.file_path,
                sym.start_line,
                sym.end_line,
                sym.parent.as_deref().unwrap_or("-"),
                sym.signature.as_deref().unwrap_or("-"),
                stable
            );
            let body = serde_json::json!({
                "path": mem_path,
                "content": content,
                "metadata": {
                    "kind": "code_symbol",
                    "evidence_kind": "codegraph",
                    "file": sym.file_path,
                    "stable_id": stable
                }
            });
            let url = format!("{}/memory/add", base_url.trim_end_matches('/'));
            let resp = client
                .post(&url)
                .header("X-Xavier-Token", &token)
                .header("Content-Type", "application/json")
                .json(&body)
                .send()
                .await;
            match resp {
                Ok(r) if r.status().is_success() => upserts += 1,
                Ok(r) => {
                    tracing::debug!("memory/add {} → {}", mem_path, r.status());
                }
                Err(e) => {
                    tracing::debug!("memory/add error: {}", e);
                    break;
                }
            }
            if upserts >= MEMORY_SYMBOL_CAP {
                break;
            }
        }
        if upserts >= MEMORY_SYMBOL_CAP {
            break;
        }
    }
    Ok(upserts)
}

fn format_change(c: &PathChange) -> String {
    match &c.kind {
        PathChangeKind::Added => format!("A\t{}", c.path),
        PathChangeKind::Modified => format!("M\t{}", c.path),
        PathChangeKind::Deleted => format!("D\t{}", c.path),
        PathChangeKind::Renamed { from } => format!("R\t{}\t{}", from, c.path),
    }
}

fn format_sync_message(stats: &IndexStats, was_empty: bool) -> String {
    if was_empty {
        format!(
            "CodeGraph vacío: escaneo completo → {} archivos, {} símbolos",
            stats.total_files, stats.total_symbols
        )
    } else {
        format!(
            "Sync git aplicado → {} archivos, {} símbolos en el grafo",
            stats.total_files, stats.total_symbols
        )
    }
}

/// Take the per-repo sync lock without waiting. `None` when another process
/// holds it; the OS releases it when the returned file is dropped.
fn try_sync_lock(repo_root: &Path) -> Result<Option<std::fs::File>> {
    let dir = repo_root.join(".xavier");
    std::fs::create_dir_all(&dir)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(SYNC_LOCK_FILE))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

pub fn checkpoint_path(repo_root: &Path) -> PathBuf {
    repo_root.join(".xavier").join(SYNC_CHECKPOINT_FILE)
}

pub fn read_checkpoint(repo_root: &Path) -> Option<String> {
    let path = checkpoint_path(repo_root);
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn write_checkpoint(repo_root: &Path, head: &str) -> Result<()> {
    let xavier_dir = repo_root.join(".xavier");
    std::fs::create_dir_all(&xavier_dir)?;
    std::fs::write(checkpoint_path(repo_root), format!("{}\n", head.trim()))?;
    Ok(())
}

fn validate_git_ref(rev: &str) -> Result<()> {
    if rev.is_empty() {
        bail!("Invalid git ref: empty ref is not allowed");
    }
    if rev.starts_with('-') {
        bail!("Invalid git ref '{}': leading '-' is not allowed", rev);
    }
    if !rev.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, '_' | '.' | '/' | '~' | '^' | '{' | '}' | '@' | '-')
    }) {
        bail!("Invalid git ref '{}': contains disallowed characters", rev);
    }
    Ok(())
}

fn resolve_base_commit(repo_root: &Path, explicit: Option<&str>, staged: bool) -> Result<String> {
    if let Some(base) = explicit {
        validate_git_ref(base)?;
        git_rev_parse(repo_root, base)?;
        return Ok(base.to_string());
    }
    if staged {
        return Ok("INDEX".to_string());
    }
    if let Some(cp) = read_checkpoint(repo_root) {
        validate_git_ref(&cp)?;
        return Ok(cp);
    }
    git_rev_parse(repo_root, "HEAD~1").or_else(|_| git_rev_parse(repo_root, "HEAD"))
}

pub fn find_git_root(start: &Path) -> Option<PathBuf> {
    let mut current = std::path::absolute(start).unwrap_or_else(|_| start.to_path_buf());
    loop {
        if current.join(".git").exists() {
            return Some(current);
        }
        if !current.pop() {
            break;
        }
    }
    None
}

fn git_rev_parse(repo_root: &Path, rev: &str) -> Result<String> {
    validate_git_ref(rev)?;
    let out = Command::new("git")
        .args(["rev-parse", "--verify", "--end-of-options", rev])
        .current_dir(repo_root)
        .output()
        .with_context(|| format!("git rev-parse {} falló", rev))?;
    if !out.status.success() {
        bail!(
            "git rev-parse {} falló: {}",
            rev,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Parse `git diff --name-status` into [`PathChange`] list.
pub fn git_name_status(repo_root: &Path, base: &str, staged: bool) -> Result<Vec<PathChange>> {
    let output = if staged {
        Command::new("git")
            .args(["diff", "--name-status", "-z", "--cached", "--"])
            .current_dir(repo_root)
            .output()
            .context("git diff --cached --name-status falló")?
    } else {
        validate_git_ref(base)?;
        git_rev_parse(repo_root, base)?;
        Command::new("git")
            .args([
                "diff",
                "--name-status",
                "-z",
                "--end-of-options",
                base,
                "HEAD",
                "--",
            ])
            .current_dir(repo_root)
            .output()
            .context("git diff --name-status falló")?
    };
    if !output.status.success() {
        bail!(
            "git diff falló: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    parse_name_status_z(&output.stdout).map(|changes| {
        changes
            .into_iter()
            .filter(|c| should_index_path(&c.path))
            .filter(|c| match &c.kind {
                PathChangeKind::Renamed { from } => {
                    should_index_path(from) || should_index_path(&c.path)
                }
                _ => true,
            })
            .collect()
    })
}

fn should_index_path(path: &str) -> bool {
    let p = path.replace('\\', "/");
    if p.starts_with(".xavier/") || p.contains("/.xavier/") {
        return false;
    }
    if p.ends_with(".db") || p.ends_with(".db-wal") || p.ends_with(".db-shm") {
        return false;
    }
    // Skip common non-source noise; Indexer still filters by language extension.
    if p.starts_with("target/") || p.starts_with("target_local/") || p.starts_with("node_modules/")
    {
        return false;
    }
    true
}

/// Parse NUL-separated `git diff -z --name-status` output.
pub fn parse_name_status_z(raw: &[u8]) -> Result<Vec<PathChange>> {
    let text = String::from_utf8_lossy(raw);
    let parts: Vec<&str> = text.split('\0').filter(|s| !s.is_empty()).collect();
    let mut changes = Vec::new();
    let mut i = 0;
    while i < parts.len() {
        let status = parts[i];
        i += 1;
        if status.is_empty() {
            continue;
        }
        let code = status.chars().next().unwrap_or('M');
        match code {
            'A' | 'C' => {
                let path = parts.get(i).copied().unwrap_or("");
                i += 1;
                if !path.is_empty() {
                    changes.push(PathChange::added(path));
                }
            }
            'M' | 'T' => {
                let path = parts.get(i).copied().unwrap_or("");
                i += 1;
                if !path.is_empty() {
                    changes.push(PathChange::modified(path));
                }
            }
            'D' => {
                let path = parts.get(i).copied().unwrap_or("");
                i += 1;
                if !path.is_empty() {
                    changes.push(PathChange::deleted(path));
                }
            }
            'R' => {
                let from = parts.get(i).copied().unwrap_or("");
                let to = parts.get(i + 1).copied().unwrap_or("");
                i += 2;
                if !from.is_empty() && !to.is_empty() {
                    changes.push(PathChange::renamed(from, to));
                }
            }
            _ => {
                if let Some(path) = parts.get(i).copied() {
                    i += 1;
                    if !path.is_empty() {
                        changes.push(PathChange::modified(path));
                    }
                }
            }
        }
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run a git command in a throwaway fixture repo.
    ///
    /// The host global config may point `core.hooksPath` at the developer's
    /// hook farm (gitleaks plus a post-commit hook against a live Xavier);
    /// fixture repos must never run that tooling.
    fn git_test(repo: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .args([
                "-c",
                "user.name=xavier-test",
                "-c",
                "user.email=xavier-test@invalid",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(repo)
            .status()
            .expect("git")
            .success();
        assert!(ok, "git {args:?}");
    }

    /// Temp dir + git repo with one initial commit. `.xavier/` stays out of
    /// the commits: it changes on every sync and the delta must only carry
    /// source paths.
    fn init_fixture(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        for (rel, content) in files {
            let path = repo.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(path, content).unwrap();
        }
        std::fs::write(repo.join(".gitignore"), ".xavier/\n").unwrap();
        git_test(&repo, &["init", "-q"]);
        git_test(&repo, &["add", "."]);
        git_test(&repo, &["commit", "-q", "-m", "init"]);
        (tmp, repo)
    }

    async fn sync(repo: &Path) -> GitSyncResult {
        sync_codegraph_from_git(GitSyncOptions {
            workspace: repo.to_path_buf(),
            ..Default::default()
        })
        .await
        .expect("sync")
    }

    fn open_repo_db(repo: &Path) -> CodeGraphDB {
        let root = repo.canonicalize().expect("canonical repo");
        let db_path = xavier::codebase::repo_identity::code_graph_db_path_for_root(&root);
        CodeGraphDB::new(&db_path).expect("open repo graph")
    }

    fn isolate_git_env() {
        // Under git hooks these point at the real checkout; never inherit them.
        for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
            std::env::remove_var(var);
        }
    }

    /// UTF-16LE with BOM: NUL bytes inside the binary-sniff window, so
    /// `parse_file` skips it permanently (the same bytes can never parse).
    fn utf16le(text: &str) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn parses_name_status_z_basic() {
        let raw = b"A\0src/new.rs\0M\0src/old.rs\0D\0src/gone.rs\0R100\0src/a.rs\0src/b.rs\0";
        let changes = parse_name_status_z(raw).expect("parse");
        assert_eq!(changes.len(), 4);
        assert_eq!(changes[0], PathChange::added("src/new.rs"));
        assert_eq!(changes[1], PathChange::modified("src/old.rs"));
        assert_eq!(changes[2], PathChange::deleted("src/gone.rs"));
        assert_eq!(changes[3], PathChange::renamed("src/a.rs", "src/b.rs"));
    }

    #[test]
    fn skips_xavier_and_db_paths() {
        assert!(!should_index_path(".xavier/codegraph.json"));
        assert!(!should_index_path("data/code_graph.db"));
        assert!(should_index_path("src/main.rs"));
    }

    #[test]
    fn rejects_git_flag_injection_in_base_ref() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(git_name_status(tmp.path(), "--output=/tmp/pwn", false).is_err());
        assert!(git_name_status(tmp.path(), "-x", false).is_err());
        assert!(git_name_status(tmp.path(), "", false).is_err());
        assert!(resolve_base_commit(tmp.path(), Some("--output=/tmp/pwn"), false).is_err());
        assert!(validate_git_ref("HEAD~1").is_ok());
        assert!(validate_git_ref("refs/heads/main").is_ok());
    }

    #[tokio::test]
    async fn git_sync_writes_the_repo_graph_not_the_shared_one() {
        let _env = crate::settings::tests::TempEnv::new();
        isolate_git_env();
        let tmp = tempfile::tempdir().unwrap();
        let shared = tmp.path().join("shared").join("code_graph.db");
        std::env::set_var("XAVIER_CODE_GRAPH_DB_PATH", &shared);

        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn synced_fn() {}\n").unwrap();
        git_test(&repo, &["init", "-q"]);
        git_test(&repo, &["add", "."]);
        git_test(&repo, &["commit", "-q", "-m", "init"]);

        sync(&repo).await;

        let repo_db = xavier::codebase::repo_identity::code_graph_db_path_for_root(
            &repo.canonicalize().unwrap(),
        );
        assert!(
            repo_db.exists(),
            "repo graph not written: {}",
            repo_db.display()
        );
        assert!(!shared.exists(), "shared graph must not be written");
        let db = CodeGraphDB::new(&repo_db).unwrap();
        assert!(!db.find_by_name("synced_fn", 1).unwrap().is_empty());
    }

    /// HIGH 2 regression: a file that can never parse (`GraphError::Skipped`:
    /// over the 64 MiB cap or binary content such as UTF-16) used to be
    /// reported as a batch failure, so the checkpoint never advanced and every
    /// `code sync --git` re-diffed an ever-growing delta while promising a
    /// retry that could not happen. It is now reported but never pins the
    /// checkpoint; its previous rows are deleted (the kept set is transient
    /// failures only, so nothing stale outlives the advanced checkpoint).
    #[tokio::test]
    async fn permanent_skip_is_reported_and_does_not_pin_checkpoint() {
        let _env = crate::settings::tests::TempEnv::new();
        isolate_git_env();
        let (_tmp, repo) = init_fixture(&[("src/lib.rs", "pub fn alpha() {}\n")]);

        let first = sync(&repo).await;
        assert_eq!(first.mode, "full_scan");
        let checkpoint = read_checkpoint(&repo).expect("checkpoint after a clean run");
        assert_eq!(checkpoint, first.head);

        // Same path, now UTF-16: the NUL sniff skips it permanently.
        std::fs::write(repo.join("src/lib.rs"), utf16le("pub fn beta() {}\n")).unwrap();
        git_test(&repo, &["add", "."]);
        git_test(&repo, &["commit", "-q", "-m", "utf16 lib"]);

        let skipped = sync(&repo).await;
        assert_eq!(skipped.mode, "git_delta");
        assert_eq!(
            skipped.skipped_files,
            Some(1),
            "a permanent skip must be reported: {skipped:?}"
        );
        assert_eq!(skipped.unparsed_files, None);
        assert_eq!(
            read_checkpoint(&repo).as_deref(),
            Some(skipped.head.as_str()),
            "a permanent skip must not pin the checkpoint"
        );
        assert_ne!(skipped.head, checkpoint);
        assert!(
            skipped.message.contains("omitidos permanentemente"),
            "the result message must state the skip: {}",
            skipped.message
        );
        let db = open_repo_db(&repo);
        assert!(
            db.find_by_name("alpha", 1).unwrap().is_empty(),
            "previous rows must be deleted on a permanent skip"
        );
        assert_eq!(db.stats().unwrap().total_files, 0);

        // The next sync starts at the advanced checkpoint: nothing to retry.
        let after = sync(&repo).await;
        assert!(
            after.changes.is_empty(),
            "permanent skip must not be re-diffed, got {:?}",
            after.changes
        );
        assert_eq!(after.skipped_files, None);
        assert_eq!(read_checkpoint(&repo), Some(skipped.head));
    }

    /// HIGH 1 regression: files dropped *before* parsing (renamed to an
    /// unsupported extension) were still counted as "kept", so the old rows of
    /// the source path survived forever. The kept set is now only real parse
    /// failures; a rename to an unindexable target deletes the old path rows
    /// and lets the checkpoint advance.
    #[tokio::test]
    async fn rename_to_unindexable_target_drops_old_rows_and_advances_checkpoint() {
        let _env = crate::settings::tests::TempEnv::new();
        isolate_git_env();
        let (_tmp, repo) = init_fixture(&[("src/lib.rs", "pub fn alpha() {}\n")]);

        let first = sync(&repo).await;
        let checkpoint = read_checkpoint(&repo).expect("checkpoint after a clean run");
        assert_eq!(checkpoint, first.head);

        std::fs::rename(repo.join("src/lib.rs"), repo.join("src/lib.rs.bak")).unwrap();
        git_test(&repo, &["add", "-A"]);
        git_test(
            &repo,
            &["commit", "-q", "-m", "rename to a non-source name"],
        );

        let renamed = sync(&repo).await;
        assert_eq!(renamed.unparsed_files, None, "{renamed:?}");
        assert_eq!(renamed.skipped_files, None, "{renamed:?}");
        assert_eq!(
            read_checkpoint(&repo).as_deref(),
            Some(renamed.head.as_str()),
            "the checkpoint must advance past a rename nothing can parse"
        );

        let db = open_repo_db(&repo);
        assert!(
            db.find_by_file("src/lib.rs").unwrap().is_empty(),
            "old path rows must be deleted"
        );
        assert!(
            db.find_by_name("alpha", 1).unwrap().is_empty(),
            "the old symbols must be gone, not orphaned"
        );
        assert_eq!(db.stats().unwrap().total_files, 0);
    }

    /// Mixed batch + checkpoint half of #4201: one file of the delta applies,
    /// the other fails **transiently** (read error, not a byte-level verdict),
    /// so the checkpoint stays with the failed file and the next run retries
    /// exactly the same delta. Invalid UTF-8 no longer qualifies: it is a
    /// permanent skip (see the test above).
    #[cfg(unix)]
    #[tokio::test]
    async fn mixed_batch_applies_parsed_file_and_holds_checkpoint_on_transient_failure() {
        use std::os::unix::fs::PermissionsExt;

        let _env = crate::settings::tests::TempEnv::new();
        isolate_git_env();
        let (_tmp, repo) = init_fixture(&[("src/lib.rs", "pub fn alpha() {}\n")]);

        let first = sync(&repo).await;
        let checkpoint = read_checkpoint(&repo).expect("checkpoint after a clean run");
        assert_eq!(checkpoint, first.head);

        std::fs::write(
            repo.join("src/lib.rs"),
            "pub fn alpha() {}\npub fn beta() {}\n",
        )
        .unwrap();
        std::fs::write(repo.join("src/new.rs"), "pub fn fresh() {}\n").unwrap();
        git_test(&repo, &["add", "."]);
        git_test(&repo, &["commit", "-q", "-m", "change lib and add new"]);

        // Commit with readable content, then break the working-tree read. The
        // failure is EACCES (transient), not a verdict on the bytes.
        let lib = repo.join("src/lib.rs");
        std::fs::set_permissions(&lib, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&lib).is_ok() {
            eprintln!("skipping: mode bits are not enforced (running as root?)");
            return;
        }

        let partial = sync(&repo).await;
        assert_eq!(partial.mode, "git_delta");
        assert_eq!(
            partial.unparsed_files,
            Some(1),
            "the unreadable file must be reported: {partial:?}"
        );
        assert_eq!(partial.skipped_files, None);
        assert_eq!(
            read_checkpoint(&repo),
            Some(checkpoint.clone()),
            "a transient failure must hold the checkpoint"
        );
        {
            let db = open_repo_db(&repo);
            assert!(
                !db.find_by_name("fresh", 1).unwrap().is_empty(),
                "the readable part of a mixed batch must still apply"
            );
            assert!(
                !db.find_by_name("alpha", 1).unwrap().is_empty(),
                "a transient failure keeps the previous rows"
            );
        }

        // Same HEAD again: the diff still starts at the held checkpoint.
        let retry = sync(&repo).await;
        assert!(
            retry.changes.iter().any(|c| c == "M\tsrc/lib.rs"),
            "unparsed path must be re-diffed, got {:?}",
            retry.changes
        );
        assert_eq!(read_checkpoint(&repo), Some(checkpoint));

        // Readable again: the same delta lands and the checkpoint advances.
        std::fs::set_permissions(&lib, std::fs::Permissions::from_mode(0o644)).unwrap();
        let clean = sync(&repo).await;
        assert_eq!(clean.unparsed_files, None);
        assert_eq!(clean.skipped_files, None);
        assert_eq!(read_checkpoint(&repo), Some(clean.head));
        let db = open_repo_db(&repo);
        assert!(
            !db.find_by_name("beta", 1).unwrap().is_empty(),
            "the retried file must be indexed"
        );
    }
}
