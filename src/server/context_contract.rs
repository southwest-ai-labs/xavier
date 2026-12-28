//! Shared context contract for MCP and HTTP context handlers.

use crate::context::{ContextBudgetConfig, ContextLevel};

pub const SHALLOW_TOKEN_BUDGET: usize = 150;
pub const MEDIUM_TOKEN_BUDGET: usize = 800;
pub const DEEP_TOKEN_BUDGET: usize = 2400;
pub const PACKAGE_DEFAULT_TOKEN_BUDGET: usize = 2048;
pub const PACKAGE_MAX_TOKEN_BUDGET: usize = 4096;
pub const DEPTH_ERROR_MESSAGE: &str = "depth must be one of shallow, medium, deep";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextDepthSpec {
    pub depth: &'static str,
    pub level: ContextLevel,
    pub token_budget: usize,
    pub max_docs: usize,
}

pub fn parse_context_depth(raw: &str) -> Result<ContextDepthSpec, &'static str> {
    let (depth, level, token_budget, max_docs) = match raw.trim().to_ascii_lowercase().as_str() {
        "shallow" => ("shallow", ContextLevel::Minimal, SHALLOW_TOKEN_BUDGET, 2),
        "medium" => ("medium", ContextLevel::Medium, MEDIUM_TOKEN_BUDGET, 5),
        "deep" => ("deep", ContextLevel::Maximum, DEEP_TOKEN_BUDGET, 10),
        _ => return Err(DEPTH_ERROR_MESSAGE),
    };
    Ok(ContextDepthSpec {
        depth,
        level,
        token_budget,
        max_docs,
    })
}

pub fn budget_config_for(spec: ContextDepthSpec) -> ContextBudgetConfig {
    let mut cfg = ContextBudgetConfig::default();
    match spec.level {
        ContextLevel::Minimal => {
            cfg.session_start_min_tokens = spec.token_budget;
            cfg.session_start_min_docs = spec.max_docs;
        }
        ContextLevel::Medium => {
            cfg.session_start_med_tokens = spec.token_budget;
            cfg.session_start_med_docs = spec.max_docs;
        }
        ContextLevel::Maximum => {
            cfg.session_start_max_tokens = spec.token_budget;
            cfg.session_start_max_docs = spec.max_docs;
        }
    }
    cfg
}

pub fn estimate_context_tokens(text: &str) -> usize {
    crate::context::estimate_tokens(text)
}

pub fn message_token_count(stored_tokens: Option<i64>, content: &str) -> usize {
    match stored_tokens {
        Some(tokens) if tokens > 0 => tokens as usize,
        _ => estimate_context_tokens(content),
    }
}

pub fn compute_savings_percentage(original_tokens: usize, optimized_tokens: usize) -> f32 {
    if original_tokens > 0 {
        (original_tokens as f32 - optimized_tokens as f32) / original_tokens as f32 * 100.0
    } else {
        0.0
    }
}

pub fn clamp_package_token_budget(requested: Option<usize>) -> usize {
    requested
        .unwrap_or(PACKAGE_DEFAULT_TOKEN_BUDGET)
        .clamp(1, PACKAGE_MAX_TOKEN_BUDGET)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;
    use crate::codebase::conversations_db::ConversationsDb;
    use crate::memory::store::InMemoryMemoryStore;
    use crate::security::auth::{Claims, UserRole};
    use crate::server::http::context::context_regenerate_routes;
    use crate::server::mcp::server::handle_tool_call;
    use crate::server::mcp::tools_memory::get_xavier_memory_tools;
    use crate::server::v1_api::{v1_context_assemble, v1_context_package};
    use crate::workspace::WorkspaceState;
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use axum::{routing::post, Extension, Router};
    use clap::Parser;
    use serde_json::{json, Value};
    use std::sync::Arc;
    use tower::ServiceExt;

    async fn post_json(app: &Router, uri: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn context_parity_across_http_cli_and_mcp() {
        crate::isolate_test_process!();
        let _env = crate::settings::tests::TempEnv::new();
        std::env::set_var("XAVIER_EMBEDDER", "disabled");

        assert_eq!(parse_context_depth("shallow").unwrap().token_budget, 150);
        assert_eq!(parse_context_depth("MEDIUM").unwrap().token_budget, 800);
        assert_eq!(parse_context_depth("deep").unwrap().token_budget, 2400);
        assert_eq!(parse_context_depth("extreme"), Err(DEPTH_ERROR_MESSAGE));
        assert_eq!(clamp_package_token_budget(Some(usize::MAX)), 4096);

        let temp = tempfile::tempdir().unwrap();
        let (state, mut ws) = crate::server::mcp::tests::test_state().await;
        let conv = ConversationsDb::open_at("parity-ws", &temp.path().join("conversations.db"))
            .await
            .unwrap();
        let mut inner = WorkspaceState::new_minimal(
            "parity-ws".into(),
            temp.path().to_path_buf(),
            Arc::clone(&ws.workspace.memory),
            Arc::new(InMemoryMemoryStore::default()),
        )
        .await;
        inner.conversations_db = Arc::new(conv);
        ws.workspace = Arc::new(inner);

        // 1. Real CLI parser: existing commands intact, no new `context` subcommand.
        let out = temp.path().join("pack.xcp");
        let export = [
            "xavier",
            "export-pack",
            "-t",
            "p",
            "-o",
            out.to_str().unwrap(),
        ];
        assert!(Cli::try_parse_from(export).is_ok());
        assert!(Cli::try_parse_from(["xavier", "session-save", "s1", "b"]).is_ok());
        assert!(Cli::try_parse_from(["xavier", "context"]).is_err());

        // 2. Real HTTP router + MCP handle_tool_call parity on the same session.
        let app = context_regenerate_routes()
            .route("/v1/context/assemble", post(v1_context_assemble))
            .route("/v1/context/package", post(v1_context_package))
            .layer(Extension(ws.clone()));
        let claims = Claims::new(
            "p".into(),
            "p@x".into(),
            UserRole::Admin,
            jiff::Span::new().hours(1),
        );
        let mcp = |tool: &'static str, args: Value| {
            let (s, w, c) = (state.clone(), ws.clone(), claims.clone());
            async move { handle_tool_call(s, w, Some(&c), tool, args).await.unwrap() }
        };

        let db = &ws.workspace.conversations_db;
        let thread = db
            .create_thread(Some("p"), None, Some("test"))
            .await
            .unwrap();
        let msg = "Unified context budget parity check for architecture decisions. ".repeat(12);
        db.store_message(&thread.id, "user", &msg, None, None, None, None, None)
            .await
            .unwrap();

        for (depth, budget) in [("shallow", 150usize), ("medium", 800usize)] {
            let arg = json!({ "session_id": thread.id, "depth": depth });
            let (st, h) = post_json(&app, "/v1/context/regenerate", arg.clone()).await;
            assert_eq!(st, StatusCode::OK, "{h}");
            let m_raw = mcp("xavier_context_restore", arg).await;
            assert_eq!(m_raw["isError"], false, "{m_raw}");
            let m: Value =
                serde_json::from_str(m_raw["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(h["token_usage"]["budget"], budget);
            assert_eq!(m["token_usage"]["budget"], budget);
            let est = estimate_context_tokens(h["context"].as_str().unwrap()) as u64;
            assert_eq!(h["token_usage"]["token_count"].as_u64(), Some(est));
            assert_eq!(
                h["token_usage"]["token_count"],
                m["token_usage"]["optimized"]
            );
            assert_eq!(
                h["savings"]["original_tokens"],
                m["token_usage"]["original"]
            );
            assert!(m["token_usage"]["savings_percentage"].is_f64());
            assert!(h["savings"]["savings_percentage"].is_f64());
        }

        let bad = json!({ "session_id": thread.id, "depth": "extreme" });
        let miss = json!({ "session_id": "missing", "depth": "medium" });
        assert_eq!(
            post_json(&app, "/v1/context/regenerate", bad).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            post_json(&app, "/v1/context/regenerate", miss).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            post_json(&app, "/v1/context/assemble", json!({"task": " "}))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            post_json(&app, "/v1/context/package", json!({"query": ""}))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );

        // 3. Clearance alignment, budget cap, and MCP memory_context/mem_context scores & filters.
        let mem = &ws.workspace.memory;
        let docs = [
            (
                "features/xavier/p",
                "Shared context contract unifies budgets",
                json!({"kind": "decision", "clearance": "Internal"}),
            ),
            (
                "notes/a/doc",
                "Quantum lattice routing spec for alpha",
                json!({"kind": "document", "clearance": "Unclassified", "project": "proj-a", "tags": ["alpha-only"]}),
            ),
            (
                "notes/b/doc",
                "Quantum lattice routing spec for beta",
                json!({"kind": "document", "clearance": "Unclassified", "project": "proj-b", "tags": ["beta-only"]}),
            ),
        ];
        for (p, c, m) in docs {
            mem.add_document(p.into(), c.into(), m).await.unwrap();
        }

        let (st, asm) = post_json(
            &app,
            "/v1/context/assemble",
            json!({"task": "context contract budgets"}),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{asm}");
        assert!(!asm["snippets"].as_array().unwrap().is_empty(), "{asm}");

        let pkg_arg = json!({"query": "Quantum lattice", "max_tokens_budget": usize::MAX});
        let (st, pkg) = post_json(&app, "/v1/context/package", pkg_arg).await;
        assert_eq!(st, StatusCode::OK, "{pkg}");
        assert!(pkg["total_tokens_estimate"].as_u64().unwrap() <= PACKAGE_MAX_TOKEN_BUDGET as u64);

        let tools = get_xavier_memory_tools();
        for name in ["memory_context", "mem_context"] {
            let p = &tools.iter().find(|t| t.name == name).unwrap().input_schema["properties"];
            assert!(
                p.get("include_activity").is_some()
                    && p.get("namespace").is_some()
                    && p.get("filters").is_some()
            );
        }

        let cases = [
            (
                "memory_context",
                json!({"query": "Quantum lattice", "namespace": "proj-a"}),
                "notes/a/doc",
            ),
            (
                "mem_context",
                json!({"query": "Quantum lattice", "filters": {"project": "proj-b"}, "include_activity": false}),
                "notes/b/doc",
            ),
            (
                "memory_context",
                json!({"query": "Quantum lattice", "filters": {"tags_any": ["alpha-only"]}}),
                "notes/a/doc",
            ),
        ];
        for (tool, args, path) in cases {
            let out = mcp(tool, args).await;
            let src = out["structuredContent"]["sources"].as_array().unwrap();
            assert_eq!(src.len(), 1, "{out}");
            assert_eq!(src[0]["path"], path);
            assert!(src[0]["score"].as_f64().unwrap_or(0.0) > 0.0, "{out}");
        }
    }
}
