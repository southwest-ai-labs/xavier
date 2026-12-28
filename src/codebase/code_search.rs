//! Shared code-search guard, limit clamping, mode validation, and per-repo graph resolution.

use crate::codebase::{connection_manager::ConnectionManager, repo_identity as ri};
use std::{path::PathBuf, sync::Arc};

pub fn clamp_code_search_limit(limit: usize) -> usize {
    limit.clamp(1, 100)
}
pub fn normalize_code_search_query(query: &str) -> Option<&str> {
    let t = query.trim();
    (!t.is_empty()).then_some(t)
}
pub fn guard_code_search(query: &str, limit: usize) -> (Option<&str>, usize) {
    (normalize_code_search_query(query), limit.clamp(1, 100))
}
pub fn parse_code_search_mode(raw: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "bm25" => Ok("bm25"),
        "fts" => Ok("fts"),
        "semantic" => Ok("semantic"),
        "hybrid" => Ok("hybrid"),
        o => Err(format!("Invalid search mode '{o}'")),
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedRepo {
    pub project_id: String,
    pub root: PathBuf,
    pub db_path: PathBuf,
    pub indexed_commit: String,
    pub head: String,
    pub stale: bool,
    pub project_id_mismatch: bool,
}

pub fn resolve_requested_repo(pid: Option<&str>, root: Option<&str>) -> Option<ResolvedRepo> {
    let abs = std::path::absolute(root.filter(|s| !s.trim().is_empty())?).ok()?;
    let root = abs.is_dir().then(|| ri::find_repo_root(&abs))??;
    let root = root.canonicalize().unwrap_or(root);
    let project_id = ri::derive_project_id(&root);
    let sup = pid.filter(|s| !s.trim().is_empty());
    sup.map(crate::codebase::validate_project_id)
        .transpose()
        .ok()?;
    let indexed_commit = ri::read_indexed_commit(&root);
    let head = ri::git_head(&root).unwrap_or_else(|| "unknown".into());
    let stale = indexed_commit != "unknown" && head != "unknown" && indexed_commit != head;
    Some(ResolvedRepo {
        project_id_mismatch: sup.is_some_and(|p| p != project_id),
        db_path: ri::code_graph_db_path_for_root(&root),
        project_id,
        root,
        indexed_commit,
        head,
        stale,
    })
}

pub enum RepoQueryResolution {
    Ready(ResolvedRepo, Arc<code_graph::query::QueryEngine>),
    Missing(Option<ResolvedRepo>, String),
    Empty(ResolvedRepo),
    Error(Option<ResolvedRepo>, String),
}

pub fn open_scoped_repo_query(pid: Option<&str>, root: Option<&str>) -> RepoQueryResolution {
    use RepoQueryResolution as R;
    let root_str = root.unwrap_or("").trim().to_string();
    if root_str.is_empty() {
        return R::Error(None, "repo.root is empty".into());
    }
    let Some(r) = resolve_requested_repo(pid, Some(&root_str)) else {
        return R::Missing(None, root_str);
    };
    if !r.db_path.exists() {
        return R::Missing(Some(r.clone()), r.root.to_string_lossy().into());
    }
    match ConnectionManager::global().get_code_graph_db(&r.db_path) {
        Err(e) => R::Error(Some(r), format!("Failed to open graph: {e}")),
        Ok(db) if db.stats().map(|s| s.total_symbols).unwrap_or(0) == 0 => R::Empty(r),
        Ok(db) => R::Ready(
            r,
            Arc::new(code_graph::query::QueryEngine::new(Arc::new(db))),
        ),
    }
}
