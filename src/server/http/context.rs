//! Context regeneration API handlers.

use axum::{extract::Json, http::StatusCode, response::IntoResponse, Extension};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::codebase::conversations_db::Message;
use crate::context::{
    ContextBudgetConfig, ContextBuilder, ContextBuilderConfig, ContextDocument, ContextLevel,
    Orchestrator,
};
use crate::observability::token_accounting::TRACKER;
use crate::workspace::WorkspaceContext;

/// Minimum confidence score required to inject skills during Maximum-level context fusion.
///
/// Distinct from dispatch threshold ([`crate::context::skill_dispatcher::MIN_DISPATCH_CONFIDENCE`] at 0.40),
/// context fusion requires higher confidence (0.50) to prevent weak skill matches from polluting
/// prompt token budgets.
pub const FUSION_SKILL_CONFIDENCE_THRESHOLD: f32 = 0.5;

/// Backward-compatible alias for [`FUSION_SKILL_CONFIDENCE_THRESHOLD`].
pub const SKILL_CONFIDENCE_THRESHOLD: f32 = FUSION_SKILL_CONFIDENCE_THRESHOLD;

const _: () =
    assert!(FUSION_SKILL_CONFIDENCE_THRESHOLD > 0.0 && FUSION_SKILL_CONFIDENCE_THRESHOLD <= 1.0);
const _: () = assert!(
    crate::context::skill_dispatcher::MIN_DISPATCH_CONFIDENCE < FUSION_SKILL_CONFIDENCE_THRESHOLD
);

/// Predicate to check if a prompt is trivial (acknowledgments, greetings, very short confirmations).
/// Such prompts skip skill dispatch entirely (0 ms path).
pub fn is_trivial_prompt(prompt: &str) -> bool {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return true;
    }

    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.len() > 5 {
        return false;
    }

    let normalized: String = trimmed
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect();

    let clean = normalized.trim();
    matches!(
        clean,
        "ok" | "ok thanks"
            | "ok thank you"
            | "thanks"
            | "thank you"
            | "thx"
            | "yes"
            | "yeah"
            | "yep"
            | "no"
            | "nope"
            | "sure"
            | "got it"
            | "understood"
            | "cool"
            | "great"
            | "hello"
            | "hi"
            | "hey"
            | "good morning"
            | "good afternoon"
            | "good evening"
            | "bye"
            | "goodbye"
            | "done"
            | "proceed"
            | "continue"
            | "k"
    )
}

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
    pub budget: usize,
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

/// Truncate fused skill instructions to the remaining token budget.
/// Returns `None` when there is no budget left, so the caller injects
/// nothing instead of the full untruncated body (issue #2826).
pub(crate) fn compact_skill_instructions(
    instructions: String,
    remaining_budget: usize,
) -> Option<String> {
    if instructions.is_empty() || remaining_budget == 0 {
        return None;
    }
    let words: Vec<&str> = instructions.split_whitespace().collect();
    if words.len() > remaining_budget {
        Some(words[..remaining_budget].join(" "))
    } else {
        Some(instructions)
    }
}

pub(crate) fn fusion_composition_document(
    session_id: &str,
    composition: String,
    remaining_budget: usize,
) -> Option<ContextDocument> {
    let tokens = crate::context::token_estimate::estimate_tokens(&composition)
        .max(composition.split_whitespace().count());
    if composition.is_empty() || tokens > remaining_budget {
        return None;
    }
    Some(
        ContextDocument::new("task-composition", session_id, "context", composition)
            .with_token_count(tokens)
            .with_metadata(serde_json::json!({ "is_external": true })),
    )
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
    use crate::server::context_contract::{
        budget_config_for, compute_savings_percentage, estimate_context_tokens,
        message_token_count, parse_context_depth,
    };

    if payload.session_id.trim().is_empty() {
        return crate::error::ApiError::validation("session_id is required").into_response();
    }
    let spec = match parse_context_depth(&payload.depth) {
        Ok(spec) => spec,
        Err(message) => return crate::error::ApiError::validation(message).into_response(),
    };
    let level = spec.level;
    let token_budget = spec.token_budget;

    match workspace
        .workspace
        .session_has_context(&payload.session_id)
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            return crate::error::ApiError::not_found(format!(
                "no saved context for session {}",
                payload.session_id
            ))
            .into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Failed to check session: {}", e) })),
            )
                .into_response();
        }
    }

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
        .map(|m| message_token_count(m.tokens, &m.content))
        .sum();

    // Convert messages to ContextDocuments
    let context_docs: Vec<ContextDocument> = messages
        .into_iter()
        .map(|m| {
            let token_count = message_token_count(m.tokens, &m.content);
            ContextDocument::new(m.id, &payload.session_id, m.role, m.content)
                .with_token_count(token_count)
                .with_created_at(m.created_at)
        })
        .collect();

    // 2. Use Orchestrator to select relevant documents
    let budget_config = budget_config_for(spec);

    let orchestrator = Orchestrator::with_budgets(budget_config).with_memory(
        Arc::clone(&workspace.workspace.memory),
        Some(Arc::clone(&workspace.workspace.belief_graph)),
    );

    let plan = orchestrator
        .session_start(&payload.session_id, "regenerate context", &context_docs)
        .await;
    let selected_docs = orchestrator
        .execute(&plan, &context_docs, &payload.session_id)
        .await;

    // 3. Skill Dispatch on Maximum Level (Session Fusion)
    let mut injected_skills: Vec<String> = Vec::new();
    let mut injected_memories: Vec<ContextDocument> = Vec::new();

    if level == ContextLevel::Maximum {
        // Extract latest prompt from context documents
        let latest_prompt = context_docs
            .iter()
            .rev()
            .find(|d| d.role == "user")
            .map(|d| d.content.as_str())
            .or_else(|| context_docs.last().map(|d| d.content.as_str()))
            .unwrap_or("");

        if !is_trivial_prompt(latest_prompt) {
            use crate::context::skill_dispatcher::SkillDispatchRequest;
            use crate::context::skill_registry::build_skill_registry;
            use crate::context::SkillDispatcher;

            let workspace_root = std::path::PathBuf::from(&workspace.workspace_id);
            let registry = build_skill_registry(&workspace_root).await;
            let memory = workspace.workspace.memory.clone();
            let dispatcher = SkillDispatcher::new(registry, Some(memory)).with_clearance(
                requester
                    .map(|Extension(level)| level)
                    .unwrap_or_else(crate::security::clearance::default_clearance),
            );

            let selected_tokens: usize = selected_docs.iter().map(|d| d.token_count).sum();
            let remaining_budget = token_budget.saturating_sub(selected_tokens);
            let dispatch_request = SkillDispatchRequest {
                task: latest_prompt.to_string(),
                model_hint: None,
                max_tokens: Some(remaining_budget),
                project: None,
            };

            if let Ok(result) = dispatcher.dispatch(&dispatch_request).await {
                if result.confidence >= FUSION_SKILL_CONFIDENCE_THRESHOLD {
                    let mut remaining_budget = remaining_budget;
                    if let Some(doc) = fusion_composition_document(
                        &payload.session_id,
                        result.context_pack.composition,
                        remaining_budget,
                    ) {
                        remaining_budget = remaining_budget.saturating_sub(doc.token_count);
                        injected_memories.push(doc);
                    }

                    if !result.context_pack.system_instructions.is_empty() {
                        let instructions = result.context_pack.system_instructions;
                        if let Some(compacted) =
                            compact_skill_instructions(instructions, remaining_budget)
                        {
                            injected_skills.push(compacted);
                        }
                    }
                }
            }
        }
    }

    // 4. Build optimized context
    let builder_config = ContextBuilderConfig {
        enable_compression: level != ContextLevel::Maximum,
        ..ContextBuilderConfig::default()
    };
    let builder = ContextBuilder::new(builder_config);

    let context_string = builder.build(level, &selected_docs, &injected_memories, &injected_skills);
    let optimized_token_count = estimate_context_tokens(&context_string);

    let savings_percentage =
        compute_savings_percentage(original_token_count, optimized_token_count);

    // Track savings (assume 0.01 USD per 1k tokens as default for now)
    TRACKER
        .track(
            payload.session_id.clone(),
            original_token_count,
            optimized_token_count,
            0.01,
        )
        .await;

    Json(RegenerateResponse {
        status: "ok".to_string(),
        context: context_string,
        token_usage: TokenUsage {
            depth: spec.depth.to_string(),
            token_count: optimized_token_count,
            budget: token_budget,
        },
        savings: TokenSavings {
            original_tokens: original_token_count,
            optimized_tokens: optimized_token_count,
            savings_percentage,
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
    async fn test_mcp_context_restore_uses_shared_service_with_fusion_and_clearance() {
        use crate::security::clearance::ClearanceLevel;
        use crate::server::mcp::{
            tools_context::handle_context_tool,
            tools_memory::{with_mcp_caller, McpCaller},
        };

        let (ws, _h, _r, prev) = fusion_test_workspace(
            "mesh-architect",
            "Design distributed mesh consensus protocols and architecture",
        )
        .await;
        let canary = "TOP_SECRET_MESH_CANARY_9911";
        let mem = &ws.workspace.memory;
        let doc = format!("Distributed mesh consensus protocol secret plan: {canary}");
        let meta = serde_json::json!({ "kind": "decision", "clearance": "SECRET" });
        mem.add_document("memory/secret.md".into(), doc, meta)
            .await
            .unwrap();
        let db = &ws.workspace.conversations_db;
        let tid = db
            .create_thread(Some("p"), None, Some("t"))
            .await
            .unwrap()
            .id;
        let msg = "Design the distributed mesh consensus protocol for the cluster";
        db.store_message(&tid, "user", msg, None, None, None, None, Some(40))
            .await
            .unwrap();
        let (st, _) = crate::server::mcp::tests::test_state().await;
        let call = |sid: &str, depth: &str, clr: ClearanceLevel| {
            let (st, ws) = (st.clone(), ws.clone());
            let args = serde_json::json!({"session_id": sid, "depth": depth});
            async move {
                let caller = McpCaller {
                    space: None,
                    clearance: clr,
                };
                let f = handle_context_tool(st, ws, "xavier_context_restore", args);
                let raw = with_mcp_caller(caller, f).await.unwrap();
                let txt = raw["content"][0]["text"].as_str().unwrap_or("");
                let body: serde_json::Value = serde_json::from_str(txt).unwrap_or_default();
                (raw["isError"].as_bool().unwrap_or(true), body)
            }
        };

        let (err, top) = call(&tid, "deep", ClearanceLevel::TopSecret).await;
        let ctx = top["context"].as_str().unwrap();
        assert!(!err && ctx.contains("# Available Skills") && ctx.contains(canary));
        assert_eq!(
            top["token_usage"]["optimized"].as_u64(),
            Some(crate::context::estimate_tokens(ctx) as u64)
        );
        let (err, low) = call(&tid, "deep", ClearanceLevel::Unclassified).await;
        assert!(!err && !low["context"].as_str().unwrap().contains(canary));
        assert!(call(&tid, "extreme", ClearanceLevel::Unclassified).await.0);
        assert!(
            call(
                "unknown-restore-svc",
                "medium",
                ClearanceLevel::Unclassified
            )
            .await
            .0
        );
        restore_home(prev);
    }
}
