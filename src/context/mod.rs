//! Context regeneration system.

pub mod bm25;
pub mod builder;
pub mod classifier;
pub mod dossier;
pub mod executor;
pub mod graph_retriever;
pub mod hybrid;
pub mod indexer;
pub mod manager;
pub mod monitoring;
pub mod orchestrator;
pub mod pipeline;
pub mod query_processor;
pub mod query_router;
pub mod regen_loop;
pub mod reranker;
pub mod restore_service;
pub mod skill_controller;
pub mod skill_dispatcher;
pub mod skill_registry;
pub mod skills;
pub mod timeline;
pub mod token_estimate;

#[cfg(test)]
mod tests_query_router;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

pub use builder::{
    get_project_context, matches_project_context, ContextBuilder, ContextBuilderConfig,
};
pub use classifier::{ContextClassifier, ContextLevel};
pub use executor::SkillExecutor;
pub use indexer::ContextIndexer;
pub use manager::ContextManager;
pub use monitoring::ContextMetrics;
pub use orchestrator::{ContextBudgetConfig, ExecutionPlan, HookKind, Orchestrator};
pub use pipeline::{ContextRegenerationPipeline, RecallMetrics};
pub use query_processor::QueryProcessor;
pub use regen_loop::{RegenDecision, RegenerationConfig, RegenerationLoop, SessionRegenStats};
pub use reranker::*;
pub use restore_service::{
    ContextRestoreRequest, ContextRestoreResult, ContextRestoreService, RestoreDepth, RestoreError,
    FUSION_SKILL_CONFIDENCE_THRESHOLD, SESSION_LOOKUP_TIMEOUT,
};
pub use skill_controller::manifest::Manifest as SkillManifest;
pub use skill_controller::plan::{ProjectionPlan, ResolvedRoots as SkillResolvedRoots};
pub use skill_controller::planner::build_plan as build_skill_plan;
pub use skill_controller::policy::FsPolicy as SkillFsPolicy;
pub use skill_controller::projector::{apply_plan as apply_skill_plan, ApplyReport, EntryOutcome};
pub use skill_controller::rollback::{rollback_transaction, RollbackOutcome, RollbackReport};
pub use skill_controller::state::Journal as SkillJournal;
pub use skill_dispatcher::{
    ContextPack, SkillDispatchRequest, SkillDispatchResult, SkillDispatcher,
};
pub use skill_registry::{cosine_similarity, skill_embed_text, IndexedSkill, SkillRegistry};
pub use skills::{Skill, SkillLoader};
pub use timeline::{TimeSlice, TimelineEngine, TimelineEventSummary, TimelineQuery};
pub use token_estimate::estimate_tokens;

/// Canonical unit used by context regeneration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContextDocument {
    pub id: String,
    pub session_id: String,
    pub role: String,
    pub content: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub tool_calls: Vec<String>,
    #[serde(default)]
    pub metadata: serde_json::Value,
    pub created_at: Timestamp,
    pub token_count: usize,
}

impl ContextDocument {
    /// New.
    pub fn new(
        id: impl Into<String>,
        session_id: impl Into<String>,
        role: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        let content = content.into();
        let token_count = estimate_tokens(&content);
        Self {
            id: id.into(),
            session_id: session_id.into(),
            role: role.into(),
            token_count,
            content,
            path: String::new(),
            tool_calls: Vec::new(),
            metadata: serde_json::Value::Null,
            created_at: Timestamp::now(),
        }
    }

    /// With path.
    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        self.path = path.into();
        self
    }

    /// Checks if this document matches the given project_id.
    pub fn matches_project(&self, project_id: &str) -> bool {
        builder::matches_project_context(self, project_id)
    }

    /// With tool calls.
    pub fn with_tool_calls(mut self, tool_calls: Vec<String>) -> Self {
        self.tool_calls = tool_calls;
        self
    }

    /// With metadata.
    pub fn with_metadata(mut self, metadata: serde_json::Value) -> Self {
        self.metadata = metadata;
        self
    }

    /// With created at.
    pub fn with_created_at(mut self, created_at: Timestamp) -> Self {
        self.created_at = created_at;
        self
    }

    /// With token count.
    pub fn with_token_count(mut self, token_count: usize) -> Self {
        self.token_count = token_count;
        self
    }
}
