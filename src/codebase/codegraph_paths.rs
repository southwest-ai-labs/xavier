//! Shared code-graph path resolution.
//!
//! Centralises where the code-graph SQLite DB and its portable JSON dump
//! live, so that CLI, maturity scanner, auto-docs, and any other consumer
//! resolve the same paths.
//!
//! See [`docs/research/PLAN-DEFINITIVO-XTSP-GPU-LAB.md`](https://github.com/iberi22/xavier/tree/main/docs/research/PLAN-DEFINITIVO-XTSP-GPU-LAB.md)
//! for the architectural plan that drove these helpers.

use std::path::{Path, PathBuf};

/// Returns the path to the code-graph SQLite database for `workspace`.
///
/// For the current workspace (`.` / cwd) this is the daemon's own graph:
/// `XAVIER_CODE_GRAPH_DB_PATH` when set, else
/// `XavierSettings::resolve_data_dir()/code_graph.db`. Any other workspace is
/// always anchored at `workspace/.xavier/code_graph.db` (XAV-01): the override
/// names ONE file, so applying it to every workspace would make all repos
/// share, and overwrite, a single graph.
pub fn code_graph_db_path_for(workspace: &Path) -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_default();
    if workspace != Path::new(".") && workspace != cwd {
        return workspace.join(".xavier").join("code_graph.db");
    }
    if let Ok(override_path) = std::env::var("XAVIER_CODE_GRAPH_DB_PATH") {
        if !override_path.trim().is_empty() {
            return PathBuf::from(override_path);
        }
    }
    crate::settings::XavierSettings::resolve_data_dir().join("code_graph.db")
}

/// Returns the path to the portable JSON dump for `workspace`.
///
/// Always placed under `workspace/.xavier/codegraph.json`.
/// This dump is produced after `code scan` / `code index` and consumed
/// by the maturity scanner.
pub fn codegraph_dump_path_for(workspace: &Path) -> PathBuf {
    workspace.join(".xavier").join("codegraph.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_code_graph_db_path_for_default() {
        let path = code_graph_db_path_for(Path::new("."));
        assert!(!path.as_os_str().is_empty());
    }

    #[test]
    fn test_code_graph_db_path_for_explicit() {
        // Serialize with other tests that mutate XAVIER_CODE_GRAPH_DB_PATH.
        let _temp_env = crate::settings::tests::TempEnv::new();
        std::env::remove_var("XAVIER_CODE_GRAPH_DB_PATH");
        let ws = Path::new("/tmp/test-workspace");
        let path = code_graph_db_path_for(ws);
        assert_eq!(path, ws.join(".xavier").join("code_graph.db"));
    }

    #[test]
    fn override_never_redirects_an_explicit_workspace() {
        // Regression: settings export XAVIER_CODE_GRAPH_DB_PATH (the daemon's
        // own graph); a test indexing a tempdir repo then wrote into the
        // production data/code_graph.db and pruned it.
        let _temp_env = crate::settings::tests::TempEnv::new();
        let tmp = tempfile::tempdir().unwrap();
        let shared = tmp.path().join("shared").join("code_graph.db");
        std::env::set_var("XAVIER_CODE_GRAPH_DB_PATH", &shared);
        let repo = tmp.path().join("repo-a");
        assert_eq!(
            code_graph_db_path_for(&repo),
            repo.join(".xavier").join("code_graph.db")
        );
        assert_eq!(code_graph_db_path_for(Path::new(".")), shared);
        std::env::remove_var("XAVIER_CODE_GRAPH_DB_PATH");
    }

    #[test]
    fn test_codegraph_dump_path_for() {
        let ws = Path::new("/tmp/test-workspace");
        let path = codegraph_dump_path_for(ws);
        assert_eq!(path, ws.join(".xavier").join("codegraph.json"));
    }

    #[test]
    fn test_codegraph_dump_path_is_not_db_path() {
        let ws = Path::new("/tmp/test-workspace");
        assert_ne!(code_graph_db_path_for(ws), codegraph_dump_path_for(ws),);
    }
}
