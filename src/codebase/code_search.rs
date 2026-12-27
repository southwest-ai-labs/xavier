//! Shared canonical code-search contract across HTTP `POST /code/search`,
//! MCP `codegraph_explore`, and CLI `xavier code find`.
//!
//! Enforces consistent defaults (`limit = 10`, clamped to `1..=100`),
//! strict mode validation (`bm25`, `fts`, `semantic`, `hybrid`),
//! XAV-01 per-repository graph resolution with no silent global fallback,
//! predictable degradation when no active embedder is configured,
//! and normalized symbol result fields.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::codebase::connection_manager::ConnectionManager;
use crate::codebase::repo_identity::{
    code_graph_db_path_for_root, derive_project_id, find_repo_root, git_head, read_indexed_commit,
    UNKNOWN_COMMIT,
};
use crate::codebase::validate_project_id;
use crate::embedding::Embedder;

/// Canonical default result limit across HTTP, MCP, and CLI code search.
pub const DEFAULT_CODE_SEARCH_LIMIT: usize = 10;
/// Minimum clamped result limit.
pub const MIN_CODE_SEARCH_LIMIT: usize = 1;
/// Maximum clamped result limit.
pub const MAX_CODE_SEARCH_LIMIT: usize = 100;

/// Validated search modes accepted by the shared code-search contract.
pub const VALID_CODE_SEARCH_MODES: &[&str] = &["bm25", "fts", "semantic", "hybrid"];

/// An on-disk index older than this is reported as stale.
const STALE_INDEX_AFTER_SECS: u64 = 24 * 60 * 60;

/// Clamp any requested code-search limit to `1..=100`.
pub fn clamp_code_search_limit(limit: usize) -> usize {
    limit.clamp(MIN_CODE_SEARCH_LIMIT, MAX_CODE_SEARCH_LIMIT)
}

/// Parse an optional JSON `limit` parameter, defaulting to 10, rejecting
/// negative or non-integer values, and clamping valid integers to `1..=100`.
pub fn parse_code_search_limit_json(value: Option<&Value>) -> Result<usize, String> {
    match value {
        None | Some(Value::Null) => Ok(DEFAULT_CODE_SEARCH_LIMIT),
        Some(v) => {
            let n = v
                .as_u64()
                .ok_or_else(|| "'limit' must be a non-negative integer".to_string())?;
            Ok(clamp_code_search_limit(n as usize))
        }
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
    /// Strictly validate a mode string against `bm25`, `fts`, `semantic`, and `hybrid`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bm25" => Ok(Self::Bm25),
            "fts" => Ok(Self::Fts),
            "semantic" => Ok(Self::Semantic),
            "hybrid" => Ok(Self::Hybrid),
            other => Err(format!(
                "Invalid search mode '{}'. Valid modes are: {}",
                other,
                VALID_CODE_SEARCH_MODES.join(", ")
            )),
        }
    }

    /// Canonical lowercase string label for this mode.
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
    fn from(symbol: code_graph::types::Symbol) -> Self {
        Self {
            id: symbol.id,
            stable_id: symbol.stable_id,
            path: symbol.file_path,
            symbol: symbol.name,
            symbol_type: format!("{:?}", symbol.kind),
            language: format!("{:?}", symbol.lang),
            line: symbol.start_line,
            end_line: symbol.end_line,
            signature: symbol.signature,
            parent: symbol.parent,
            complexity: symbol.complexity,
        }
    }
}

impl NormalizedCodeSymbol {
    /// Render as canonical JSON object with the 11 normalized fields.
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "stable_id": self.stable_id,
            "path": self.path,
            "symbol": self.symbol,
            "symbol_type": self.symbol_type,
            "language": self.language,
            "line": self.line,
            "end_line": self.end_line,
            "signature": self.signature,
            "parent": self.parent,
            "complexity": self.complexity,
        })
    }

    /// Render as JSON object preserving backward-compatible `name` alias for
    /// existing `codegraph_explore` callers while exposing all normalized fields.
    pub fn to_mcp_compat_json(&self) -> Value {
        json!({
            "id": self.id,
            "stable_id": self.stable_id,
            "path": self.path,
            "symbol": self.symbol,
            "name": self.symbol,
            "symbol_type": self.symbol_type,
            "language": self.language,
            "line": self.line,
            "end_line": self.end_line,
            "signature": self.signature,
            "parent": self.parent,
            "complexity": self.complexity,
        })
    }
}

/// Optional XAV-01 repository scoping parameters for code search.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CodeSearchRepoScope {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub root: Option<String>,
    #[serde(default)]
    pub indexed_commit: Option<String>,
}

impl CodeSearchRepoScope {
    /// Parse an optional MCP `repo` argument (either an object matching
    /// `RepoIdentityPayload` or a string path treated as `root`).
    pub fn from_mcp_arg(value: Option<&Value>) -> Result<Option<Self>, String> {
        match value {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(root)) => Ok(Some(Self {
                project_id: None,
                root: Some(root.clone()),
                indexed_commit: None,
            })),
            Some(Value::Object(map)) => {
                let get_opt_str = |key: &str| -> Result<Option<String>, String> {
                    match map.get(key) {
                        None | Some(Value::Null) => Ok(None),
                        Some(Value::String(s)) => Ok(Some(s.clone())),
                        Some(_) => Err(format!("'repo.{key}' must be a string")),
                    }
                };
                Ok(Some(Self {
                    project_id: get_opt_str("project_id")?,
                    root: get_opt_str("root")?,
                    indexed_commit: get_opt_str("indexed_commit")?,
                }))
            }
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
    /// Canonical JSON echo object for per-repo responses.
    pub fn to_json(&self) -> Value {
        json!({
            "project_id": self.project_id,
            "root": self.root.to_string_lossy(),
            "indexed_commit": self.indexed_commit,
            "head": self.head,
            "stale": self.stale,
            "index": index_freshness_json(&self.db_path),
        })
    }
}

/// Outcome of resolving an explicit XAV-01 repository scope (no fallback to global graph).
pub enum RepoGraphResolution {
    /// Scope parameters were malformed (empty `root` or invalid `project_id`).
    Invalid(String),
    /// Repository directory or `<root>/.xavier/code_graph.db` does not exist.
    Missing {
        project_id: String,
        root: String,
        indexed_commit: String,
        warning: String,
        repo: Option<ResolvedCodeSearchRepo>,
    },
    /// Database opened successfully but contains zero indexed symbols.
    Empty {
        repo: ResolvedCodeSearchRepo,
        warning: String,
    },
    /// Database exists but could not be opened.
    Error {
        repo: ResolvedCodeSearchRepo,
        message: String,
    },
    /// Per-repository graph is ready to query.
    Ready {
        repo: ResolvedCodeSearchRepo,
        query: Arc<code_graph::query::QueryEngine>,
    },
}

fn index_freshness_json(db_path: &Path) -> Value {
    let modified = std::fs::metadata(db_path)
        .ok()
        .and_then(|meta| meta.modified().ok());
    let age_seconds = modified
        .and_then(|time| time.elapsed().ok())
        .map(|age| age.as_secs());
    json!({
        "path": db_path.to_string_lossy(),
        "present": db_path.exists(),
        "last_modified": modified
            .and_then(|time| jiff::Timestamp::try_from(time).ok().map(|ts| ts.to_string())),
        "index_age_seconds": age_seconds,
        "stale": age_seconds.is_some_and(|secs| secs > STALE_INDEX_AFTER_SECS),
    })
}

/// Resolve an explicit XAV-01 repository scope to its per-repo `QueryEngine`.
///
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

    let Ok(abs) = std::path::absolute(raw_root) else {
        return RepoGraphResolution::Missing {
            project_id: scope
                .project_id
                .clone()
                .unwrap_or_else(|| "unknown".to_string()),
            root: raw_root.to_string(),
            indexed_commit: scope
                .indexed_commit
                .clone()
                .unwrap_or_else(|| UNKNOWN_COMMIT.to_string()),
            warning: format!(
                "No CodeGraph index found for '{}'. Run `xavier code scan .` in that repository.",
                raw_root
            ),
            repo: None,
        };
    };

    if !abs.is_dir() {
        return RepoGraphResolution::Missing {
            project_id: scope
                .project_id
                .clone()
                .unwrap_or_else(|| "unknown".to_string()),
            root: raw_root.to_string(),
            indexed_commit: scope
                .indexed_commit
                .clone()
                .unwrap_or_else(|| UNKNOWN_COMMIT.to_string()),
            warning: format!(
                "No CodeGraph index found for '{}'. Run `xavier code scan .` in that repository.",
                raw_root
            ),
            repo: None,
        };
    }

    let Some(repo_root) = find_repo_root(&abs) else {
        return RepoGraphResolution::Missing {
            project_id: scope
                .project_id
                .clone()
                .unwrap_or_else(|| "unknown".to_string()),
            root: raw_root.to_string(),
            indexed_commit: scope
                .indexed_commit
                .clone()
                .unwrap_or_else(|| UNKNOWN_COMMIT.to_string()),
            warning: format!(
                "No CodeGraph index found for '{}'. Run `xavier code scan .` in that repository.",
                raw_root
            ),
            repo: None,
        };
    };

    let canonical = repo_root.canonicalize().unwrap_or(repo_root);
    let project_id = derive_project_id(&canonical);
    let indexed_commit = read_indexed_commit(&canonical);
    let head = git_head(&canonical).unwrap_or_else(|| UNKNOWN_COMMIT.to_string());
    let stale =
        indexed_commit != UNKNOWN_COMMIT && head != UNKNOWN_COMMIT && indexed_commit != head;
    let db_path = code_graph_db_path_for_root(&canonical);

    let resolved = ResolvedCodeSearchRepo {
        project_id,
        root: canonical,
        db_path,
        indexed_commit,
        head,
        stale,
    };

    if !resolved.db_path.exists() {
        let warning = format!(
            "No CodeGraph index found for '{}' (missing {}). Run `xavier code scan .` in that repository.",
            resolved.root.display(),
            resolved.db_path.display()
        );
        return RepoGraphResolution::Missing {
            project_id: resolved.project_id.clone(),
            root: resolved.root.to_string_lossy().into_owned(),
            indexed_commit: resolved.indexed_commit.clone(),
            warning,
            repo: Some(resolved),
        };
    }

    let repo_db = match ConnectionManager::global().get_code_graph_db(&resolved.db_path) {
        Ok(db) => db,
        Err(error) => {
            let message = format!(
                "Failed to open CodeGraph index for '{}': {}",
                resolved.root.display(),
                error
            );
            return RepoGraphResolution::Error {
                repo: resolved,
                message,
            };
        }
    };

    if repo_db.stats().map(|s| s.total_symbols).unwrap_or(0) == 0 {
        let warning = format!(
            "CodeGraph index is empty for '{}' (total_symbols=0). Run `xavier code scan .` in that repository.",
            resolved.root.display()
        );
        return RepoGraphResolution::Empty {
            repo: resolved,
            warning,
        };
    }

    let query = Arc::new(code_graph::query::QueryEngine::new(Arc::new(repo_db)));
    RepoGraphResolution::Ready {
        repo: resolved,
        query,
    }
}

/// Bridge between Xavier's `Embedder` and `code_graph`'s `SymbolEmbedder`.
pub struct XavierSymbolEmbedder {
    embedder: Arc<dyn Embedder>,
}

impl XavierSymbolEmbedder {
    pub fn new(embedder: Arc<dyn Embedder>) -> Self {
        Self { embedder }
    }
}

#[async_trait::async_trait]
impl code_graph::types::SymbolEmbedder for XavierSymbolEmbedder {
    async fn embed(&self, text: &str) -> Result<Vec<f32>, code_graph::GraphError> {
        self.embedder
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

/// Execute code search using the shared canonical contract.
///
/// When `semantic` or `hybrid` mode is requested without an active embedder
/// (such as `XAVIER_EMBEDDER=disabled` or `NoopEmbedder` with `dimension() == 0`),
/// degrades predictably to `bm25` lexical search and reports `effective_mode = Bm25`
/// with `degraded_reason = Some("embedder_unavailable")`.
pub async fn execute_code_search(
    query_engine: &code_graph::query::QueryEngine,
    query: &str,
    mode: CodeSearchMode,
    limit: usize,
    embedder: Option<Arc<dyn Embedder>>,
) -> Result<CodeSearchOutcome, code_graph::GraphError> {
    let limit = clamp_code_search_limit(limit);

    match mode {
        CodeSearchMode::Bm25 | CodeSearchMode::Fts => {
            let res = query_engine.search(query, limit)?;
            Ok(CodeSearchOutcome {
                symbols: res
                    .symbols
                    .into_iter()
                    .map(NormalizedCodeSymbol::from)
                    .collect(),
                requested_mode: mode,
                effective_mode: mode,
                query_time_ms: res.query_time_ms,
                degraded_reason: None,
                warning: None,
            })
        }
        CodeSearchMode::Semantic | CodeSearchMode::Hybrid => {
            let active_embedder = embedder.filter(|e| e.dimension() > 0);
            let Some(active_embedder) = active_embedder else {
                let res = query_engine.search(query, limit)?;
                return Ok(CodeSearchOutcome {
                    symbols: res
                        .symbols
                        .into_iter()
                        .map(NormalizedCodeSymbol::from)
                        .collect(),
                    requested_mode: mode,
                    effective_mode: CodeSearchMode::Bm25,
                    query_time_ms: res.query_time_ms,
                    degraded_reason: Some("embedder_unavailable"),
                    warning: Some(format!(
                        "Embedder unavailable; degraded from {} to bm25 lexical search.",
                        mode.as_str()
                    )),
                });
            };

            let symbol_embedder = XavierSymbolEmbedder::new(active_embedder);
            let search_result = match mode {
                CodeSearchMode::Semantic => {
                    query_engine
                        .semantic_search(query, &symbol_embedder, limit)
                        .await
                }
                CodeSearchMode::Hybrid => {
                    query_engine
                        .hybrid_search(query, &symbol_embedder, limit)
                        .await
                }
                CodeSearchMode::Bm25 | CodeSearchMode::Fts => unreachable!(),
            };

            match search_result {
                Ok(res) => Ok(CodeSearchOutcome {
                    symbols: res
                        .symbols
                        .into_iter()
                        .map(NormalizedCodeSymbol::from)
                        .collect(),
                    requested_mode: mode,
                    effective_mode: mode,
                    query_time_ms: res.query_time_ms,
                    degraded_reason: None,
                    warning: None,
                }),
                Err(_) => {
                    let res = query_engine.search(query, limit)?;
                    Ok(CodeSearchOutcome {
                        symbols: res
                            .symbols
                            .into_iter()
                            .map(NormalizedCodeSymbol::from)
                            .collect(),
                        requested_mode: mode,
                        effective_mode: CodeSearchMode::Bm25,
                        query_time_ms: res.query_time_ms,
                        degraded_reason: Some("embedder_unavailable"),
                        warning: Some(format!(
                            "Embedder failed during {} search; degraded to bm25 lexical search.",
                            mode.as_str()
                        )),
                    })
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embedding::NoopEmbedder;

    #[test]
    fn mode_validation_accepts_known_and_rejects_unknown() {
        assert_eq!(CodeSearchMode::parse("bm25").unwrap(), CodeSearchMode::Bm25);
        assert_eq!(CodeSearchMode::parse("FTS").unwrap(), CodeSearchMode::Fts);
        assert_eq!(
            CodeSearchMode::parse(" Semantic ").unwrap(),
            CodeSearchMode::Semantic
        );
        assert_eq!(
            CodeSearchMode::parse("hybrid").unwrap(),
            CodeSearchMode::Hybrid
        );

        let err = CodeSearchMode::parse("fuzzy_magic").unwrap_err();
        assert!(err.contains("bm25"), "{err}");
        assert!(err.contains("fts"), "{err}");
        assert!(err.contains("semantic"), "{err}");
        assert!(err.contains("hybrid"), "{err}");
    }

    #[test]
    fn limit_parsing_defaults_clamps_and_rejects_invalid() {
        assert_eq!(parse_code_search_limit_json(None).unwrap(), 10);
        assert_eq!(
            parse_code_search_limit_json(Some(&Value::Null)).unwrap(),
            10
        );
        assert_eq!(parse_code_search_limit_json(Some(&json!(0))).unwrap(), 1);
        assert_eq!(
            parse_code_search_limit_json(Some(&json!(250))).unwrap(),
            100
        );
        assert_eq!(parse_code_search_limit_json(Some(&json!(25))).unwrap(), 25);

        assert!(parse_code_search_limit_json(Some(&json!(-1)))
            .unwrap_err()
            .contains("non-negative integer"));
        assert!(parse_code_search_limit_json(Some(&json!("10")))
            .unwrap_err()
            .contains("non-negative integer"));
        assert!(parse_code_search_limit_json(Some(&json!(1.5)))
            .unwrap_err()
            .contains("non-negative integer"));
    }

    #[tokio::test]
    async fn execute_degrades_predictably_when_embedder_disabled() {
        let db = Arc::new(code_graph::db::CodeGraphDB::in_memory().unwrap());
        db.insert_symbol(&code_graph::types::Symbol {
            name: "validate_session_token".to_string(),
            kind: code_graph::types::SymbolKind::Function,
            lang: code_graph::types::Language::Rust,
            file_path: "src/auth.rs".to_string(),
            start_line: 10,
            end_line: 20,
            ..Default::default()
        })
        .unwrap();
        let engine = code_graph::query::QueryEngine::new(db);

        for requested in [CodeSearchMode::Hybrid, CodeSearchMode::Semantic] {
            let outcome = execute_code_search(
                &engine,
                "validate_session_token",
                requested,
                10,
                Some(Arc::new(NoopEmbedder)),
            )
            .await
            .unwrap();
            assert_eq!(outcome.requested_mode, requested);
            assert_eq!(outcome.effective_mode, CodeSearchMode::Bm25);
            assert_eq!(outcome.degraded_reason, Some("embedder_unavailable"));
            assert_eq!(outcome.symbols.len(), 1);
            assert_eq!(outcome.symbols[0].symbol, "validate_session_token");
            assert_eq!(outcome.symbols[0].path, "src/auth.rs");
            assert_eq!(outcome.symbols[0].line, 10);
            assert_eq!(outcome.symbols[0].end_line, 20);
        }
    }
}
