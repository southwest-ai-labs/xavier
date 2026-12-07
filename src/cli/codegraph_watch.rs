//! Opt-in reactive CodeGraph freshness for the daemon's workspace repo.
//!
//! With `XAVIER_CODEGRAPH_WATCH=1` the HTTP daemon watches its workspace
//! repository and applies file changes to that repo's own graph,
//! `<repo>/.xavier/code_graph.db` (XAV-01), so the index does not go stale
//! between scans. Off by default: a watcher costs inotify watches and a
//! re-parse per save.

use std::path::Path;
use std::sync::Arc;

use code_graph::indexer::watcher::CodeGraphWatcher;
use xavier::codebase::connection_manager::ConnectionManager;
use xavier::codebase::repo_identity::{code_graph_db_path_for_root, find_repo_root};

/// Environment variable that enables the watcher.
pub const CODEGRAPH_WATCH_ENV: &str = "XAVIER_CODEGRAPH_WATCH";

/// True for `1`, `true` or `yes` (trimmed, case-insensitive).
pub fn codegraph_watch_enabled(raw: Option<&str>) -> bool {
    raw.map(|v| v.trim().to_ascii_lowercase())
        .is_some_and(|v| matches!(v.as_str(), "1" | "true" | "yes"))
}

/// Start the watcher for the repo containing `workspace_dir` when enabled.
///
/// Returns `None` (and logs why) when disabled, when the workspace is not in a
/// repository, or when the repo has no graph yet: the watcher only keeps an
/// existing per-repo index fresh, it never creates or redirects one. The
/// returned handle must be kept alive; dropping it stops watching.
pub fn start_workspace_codegraph_watcher(
    enabled: bool,
    workspace_dir: &Path,
) -> Option<CodeGraphWatcher> {
    if !enabled {
        tracing::info!(
            "CodeGraph file watcher is disabled (enable with {}=1)",
            CODEGRAPH_WATCH_ENV
        );
        return None;
    }
    let Some(root) = find_repo_root(workspace_dir) else {
        tracing::warn!(
            workspace = %workspace_dir.display(),
            "CodeGraph file watcher not started: workspace is not inside a repository"
        );
        return None;
    };
    let root = root.canonicalize().unwrap_or(root);
    let db_path = code_graph_db_path_for_root(&root);
    if !db_path.exists() {
        tracing::warn!(
            path = %db_path.display(),
            "CodeGraph file watcher not started: no index for this repository yet. Run 'xavier code scan .' in {}",
            root.display()
        );
        return None;
    }
    let db = match ConnectionManager::global().get_code_graph_db(&db_path) {
        Ok(db) => Arc::new(db),
        Err(e) => {
            tracing::warn!(path = %db_path.display(), "CodeGraph file watcher not started: {e}");
            return None;
        }
    };
    let indexer = Arc::new(code_graph::indexer::Indexer::new(db));
    match CodeGraphWatcher::start(indexer, root.clone(), None) {
        Ok(watcher) => {
            tracing::info!(root = %root.display(), db = %db_path.display(), "CodeGraph file watcher started");
            Some(watcher)
        }
        Err(e) => {
            tracing::warn!(root = %root.display(), "CodeGraph file watcher failed to start: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_flag_is_opt_in() {
        assert!(!codegraph_watch_enabled(None));
        assert!(!codegraph_watch_enabled(Some("")));
        assert!(!codegraph_watch_enabled(Some("0")));
        assert!(!codegraph_watch_enabled(Some("off")));
        assert!(codegraph_watch_enabled(Some("1")));
        assert!(codegraph_watch_enabled(Some(" TRUE ")));
        assert!(codegraph_watch_enabled(Some("yes")));
    }

    #[tokio::test]
    async fn watcher_needs_an_existing_repo_index() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();

        assert!(start_workspace_codegraph_watcher(false, &repo).is_none());
        // Enabled but never scanned: nothing is created, nothing is watched.
        assert!(start_workspace_codegraph_watcher(true, &repo).is_none());
        assert!(!code_graph_db_path_for_root(&repo).exists());

        let db_path = code_graph_db_path_for_root(&repo.canonicalize().unwrap());
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        drop(code_graph::db::CodeGraphDB::new(&db_path).unwrap());
        let mut watcher =
            start_workspace_codegraph_watcher(true, &repo).expect("indexed repo is watched");
        watcher.stop().await;
        ConnectionManager::global().unload_code_graph_db(&db_path);
    }
}
