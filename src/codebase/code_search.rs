//! Shared code-search guard, limit clamping, mode validation, per-repo graph resolution,
//! and canonical code-search contract across HTTP `POST /code/search`, MCP `codegraph_explore`,
//! and CLI `xavier code find`.

use std::{path::PathBuf, sync::Arc};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::codebase::{
    connection_manager::ConnectionManager, repo_identity as ri, validate_project_id,
};
use crate::embedding::Embedder;

pub const DEFAULT_CODE_SEARCH_LIMIT: usize = 10;
pub const MIN_CODE_SEARCH_LIMIT: usize = 1;
pub const MAX_CODE_SEARCH_LIMIT: usize = 100;
pub const VALID_CODE_SEARCH_MODES: &[&str] = &["bm25", "fts", "semantic", "hybrid"];

const STALE_INDEX_AFTER_SECS: u64 = 24 * 60 * 60;

pub fn clamp_code_search_limit(limit: usize) -> usize {
    limit.clamp(MIN_CODE_SEARCH_LIMIT, MAX_CODE_SEARCH_LIMIT)
}
pub fn normalize_code_search_query(query: &str) -> Option<&str> {
    let t = query.trim();
    (!t.is_empty()).then_some(t)
}
pub fn guard_code_search(query: &str, limit: usize) -> (Option<&str>, usize) {
    (
        normalize_code_search_query(query),
        clamp_code_search_limit(limit),
    )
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
    sup.map(validate_project_id).transpose().ok()?;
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

/// Parse an optional JSON `limit` (default 10, clamped `1..=100`, rejects negative/non-integer).
pub fn parse_code_search_limit_json(value: Option<&Value>) -> Result<usize, String> {
    match value {
        None | Some(Value::Null) => Ok(DEFAULT_CODE_SEARCH_LIMIT),
        Some(v) => v
            .as_u64()
            .map(|n| clamp_code_search_limit(n as usize))
            .ok_or_else(|| "'limit' must be a non-negative integer".to_string()),
    }
}

/// Validated execution mode for code search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeSearchMode {
    Bm25,
    Fts,
    Semantic,
    Hybrid,
}

impl CodeSearchMode {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bm25" => Ok(Self::Bm25),
            "fts" => Ok(Self::Fts),
            "semantic" => Ok(Self::Semantic),
            "hybrid" => Ok(Self::Hybrid),
            other => Err(format!(
                "Invalid search mode '{other}'. Valid modes are: {}",
                VALID_CODE_SEARCH_MODES.join(", ")
            )),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Bm25 => "bm25",
            Self::Fts => "fts",
            Self::Semantic => "semantic",
            Self::Hybrid => "hybrid",
        }
    }
}

/// Normalized symbol representation shared across HTTP, MCP, and CLI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NormalizedCodeSymbol {
    pub id: Option<i64>,
    pub stable_id: Option<String>,
    pub path: String,
    pub symbol: String,
    pub symbol_type: String,
    pub language: String,
    pub line: u32,
    pub end_line: u32,
    pub signature: Option<String>,
    pub parent: Option<String>,
    pub complexity: Option<f32>,
}

impl From<code_graph::types::Symbol> for NormalizedCodeSymbol {
    fn from(s: code_graph::types::Symbol) -> Self {
        Self {
            id: s.id,
            stable_id: s.stable_id,
            path: s.file_path,
            symbol: s.name,
            symbol_type: format!("{:?}", s.kind),
            language: format!("{:?}", s.lang),
            line: s.start_line,
            end_line: s.end_line,
            signature: s.signature,
            parent: s.parent,
            complexity: s.complexity,
        }
    }
}

impl NormalizedCodeSymbol {
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// Canonical JSON plus backward-compatible `name` alias for `codegraph_explore`.
    pub fn to_mcp_compat_json(&self) -> Value {
        let mut obj = self.to_json();
        obj["name"] = json!(self.symbol);
        obj
    }
}

/// Optional XAV-01 repository scoping parameters for code search.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CodeSearchRepoScope {
    pub project_id: Option<String>,
    pub root: Option<String>,
    pub indexed_commit: Option<String>,
}

impl CodeSearchRepoScope {
    /// Parse an optional MCP `repo` argument (object or root path string).
    pub fn from_mcp_arg(value: Option<&Value>) -> Result<Option<Self>, String> {
        match value {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(root)) => Ok(Some(Self {
                root: Some(root.clone()),
                ..Default::default()
            })),
            Some(v @ Value::Object(_)) => serde_json::from_value(v.clone())
                .map(Some)
                .map_err(|e| format!("Invalid 'repo' object: {e}")),
            Some(_) => Err("'repo' must be an object or repository root path string".to_string()),
        }
    }
}

/// Metadata for a resolved per-repository CodeGraph index.
#[derive(Debug, Clone)]
pub struct ResolvedCodeSearchRepo {
    pub project_id: String,
    pub root: PathBuf,
    pub db_path: PathBuf,
    pub indexed_commit: String,
    pub head: String,
    pub stale: bool,
}

impl ResolvedCodeSearchRepo {
    pub fn to_json(&self) -> Value {
        let modified = std::fs::metadata(&self.db_path)
            .ok()
            .and_then(|m| m.modified().ok());
        let age = modified.and_then(|t| t.elapsed().ok()).map(|a| a.as_secs());
        let last_mod =
            modified.and_then(|t| jiff::Timestamp::try_from(t).ok().map(|s| s.to_string()));
        json!({
            "project_id": self.project_id,
            "root": self.root.to_string_lossy(),
            "indexed_commit": self.indexed_commit,
            "head": self.head,
            "stale": self.stale,
            "index": {
                "path": self.db_path.to_string_lossy(),
                "present": self.db_path.exists(),
                "last_modified": last_mod,
                "index_age_seconds": age,
                "stale": age.is_some_and(|secs| secs > STALE_INDEX_AFTER_SECS),
            },
        })
    }
}

/// Outcome of resolving an explicit XAV-01 repository scope (no global fallback).
pub enum RepoGraphResolution {
    Invalid(String),
    Missing {
        project_id: String,
        root: String,
        indexed_commit: String,
        warning: String,
        repo: Option<ResolvedCodeSearchRepo>,
    },
    Empty {
        repo: ResolvedCodeSearchRepo,
        warning: String,
    },
    Error {
        repo: ResolvedCodeSearchRepo,
        message: String,
    },
    Ready {
        repo: ResolvedCodeSearchRepo,
        query: Arc<code_graph::query::QueryEngine>,
    },
}

/// Resolve an explicit XAV-01 repository scope to its per-repo `QueryEngine`.
/// Never falls back to the shared workspace graph.
pub fn resolve_repo_graph(scope: &CodeSearchRepoScope) -> RepoGraphResolution {
    let raw_root = scope.root.as_deref().unwrap_or("").trim();
    if raw_root.is_empty() {
        return RepoGraphResolution::Invalid(
            "repo.root cannot be empty when repo scoping is specified".to_string(),
        );
    }
    if let Some(pid) = scope.project_id.as_deref().filter(|s| !s.trim().is_empty()) {
        if let Err(err) = validate_project_id(pid) {
            return RepoGraphResolution::Invalid(err.to_string());
        }
    }

    let Some(repo_root) = std::path::absolute(raw_root)
        .ok()
        .filter(|p| p.is_dir())
        .and_then(|p| ri::find_repo_root(&p))
    else {
        return RepoGraphResolution::Missing {
            project_id: scope.project_id.clone().unwrap_or_else(|| "unknown".into()),
            root: raw_root.to_string(),
            indexed_commit: scope
                .indexed_commit
                .clone()
                .unwrap_or_else(|| ri::UNKNOWN_COMMIT.into()),
            warning: format!(
                "No CodeGraph index found for '{raw_root}'. Run `xavier code scan .` in that repository."
            ),
            repo: None,
        };
    };

    let canonical = repo_root.canonicalize().unwrap_or(repo_root);
    let indexed_commit = ri::read_indexed_commit(&canonical);
    let head = ri::git_head(&canonical).unwrap_or_else(|| ri::UNKNOWN_COMMIT.to_string());
    let stale = indexed_commit != ri::UNKNOWN_COMMIT
        && head != ri::UNKNOWN_COMMIT
        && indexed_commit != head;
    let resolved = ResolvedCodeSearchRepo {
        project_id: ri::derive_project_id(&canonical),
        db_path: ri::code_graph_db_path_for_root(&canonical),
        root: canonical,
        indexed_commit,
        head,
        stale,
    };

    if !resolved.db_path.exists() {
        return RepoGraphResolution::Missing {
            project_id: resolved.project_id.clone(),
            root: resolved.root.to_string_lossy().into_owned(),
            indexed_commit: resolved.indexed_commit.clone(),
            warning: format!(
                "No CodeGraph index found for '{}' (missing {}). Run `xavier code scan .` in that repository.",
                resolved.root.display(),
                resolved.db_path.display()
            ),
            repo: Some(resolved),
        };
    }

    let repo_db = match ConnectionManager::global().get_code_graph_db(&resolved.db_path) {
        Ok(db) => db,
        Err(error) => {
            return RepoGraphResolution::Error {
                message: format!(
                    "Failed to open CodeGraph index for '{}': {error}",
                    resolved.root.display()
                ),
                repo: resolved,
            };
        }
    };

    if repo_db.stats().map(|s| s.total_symbols).unwrap_or(0) == 0 {
        return RepoGraphResolution::Empty {
            warning: format!(
                "CodeGraph index is empty for '{}' (total_symbols=0). Run `xavier code scan .` in that repository.",
                resolved.root.display()
            ),
            repo: resolved,
        };
    }

    RepoGraphResolution::Ready {
        repo: resolved,
        query: Arc::new(code_graph::query::QueryEngine::new(Arc::new(repo_db))),
    }
}

/// Bridge between Xavier's `Embedder` and `code_graph`'s `SymbolEmbedder`.
pub struct XavierSymbolEmbedder(Arc<dyn Embedder>);

impl XavierSymbolEmbedder {
    pub fn new(embedder: Arc<dyn Embedder>) -> Self {
        Self(embedder)
    }
}

#[async_trait::async_trait]
impl code_graph::types::SymbolEmbedder for XavierSymbolEmbedder {
    async fn embed(&self, text: &str) -> Result<Vec<f32>, code_graph::GraphError> {
        self.0
            .encode(text)
            .await
            .map_err(|e| code_graph::GraphError::Database(e.to_string()))
    }
}

/// Outcome of executing a canonical code search.
#[derive(Debug, Clone)]
pub struct CodeSearchOutcome {
    pub symbols: Vec<NormalizedCodeSymbol>,
    pub requested_mode: CodeSearchMode,
    pub effective_mode: CodeSearchMode,
    pub query_time_ms: u64,
    pub degraded_reason: Option<&'static str>,
    pub warning: Option<String>,
}

fn build_outcome(
    res: code_graph::types::QueryResult,
    requested_mode: CodeSearchMode,
    effective_mode: CodeSearchMode,
    warning: Option<String>,
) -> CodeSearchOutcome {
    CodeSearchOutcome {
        symbols: res.symbols.into_iter().map(Into::into).collect(),
        requested_mode,
        effective_mode,
        query_time_ms: res.query_time_ms,
        degraded_reason: warning.is_some().then_some("embedder_unavailable"),
        warning,
    }
}

/// Execute code search using the shared canonical contract.
/// Degrades `semantic`/`hybrid` predictably to `bm25` when no active embedder is available.
pub async fn execute_code_search(
    query_engine: &code_graph::query::QueryEngine,
    query: &str,
    mode: CodeSearchMode,
    limit: usize,
    embedder: Option<Arc<dyn Embedder>>,
) -> Result<CodeSearchOutcome, code_graph::GraphError> {
    let limit = clamp_code_search_limit(limit);
    if matches!(mode, CodeSearchMode::Bm25 | CodeSearchMode::Fts) {
        return Ok(build_outcome(
            query_engine.search(query, limit)?,
            mode,
            mode,
            None,
        ));
    }

    let degrade = |warning: String| -> Result<CodeSearchOutcome, code_graph::GraphError> {
        Ok(build_outcome(
            query_engine.search(query, limit)?,
            mode,
            CodeSearchMode::Bm25,
            Some(warning),
        ))
    };

    let Some(active) = embedder.filter(|e| e.dimension() > 0) else {
        return degrade(format!(
            "Embedder unavailable; degraded from {} to bm25 lexical search.",
            mode.as_str()
        ));
    };

    let sym_embedder = XavierSymbolEmbedder::new(active);
    let result = match mode {
        CodeSearchMode::Semantic => {
            query_engine
                .semantic_search(query, &sym_embedder, limit)
                .await
        }
        CodeSearchMode::Hybrid => {
            query_engine
                .hybrid_search(query, &sym_embedder, limit)
                .await
        }
        CodeSearchMode::Bm25 | CodeSearchMode::Fts => unreachable!(),
    };

    match result {
        Ok(res) => Ok(build_outcome(res, mode, mode, None)),
        Err(_) => degrade(format!(
            "Embedder failed during {} search; degraded to bm25 lexical search.",
            mode.as_str()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embedding::NoopEmbedder;

    #[test]
    fn mode_and_limit_validation_enforce_contract() {
        for (raw, expected) in [
            ("bm25", CodeSearchMode::Bm25),
            ("FTS", CodeSearchMode::Fts),
            (" Semantic ", CodeSearchMode::Semantic),
            ("hybrid", CodeSearchMode::Hybrid),
        ] {
            assert_eq!(CodeSearchMode::parse(raw).unwrap(), expected);
        }
        let err = CodeSearchMode::parse("fuzzy_magic").unwrap_err();
        assert!(
            VALID_CODE_SEARCH_MODES.iter().all(|m| err.contains(m)),
            "{err}"
        );

        for (input, expected) in [
            (None, 10),
            (Some(Value::Null), 10),
            (Some(json!(0)), 1),
            (Some(json!(250)), 100),
            (Some(json!(25)), 25),
        ] {
            assert_eq!(parse_code_search_limit_json(input.as_ref()), Ok(expected));
        }
        for bad in [json!(-1), json!("10"), json!(1.5)] {
            assert!(parse_code_search_limit_json(Some(&bad)).is_err());
        }
    }

    #[test]
    fn repo_scope_rejects_invalid_and_reports_missing() {
        let bad_pid = CodeSearchRepoScope {
            project_id: Some("../escape".into()),
            root: Some("/tmp".into()),
            ..Default::default()
        };
        assert!(matches!(
            resolve_repo_graph(&CodeSearchRepoScope::default()),
            RepoGraphResolution::Invalid(_)
        ));
        assert!(matches!(
            resolve_repo_graph(&bad_pid),
            RepoGraphResolution::Invalid(_)
        ));
        let miss = CodeSearchRepoScope {
            root: Some("/nonexistent/xavier-repo-scope".into()),
            ..Default::default()
        };
        assert!(matches!(
            resolve_repo_graph(&miss),
            RepoGraphResolution::Missing { repo: None, .. }
        ));
    }

    #[tokio::test]
    async fn execute_degrades_when_embedder_disabled() {
        let db = Arc::new(code_graph::db::CodeGraphDB::in_memory().unwrap());
        let sym = code_graph::types::Symbol {
            name: "validate_session_token".into(),
            kind: code_graph::types::SymbolKind::Function,
            lang: code_graph::types::Language::Rust,
            file_path: "src/auth.rs".into(),
            start_line: 10,
            end_line: 20,
            ..Default::default()
        };
        db.insert_symbol(&sym).unwrap();
        let engine = code_graph::query::QueryEngine::new(db);
        let noop: Option<Arc<dyn Embedder>> = Some(Arc::new(NoopEmbedder));

        for req in [CodeSearchMode::Hybrid, CodeSearchMode::Semantic] {
            let out = execute_code_search(&engine, &sym.name, req, 10, noop.clone())
                .await
                .unwrap();
            assert_eq!(out.requested_mode, req);
            assert_eq!(out.effective_mode, CodeSearchMode::Bm25);
            assert_eq!(out.degraded_reason, Some("embedder_unavailable"));
            assert_eq!(out.symbols.len(), 1);
            assert_eq!(out.symbols[0].to_mcp_compat_json()["name"], sym.name);
        }
    }
}
