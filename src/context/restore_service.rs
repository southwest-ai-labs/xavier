//! Shared context restoration service backing both HTTP `POST /v1/context/regenerate`
//! and MCP `xavier_context_restore`.
//!
//! Centralizes the canonical depth-to-budget table, strict depth and session validation,
//! bounded session existence checks, optional deep-mode `SkillDispatcher` fusion with
//! clearance propagation, and unified token estimation via [`crate::context::estimate_tokens`].

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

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
use crate::workspace::WorkspaceContext;

/// Upper bound for bounded session existence lookups in [`ContextRestoreService`].
pub const SESSION_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Canonical token budget for `shallow` (`Minimal`) context restoration.
pub const SHALLOW_TOKEN_BUDGET: usize = 150;
/// Canonical token budget for `medium` (`Medium`) context restoration.
pub const MEDIUM_TOKEN_BUDGET: usize = 800;
/// Canonical token budget for `deep` (`Maximum`) context restoration.
pub const DEEP_TOKEN_BUDGET: usize = 2_400;

/// Canonical max document count for `shallow` (`Minimal`) context restoration.
pub const SHALLOW_MAX_DOCS: usize = 2;
/// Canonical max document count for `medium` (`Medium`) context restoration.
pub const MEDIUM_MAX_DOCS: usize = 5;
/// Canonical max document count for `deep` (`Maximum`) context restoration.
pub const DEEP_MAX_DOCS: usize = 10;

/// Minimum confidence score required to inject skills during Maximum-level context fusion.
///
/// Distinct from dispatch threshold ([`crate::context::skill_dispatcher::MIN_DISPATCH_CONFIDENCE`] at 0.40),
/// context fusion requires higher confidence (0.50) to prevent weak skill matches from polluting
/// prompt token budgets.
pub const FUSION_SKILL_CONFIDENCE_THRESHOLD: f32 = 0.5;

const _: () =
    assert!(FUSION_SKILL_CONFIDENCE_THRESHOLD > 0.0 && FUSION_SKILL_CONFIDENCE_THRESHOLD <= 1.0);
const _: () = assert!(
    crate::context::skill_dispatcher::MIN_DISPATCH_CONFIDENCE < FUSION_SKILL_CONFIDENCE_THRESHOLD
);

/// Canonical restoration depth shared across HTTP and MCP surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreDepth {
    Shallow,
    Medium,
    Deep,
}

impl RestoreDepth {
    /// Strictly parse a depth string (`shallow`, `medium`, or `deep`, case-insensitive).
    pub fn parse(raw: &str) -> Result<Self, RestoreError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "shallow" => Ok(Self::Shallow),
            "medium" => Ok(Self::Medium),
            "deep" => Ok(Self::Deep),
            _ => Err(RestoreError::InvalidDepth(
                "depth must be one of shallow, medium, deep".to_string(),
            )),
        }
    }

    /// Canonical lowercase representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shallow => "shallow",
            Self::Medium => "medium",
            Self::Deep => "deep",
        }
    }

    /// Corresponding [`ContextLevel`].
    pub const fn level(self) -> ContextLevel {
        match self {
            Self::Shallow => ContextLevel::Minimal,
            Self::Medium => ContextLevel::Medium,
            Self::Deep => ContextLevel::Maximum,
        }
    }

    /// Canonical token budget for this depth (`150 / 800 / 2400`).
    pub const fn token_budget(self) -> usize {
        match self {
            Self::Shallow => SHALLOW_TOKEN_BUDGET,
            Self::Medium => MEDIUM_TOKEN_BUDGET,
            Self::Deep => DEEP_TOKEN_BUDGET,
        }
    }

    /// Canonical maximum document count for this depth (`2 / 5 / 10`).
    pub const fn max_docs(self) -> usize {
        match self {
            Self::Shallow => SHALLOW_MAX_DOCS,
            Self::Medium => MEDIUM_MAX_DOCS,
            Self::Deep => DEEP_MAX_DOCS,
        }
    }
}

/// Request parameters for [`ContextRestoreService::restore`].
#[derive(Debug, Clone)]
pub struct ContextRestoreRequest {
    pub session_id: String,
    pub depth: RestoreDepth,
    pub requester_clearance: ClearanceLevel,
    /// When `true` and `depth == RestoreDepth::Deep`, dispatches the latest
    /// non-trivial prompt through [`SkillDispatcher`] using `requester_clearance`.
    pub enable_skill_fusion: bool,
}

impl ContextRestoreRequest {
    pub fn new(
        session_id: impl Into<String>,
        depth: RestoreDepth,
        requester_clearance: ClearanceLevel,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            depth,
            requester_clearance,
            enable_skill_fusion: true,
        }
    }

    pub fn with_skill_fusion(mut self, enabled: bool) -> Self {
        self.enable_skill_fusion = enabled;
        self
    }
}

/// Result returned by [`ContextRestoreService::restore`].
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

/// Errors produced by [`ContextRestoreService`].
#[derive(Debug, Error)]
pub enum RestoreError {
    #[error("{0}")]
    InvalidSessionId(String),
    #[error("{0}")]
    InvalidDepth(String),
    #[error("no saved context for session {session_id}")]
    SessionNotFound { session_id: String },
    #[error("session lookup for {session_id} timed out after {timeout_secs}s")]
    SessionLookupTimeout {
        session_id: String,
        timeout_secs: u64,
    },
    #[error("context store unavailable for session {session_id}: {message}")]
    StoreUnavailable { session_id: String, message: String },
}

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

/// Truncate fused skill instructions to the remaining token budget.
/// Returns `None` when there is no budget left, so the caller injects
/// nothing instead of the full untruncated body (issue #2826).
pub fn compact_skill_instructions(instructions: String, remaining_budget: usize) -> Option<String> {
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

/// Wrap composed skill-controller evidence into an untrusted `context`-role
/// document if it fits within `remaining_budget`.
pub fn fusion_composition_document(
    session_id: &str,
    composition: String,
    remaining_budget: usize,
) -> Option<ContextDocument> {
    let tokens = estimate_tokens(&composition).max(composition.split_whitespace().count());
    if composition.is_empty() || tokens > remaining_budget {
        return None;
    }
    Some(
        ContextDocument::new("task-composition", session_id, "context", composition)
            .with_token_count(tokens)
            .with_metadata(serde_json::json!({ "is_external": true })),
    )
}

/// Shared context restoration service used by HTTP and MCP handlers.
pub struct ContextRestoreService;

impl ContextRestoreService {
    /// Validate inputs, verify bounded session existence, orchestrate message
    /// selection, optionally run deep-mode skill fusion, build the context block,
    /// count tokens via [`estimate_tokens`], and record savings in [`TRACKER`].
    pub async fn restore(
        workspace: &WorkspaceContext,
        request: ContextRestoreRequest,
    ) -> Result<ContextRestoreResult, RestoreError> {
        let session_id = request.session_id.as_str();
        if session_id.trim().is_empty() {
            return Err(RestoreError::InvalidSessionId(
                "session_id must be a non-empty string".to_string(),
            ));
        }
        if let Err(message) = validate_session_id(session_id) {
            return Err(RestoreError::InvalidSessionId(message.to_string()));
        }

        // Bounded existence check: unknown sessions must fail fast without
        // reaching expensive orchestrator or skill-dispatch paths.
        match tokio::time::timeout(
            SESSION_LOOKUP_TIMEOUT,
            workspace.workspace.session_has_context(session_id),
        )
        .await
        {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => {
                return Err(RestoreError::SessionNotFound {
                    session_id: session_id.to_string(),
                });
            }
            Ok(Err(e)) => {
                return Err(RestoreError::StoreUnavailable {
                    session_id: session_id.to_string(),
                    message: e.to_string(),
                });
            }
            Err(_) => {
                return Err(RestoreError::SessionLookupTimeout {
                    session_id: session_id.to_string(),
                    timeout_secs: SESSION_LOOKUP_TIMEOUT.as_secs(),
                });
            }
        }

        let messages = workspace
            .workspace
            .conversations_db
            .get_thread_messages(session_id)
            .await
            .map_err(|e| RestoreError::StoreUnavailable {
                session_id: session_id.to_string(),
                message: e.to_string(),
            })?;

        let own_ids: HashSet<String> = messages.iter().map(|m| m.id.clone()).collect();
        let has_messages = !messages.is_empty();

        let original_tokens: usize = messages
            .iter()
            .map(|m| {
                let tokens = m.tokens.unwrap_or(0) as usize;
                if tokens > 0 {
                    tokens
                } else {
                    estimate_tokens(&m.content)
                }
            })
            .sum();

        let context_docs: Vec<ContextDocument> = messages
            .into_iter()
            .map(|m| {
                let token_count = m.tokens.unwrap_or(0) as usize;
                let token_count = if token_count > 0 {
                    token_count
                } else {
                    estimate_tokens(&m.content)
                };
                ContextDocument::new(m.id, session_id, m.role, m.content)
                    .with_token_count(token_count)
                    .with_created_at(m.created_at)
            })
            .collect();

        let level = request.depth.level();
        let token_budget = request.depth.token_budget();
        let max_docs = request.depth.max_docs();

        let mut budget_config = ContextBudgetConfig::default();
        match level {
            ContextLevel::Minimal => {
                budget_config.session_start_min_tokens = token_budget;
                budget_config.session_start_min_docs = max_docs;
            }
            ContextLevel::Medium => {
                budget_config.session_start_med_tokens = token_budget;
                budget_config.session_start_med_docs = max_docs;
            }
            ContextLevel::Maximum => {
                budget_config.session_start_max_tokens = token_budget;
                budget_config.session_start_max_docs = max_docs;
            }
        }

        let orchestrator = Orchestrator::with_budgets(budget_config).with_memory(
            Arc::clone(&workspace.workspace.memory),
            Some(Arc::clone(&workspace.workspace.belief_graph)),
        );

        let plan = orchestrator
            .session_start(session_id, "restore context", &context_docs)
            .await;
        let mut selected_docs = orchestrator.execute(&plan, &context_docs, session_id).await;
        // Only the session's own messages count as its history.
        selected_docs.retain(|d| own_ids.contains(&d.id));

        let mut injected_skills: Vec<String> = Vec::new();
        let mut injected_memories: Vec<ContextDocument> = Vec::new();

        if request.enable_skill_fusion && level == ContextLevel::Maximum {
            let latest_prompt = context_docs
                .iter()
                .rev()
                .find(|d| d.role == "user")
                .map(|d| d.content.as_str())
                .or_else(|| context_docs.last().map(|d| d.content.as_str()))
                .unwrap_or("");

            if !is_trivial_prompt(latest_prompt) {
                let workspace_root = PathBuf::from(&workspace.workspace_id);
                let registry = build_skill_registry(&workspace_root).await;
                let memory = Arc::clone(&workspace.workspace.memory);
                let dispatcher = SkillDispatcher::new(registry, Some(memory))
                    .with_clearance(request.requester_clearance);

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
                            session_id,
                            result.context_pack.composition,
                            remaining_budget,
                        ) {
                            remaining_budget = remaining_budget.saturating_sub(doc.token_count);
                            injected_memories.push(doc);
                        }

                        if !result.context_pack.system_instructions.is_empty() {
                            if let Some(compacted) = compact_skill_instructions(
                                result.context_pack.system_instructions,
                                remaining_budget,
                            ) {
                                injected_skills.push(compacted);
                            }
                        }
                    }
                }
            }
        }

        let builder_config = ContextBuilderConfig {
            enable_compression: level != ContextLevel::Maximum,
            ..ContextBuilderConfig::default()
        };
        let builder = ContextBuilder::new(builder_config);
        let mut context =
            builder.build(level, &selected_docs, &injected_memories, &injected_skills);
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
            .track(
                session_id.to_string(),
                original_tokens,
                optimized_tokens,
                0.01,
            )
            .await;

        Ok(ContextRestoreResult {
            session_id: session_id.to_string(),
            depth: request.depth,
            context,
            original_tokens,
            optimized_tokens,
            savings_percentage,
            has_messages,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_depth_table() {
        assert_eq!(
            RestoreDepth::parse("shallow").unwrap(),
            RestoreDepth::Shallow
        );
        assert_eq!(RestoreDepth::parse("MEDIUM").unwrap(), RestoreDepth::Medium);
        assert_eq!(RestoreDepth::parse(" deep ").unwrap(), RestoreDepth::Deep);
        assert!(RestoreDepth::parse("extreme").is_err());
        assert!(RestoreDepth::parse("").is_err());

        assert_eq!(RestoreDepth::Shallow.token_budget(), 150);
        assert_eq!(RestoreDepth::Medium.token_budget(), 800);
        assert_eq!(RestoreDepth::Deep.token_budget(), 2400);

        assert_eq!(RestoreDepth::Shallow.max_docs(), 2);
        assert_eq!(RestoreDepth::Medium.max_docs(), 5);
        assert_eq!(RestoreDepth::Deep.max_docs(), 10);

        assert_eq!(RestoreDepth::Shallow.level(), ContextLevel::Minimal);
        assert_eq!(RestoreDepth::Medium.level(), ContextLevel::Medium);
        assert_eq!(RestoreDepth::Deep.level(), ContextLevel::Maximum);
    }
}
