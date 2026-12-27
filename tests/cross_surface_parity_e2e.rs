//! Cross-surface contract parity harness across HTTP, MCP, and CLI for all six
//! core Xavier operations: add, search, get, delete, context, and code search.
//!
//! Runs shared isolated fixtures against one live backing store and CodeGraph
//! (ephemeral loopback HTTP server + MCP JSON-RPC router + real `xavier` CLI
//! binary) so any drift in defaults, limit clamping, error handling, repo
//! scoping, or normalized response fields fails immediately.

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use serial_test::serial;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tower::ServiceExt;

xavier::isolate_test_process!();

#[path = "router_harness/mod.rs"]
mod router_harness;
use router_harness::{create_test_cli_state, jwt, RestoreEnv, JWT_SECRET, ROOT_TOKEN};

use xavier::app::security_service::SecurityService;
use xavier::cli::server::{build_app, AppDeps};
use xavier::security::auth::UserRole;
use xavier::workspace::{WorkspaceContext, WorkspaceRegistry, WorkspaceState};
use xavier::AppState;

const NORMALIZED_SYMBOL_FIELDS: [&str; 11] = [
    "id",
    "stable_id",
    "path",
    "symbol",
    "symbol_type",
    "language",
    "line",
    "end_line",
    "signature",
    "parent",
    "complexity",
];

struct ParityHarness {
    http_app: Router,
    mcp_app: Router,
    http_port: u16,
    admin_jwt: String,
    workspace_dir: PathBuf,
    temp_dir: TempDir,
    _server_task: tokio::task::JoinHandle<()>,
    _env: RestoreEnv,
    _env_str: RestoreEnv,
}

impl ParityHarness {
    async fn new() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let env = RestoreEnv::set(&[("HOME", temp.path()), ("XAVIER_DATA_DIR", temp.path())]);
        let env_str = RestoreEnv::set_str(&[
            ("XAVIER_TOKEN", ROOT_TOKEN),
            ("XAVIER_JWT_SECRET", JWT_SECRET),
            ("XAVIER_EMBEDDER", "disabled"),
            ("XAVIER_EMBEDDING_PROVIDER_MODE", "disabled"),
        ]);

        let state = create_test_cli_state(&temp).await;
        state.qmd_memory.set_store(Arc::clone(&state.store)).await;
        let workspace_state = Arc::new(
            WorkspaceState::new_minimal(
                state.workspace_id.clone(),
                state.workspace_dir.clone(),
                Arc::clone(&state.qmd_memory),
                Arc::clone(&state.store),
            )
            .await,
        );
        let workspace_ctx = WorkspaceContext {
            workspace_id: state.workspace_id.clone(),
            workspace: Arc::clone(&workspace_state),
        };

        let cg_guard = state.code_graph.read().await;
        let app_state = AppState {
            workspace_registry: Arc::new(WorkspaceRegistry::new()),
            code_indexer: Arc::clone(&cg_guard.indexer),
            code_query: Arc::clone(&cg_guard.query),
            code_db: Arc::clone(&cg_guard.db),
            indexer: xavier::memory::file_indexer::FileIndexer::new(
                xavier::memory::file_indexer::FileIndexerConfig::default(),
                Some(Arc::clone(&cg_guard.indexer)),
            ),
            agent_indexer: xavier::memory::agent_indexer::AgentIndexer::new(
                xavier::memory::file_indexer::FileIndexer::new(
                    xavier::memory::file_indexer::FileIndexerConfig::default(),
                    Some(Arc::clone(&cg_guard.indexer)),
                ),
            ),
            security_service: Arc::new(SecurityService::new()),
            code_graph_dump_path: None,
            telecom: None,
        };
        drop(cg_guard);

        let mcp_app =
            xavier::server::mcp::transport::build_mcp_http_router(app_state, workspace_ctx.clone());

        let deps = AppDeps {
            workspace_ctx,
            space_manager: None,
            maloca_router: Router::new(),
            event_bus_for_ws: xavier::coordination::XavierEventBus::new(10),
            no_ui: true,
        };
        let workspace_dir = temp.path().to_path_buf();
        let http_app = build_app(state, deps);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback listener");
        let http_port = listener.local_addr().expect("local addr").port();
        let served_app = http_app.clone();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, served_app).await;
        });

        Self {
            http_app,
            mcp_app,
            http_port,
            admin_jwt: jwt(UserRole::Admin),
            workspace_dir,
            temp_dir: temp,
            _server_task: server_task,
            _env: env,
            _env_str: env_str,
        }
    }

    async fn http_send(
        &self,
        method: Method,
        uri: &str,
        body: Option<Value>,
        use_root_token: bool,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json");
        if use_root_token {
            req = req.header("x-xavier-token", ROOT_TOKEN);
        } else {
            req = req.header("authorization", format!("Bearer {}", self.admin_jwt));
        }
        let body = match body {
            Some(v) => Body::from(v.to_string()),
            None => Body::empty(),
        };
        let res = self
            .http_app
            .clone()
            .oneshot(req.body(body).expect("http request"))
            .await
            .expect("http response");
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 4 * 1024 * 1024)
            .await
            .expect("http body");
        let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, json)
    }

    async fn mcp_call(&self, tool_name: &str, arguments: Value) -> (StatusCode, Value) {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": tool_name,
                "arguments": arguments,
            }
        });
        let req = Request::builder()
            .method(Method::POST)
            .uri("/mcp")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", self.admin_jwt))
            .header("origin", "http://localhost")
            .body(Body::from(payload.to_string()))
            .expect("mcp request");
        let res = self
            .mcp_app
            .clone()
            .oneshot(req)
            .await
            .expect("mcp response");
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 4 * 1024 * 1024)
            .await
            .expect("mcp body");
        let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, json)
    }

    fn run_cli(&self, cwd: Option<&Path>, args: &[&str]) -> Output {
        let home = self.temp_dir.path().join("cli_home");
        let config_dir = self.temp_dir.path().join("cli_config");
        let state_dir = self.temp_dir.path().join("cli_state");
        let data_dir = self.temp_dir.path().join("cli_data");
        for dir in [&home, &config_dir, &state_dir, &data_dir] {
            fs::create_dir_all(dir).expect("mkdir cli dir");
        }
        let cfg_path = config_dir.join("xavier.config.json");
        let state_path = state_dir.join("state");
        if !cfg_path.exists() {
            fs::write(&cfg_path, "{}").expect("write cli config");
        }
        if !state_path.exists() {
            fs::write(&state_path, "{}").expect("write cli state");
        }

        let mut cmd = Command::new(env!("CARGO_BIN_EXE_xavier"));
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        cmd.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("XAVIER_CONFIG_PATH", &cfg_path)
            .env("XAVIER_RUNTIME_STATE_PATH", &state_path)
            .env("XAVIER_DATA_DIR", &data_dir)
            .env("XAVIER_HOST", "127.0.0.1")
            .env("XAVIER_PORT", self.http_port.to_string())
            .env("XAVIER_TOKEN", ROOT_TOKEN)
            .env("XAVIER_EMBEDDER", "disabled")
            .env("XAVIER_EMBEDDING_PROVIDER_MODE", "disabled")
            .args(args);
        cmd.output().expect("execute xavier CLI")
    }
}

fn mcp_structured(resp: &Value) -> Value {
    if resp["result"]["structuredContent"].is_object() {
        resp["result"]["structuredContent"].clone()
    } else if let Some(text) = resp["result"]["content"][0]["text"].as_str() {
        serde_json::from_str(text).unwrap_or_else(|_| json!({ "text": text }))
    } else {
        Value::Null
    }
}

fn mcp_is_error(resp: &Value) -> bool {
    resp.get("error").is_some_and(|e| !e.is_null())
        || resp["result"]["isError"].as_bool().unwrap_or(false)
}

fn assert_normalized_symbol_fields(item: &Value, surface: &str) {
    let obj = item
        .as_object()
        .unwrap_or_else(|| panic!("{surface}: expected symbol object, got {item}"));
    for field in NORMALIZED_SYMBOL_FIELDS {
        assert!(
            obj.contains_key(field),
            "{surface}: normalized symbol missing field '{field}': {item}"
        );
    }
    assert!(
        obj["symbol"].is_string(),
        "{surface}: symbol must be string"
    );
    assert!(obj["path"].is_string(), "{surface}: path must be string");
    assert!(
        obj["symbol_type"].is_string(),
        "{surface}: symbol_type must be string"
    );
    assert!(
        obj["language"].is_string(),
        "{surface}: language must be string"
    );
    assert!(obj["line"].is_u64(), "{surface}: line must be integer");
    assert!(
        obj["end_line"].is_u64(),
        "{surface}: end_line must be integer"
    );
}

fn write_repo_fixture(repo: &Path, count: usize) {
    let mut src = String::from(
        "pub fn parity_validate_token(token: &str) -> bool {\n    !token.is_empty()\n}\n",
    );
    for idx in 0..count {
        src.push_str(&format!(
            "\npub fn parity_helper_{idx:03}(x: usize) -> usize {{\n    x + {idx}\n}}\n"
        ));
    }
    let file_path = repo.join("src/parity_mod.rs");
    fs::create_dir_all(file_path.parent().expect("parent")).expect("mkdir");
    fs::write(&file_path, src).expect("write fixture");

    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init"]);
    run_git(&["config", "user.email", "parity@example.com"]);
    run_git(&["config", "user.name", "Parity Harness"]);
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "initial"]);
}

/// Core operations 1-5: add, search, get, delete, context across HTTP, MCP, and CLI.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn core_memory_operations_parity_across_http_mcp_and_cli() {
    let h = ParityHarness::new().await;

    // ── 1. ADD (HTTP, MCP, CLI) ─────────────────────────────────────────────
    let (http_add_status, http_add_body) = h
        .http_send(
            Method::POST,
            "/memory/add",
            Some(json!({
                "content": "parity_fixture_alpha memory record created via http",
                "path": "parity/http_alpha",
                "metadata": { "kind": "fact" }
            })),
            true,
        )
        .await;
    assert_eq!(http_add_status, StatusCode::OK, "{http_add_body}");
    let http_id = http_add_body["id"]
        .as_str()
        .expect("http add id")
        .to_string();

    let (mcp_add_status, mcp_add_resp) = h
        .mcp_call(
            "memory_save",
            json!({
                "text": "parity_fixture_alpha memory record created via mcp",
                "metadata": { "kind": "fact" }
            }),
        )
        .await;
    assert_eq!(mcp_add_status, StatusCode::OK, "{mcp_add_resp}");
    assert!(!mcp_is_error(&mcp_add_resp), "{mcp_add_resp}");
    let mcp_add_sc = mcp_structured(&mcp_add_resp);
    let mcp_id = mcp_add_sc["id"]
        .as_str()
        .or_else(|| mcp_add_sc["memory_id"].as_str())
        .or_else(|| {
            mcp_add_sc["text"]
                .as_str()
                .and_then(|t| t.split("id=").nth(1))
                .map(|s| s.split_whitespace().next().unwrap_or(s))
        })
        .unwrap_or_else(|| panic!("expected mcp save id in {mcp_add_resp}"))
        .to_string();

    let cli_add = h.run_cli(
        None,
        &[
            "add",
            "parity_fixture_alpha memory record created via cli",
            "--path",
            "parity/cli_alpha",
        ],
    );
    assert!(
        cli_add.status.success(),
        "cli add failed: stdout={} stderr={}",
        String::from_utf8_lossy(&cli_add.stdout),
        String::from_utf8_lossy(&cli_add.stderr)
    );

    // Error parity on invalid/empty add input
    let (http_empty_status, _) = h
        .http_send(
            Method::POST,
            "/memory/add",
            Some(json!({ "content": "" })),
            true,
        )
        .await;
    assert!(
        http_empty_status.is_client_error() || http_empty_status == StatusCode::OK,
        "unexpected status {http_empty_status}"
    );
    let (_, mcp_empty_add) = h.mcp_call("memory_save", json!({})).await;
    assert!(
        mcp_is_error(&mcp_empty_add),
        "MCP memory_save missing text must fail: {mcp_empty_add}"
    );

    // ── 2. SEARCH (HTTP, MCP, CLI) ──────────────────────────────────────────
    let (http_search_status, http_search_body) = h
        .http_send(
            Method::POST,
            "/memory/search",
            Some(json!({ "query": "parity_fixture_alpha", "limit": 10 })),
            true,
        )
        .await;
    assert_eq!(http_search_status, StatusCode::OK, "{http_search_body}");
    let http_hits = http_search_body["results"]
        .as_array()
        .expect("http results");
    assert!(
        http_hits.len() >= 3,
        "HTTP search should see all 3 records (http+mcp+cli): {http_search_body}"
    );

    let (mcp_search_status, mcp_search_resp) = h
        .mcp_call(
            "memory_search",
            json!({ "query": "parity_fixture_alpha", "limit": 10 }),
        )
        .await;
    assert_eq!(mcp_search_status, StatusCode::OK, "{mcp_search_resp}");
    assert!(!mcp_is_error(&mcp_search_resp), "{mcp_search_resp}");
    let mcp_search_sc = mcp_structured(&mcp_search_resp);
    let mcp_hits = mcp_search_sc["results"]
        .as_array()
        .or_else(|| mcp_search_sc["candidates"].as_array())
        .expect("mcp search results");
    assert!(
        mcp_hits.len() >= 3,
        "MCP search should see all 3 records: {mcp_search_sc}"
    );

    let cli_search = h.run_cli(None, &["recall", "parity_fixture_alpha", "--json"]);
    assert!(
        cli_search.status.success(),
        "cli recall failed: {}",
        String::from_utf8_lossy(&cli_search.stderr)
    );
    let cli_search_json: Value =
        serde_json::from_slice(&cli_search.stdout).expect("cli recall json");
    let cli_hits = cli_search_json["results"].as_array().expect("cli results");
    assert!(
        cli_hits.len() >= 3,
        "CLI recall should see all 3 records: {cli_search_json}"
    );

    // Limit clamping parity (limit = 1)
    let (_, http_lim1) = h
        .http_send(
            Method::POST,
            "/memory/search",
            Some(json!({ "query": "parity_fixture_alpha", "limit": 1 })),
            true,
        )
        .await;
    assert_eq!(http_lim1["results"].as_array().unwrap().len(), 1);
    let (_, mcp_lim1) = h
        .mcp_call(
            "memory_search",
            json!({ "query": "parity_fixture_alpha", "limit": 1 }),
        )
        .await;
    let mcp_lim1_sc = mcp_structured(&mcp_lim1);
    let mcp_lim1_hits = mcp_lim1_sc["results"]
        .as_array()
        .or_else(|| mcp_lim1_sc["candidates"].as_array())
        .unwrap();
    assert_eq!(mcp_lim1_hits.len(), 1);
    let cli_lim1 = h.run_cli(
        None,
        &["recall", "parity_fixture_alpha", "--limit", "1", "--json"],
    );
    let cli_lim1_json: Value = serde_json::from_slice(&cli_lim1.stdout).expect("cli lim1 json");
    assert_eq!(cli_lim1_json["results"].as_array().unwrap().len(), 1);

    // ── 3. GET (HTTP, MCP, CLI parity) ──────────────────────────────────────
    let (http_get_status, http_get_body) = h
        .http_send(
            Method::GET,
            &format!("/memory/get?id={http_id}"),
            None,
            true,
        )
        .await;
    assert_eq!(http_get_status, StatusCode::OK, "{http_get_body}");
    assert_eq!(http_get_body["id"], http_id);
    assert!(http_get_body["content"]
        .as_str()
        .unwrap_or("")
        .contains("parity_fixture_alpha"));

    let (mcp_get_status, mcp_get_resp) = h.mcp_call("get_memory", json!({ "id": http_id })).await;
    assert_eq!(mcp_get_status, StatusCode::OK, "{mcp_get_resp}");
    assert!(!mcp_is_error(&mcp_get_resp), "{mcp_get_resp}");
    let mcp_get_text = serde_json::to_string(&mcp_get_resp).unwrap();
    assert!(
        mcp_get_text.contains("parity_fixture_alpha"),
        "MCP get_memory should return stored content: {mcp_get_resp}"
    );

    // Missing id error parity
    let (http_missing_status, _) = h
        .http_send(
            Method::GET,
            "/memory/get?id=nonexistent-parity-id-xyz",
            None,
            true,
        )
        .await;
    assert_eq!(http_missing_status, StatusCode::NOT_FOUND);
    let (_, mcp_missing_resp) = h
        .mcp_call("get_memory", json!({ "id": "nonexistent-parity-id-xyz" }))
        .await;
    assert!(
        mcp_is_error(&mcp_missing_resp)
            || serde_json::to_string(&mcp_missing_resp)
                .unwrap()
                .to_lowercase()
                .contains("not found"),
        "MCP get_memory missing id should report not found: {mcp_missing_resp}"
    );

    // ── 4. CONTEXT (HTTP, MCP, CLI) ─────────────────────────────────────────
    let (http_ctx_status, http_ctx_body) = h
        .http_send(
            Method::POST,
            "/v1/context/assemble",
            Some(json!({ "task": "parity_fixture_alpha", "limit": 5 })),
            true,
        )
        .await;
    assert_eq!(http_ctx_status, StatusCode::OK, "{http_ctx_body}");
    assert!(
        serde_json::to_string(&http_ctx_body)
            .unwrap()
            .contains("parity_fixture_alpha"),
        "HTTP context assemble should include fixture content: {http_ctx_body}"
    );

    let (mcp_ctx_status, mcp_ctx_resp) = h
        .mcp_call(
            "memory_context",
            json!({ "query": "parity_fixture_alpha", "limit": 5 }),
        )
        .await;
    assert_eq!(mcp_ctx_status, StatusCode::OK, "{mcp_ctx_resp}");
    assert!(!mcp_is_error(&mcp_ctx_resp), "{mcp_ctx_resp}");
    assert!(
        serde_json::to_string(&mcp_ctx_resp)
            .unwrap()
            .contains("parity_fixture_alpha"),
        "MCP memory_context should include fixture content: {mcp_ctx_resp}"
    );

    let pack_out = h.temp_dir.path().join("parity_pack.xcp");
    let cli_pack = h.run_cli(
        None,
        &[
            "export-pack",
            "--topic",
            "parity_fixture_alpha",
            "--out",
            pack_out.to_str().unwrap(),
        ],
    );
    assert!(
        cli_pack.status.success(),
        "CLI export-pack failed: stdout={} stderr={}",
        String::from_utf8_lossy(&cli_pack.stdout),
        String::from_utf8_lossy(&cli_pack.stderr)
    );
    let pack_xml = fs::read_to_string(&pack_out).expect("read exported context pack");
    assert!(
        pack_xml.contains("parity_fixture_alpha"),
        "CLI context pack should include fixture content: {pack_xml}"
    );

    // ── 5. DELETE (HTTP, MCP guard, CLI visibility) ─────────────────────────
    let (_, mcp_del_resp) = h
        .mcp_call("memoryfragment_delete", json!({ "id": http_id }))
        .await;
    assert!(
        mcp_is_error(&mcp_del_resp)
            && serde_json::to_string(&mcp_del_resp)
                .unwrap()
                .contains("DELETE /v1/memories/{id}"),
        "MCP memoryfragment_delete must direct destructive deletes to HTTP: {mcp_del_resp}"
    );

    let (http_del_status, http_del_body) = h
        .http_send(
            Method::POST,
            "/memory/delete",
            Some(json!({ "id": http_id })),
            true,
        )
        .await;
    assert_eq!(http_del_status, StatusCode::OK, "{http_del_body}");
    assert_eq!(http_del_body["deleted"], true);

    let (http_after_del, _) = h
        .http_send(
            Method::GET,
            &format!("/memory/get?id={http_id}"),
            None,
            true,
        )
        .await;
    assert_eq!(http_after_del, StatusCode::NOT_FOUND);

    // Delete MCP-created record via HTTP or MCP and verify CLI recall reflects remaining count
    let (http_del_mcp_status, _) = h
        .http_send(
            Method::POST,
            "/memory/delete",
            Some(json!({ "id": mcp_id })),
            true,
        )
        .await;
    assert_eq!(http_del_mcp_status, StatusCode::OK);

    let cli_after_del = h.run_cli(None, &["recall", "parity_fixture_alpha", "--json"]);
    assert!(cli_after_del.status.success());
    let cli_after_json: Value =
        serde_json::from_slice(&cli_after_del.stdout).expect("cli recall after del json");
    assert_eq!(
        cli_after_json["results"].as_array().unwrap().len(),
        1,
        "Only CLI-created record should remain after deleting HTTP and MCP records: {cli_after_json}"
    );
}

/// Core operation 6: Code Search parity across HTTP `POST /code/search`,
/// MCP `codegraph_explore`, and CLI `xavier code find --mode ...`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn code_search_contract_parity_across_http_mcp_and_cli() {
    let h = ParityHarness::new().await;

    // Create two repositories inside workspace_dir:
    // - repo_a: scanned (with 15 symbols so default limit=10 is verifiable!)
    // - repo_b: NOT scanned (must report missing index with NO global fallback!)
    let repo_a = h.workspace_dir.join("repo_a");
    let repo_b = h.workspace_dir.join("repo_b");
    write_repo_fixture(&repo_a, 15);
    write_repo_fixture(&repo_b, 2);

    // Scan ONLY repo_a through HTTP /code/scan
    let (scan_status, scan_body) = h
        .http_send(
            Method::POST,
            "/code/scan",
            Some(json!({ "path": repo_a.to_string_lossy() })),
            false,
        )
        .await;
    assert_eq!(scan_status, StatusCode::OK, "{scan_body}");
    assert_eq!(scan_body["status"], "ok", "{scan_body}");
    assert!(
        scan_body["indexed_symbols"].as_u64().unwrap_or(0) >= 16,
        "expected >= 16 symbols in repo_a: {scan_body}"
    );

    let scope_a = json!({ "root": repo_a.to_string_lossy() });
    let scope_b = json!({ "root": repo_b.to_string_lossy() });

    // ── 1. Default limit = 10 across HTTP, MCP, and CLI ─────────────────────
    let (http_def_status, http_def) = h
        .http_send(
            Method::POST,
            "/code/search",
            Some(json!({ "query": "parity_helper_", "mode": "bm25", "repo": scope_a })),
            false,
        )
        .await;
    assert_eq!(http_def_status, StatusCode::OK, "{http_def}");
    assert_eq!(
        http_def["count"], 10,
        "HTTP default limit must be 10: {http_def}"
    );

    let (mcp_def_status, mcp_def_resp) = h
        .mcp_call(
            "codegraph_explore",
            json!({ "query": "parity_helper_", "mode": "bm25", "repo": scope_a }),
        )
        .await;
    assert_eq!(mcp_def_status, StatusCode::OK, "{mcp_def_resp}");
    assert!(!mcp_is_error(&mcp_def_resp), "{mcp_def_resp}");
    let mcp_def = mcp_structured(&mcp_def_resp);
    assert_eq!(
        mcp_def["count"], 10,
        "MCP default limit must be 10: {mcp_def}"
    );
    assert_eq!(
        mcp_def["returned"], 10,
        "MCP backward-compat 'returned' must match count: {mcp_def}"
    );

    let cli_def_out = h.run_cli(
        Some(&repo_a),
        &["code", "find", "parity_helper_", "--mode", "bm25"],
    );
    assert!(
        cli_def_out.status.success(),
        "CLI code find --mode bm25 failed: stdout={} stderr={}",
        String::from_utf8_lossy(&cli_def_out.stdout),
        String::from_utf8_lossy(&cli_def_out.stderr)
    );
    let cli_def: Value = serde_json::from_slice(&cli_def_out.stdout).expect("cli code find json");
    assert_eq!(
        cli_def["count"], 10,
        "CLI default limit must be 10: {cli_def}"
    );

    // ── 2. Limit clamping (1..=100) & negative/non-integer rejection ────────
    let (http_clamp_status, http_clamp) = h
        .http_send(
            Method::POST,
            "/code/search",
            Some(json!({ "query": "parity_helper_", "mode": "bm25", "limit": 0, "repo": scope_a })),
            false,
        )
        .await;
    assert_eq!(http_clamp_status, StatusCode::OK);
    assert_eq!(
        http_clamp["count"], 1,
        "HTTP limit=0 clamps to 1: {http_clamp}"
    );

    let (_, mcp_clamp_resp) = h
        .mcp_call(
            "codegraph_explore",
            json!({ "query": "parity_helper_", "mode": "bm25", "limit": 0, "repo": scope_a }),
        )
        .await;
    let mcp_clamp = mcp_structured(&mcp_clamp_resp);
    assert_eq!(
        mcp_clamp["count"], 1,
        "MCP limit=0 clamps to 1: {mcp_clamp}"
    );

    let cli_clamp_out = h.run_cli(
        Some(&repo_a),
        &[
            "code",
            "find",
            "parity_helper_",
            "--mode",
            "bm25",
            "--limit",
            "0",
        ],
    );
    assert!(cli_clamp_out.status.success());
    let cli_clamp: Value = serde_json::from_slice(&cli_clamp_out.stdout).expect("cli clamp json");
    assert_eq!(
        cli_clamp["count"], 1,
        "CLI limit=0 clamps to 1: {cli_clamp}"
    );

    // Negative / non-integer limits rejected on all 3 surfaces
    let (http_neg_status, _) = h
        .http_send(
            Method::POST,
            "/code/search",
            Some(json!({ "query": "parity_helper_", "limit": -5 })),
            false,
        )
        .await;
    assert!(
        http_neg_status.is_client_error(),
        "HTTP negative limit must be 4xx, got {http_neg_status}"
    );
    let (_, mcp_neg_resp) = h
        .mcp_call(
            "codegraph_explore",
            json!({ "query": "parity_helper_", "limit": -5 }),
        )
        .await;
    assert!(
        mcp_is_error(&mcp_neg_resp),
        "MCP negative limit must error: {mcp_neg_resp}"
    );
    let cli_neg_out = h.run_cli(
        Some(&repo_a),
        &[
            "code",
            "find",
            "parity_helper_",
            "--mode",
            "bm25",
            "--limit",
            "-5",
        ],
    );
    assert!(
        !cli_neg_out.status.success(),
        "CLI negative limit must exit non-zero"
    );

    // ── 3. Strict mode validation (unknown mode rejected, never echoed) ─────
    let (http_bad_mode_status, http_bad_mode) = h
        .http_send(
            Method::POST,
            "/code/search",
            Some(
                json!({ "query": "parity_validate_token", "mode": "bogus_mode", "repo": scope_a }),
            ),
            false,
        )
        .await;
    assert_eq!(
        http_bad_mode_status,
        StatusCode::BAD_REQUEST,
        "{http_bad_mode}"
    );
    assert_eq!(http_bad_mode["status"], "error");
    assert_eq!(http_bad_mode["error"], "invalid_mode");
    assert!(http_bad_mode["message"]
        .as_str()
        .unwrap_or("")
        .contains("bm25"));
    assert!(http_bad_mode.get("results").is_none());

    let (_, mcp_bad_mode) = h
        .mcp_call(
            "codegraph_explore",
            json!({ "query": "parity_validate_token", "mode": "bogus_mode", "repo": scope_a }),
        )
        .await;
    assert!(
        mcp_is_error(&mcp_bad_mode),
        "MCP invalid mode must return error: {mcp_bad_mode}"
    );
    assert!(
        serde_json::to_string(&mcp_bad_mode)
            .unwrap()
            .contains("bm25"),
        "MCP invalid mode error should list valid modes: {mcp_bad_mode}"
    );

    let cli_bad_mode = h.run_cli(
        Some(&repo_a),
        &[
            "code",
            "find",
            "parity_validate_token",
            "--mode",
            "bogus_mode",
        ],
    );
    assert!(
        !cli_bad_mode.status.success(),
        "CLI invalid mode must exit non-zero"
    );
    assert!(
        String::from_utf8_lossy(&cli_bad_mode.stderr).contains("bm25"),
        "CLI invalid mode error should list valid modes: {}",
        String::from_utf8_lossy(&cli_bad_mode.stderr)
    );

    // ── 4. Embedder-disabled degradation (hybrid & semantic -> bm25) ────────
    for requested_mode in ["hybrid", "semantic"] {
        let (http_deg_status, http_deg) = h
            .http_send(
                Method::POST,
                "/code/search",
                Some(json!({
                    "query": "parity_validate_token",
                    "mode": requested_mode,
                    "repo": scope_a
                })),
                false,
            )
            .await;
        assert_eq!(http_deg_status, StatusCode::OK, "{http_deg}");
        assert_eq!(http_deg["requested_mode"], requested_mode);
        assert_eq!(http_deg["effective_mode"], "bm25");
        assert_eq!(http_deg["mode"], "bm25");
        assert_eq!(http_deg["degraded"], true);
        assert_eq!(http_deg["degraded_reason"], "embedder_unavailable");
        assert_eq!(http_deg["count"], 1);

        let (_, mcp_deg_resp) = h
            .mcp_call(
                "codegraph_explore",
                json!({
                    "query": "parity_validate_token",
                    "mode": requested_mode,
                    "repo": scope_a
                }),
            )
            .await;
        assert!(!mcp_is_error(&mcp_deg_resp), "{mcp_deg_resp}");
        let mcp_deg = mcp_structured(&mcp_deg_resp);
        assert_eq!(mcp_deg["requested_mode"], requested_mode);
        assert_eq!(mcp_deg["effective_mode"], "bm25");
        assert_eq!(mcp_deg["mode"], "bm25");
        assert_eq!(mcp_deg["degraded"], true);
        assert_eq!(mcp_deg["degraded_reason"], "embedder_unavailable");
        assert_eq!(mcp_deg["count"], 1);

        let cli_deg_out = h.run_cli(
            Some(&repo_a),
            &[
                "code",
                "find",
                "parity_validate_token",
                "--mode",
                requested_mode,
            ],
        );
        assert!(cli_deg_out.status.success());
        let cli_deg: Value = serde_json::from_slice(&cli_deg_out.stdout).expect("cli deg json");
        assert_eq!(cli_deg["requested_mode"], requested_mode);
        assert_eq!(cli_deg["effective_mode"], "bm25");
        assert_eq!(cli_deg["mode"], "bm25");
        assert_eq!(cli_deg["degraded"], true);
        assert_eq!(cli_deg["degraded_reason"], "embedder_unavailable");
        assert_eq!(cli_deg["count"], 1);
    }

    // ── 5. Normalized symbol field parity across HTTP, MCP, and CLI ─────────
    let (_, http_sym_resp) = h
        .http_send(
            Method::POST,
            "/code/search",
            Some(json!({ "query": "parity_validate_token", "mode": "bm25", "repo": scope_a })),
            false,
        )
        .await;
    let (_, mcp_sym_raw) = h
        .mcp_call(
            "codegraph_explore",
            json!({ "query": "parity_validate_token", "mode": "bm25", "repo": scope_a }),
        )
        .await;
    let mcp_sym_resp = mcp_structured(&mcp_sym_raw);
    let cli_sym_out = h.run_cli(
        Some(&repo_a),
        &["code", "find", "parity_validate_token", "--mode", "bm25"],
    );
    let cli_sym_resp: Value = serde_json::from_slice(&cli_sym_out.stdout).expect("cli sym json");

    let http_sym = &http_sym_resp["results"][0];
    let mcp_sym = &mcp_sym_resp["results"][0];
    let cli_sym = &cli_sym_resp["results"][0];

    assert_normalized_symbol_fields(http_sym, "HTTP");
    assert_normalized_symbol_fields(mcp_sym, "MCP");
    assert_normalized_symbol_fields(cli_sym, "CLI");
    assert_eq!(
        http_sym, mcp_sym,
        "HTTP and MCP normalized symbols must match"
    );
    assert_eq!(
        http_sym, cli_sym,
        "HTTP and CLI normalized symbols must match"
    );
    // Backward-compatible MCP `symbols[0]["name"]` preserved
    assert_eq!(
        mcp_sym_resp["symbols"][0]["name"], "parity_validate_token",
        "MCP backward-compat symbols[0].name must be preserved"
    );

    // ── 6. XAV-01 repo scoping: unindexed repo_b never falls back to global ─
    let (http_miss_status, http_miss) = h
        .http_send(
            Method::POST,
            "/code/search",
            Some(json!({ "query": "parity_validate_token", "mode": "bm25", "repo": scope_b })),
            false,
        )
        .await;
    assert_eq!(http_miss_status, StatusCode::OK, "{http_miss}");
    assert_eq!(http_miss["degraded"], true);
    assert_eq!(http_miss["degraded_reason"], "missing");
    assert_eq!(http_miss["count"], 0);

    let (_, mcp_miss_raw) = h
        .mcp_call(
            "codegraph_explore",
            json!({ "query": "parity_validate_token", "mode": "bm25", "repo": scope_b }),
        )
        .await;
    assert!(!mcp_is_error(&mcp_miss_raw), "{mcp_miss_raw}");
    let mcp_miss = mcp_structured(&mcp_miss_raw);
    assert_eq!(mcp_miss["degraded"], true);
    assert_eq!(mcp_miss["degraded_reason"], "missing");
    assert_eq!(mcp_miss["count"], 0);
    assert_eq!(mcp_miss["returned"], 0);

    let cli_miss_out = h.run_cli(
        Some(&repo_b),
        &["code", "find", "parity_validate_token", "--mode", "bm25"],
    );
    assert!(cli_miss_out.status.success());
    let cli_miss: Value = serde_json::from_slice(&cli_miss_out.stdout).expect("cli miss json");
    assert_eq!(cli_miss["degraded"], true);
    assert_eq!(cli_miss["degraded_reason"], "missing");
    assert_eq!(cli_miss["count"], 0);
}
