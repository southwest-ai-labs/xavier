//! Shared code-search guard, limit clamping, mode validation, and per-repo graph resolution.

use crate::codebase::connection_manager::ConnectionManager;
use crate::codebase::repo_identity;
use std::path::PathBuf;
use std::sync::Arc;

pub const MIN_CODE_SEARCH_LIMIT: usize = 1;
pub const MAX_CODE_SEARCH_LIMIT: usize = 100;

/// Validated query and clamped limit (`1..=100`) for code search entrypoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodeSearchGuard<'a> {
    pub query: Option<&'a str>,
    pub limit: usize,
}

pub fn clamp_code_search_limit(limit: usize) -> usize {
    limit.clamp(MIN_CODE_SEARCH_LIMIT, MAX_CODE_SEARCH_LIMIT)
}

pub fn normalize_code_search_query(query: &str) -> Option<&str> {
    let trimmed = query.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

pub fn guard_code_search(query: &str, limit: usize) -> CodeSearchGuard<'_> {
    CodeSearchGuard {
        query: normalize_code_search_query(query),
        limit: clamp_code_search_limit(limit),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeSearchMode {
    Bm25,
    Fts,
    Semantic,
    Hybrid,
}

impl CodeSearchMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bm25 => "bm25",
            Self::Fts => "fts",
            Self::Semantic => "semantic",
            Self::Hybrid => "hybrid",
        }
    }
}

pub fn parse_code_search_mode(raw: &str) -> Result<CodeSearchMode, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "bm25" => Ok(CodeSearchMode::Bm25),
        "fts" => Ok(CodeSearchMode::Fts),
        "semantic" => Ok(CodeSearchMode::Semantic),
        "hybrid" => Ok(CodeSearchMode::Hybrid),
        other => Err(format!(
            "Invalid search mode '{other}': expected one of bm25, fts, semantic, hybrid"
        )),
    }
}

/// Server-side resolution of a requested repository's CodeGraph index.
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

/// Resolve a requested repository to its on-disk `<root>/.xavier/code_graph.db`.
pub fn resolve_requested_repo(
    project_id: Option<&str>,
    root: Option<&str>,
) -> Option<ResolvedRepo> {
    let raw = root.filter(|s| !s.trim().is_empty())?;
    let abs = std::path::absolute(raw).ok()?;
    if !abs.is_dir() {
        return None;
    }
    let repo_root = repo_identity::find_repo_root(&abs)?;
    let canonical = repo_root.canonicalize().unwrap_or(repo_root);
    let derived = repo_identity::derive_project_id(&canonical);
    let supplied = project_id.filter(|s| !s.trim().is_empty());
    if let Some(pid) = supplied {
        crate::codebase::validate_project_id(pid).ok()?;
    }
    let indexed_commit = repo_identity::read_indexed_commit(&canonical);
    let head = repo_identity::git_head(&canonical).unwrap_or_else(|| "unknown".to_string());
    let stale = indexed_commit != "unknown" && head != "unknown" && indexed_commit != head;
    Some(ResolvedRepo {
        project_id: derived.clone(),
        root: canonical.clone(),
        db_path: repo_identity::code_graph_db_path_for_root(&canonical),
        indexed_commit,
        head,
        stale,
        project_id_mismatch: supplied.is_some_and(|pid| pid != derived),
    })
}

pub enum RepoQueryResolution {
    Ready {
        resolved: ResolvedRepo,
        query: Arc<code_graph::query::QueryEngine>,
    },
    Missing {
        resolved: Option<ResolvedRepo>,
        root: String,
    },
    Empty {
        resolved: ResolvedRepo,
    },
    Error {
        resolved: Option<ResolvedRepo>,
        message: String,
    },
}

/// Open the per-repo `QueryEngine` for an explicit `(project_id, root)` scope.
pub fn open_scoped_repo_query(project_id: Option<&str>, root: Option<&str>) -> RepoQueryResolution {
    let root_str = root.unwrap_or("").trim().to_string();
    if root_str.is_empty() {
        return RepoQueryResolution::Error {
            resolved: None,
            message: "repo.root is empty".to_string(),
        };
    }
    let Some(r) = resolve_requested_repo(project_id, Some(&root_str)) else {
        return RepoQueryResolution::Missing {
            resolved: None,
            root: root_str,
        };
    };
    if !r.db_path.exists() {
        return RepoQueryResolution::Missing {
            root: r.root.to_string_lossy().into_owned(),
            resolved: Some(r),
        };
    }
    let db = match ConnectionManager::global().get_code_graph_db(&r.db_path) {
        Ok(db) => db,
        Err(err) => {
            let message = format!(
                "Failed to open code graph for '{}': {}",
                r.root.display(),
                err
            );
            return RepoQueryResolution::Error {
                resolved: Some(r),
                message,
            };
        }
    };
    if db.stats().map(|s| s.total_symbols).unwrap_or(0) == 0 {
        return RepoQueryResolution::Empty { resolved: r };
    }
    RepoQueryResolution::Ready {
        resolved: r,
        query: Arc::new(code_graph::query::QueryEngine::new(Arc::new(db))),
    }
}
