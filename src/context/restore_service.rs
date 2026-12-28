//! Shared context restoration service backing HTTP `POST /v1/context/regenerate`
//! and MCP `xavier_context_restore`.

use std::{collections::HashSet, path::PathBuf, sync::Arc, time::Duration};
use thiserror::Error;

use crate::codebase::conversations_db::validate_session_id;
use crate::context::skill_dispatcher::SkillDispatchRequest;
use crate::context::skill_registry::build_skill_registry;
use crate::context::{
    estimate_tokens, ContextBudgetConfig, ContextBuilder, ContextBuilderConfig, ContextDocument,
    ContextLevel, Orchestrator, SkillDispatcher,
};
use crate::observability::token_accounting::TRACKER;
use crate::security::clearance::ClearanceLevel;
use crate::server::http::context::{
    compact_skill_instructions, fusion_composition_document, is_trivial_prompt,
    FUSION_SKILL_CONFIDENCE_THRESHOLD,
};
use crate::workspace::WorkspaceContext;

pub const SESSION_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreDepth {
    Shallow,
    Medium,
    Deep,
}

impl RestoreDepth {
    pub fn parse(raw: &str) -> Result<Self, RestoreError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "shallow" => Ok(Self::Shallow),
            "medium" => Ok(Self::Medium),
            "deep" => Ok(Self::Deep),
            _ => Err(RestoreError::InvalidDepth(
                "depth must be one of shallow, medium, deep".into(),
            )),
        }
    }

    const fn spec(self) -> (&'static str, ContextLevel, usize, usize) {
        match self {
            Self::Shallow => ("shallow", ContextLevel::Minimal, 150, 2),
            Self::Medium => ("medium", ContextLevel::Medium, 800, 5),
            Self::Deep => ("deep", ContextLevel::Maximum, 2_400, 10),
        }
    }

    pub const fn as_str(self) -> &'static str {
        self.spec().0
    }
    pub const fn level(self) -> ContextLevel {
        self.spec().1
    }
    pub const fn token_budget(self) -> usize {
        self.spec().2
    }
    pub const fn max_docs(self) -> usize {
        self.spec().3
    }
}

#[derive(Debug, Clone)]
pub struct ContextRestoreRequest {
    pub session_id: String,
    pub depth: RestoreDepth,
    pub requester_clearance: ClearanceLevel,
    pub enable_skill_fusion: bool,
}

#[derive(Debug, Clone)]
pub struct ContextRestoreResult {
    pub session_id: String,
    pub depth: RestoreDepth,
    pub context: String,
    pub original_tokens: usize,
    pub optimized_tokens: usize,
    pub savings_percentage: f32,
    pub has_messages: bool,
}

#[derive(Debug, Error)]
pub enum RestoreError {
    #[error("{0}")]
    InvalidSessionId(String),
    #[error("{0}")]
    InvalidDepth(String),
    #[error("no saved context for session {0}")]
    SessionNotFound(String),
    #[error("session lookup for {0} timed out after {1}s")]
    SessionLookupTimeout(String, u64),
    #[error("context store unavailable for session {0}: {1}")]
    StoreUnavailable(String, String),
}

pub struct ContextRestoreService;

impl ContextRestoreService {
    pub async fn restore(
        workspace: &WorkspaceContext,
        request: ContextRestoreRequest,
    ) -> Result<ContextRestoreResult, RestoreError> {
        let sid = request.session_id.as_str();
        if sid.trim().is_empty() {
            return Err(RestoreError::InvalidSessionId(
                "session_id must be a non-empty string".into(),
            ));
        }
        validate_session_id(sid).map_err(|m| RestoreError::InvalidSessionId(m.to_string()))?;

        match tokio::time::timeout(
            SESSION_LOOKUP_TIMEOUT,
            workspace.workspace.session_has_context(sid),
        )
        .await
        {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => return Err(RestoreError::SessionNotFound(sid.into())),
            Ok(Err(e)) => return Err(RestoreError::StoreUnavailable(sid.into(), e.to_string())),
            Err(_) => {
                return Err(RestoreError::SessionLookupTimeout(
                    sid.into(),
                    SESSION_LOOKUP_TIMEOUT.as_secs(),
                ));
            }
        }

        let messages = workspace
            .workspace
            .conversations_db
            .get_thread_messages(sid)
            .await
            .map_err(|e| RestoreError::StoreUnavailable(sid.into(), e.to_string()))?;
        let own_ids: HashSet<String> = messages.iter().map(|m| m.id.clone()).collect();
        let has_messages = !messages.is_empty();
        let tok = |stored: Option<i64>, c: &str| {
            stored
                .filter(|&t| t > 0)
                .map_or_else(|| estimate_tokens(c), |t| t as usize)
        };
        let original_tokens: usize = messages.iter().map(|m| tok(m.tokens, &m.content)).sum();
        let docs: Vec<ContextDocument> = messages
            .into_iter()
            .map(|m| {
                let tc = tok(m.tokens, &m.content);
                ContextDocument::new(m.id, sid, m.role, m.content)
                    .with_token_count(tc)
                    .with_created_at(m.created_at)
            })
            .collect();

        let (level, budget, max_docs) = (
            request.depth.level(),
            request.depth.token_budget(),
            request.depth.max_docs(),
        );
        let mut cfg = ContextBudgetConfig::default();
        match level {
            ContextLevel::Minimal => {
                cfg.session_start_min_tokens = budget;
                cfg.session_start_min_docs = max_docs;
            }
            ContextLevel::Medium => {
                cfg.session_start_med_tokens = budget;
                cfg.session_start_med_docs = max_docs;
            }
            ContextLevel::Maximum => {
                cfg.session_start_max_tokens = budget;
                cfg.session_start_max_docs = max_docs;
            }
        }

        let orch = Orchestrator::with_budgets(cfg).with_memory(
            Arc::clone(&workspace.workspace.memory),
            Some(Arc::clone(&workspace.workspace.belief_graph)),
        );
        let plan = orch.session_start(sid, "restore context", &docs).await;
        let mut selected = orch.execute(&plan, &docs, sid).await;
        selected.retain(|d| own_ids.contains(&d.id));

        let (mut skills, mut memories) = (Vec::new(), Vec::new());
        if request.enable_skill_fusion && level == ContextLevel::Maximum {
            let prompt = docs
                .iter()
                .rev()
                .find(|d| d.role == "user")
                .or_else(|| docs.last())
                .map(|d| d.content.as_str())
                .unwrap_or("");
            if !is_trivial_prompt(prompt) {
                let registry = build_skill_registry(&PathBuf::from(&workspace.workspace_id)).await;
                let dispatcher =
                    SkillDispatcher::new(registry, Some(Arc::clone(&workspace.workspace.memory)))
                        .with_clearance(request.requester_clearance);
                let mut rem = budget.saturating_sub(selected.iter().map(|d| d.token_count).sum());
                let req = SkillDispatchRequest {
                    task: prompt.into(),
                    model_hint: None,
                    max_tokens: Some(rem),
                    project: None,
                };
                if let Ok(res) = dispatcher.dispatch(&req).await {
                    if res.confidence >= FUSION_SKILL_CONFIDENCE_THRESHOLD {
                        if let Some(doc) =
                            fusion_composition_document(sid, res.context_pack.composition, rem)
                        {
                            rem = rem.saturating_sub(doc.token_count);
                            memories.push(doc);
                        }
                        if let Some(s) =
                            compact_skill_instructions(res.context_pack.system_instructions, rem)
                        {
                            skills.push(s);
                        }
                    }
                }
            }
        }

        let mut context = ContextBuilder::new(ContextBuilderConfig {
            enable_compression: level != ContextLevel::Maximum,
            ..ContextBuilderConfig::default()
        })
        .build(level, &selected, &memories, &skills);
        if !has_messages {
            context.push_str("# Recent Messages\n(no messages recorded for this session)\n");
        }

        let optimized_tokens = estimate_tokens(&context);
        let savings_percentage = if original_tokens > 0 {
            (original_tokens as f32 - optimized_tokens as f32) / original_tokens as f32 * 100.0
        } else {
            0.0
        };
        TRACKER
            .track(sid.into(), original_tokens, optimized_tokens, 0.01)
            .await;

        Ok(ContextRestoreResult {
            session_id: sid.into(),
            depth: request.depth,
            context,
            original_tokens,
            optimized_tokens,
            savings_percentage,
            has_messages,
        })
    }
}
