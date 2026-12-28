//! Type definitions for System3
//!
//! Provides the implementation and data structures for this module's
//! responsibilities within the Xavier cognitive memory system.
use crate::memory::semantic_cache::SemanticCache;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Response del System 3
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetaObservations {
    pub reasoning_consistency: f64,
    pub bias_score: f64,
    pub confidence_drift: f64,
    pub dominant_framework: String,
}

impl Default for MetaObservations {
    fn default() -> Self {
        Self {
            reasoning_consistency: 1.0,
            bias_score: 0.0,
            confidence_drift: 0.0,
            dominant_framework: "neutral".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionResult {
    pub query: String,
    pub response: String,
    pub actions_taken: Vec<Action>,
    pub memory_updates: Vec<MemoryUpdate>,
    pub tool_calls: Vec<ToolCall>,
    pub success: bool,
    pub semantic_cache_hit: bool,
    pub llm_used: bool,
    pub model: Option<String>,
    pub meta_observations: Option<MetaObservations>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Action {
    pub action_type: ActionType,
    pub description: String,
    pub target: Option<String>,
    pub result: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ActionType {
    Response,
    MemoryStore,
    ToolExecution,
    BeliefUpdate,
    NoOp,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryUpdate {
    pub path: String,
    pub content: String,
    pub operation: MemoryOperation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum MemoryOperation {
    Create,
    Update,
    Delete,
    Compress,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub tool_name: String,
    pub arguments: serde_json::Value,
    pub result: Option<String>,
}

/// Config del Actor
#[derive(Clone)]
pub struct ActorConfig {
    pub use_llm: bool,
    pub max_actions: usize,
    pub semantic_cache: Option<Arc<SemanticCache>>,
    pub expected_mutation_epoch: Option<u64>,
    pub model_override: Option<String>,
    pub provider_override: Option<String>,
}

impl Default for ActorConfig {
    fn default() -> Self {
        Self {
            use_llm: true,
            max_actions: 5,
            semantic_cache: None,
            expected_mutation_epoch: None,
            model_override: None,
            provider_override: None,
        }
    }
}
