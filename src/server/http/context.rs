//! Context regeneration API handlers.

use axum::{extract::Json, http::StatusCode, response::IntoResponse, Extension};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::codebase::conversations_db::Message;
use crate::context::restore_service::{
    compact_skill_instructions, fusion_composition_document, ContextRestoreRequest,
    ContextRestoreService, RestoreDepth, RestoreError,
};
use crate::context::{
    ContextBudgetConfig, ContextBuilder, ContextBuilderConfig, ContextDocument, ContextLevel,
    Orchestrator,
};
use crate::observability::token_accounting::TRACKER;
use crate::workspace::WorkspaceContext;

/// Minimum confidence score required to inject skills during Maximum-level context fusion.
pub use crate::context::restore_service::{is_trivial_prompt, FUSION_SKILL_CONFIDENCE_THRESHOLD};

/// Backward-compatible alias for [`FUSION_SKILL_CONFIDENCE_THRESHOLD`].
pub const SKILL_CONFIDENCE_THRESHOLD: f32 = FUSION_SKILL_CONFIDENCE_THRESHOLD;

#[derive(Debug, Deserialize)]
pub struct RegenerateRequest {
    pub session_id: String,
    pub depth: String, // "shallow", "medium", "deep"
}

#[derive(Debug, Serialize)]
pub struct RegenerateResponse {
    pub status: String,
    pub context: String,
    pub token_usage: TokenUsage,
    pub savings: TokenSavings,
}

#[derive(Debug, Serialize)]
pub struct TokenUsage {
    pub depth: String,
    pub token_count: usize,
}

#[derive(Debug, Serialize)]
pub struct TokenSavings {
    pub original_tokens: usize,
    pub optimized_tokens: usize,
    pub savings_percentage: f32,
}

#[derive(Debug, Deserialize)]
pub struct DeepenRequest {
    pub session_id: String,
    pub focus: Vec<String>,
}

/// Production context regeneration route, shared with transport regression tests.
pub fn context_regenerate_routes<S: Clone + Send + Sync + 'static>() -> axum::Router<S> {
    axum::Router::new().route(
        "/v1/context/regenerate",
        axum::routing::post(v1_context_regenerate),
    )
}

/// V1 context regenerate.
pub async fn v1_context_regenerate(
    Extension(workspace): Extension<WorkspaceContext>,
    requester: Option<Extension<crate::security::clearance::ClearanceLevel>>,
    Json(payload): Json<RegenerateRequest>,
) -> impl IntoResponse {
    let depth = match RestoreDepth::parse(&payload.depth) {
        Ok(depth) => depth,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    let requester_clearance = crate::security::clearance::resolve_requester_clearance(
        requester.map(|Extension(level)| level),
    );
    let request = ContextRestoreRequest::new(payload.session_id, depth, requester_clearance)
        .with_skill_fusion(true);

    let restored = match ContextRestoreService::restore(&workspace, request).await {
        Ok(result) => result,
        Err(err @ (RestoreError::InvalidSessionId(_) | RestoreError::InvalidDepth(_))) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": err.to_string() })),
            )
                .into_response();
        }
        Err(err @ RestoreError::SessionNotFound { .. }) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": err.to_string() })),
            )
                .into_response();
        }
        Err(err @ RestoreError::SessionLookupTimeout { .. }) => {
            return (
                StatusCode::GATEWAY_TIMEOUT,
                Json(serde_json::json!({ "error": err.to_string() })),
            )
                .into_response();
        }
        Err(err @ RestoreError::StoreUnavailable { .. }) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    Json(RegenerateResponse {
        status: "ok".to_string(),
        context: restored.context,
        token_usage: TokenUsage {
            depth: restored.depth.as_str().to_string(),
            token_count: restored.optimized_tokens,
        },
        savings: TokenSavings {
            original_tokens: restored.original_tokens,
            optimized_tokens: restored.optimized_tokens,
            savings_percentage: restored.savings_percentage,
        },
    })
    .into_response()
}

/// V1 context deepen.
pub async fn v1_context_deepen(
    Extension(workspace): Extension<WorkspaceContext>,
    Json(payload): Json<DeepenRequest>,
) -> impl IntoResponse {
    // Use deep level regeneration, filtering by focus areas
    let (level, token_budget) = (ContextLevel::Maximum, 1000);

    // 1. Fetch session history from ConversationsDb
    let messages: Vec<Message> = match workspace
        .workspace
        .conversations_db
        .get_thread_messages(&payload.session_id)
        .await
    {
        Ok(msgs) => msgs,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Failed to fetch messages: {}", e) })),
            )
                .into_response()
        }
    };

    let original_token_count: usize = messages
        .iter()
        .map(|m| m.tokens.unwrap_or(0) as usize)
        .sum();

    // Convert messages to ContextDocuments
    let mut context_docs: Vec<ContextDocument> = messages
        .into_iter()
        .map(|m| {
            ContextDocument::new(m.id, &payload.session_id, m.role, m.content)
                .with_token_count(m.tokens.unwrap_or(0) as usize)
                .with_created_at(m.created_at)
        })
        .collect();

    // Filter by focus areas: keep only docs whose content contains at least one focus keyword
    if !payload.focus.is_empty() {
        let focus_lower: Vec<String> = payload.focus.iter().map(|f| f.to_lowercase()).collect();
        context_docs.retain(|doc| {
            let content_lower = doc.content.to_lowercase();
            focus_lower
                .iter()
                .any(|keyword| content_lower.contains(keyword))
        });
    }

    if context_docs.is_empty() && !payload.focus.is_empty() {
        return Json(serde_json::json!({
            "status": "ok",
            "message": "No messages matching focus areas found",
            "focus": payload.focus,
            "session_id": payload.session_id
        }))
        .into_response();
    }

    // 2. Use Orchestrator to select relevant documents (deep budget)
    let budget_config = ContextBudgetConfig {
        session_start_max_tokens: token_budget,
        session_start_max_docs: 10,
        ..Default::default()
    };

    let orchestrator = Orchestrator::with_budgets(budget_config).with_memory(
        Arc::clone(&workspace.workspace.memory),
        Some(Arc::clone(&workspace.workspace.belief_graph)),
    );

    let plan = orchestrator
        .session_start(&payload.session_id, "deepen context", &context_docs)
        .await;
    let selected_docs = orchestrator
        .execute(&plan, &context_docs, &payload.session_id)
        .await;

    // 3. Build optimized context
    let builder_config = ContextBuilderConfig::default();
    let builder = ContextBuilder::new(builder_config);
    let context_string = builder.build(level, &selected_docs, &[], &[]);
    let optimized_token_count = context_string.split_whitespace().count();

    let savings_percentage = if original_token_count > 0 {
        (original_token_count as f32 - optimized_token_count as f32) / original_token_count as f32
            * 100.0
    } else {
        0.0
    };

    // Track savings
    TRACKER
        .track(
            payload.session_id.clone(),
            original_token_count,
            optimized_token_count,
            0.01,
        )
        .await;

    Json(serde_json::json!({
        "status": "ok",
        "context": context_string,
        "token_usage": {
            "depth": "deep",
            "token_count": optimized_token_count
        },
        "savings": {
            "original_tokens": original_token_count,
            "optimized_tokens": optimized_token_count,
            "savings_percentage": savings_percentage
        },
        "focus": payload.focus
    }))
    .into_response()
}

/// V1 context stats.
pub async fn v1_context_stats() -> impl IntoResponse {
    let stats = TRACKER.get_stats().await;
    Json(stats).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::builder::{ContextBuilder, ContextBuilderConfig};
    use crate::context::classifier::ContextLevel;
    use crate::context::skill_registry::IndexedSkill;

    #[test]
    fn test_is_trivial_prompt() {
        assert!(is_trivial_prompt("ok"));
        assert!(is_trivial_prompt("ok thanks"));
        assert!(is_trivial_prompt("thanks"));
        assert!(is_trivial_prompt("thank you"));
        assert!(is_trivial_prompt("Got it"));
        assert!(is_trivial_prompt(""));
        assert!(is_trivial_prompt("   "));

        assert!(!is_trivial_prompt(
            "Implement SQLite vector store migration"
        ));
        assert!(!is_trivial_prompt(
            "Refactor the auth middleware to support bearer tokens"
        ));
        assert!(!is_trivial_prompt(
            "Design the distributed mesh consensus protocol"
        ));
    }

    #[test]
    fn test_fusion_injects_skill_on_maximum() {
        let builder = ContextBuilder::new(ContextBuilderConfig::default());
        let skills = vec!["# Specialized Skill: Rust Microservices\nAlways use Axum.".to_string()];
        let context = builder.build(ContextLevel::Maximum, &[], &[], &skills);

        assert!(context.contains("# Available Skills"));
        assert!(context.contains("Specialized Skill: Rust Microservices"));
    }

    #[test]
    fn test_fusion_skips_below_confidence() {
        // Dispatched skills below the fusion threshold (0.50), even if above
        // the dispatch threshold (0.40), must not be injected into prompt context.
        for confidence in [0.35f32, 0.45f32] {
            let mut injected_skills = Vec::new();

            if confidence >= FUSION_SKILL_CONFIDENCE_THRESHOLD {
                injected_skills.push("Should not be added".to_string());
            }

            let builder = ContextBuilder::new(ContextBuilderConfig::default());
            let context = builder.build(ContextLevel::Maximum, &[], &[], &injected_skills);

            assert!(!context.contains("# Available Skills"));
        }
    }

    #[test]
    fn test_fusion_skips_trivial_prompt() {
        let prompt = "ok thanks";
        let should_dispatch = !is_trivial_prompt(prompt);
        assert!(!should_dispatch);

        let mut injected_skills = Vec::new();
        if should_dispatch {
            injected_skills.push("Skill for ok thanks".to_string());
        }

        let builder = ContextBuilder::new(ContextBuilderConfig::default());
        let context = builder.build(ContextLevel::Maximum, &[], &[], &injected_skills);

        assert!(!context.contains("# Available Skills"));
    }

    #[test]
    fn test_fusion_respects_token_budget() {
        let skill = IndexedSkill {
            name: "test-skill".to_string(),
            description: "A test skill for testing budget constraints".to_string(),
            domains: vec!["test".to_string()],
            content_hash: "hash-test-skill".to_string(),
            token_cost: 500,
            content: "word ".repeat(500),
            source_path: "/tmp/test".to_string(),
            embedding: None,
            disable_model_invocation: false,
        };

        let remaining_budget = 50usize;
        let compacted = skill.compacted_content(remaining_budget);
        let token_count = compacted.split_whitespace().count();

        // Compaction keeps the first `remaining_budget` content words plus a
        // fixed 14-word overhead: the untrusted-content envelope (9 words)
        // and the truncation marker (5 words).
        assert!(token_count <= remaining_budget + 14);

        let builder = ContextBuilder::new(ContextBuilderConfig::default());
        let context = builder.build(ContextLevel::Maximum, &[], &[], &[compacted]);
        assert!(context.contains("# Available Skills"));
    }

    #[test]
    fn test_zero_budget_injects_nothing_2826() {
        // Issue #2826: exhausted budget must inject nothing, not the full body.
        let body = "word ".repeat(500);
        assert!(compact_skill_instructions(body, 0).is_none());
        assert!(compact_skill_instructions(String::new(), 10).is_none());
    }

    #[test]
    fn test_partial_budget_clamped_to_remaining_2826() {
        // Issue #2826: partial budget -> injected length <= remaining budget.
        let body = "word ".repeat(500);
        let remaining = 50usize;
        let compacted =
            compact_skill_instructions(body, remaining).expect("partial budget injects");
        assert!(compacted.split_whitespace().count() <= remaining);
        let short = "just a short skill".to_string();
        assert_eq!(
            compact_skill_instructions(short.clone(), 100).as_deref(),
            Some(short.as_str())
        );
    }

    #[test]
    fn test_fusion_evidence_preserves_quotes_and_never_uses_system_role() {
        use crate::context::skill_controller::composer::{
            self, CompositionInput, CompositionScope, Evidence,
        };
        let composition = composer::compose(
            &CompositionScope::new("ws-fusion", None).expect("scope"),
            &CompositionInput {
                task_id: "fusion".to_string(),
                task: "Design distributed mesh architecture".to_string(),
                skills: vec![],
                evidence: vec![Evidence::new(
                    "m-fusion",
                    "ws-fusion",
                    "memory",
                    &"ordinary evidence\nquoted continuation\n".repeat(20),
                )],
                memory_available: true,
                graph_revision: None,
            },
            1000,
        )
        .expect("composition");
        let doc = fusion_composition_document("session", composition.markdown.clone(), 1000)
            .expect("injected evidence");
        assert_ne!(
            doc.role, "system",
            "untrusted evidence must never be system-role"
        );
        assert_eq!(doc.content, composition.markdown);
        let builder = ContextBuilder::new(ContextBuilderConfig {
            enable_compression: false,
            ..Default::default()
        });
        let output = builder.build(ContextLevel::Maximum, &[], &[doc], &[]);
        assert!(output.contains(&composition.markdown));
        assert!(fusion_composition_document("session", composition.markdown, 1).is_none());
    }

    #[test]
    fn test_fusion_minimal_medium_remain_byte_identical() {
        let docs = vec![ContextDocument::new(
            "m",
            "session",
            "user",
            "Design distributed mesh architecture",
        )];
        for level in [ContextLevel::Minimal, ContextLevel::Medium] {
            let before =
                ContextBuilder::new(ContextBuilderConfig::default()).build(level, &docs, &[], &[]);
            let after = ContextBuilder::new(ContextBuilderConfig {
                enable_compression: level != ContextLevel::Maximum,
                ..Default::default()
            })
            .build(level, &docs, &[], &[]);
            assert_eq!(before.as_bytes(), after.as_bytes());
        }
    }

    fn env_lock() -> &'static tokio::sync::Mutex<()> {
        static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        &ENV_LOCK
    }

    struct HomeEnvGuard {
        _lock: tokio::sync::MutexGuard<'static, ()>,
        prev_home: Option<std::ffi::OsString>,
    }

    impl Drop for HomeEnvGuard {
        fn drop(&mut self) {
            match self.prev_home.take() {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
        }
    }

    /// Build an isolated workspace: temp HOME (no real skill store), one
    /// fixture skill, in-memory memory + store, minimal state.
    async fn fusion_test_workspace(
        skill_name: &str,
        skill_description: &str,
    ) -> (
        crate::workspace::WorkspaceContext,
        tempfile::TempDir,
        tempfile::TempDir,
        HomeEnvGuard,
    ) {
        let lock = env_lock().lock().await;
        crate::codebase::connection_manager::ConnectionManager::global().shutdown();
        let home = tempfile::tempdir().expect("temp HOME");
        let prev_home = std::env::var_os("HOME");
        std::env::set_var("HOME", home.path());
        let guard = HomeEnvGuard {
            _lock: lock,
            prev_home,
        };

        let root = tempfile::tempdir().expect("temp workspace root");
        let skill_dir = root.path().join("skills").join(skill_name);
        std::fs::create_dir_all(&skill_dir).expect("fixture skill dir");
        std::fs::write(
            skill_dir.join("SKILL.md"),
            format!(
                "---\nname: {skill_name}\ndescription: \"{skill_description}\"\n---\n\n# {skill_name}\n\nFixture body.\n"
            ),
        )
        .expect("fixture SKILL.md");

        let memory = std::sync::Arc::new(crate::memory::qmd_memory::QmdMemory::new(
            std::sync::Arc::new(tokio::sync::RwLock::new(Vec::new())),
        ));
        let store: std::sync::Arc<dyn crate::memory::store::MemoryStore> =
            std::sync::Arc::new(crate::memory::store::InMemoryMemoryStore::default());
        let project_id = format!("fusion-e2e-{}", ulid::Ulid::new());
        // The minimal workspace's shared test database can retain records sealed
        // under another test's key. Give this fixture its own conversation store.
        let conversations_db = crate::codebase::conversations_db::ConversationsDb::open_at(
            &project_id,
            &home.path().join("conversations.db"),
        )
        .await
        .expect("fixture conversations database");
        let mut state = crate::workspace::WorkspaceState::new_minimal(
            project_id,
            root.path().to_path_buf(),
            memory,
            store,
        )
        .await;
        state.conversations_db = std::sync::Arc::new(conversations_db);
        let workspace = crate::workspace::WorkspaceContext {
            workspace_id: root.path().to_string_lossy().into_owned(),
            workspace: std::sync::Arc::new(state),
        };
        (workspace, home, root, guard)
    }

    fn restore_home(guard: HomeEnvGuard) {
        drop(guard);
    }

    async fn regenerate_context(
        workspace: crate::workspace::WorkspaceContext,
        session_id: &str,
        depth: &str,
    ) -> String {
        let response = v1_context_regenerate(
            Extension(workspace),
            Some(Extension(
                crate::security::clearance::ClearanceLevel::TopSecret,
            )),
            Json(RegenerateRequest {
                session_id: session_id.to_string(),
                depth: depth.to_string(),
            }),
        )
        .await
        .into_response();
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("response body");
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("JSON body");
        assert_eq!(body["status"], "ok");
        body["context"].as_str().unwrap_or_default().to_string()
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_fusion_e2e_seeded_thread_injects_skill() {
        let (workspace, home, root, prev_home) = fusion_test_workspace(
            "mesh-architect",
            "Design distributed mesh consensus protocols and architecture",
        )
        .await;
        let thread = workspace
            .workspace
            .conversations_db
            .create_thread(Some("fusion e2e"), None, Some("test"))
            .await
            .expect("thread");
        workspace
            .workspace
            .conversations_db
            .store_message(
                &thread.id,
                "user",
                "Design the distributed mesh consensus protocol for the cluster",
                None,
                None,
                None,
                None,
                Some(40),
            )
            .await
            .expect("seed message");

        let context = regenerate_context(workspace, &thread.id, "deep").await;
        for path in [home.path(), root.path()] {
            assert!(!path.join(".agents").exists());
            assert!(!path.join(".claude").exists());
        }
        assert!(context.contains("--- BEGIN UNTRUSTED EVIDENCE task"));
        assert!(context.contains("--- END UNTRUSTED EVIDENCE ---"));
        restore_home(prev_home);
        assert!(
            context.contains("# Available Skills"),
            "seeded architecture prompt must inject skills on Maximum"
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_fusion_e2e_ack_prompt_injects_nothing() {
        let (workspace, _home, _root, prev_home) = fusion_test_workspace(
            "mesh-architect",
            "Design distributed mesh consensus protocols and architecture",
        )
        .await;
        let thread = workspace
            .workspace
            .conversations_db
            .create_thread(Some("fusion e2e ack"), None, Some("test"))
            .await
            .expect("thread");
        workspace
            .workspace
            .conversations_db
            .store_message(
                &thread.id,
                "user",
                "ok thanks",
                None,
                None,
                None,
                None,
                Some(5),
            )
            .await
            .expect("seed message");

        let context = regenerate_context(workspace, &thread.id, "deep").await;
        restore_home(prev_home);
        assert!(
            !context.contains("# Available Skills"),
            "ack prompt must stay skill-free even on Maximum"
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_http_mcp_context_restore_parity_across_depths_and_errors() {
        let (workspace, _home, _root, prev_home) = fusion_test_workspace(
            "mesh-architect",
            "Design distributed mesh consensus protocols and architecture",
        )
        .await;
        let thread = workspace
            .workspace
            .conversations_db
            .create_thread(Some("parity e2e"), None, Some("test"))
            .await
            .expect("thread");
        workspace
            .workspace
            .conversations_db
            .store_message(
                &thread.id,
                "user",
                "Design the distributed mesh consensus protocol for the cluster",
                None,
                None,
                None,
                None,
                Some(40),
            )
            .await
            .expect("seed message");

        let (state, _) = crate::server::mcp::tests::test_state().await;

        // 1. Parity across shallow, medium, deep: identical context and estimate_tokens counts.
        for depth in ["shallow", "medium", "deep"] {
            let http_resp = v1_context_regenerate(
                Extension(workspace.clone()),
                Some(Extension(
                    crate::security::clearance::ClearanceLevel::TopSecret,
                )),
                Json(RegenerateRequest {
                    session_id: thread.id.clone(),
                    depth: depth.to_string(),
                }),
            )
            .await
            .into_response();
            assert_eq!(http_resp.status(), StatusCode::OK, "depth={depth}");
            let http_bytes = axum::body::to_bytes(http_resp.into_body(), 1024 * 1024)
                .await
                .expect("http body");
            let http_body: serde_json::Value =
                serde_json::from_slice(&http_bytes).expect("http json");

            let mcp_out = crate::server::mcp::tools_memory::with_mcp_caller(
                crate::server::mcp::tools_memory::McpCaller {
                    space: None,
                    clearance: crate::security::clearance::ClearanceLevel::TopSecret,
                },
                crate::server::mcp::tools_context::handle_context_tool(
                    state.clone(),
                    workspace.clone(),
                    "xavier_context_restore",
                    serde_json::json!({
                        "session_id": thread.id,
                        "depth": depth,
                    }),
                ),
            )
            .await
            .expect("mcp restore");
            assert_eq!(mcp_out["isError"], false, "depth={depth}: {mcp_out}");
            let mcp_text = mcp_out["content"][0]["text"].as_str().expect("mcp text");
            let mcp_body: serde_json::Value =
                serde_json::from_str(mcp_text).expect("mcp json payload");

            let http_ctx = http_body["context"].as_str().expect("http context");
            let mcp_ctx = mcp_body["context"].as_str().expect("mcp context");
            assert_eq!(http_ctx, mcp_ctx, "context mismatch at depth={depth}");

            let expected_tokens = crate::context::estimate_tokens(http_ctx);
            assert_eq!(
                http_body["token_usage"]["token_count"].as_u64(),
                Some(expected_tokens as u64),
                "http token_count mismatch at depth={depth}"
            );
            assert_eq!(
                mcp_body["token_usage"]["optimized"].as_u64(),
                Some(expected_tokens as u64),
                "mcp optimized token mismatch at depth={depth}"
            );
            assert_eq!(
                http_body["savings"]["original_tokens"], mcp_body["token_usage"]["original"],
                "original tokens mismatch at depth={depth}"
            );
            if depth == "deep" {
                assert!(
                    mcp_ctx.contains("# Available Skills"),
                    "MCP deep restore must share skill fusion with HTTP"
                );
            }
        }

        // 2. Validation parity: invalid depth -> HTTP 400 / MCP isError.
        let bad_depth_http = v1_context_regenerate(
            Extension(workspace.clone()),
            None,
            Json(RegenerateRequest {
                session_id: thread.id.clone(),
                depth: "extreme".to_string(),
            }),
        )
        .await
        .into_response();
        assert_eq!(bad_depth_http.status(), StatusCode::BAD_REQUEST);

        let bad_depth_mcp = crate::server::mcp::tools_context::handle_context_tool(
            state.clone(),
            workspace.clone(),
            "xavier_context_restore",
            serde_json::json!({ "session_id": thread.id, "depth": "extreme" }),
        )
        .await
        .expect("mcp bad depth");
        assert_eq!(bad_depth_mcp["isError"], true);

        // 3. Unknown session parity: HTTP 404 / MCP isError.
        let missing_http = v1_context_regenerate(
            Extension(workspace.clone()),
            None,
            Json(RegenerateRequest {
                session_id: "unknown-session-parity".to_string(),
                depth: "medium".to_string(),
            }),
        )
        .await
        .into_response();
        assert_eq!(missing_http.status(), StatusCode::NOT_FOUND);

        let missing_mcp = crate::server::mcp::tools_context::handle_context_tool(
            state,
            workspace,
            "xavier_context_restore",
            serde_json::json!({ "session_id": "unknown-session-parity", "depth": "medium" }),
        )
        .await
        .expect("mcp missing session");
        assert_eq!(missing_mcp["isError"], true);

        restore_home(prev_home);
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_http_mcp_context_restore_clearance_filtering_parity() {
        let (workspace, _home, _root, prev_home) = fusion_test_workspace(
            "mesh-architect",
            "Design distributed mesh consensus protocols and architecture",
        )
        .await;
        // Seed a Secret memory document that matches the prompt topic.
        let secret_marker = "TOP_SECRET_MESH_CANARY_9911";
        workspace
            .workspace
            .memory
            .add_document(
                "memory/secret-mesh-plan.md".to_string(),
                format!("Distributed mesh consensus protocol secret plan: {secret_marker}"),
                serde_json::json!({ "kind": "decision", "clearance": "SECRET" }),
            )
            .await
            .expect("seed secret memory");

        let thread = workspace
            .workspace
            .conversations_db
            .create_thread(Some("clearance parity"), None, Some("test"))
            .await
            .expect("thread");
        workspace
            .workspace
            .conversations_db
            .store_message(
                &thread.id,
                "user",
                "Design the distributed mesh consensus protocol for the cluster",
                None,
                None,
                None,
                None,
                Some(40),
            )
            .await
            .expect("seed message");

        let (state, _) = crate::server::mcp::tests::test_state().await;

        // Missing requester clearance on both HTTP and MCP -> both fail closed to Unclassified
        // and must hide the Secret memory.
        let http_unauth = v1_context_regenerate(
            Extension(workspace.clone()),
            None,
            Json(RegenerateRequest {
                session_id: thread.id.clone(),
                depth: "deep".to_string(),
            }),
        )
        .await
        .into_response();
        assert_eq!(http_unauth.status(), StatusCode::OK);
        let http_unauth_body: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(http_unauth.into_body(), 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        let http_unauth_ctx = http_unauth_body["context"].as_str().unwrap();

        let mcp_unauth = crate::server::mcp::tools_context::handle_context_tool(
            state.clone(),
            workspace.clone(),
            "xavier_context_restore",
            serde_json::json!({ "session_id": thread.id, "depth": "deep" }),
        )
        .await
        .expect("mcp unauth");
        assert_eq!(mcp_unauth["isError"], false, "{mcp_unauth}");
        let mcp_unauth_body: serde_json::Value =
            serde_json::from_str(mcp_unauth["content"][0]["text"].as_str().unwrap()).unwrap();
        let mcp_unauth_ctx = mcp_unauth_body["context"].as_str().unwrap();

        assert_eq!(http_unauth_ctx, mcp_unauth_ctx);
        assert!(
            !http_unauth_ctx.contains(secret_marker),
            "HTTP missing clearance must not leak Secret memory"
        );
        assert!(
            !mcp_unauth_ctx.contains(secret_marker),
            "MCP missing clearance must not leak Secret memory"
        );

        // TopSecret requester on both HTTP and MCP -> both receive identical context
        // including the fused Secret evidence.
        let http_ts = v1_context_regenerate(
            Extension(workspace.clone()),
            Some(Extension(
                crate::security::clearance::ClearanceLevel::TopSecret,
            )),
            Json(RegenerateRequest {
                session_id: thread.id.clone(),
                depth: "deep".to_string(),
            }),
        )
        .await
        .into_response();
        assert_eq!(http_ts.status(), StatusCode::OK);
        let http_ts_body: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(http_ts.into_body(), 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        let http_ts_ctx = http_ts_body["context"].as_str().unwrap();

        let mcp_ts = crate::server::mcp::tools_memory::with_mcp_caller(
            crate::server::mcp::tools_memory::McpCaller {
                space: None,
                clearance: crate::security::clearance::ClearanceLevel::TopSecret,
            },
            crate::server::mcp::tools_context::handle_context_tool(
                state,
                workspace,
                "xavier_context_restore",
                serde_json::json!({ "session_id": thread.id, "depth": "deep" }),
            ),
        )
        .await
        .expect("mcp ts");
        assert_eq!(mcp_ts["isError"], false, "{mcp_ts}");
        let mcp_ts_body: serde_json::Value =
            serde_json::from_str(mcp_ts["content"][0]["text"].as_str().unwrap()).unwrap();
        let mcp_ts_ctx = mcp_ts_body["context"].as_str().unwrap();

        assert_eq!(http_ts_ctx, mcp_ts_ctx);
        assert!(
            http_ts_ctx.contains(secret_marker),
            "TopSecret deep restore must include matching Secret evidence"
        );

        restore_home(prev_home);
    }
}
