//! MCP transports — stdio and HTTP+SSE entry points.
//!
//! Both transports share a single [`build_mcp_state`] that initializes the
//! memory store, builds the shared application state, and authenticates the
//! MCP workspace. The actual JSON-RPC dispatch lives in
//! [`xavier::server::mcp::session::dispatch_mcp_value`], so both transports
//! expose identical protocol behavior with no duplicated logic.

use anyhow::Result;
use std::sync::Arc;
use xavier::app::security_service::SecurityService;
use xavier::server::mcp::transport::start_mcp_http_server;
use xavier::server::mcp_stdio::run_stdio_loop;
use xavier::workspace::{WorkspaceConfig, WorkspaceRegistry, WorkspaceState};
use xavier::AppState;

use crate::cli::codegraph_sync::find_git_root;
use crate::cli::config::resolve_http_bind_host;

/// Default port for the MCP HTTP+SSE server.
pub const DEFAULT_MCP_PORT: u16 = 8100;

/// Persistent CodeGraph DB the MCP process should open for `cwd` (XAV-01).
///
/// The graph is anchored in the repository the process runs in:
/// `<cwd>/.xavier/code_graph.db`, else `<git root>/.xavier/code_graph.db`.
/// `XAVIER_CODE_GRAPH_DB_PATH` is honoured only outside any repository
/// (server/container installs). There is no fallback to the shared
/// `<data dir>/code_graph.db`: it is not tied to this repo and would answer
/// with another repo's symbols. `None` means this workspace is not indexed.
fn resolve_mcp_code_db(
    cwd: &std::path::Path,
    env_override: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    resolve_code_db_in(cwd, find_git_root(cwd).as_deref(), env_override)
}

fn resolve_code_db_in(
    cwd: &std::path::Path,
    git_root: Option<&std::path::Path>,
    env_override: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    let local = cwd.join(".xavier").join("code_graph.db");
    if local.exists() {
        return Some(local);
    }
    match git_root {
        Some(root) => {
            let repo_db = root.join(".xavier").join("code_graph.db");
            repo_db.exists().then_some(repo_db)
        }
        None => env_override.filter(|p| p.exists()).map(|p| p.to_path_buf()),
    }
}

/// Set to `0`, `false` or `off` to stop `xavier mcp` from indexing its repository.
const MCP_AUTOSYNC_ENV: &str = "XAVIER_MCP_CODEGRAPH_SYNC";

/// How often `xavier mcp` compares the indexed commit with git HEAD.
const MCP_AUTOSYNC_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// Repository that `xavier mcp` indexes on its own: the one it was started in.
/// A repository rooted at the home directory or at a filesystem root is not a
/// project, and indexing it would walk the whole disk.
fn autosync_root(
    cwd: &std::path::Path,
    home: Option<&std::path::Path>,
    setting: Option<&str>,
) -> Option<std::path::PathBuf> {
    if setting.is_some_and(|v| {
        ["0", "false", "off", "no"].contains(&v.trim().to_ascii_lowercase().as_str())
    }) {
        return None;
    }
    let canonical = |p: &std::path::Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    // Returned as found: git rejects the `\\?\` form `canonicalize` gives on Windows.
    let root = find_git_root(cwd)?;
    let is_home = home.is_some_and(|h| canonical(h).starts_with(canonical(&root)));
    (!is_home).then_some(root)
}

/// Create `<root>/.xavier/code_graph.db`. A `.xavier` directory created here
/// ignores its own generated files, so the repository stays clean.
fn prepare_repo_graph(root: &std::path::Path) -> Result<std::path::PathBuf> {
    let db_path = xavier::codebase::repo_identity::code_graph_db_path_for_root(root);
    let dir = root.join(".xavier");
    if !dir.exists() {
        std::fs::create_dir_all(&dir)?;
        std::fs::write(
            dir.join(".gitignore"),
            ".gitignore\ncode_graph.db*\ncodegraph.json\ncodegraph-sync*\n",
        )?;
    }
    code_graph::db::CodeGraphDB::new(&db_path)?;
    Ok(db_path)
}

/// Build the shared MCP application state and authenticated workspace.
///
/// Used by both the stdio and HTTP+SSE transports so they share identical
/// initialization and core wiring (memory store, security service, workspace).
///
/// `autosync_root` is the repository this process will keep indexed: its graph
/// file is created when missing, so the tools read it as it fills up.
pub async fn build_mcp_state(
    autosync_root: Option<&std::path::Path>,
) -> Result<(AppState, xavier::workspace::WorkspaceContext)> {
    let workspace_id = crate::cli::utils::resolve_active_workspace();

    // Build the shared application state so the unified MCP dispatcher has
    // everything it needs (security service, workspace registry, etc.).
    let security_service = Arc::new(SecurityService::new());
    let workspace_registry = Arc::new(WorkspaceRegistry::new());

    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));

    let env_code_db = std::env::var("XAVIER_CODE_GRAPH_DB_PATH")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from);
    let found_code_db_path = resolve_mcp_code_db(&cwd, env_code_db.as_deref()).or_else(|| {
        let root = autosync_root?;
        prepare_repo_graph(root)
            .inspect_err(|e| tracing::warn!("cannot create the CodeGraph DB: {e:#}"))
            .ok()
    });

    let code_db = if let Some(ref code_db_path) = found_code_db_path {
        match code_graph::db::CodeGraphDB::new(code_db_path) {
            Ok(db) => {
                tracing::info!(
                    "MCP loaded persistent CodeGraphDB from {}",
                    code_db_path.display()
                );
                Arc::new(db)
            }
            Err(e) => {
                tracing::warn!(
                    "Failed to open persistent CodeGraphDB at {}, falling back to in_memory: {}",
                    code_db_path.display(),
                    e
                );
                Arc::new(code_graph::db::CodeGraphDB::in_memory()?)
            }
        }
    } else {
        let expected = find_git_root(&cwd)
            .unwrap_or_else(|| cwd.clone())
            .join(".xavier")
            .join("code_graph.db");
        tracing::warn!(
            path = %expected.display(),
            "No persistent CodeGraphDB for this workspace (expected {}); CodeGraph MCP tools will report a degraded, empty graph. Run 'xavier code scan .' to index this workspace",
            expected.display()
        );
        Arc::new(code_graph::db::CodeGraphDB::in_memory()?)
    };
    let code_indexer = Arc::new(code_graph::indexer::Indexer::new(Arc::clone(&code_db)));
    let code_query = Arc::new(code_graph::query::QueryEngine::new(Arc::clone(&code_db)));

    let state = AppState {
        workspace_registry: Arc::clone(&workspace_registry),
        code_indexer: Arc::clone(&code_indexer),
        code_query,
        code_db,
        indexer: xavier::memory::file_indexer::FileIndexer::new(
            xavier::memory::file_indexer::FileIndexerConfig::default(),
            Some(code_indexer.clone()),
        ),
        agent_indexer: xavier::memory::agent_indexer::AgentIndexer::new(
            xavier::memory::file_indexer::FileIndexer::new(
                xavier::memory::file_indexer::FileIndexerConfig::default(),
                Some(code_indexer.clone()),
            ),
        ),
        security_service,
        code_graph_dump_path: Some(xavier::codebase::codegraph_paths::codegraph_dump_path_for(
            &cwd,
        )),
        telecom: None,
    };

    let workspace = WorkspaceState::new(
        WorkspaceConfig {
            id: workspace_id.clone(),
            token: "mcp-token".to_string(),
            plan: xavier::workspace::PlanTier::Personal,
            memory_backend: xavier::memory::store::MemoryBackend::Vec,
            storage_limit_bytes: None,
            request_limit: None,
            request_unit_limit: None,
            embedding_provider_mode: xavier::workspace::EmbeddingProviderMode::BringYourOwn,
            managed_google_embeddings: false,
            sync_policy: xavier::workspace::SyncPolicy::CloudMirror,
            protocol: Default::default(),
            dedup: xavier::settings::types::DedupSettings::default(),
        },
        xavier::agents::RuntimeConfig::default(),
        std::env::temp_dir().join("xavier-mcp"),
    )
    .await?;
    workspace_registry.insert(workspace).await?;
    let workspace = workspace_registry
        .authenticate("mcp-token")
        .await
        .ok_or_else(|| anyhow::anyhow!("failed to authenticate MCP workspace"))?;

    Ok((state, workspace))
}

/// `xavier mcp` — start the MCP stdio transport (for local/OpenClaw integration).
pub async fn start_mcp_stdio() -> Result<()> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let setting = std::env::var(MCP_AUTOSYNC_ENV).ok();
    let root = autosync_root(&cwd, dirs::home_dir().as_deref(), setting.as_deref());
    if let Some(git_root) = find_git_root(&cwd) {
        xavier::server::mcp_stdio::set_stdio_project_root(git_root);
    }
    let (state, workspace) = build_mcp_state(root.as_deref()).await?;
    // Indexes in the background: the handshake never waits for it.
    let _watcher = root.map(|root| {
        xavier::codebase::sync::GitHeadWatcher::start(root, Some(MCP_AUTOSYNC_INTERVAL))
    });
    let workspace_state = Arc::clone(&workspace.workspace);
    let result = run_stdio_loop(state, workspace).await;
    workspace_state.flush_entity_graph().await;
    result
}

/// Start the MCP HTTP+SSE (Streamable HTTP) transport on `port`.
///
/// Binds to the resolved HTTP host (default `127.0.0.1`). Intended to be
/// spawned alongside the main HTTP server or run standalone.
pub async fn start_mcp_http(port: u16) -> Result<()> {
    let (state, workspace) = build_mcp_state(None).await?;
    let bind_host = resolve_http_bind_host();
    let bind_addr = format!("{bind_host}:{port}");
    tracing::info!("Starting Xavier MCP HTTP+SSE server on {}", bind_addr);
    start_mcp_http_server(state, workspace, bind_addr).await
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestEnvGuard {
        prev_cwd: Option<std::path::PathBuf>,
        vars: Vec<(&'static str, Option<String>)>,
    }

    impl TestEnvGuard {
        fn new(keys: &[&'static str]) -> Self {
            let vars = keys.iter().map(|&k| (k, std::env::var(k).ok())).collect();
            Self {
                prev_cwd: std::env::current_dir().ok(),
                vars,
            }
        }
    }

    impl Drop for TestEnvGuard {
        fn drop(&mut self) {
            if let Some(ref cwd) = self.prev_cwd {
                let _ = std::env::set_current_dir(cwd);
            }
            for (k, v) in &self.vars {
                if let Some(v) = v {
                    std::env::set_var(k, v);
                } else {
                    std::env::remove_var(k);
                }
            }
        }
    }

    /// Restores the process working directory captured at construction on
    /// drop, including during unwinding from a panic. Declare it after any
    /// tempdir so it drops (and restores cwd) before that tempdir is removed,
    /// never leaving the process in a deleted tempdir (or `/tmp`).
    struct CwdGuard {
        prev: std::path::PathBuf,
    }

    impl CwdGuard {
        fn new() -> Self {
            Self {
                prev: std::env::current_dir().expect("current_dir"),
            }
        }
    }

    impl Drop for CwdGuard {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.prev);
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_build_mcp_state_missing_db_fallback_warning() {
        let temp = tempfile::tempdir().expect("tempdir");
        let _guard = TestEnvGuard::new(&[
            "XAVIER_CODE_GRAPH_DB_PATH",
            "XAVIER_EMBEDDER",
            "XAVIER_TOKEN",
        ]);
        // Declared after `temp` so it drops (restoring cwd) before `temp`.
        let _cwd_guard = CwdGuard::new();
        std::env::remove_var("XAVIER_CODE_GRAPH_DB_PATH");
        std::env::set_var("XAVIER_EMBEDDER", "disabled");
        std::env::set_var("XAVIER_TOKEN", "mcp-token");
        std::env::set_current_dir(temp.path()).expect("set_current_dir");

        let res = build_mcp_state(None).await;
        assert!(
            res.is_ok(),
            "build_mcp_state should succeed when DB is missing: {:?}",
            res.err()
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_build_mcp_state_loads_local_db() {
        let temp = tempfile::tempdir().expect("tempdir");
        let xavier_dir = temp.path().join(".xavier");
        std::fs::create_dir_all(&xavier_dir).expect("create_dir_all");
        let db_path = xavier_dir.join("code_graph.db");
        {
            let _db = code_graph::db::CodeGraphDB::new(&db_path).expect("create db");
        }

        let _guard = TestEnvGuard::new(&[
            "XAVIER_CODE_GRAPH_DB_PATH",
            "XAVIER_EMBEDDER",
            "XAVIER_TOKEN",
        ]);
        // Declared after `temp` so it drops (restoring cwd) before `temp`.
        let _cwd_guard = CwdGuard::new();
        std::env::remove_var("XAVIER_CODE_GRAPH_DB_PATH");
        std::env::set_var("XAVIER_EMBEDDER", "disabled");
        std::env::set_var("XAVIER_TOKEN", "mcp-token");
        std::env::set_current_dir(temp.path()).expect("set_current_dir");

        let res = build_mcp_state(None).await;
        assert!(
            res.is_ok(),
            "build_mcp_state should load local DB: {:?}",
            res.err()
        );
    }

    #[test]
    fn autosync_skips_home_and_honours_the_switch() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let repo = home.join("work").join("repo");
        let sub = repo.join("src");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(home.join(".git")).unwrap();

        // A dotfiles repo at the home directory is never indexed.
        assert_eq!(autosync_root(&sub, Some(&home), None), None);

        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let expected = Some(repo.clone());
        assert_eq!(autosync_root(&sub, Some(&home), None), expected);
        assert_eq!(autosync_root(&sub, Some(&home), Some("1")), expected);
        assert_eq!(autosync_root(&sub, Some(&home), Some("OFF")), None);
    }

    /// The path an agent takes: start in a repo that was never scanned and
    /// query symbols through the same handle the MCP tools use.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial]
    async fn unscanned_repo_becomes_queryable_without_a_scan() {
        let temp = tempfile::tempdir().expect("tempdir");
        let repo = temp.path().canonicalize().unwrap();
        std::fs::write(repo.join("lib.rs"), "pub fn autosync_probe_symbol() {}\n").unwrap();
        for args in [
            &["init", "-q"][..],
            &["add", "lib.rs"],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--no-verify",
                "-m",
                "init",
            ],
        ] {
            let ok = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .env_remove("GIT_DIR")
                .env_remove("GIT_INDEX_FILE")
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        }
        let _guard = TestEnvGuard::new(&[
            "XAVIER_CODE_GRAPH_DB_PATH",
            "XAVIER_EMBEDDER",
            "XAVIER_TOKEN",
        ]);
        let _cwd_guard = CwdGuard::new();
        std::env::remove_var("XAVIER_CODE_GRAPH_DB_PATH");
        std::env::set_var("XAVIER_EMBEDDER", "disabled");
        std::env::set_var("XAVIER_TOKEN", "mcp-token");
        std::env::set_current_dir(&repo).expect("set_current_dir");

        let (state, _ws) = build_mcp_state(Some(&repo)).await.expect("state");
        assert_eq!(state.code_db.stats().unwrap().total_symbols, 0);

        let mut watcher = xavier::codebase::sync::GitHeadWatcher::start(
            repo.clone(),
            Some(std::time::Duration::from_secs(3600)),
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let found = loop {
            let hits = state.code_query.search("autosync_probe_symbol", 5).unwrap();
            if !hits.symbols.is_empty() || std::time::Instant::now() > deadline {
                break hits.symbols.len();
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        };
        watcher.stop().await;
        assert!(found > 0, "the background index never became visible");
        assert!(repo.join(".xavier/.gitignore").exists());
    }

    #[test]
    fn mcp_code_db_is_anchored_in_the_repo() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let shared = tmp.path().join("shared.db");
        std::fs::write(&shared, b"").unwrap();

        let repo = tmp.path().join("repo");
        let sub = repo.join("crates").join("x");
        std::fs::create_dir_all(&sub).unwrap();
        // Repo without its own graph: the shared override must NOT answer.
        assert_eq!(resolve_code_db_in(&sub, Some(&repo), Some(&shared)), None);

        let repo_db = repo.join(".xavier").join("code_graph.db");
        std::fs::create_dir_all(repo_db.parent().unwrap()).unwrap();
        std::fs::write(&repo_db, b"").unwrap();
        assert_eq!(
            resolve_code_db_in(&sub, Some(&repo), Some(&shared)),
            Some(repo_db)
        );

        // Outside any repo the explicit override is the graph.
        let plain = tmp.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(
            resolve_code_db_in(&plain, None, Some(&shared)),
            Some(shared)
        );
        assert_eq!(resolve_code_db_in(&plain, None, None), None);
    }

    #[test]
    #[serial_test::serial]
    fn cwd_guard_restores_previous_dir_after_panic() {
        let prev = std::env::current_dir().expect("current_dir before guard");
        let temp = tempfile::tempdir().expect("tempdir");
        let temp_path = temp.path().to_path_buf();

        // Normal drop restores the previous directory.
        {
            let _cwd_guard = CwdGuard::new();
            std::env::set_current_dir(&temp_path).expect("set_current_dir to tempdir");
            assert_ne!(
                std::env::current_dir().expect("current_dir in tempdir"),
                prev
            );
        }
        assert_eq!(
            std::env::current_dir().expect("current_dir after normal drop"),
            prev
        );

        // Unwinding from a panic must also restore the previous directory.
        // `_cwd_guard` is declared after `temp`, so it drops before `temp`.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _cwd_guard = CwdGuard::new();
            std::env::set_current_dir(&temp_path).expect("set_current_dir to tempdir");
            panic!("intentional panic to verify CwdGuard restores cwd on unwind");
        }));
        assert!(result.is_err(), "expected intentional panic");
        assert_eq!(
            std::env::current_dir().expect("current_dir after panic"),
            prev,
            "CwdGuard must restore the previous cwd even when the test panics"
        );
    }
}
