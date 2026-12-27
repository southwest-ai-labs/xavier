//! Request and response types for the CLI HTTP API.
//!
//! This module defines the data structures used for communication between the
//! CLI and external clients, covering memory search, code analysis, and agent management.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use xavier::memory::schema::{ContextZone, FederatedSearchRequest, MemoryQueryFilters};

#[derive(Debug, Deserialize)]
pub struct SearchPayload {
    pub query: String,
    #[serde(default = "default_limit")]
    pub limit: usize,
    #[serde(default, rename = "filters")]
    pub filters: Option<MemoryQueryFilters>,
    #[serde(default)]
    pub active_zones: Option<Vec<ContextZone>>,
    /// Whether to apply `parse_zones_from_prompt` when `active_zones` is omitted (default `true`).
    #[serde(default)]
    pub infer_zones: Option<bool>,
    /// Explicit override for `filters.primary_only` (default `true` across all surfaces).
    #[serde(default)]
    pub primary_only: Option<bool>,
    /// Requested retrieval mode: `"hybrid"` (default), `"bm25"`, or `"semantic"`.
    #[serde(default)]
    pub search_mode: Option<String>,
    /// Convenience top-level opt-in for telemetry/noise namespaces
    /// (`activity/*`, `gestalt/thinking/*`, auto activity/insight records),
    /// which general search excludes by default. Equivalent to setting
    /// `filters.include_activity = true`.
    #[serde(default)]
    pub include_activity: Option<bool>,
    /// Opt-in for space tokens: also search the memory of spaces that granted
    /// this space a read link (read-only, results tagged `source_space`).
    #[serde(default)]
    pub include_linked: Option<bool>,
    /// Omit embedding vectors from `/memory/search` results by default.
    /// Opt in with `include_embeddings: true` to include the full
    /// `embedding` vector of every hit in the response.
    #[serde(default)]
    pub include_embeddings: Option<bool>,
}

/// Unified filter options shared by `xavier search` and `xavier recall`.
#[derive(Debug, Clone, Default)]
pub struct CliSearchOptions {
    pub clusters: Vec<String>,
    pub levels: Vec<String>,
    pub project: Option<String>,
    pub agent_id: Option<String>,
    pub scope: Option<String>,
    pub kinds: Vec<String>,
    pub path_prefix: Option<String>,
    pub include_activity: bool,
    pub active_zones: Vec<String>,
    pub offline_ok: bool,
}

impl CliSearchOptions {
    /// Convert CLI filter flags into canonical [`MemoryQueryFilters`] and optional `active_zones`.
    pub fn to_filters_and_zones(
        &self,
    ) -> anyhow::Result<(MemoryQueryFilters, Option<Vec<ContextZone>>)> {
        let parsed_levels = self
            .levels
            .iter()
            .map(|l| xavier::memory::schema::MemoryLevel::parse(l))
            .collect::<Vec<_>>();

        let mut parsed_kinds = Vec::with_capacity(self.kinds.len());
        for raw_kind in &self.kinds {
            let trimmed = raw_kind.trim();
            if trimmed.is_empty() {
                continue;
            }
            let kind = xavier::memory::schema::MemoryKind::parse(trimmed).ok_or_else(|| {
                anyhow::anyhow!("Invalid --kind value '{trimmed}': unrecognized memory kind")
            })?;
            parsed_kinds.push(kind);
        }

        let parsed_zones = self
            .active_zones
            .iter()
            .filter(|z| !z.trim().is_empty())
            .map(|z| ContextZone::parse(z))
            .collect::<Vec<_>>();

        let filters = MemoryQueryFilters {
            cluster_ids: (!self.clusters.is_empty()).then(|| self.clusters.clone()),
            levels: (!parsed_levels.is_empty()).then_some(parsed_levels),
            project: self.project.clone(),
            agent_id: self.agent_id.clone(),
            scope: self.scope.clone(),
            kinds: (!parsed_kinds.is_empty()).then_some(parsed_kinds),
            path_prefix: self.path_prefix.clone(),
            include_activity: self.include_activity.then_some(true),
            ..MemoryQueryFilters::default()
        };

        let active_zones = (!parsed_zones.is_empty()).then_some(parsed_zones);
        Ok((filters, active_zones))
    }

    /// Build the canonical `/memory/search` JSON request payload for CLI commands.
    pub fn to_http_search_body(
        &self,
        query: &str,
        limit: usize,
        include_scores: bool,
    ) -> anyhow::Result<serde_json::Value> {
        let clamped_limit = xavier::memory::search_coordinator::clamp_search_limit(Some(limit));
        let (filters, active_zones) = self.to_filters_and_zones()?;
        let mut body = serde_json::json!({
            "query": query,
            "limit": clamped_limit,
            "filters": filters,
        });
        if include_scores {
            body["include_scores"] = serde_json::json!(true);
        }
        if self.include_activity {
            body["include_activity"] = serde_json::json!(true);
        }
        if let Some(zones) = active_zones {
            body["active_zones"] = serde_json::json!(zones);
        }
        Ok(body)
    }
}

#[derive(Debug, Deserialize)]
pub struct CodeScanPayload {
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct CodeFindPayload {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: usize,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub pattern: Option<String>,
    /// XAV-01: explicit repo identity (cwd-derived) so the server resolves
    /// the graph for the caller's checkout. Absent = legacy behavior.
    #[serde(default)]
    pub repo: Option<RepoIdentityPayload>,
}

/// XAV-01 explicit repo identity sent by the CLI on code stats/find.
#[derive(Debug, Serialize, Deserialize, Default, Clone)]
pub struct RepoIdentityPayload {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub root: Option<String>,
    #[serde(default)]
    pub indexed_commit: Option<String>,
}

/// XAV-01 query params for `GET /code/stats` (all optional = backward compat).
#[derive(Debug, Deserialize, Default)]
pub struct CodeStatsQuery {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub root: Option<String>,
    #[serde(default)]
    pub indexed_commit: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CodeSearchPayload {
    pub query: String,
    #[serde(default = "default_search_mode")]
    pub mode: String,
    #[serde(default = "default_limit")]
    pub limit: usize,
}

pub fn default_search_mode() -> String {
    "hybrid".to_string()
}

#[derive(Debug, Deserialize)]
pub struct CodeContextPayload {
    #[serde(default)]
    pub query: String,
    #[serde(default = "default_limit")]
    pub limit: usize,
    #[serde(default = "default_token_budget")]
    pub budget_tokens: usize,
    #[serde(default)]
    pub kind: Option<String>,
    /// Optional repo scope: reads that repo's `<root>/.xavier/code_graph.db`.
    /// Absent = the shared workspace graph.
    #[serde(default)]
    pub repo: Option<RepoIdentityPayload>,
}

#[derive(Debug, Deserialize)]
pub struct CodeMemoriesPayload {
    pub symbol: String,
    #[serde(default = "default_limit")]
    pub limit: usize,
}

#[derive(Debug, Deserialize)]
pub struct CodeGraphQueryPayload {
    pub query: String,
    #[serde(default = "default_graph_depth")]
    pub depth: usize,
    #[serde(default = "default_graph_limit")]
    pub limit: usize,
    #[serde(default)]
    pub edge_type: Option<String>,
    #[serde(default = "default_graph_budget")]
    pub budget_tokens: usize,
    #[serde(default)]
    pub repo: Option<RepoIdentityPayload>,
}

#[derive(Debug, Deserialize)]
pub struct CodeBlastRadiusPayload {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default = "default_graph_depth")]
    pub depth: usize,
    #[serde(default = "default_graph_limit")]
    pub limit: usize,
    #[serde(default)]
    pub repo: Option<RepoIdentityPayload>,
}

#[derive(Debug, Deserialize)]
pub struct AddPayload {
    pub content: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub cluster_id: Option<String>,
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub relation: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DeleteMemoryRequest {
    pub id: Option<String>,
    pub path: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateMemoryRequest {
    pub id: String,
    pub content: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
pub struct SecurityScanPayload {
    #[allow(dead_code)] // Usado solo via serde deserialization
    pub input: String,
}

#[derive(Debug, Deserialize, Clone)]
pub struct MemoryQueryPayload {
    pub query: String,
    pub limit: Option<usize>,
    #[serde(default, rename = "filters")]
    pub _filters: Option<serde_json::Value>,
    #[serde(default)]
    pub federated: Option<FederatedSearchRequest>,
}

#[derive(Debug, Deserialize)]
pub struct EvictPayload {
    #[serde(default)]
    pub priority: Option<String>,
    #[serde(default)]
    pub threshold: Option<f32>,
}

#[derive(Debug, Deserialize)]
pub struct TimelineQueryPayload {
    pub query: String,
    #[serde(default)]
    pub start_date: Option<jiff::Timestamp>,
    #[serde(default)]
    pub end_date: Option<jiff::Timestamp>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: usize,
}

#[derive(Debug, Deserialize)]
pub struct SessionCompactPayload {
    pub session_id: String,
    #[serde(default)]
    pub current_tokens: Option<usize>,
    #[serde(default = "default_compaction_threshold")]
    pub threshold_percent: f64,
}

#[derive(Debug, Deserialize)]
pub struct AgentRegisterPayload {
    pub agent_id: String,
    pub session_id: Option<String>,
    pub name: Option<String>,
    pub capabilities: Option<Vec<String>>,
    pub role: Option<String>,
    pub endpoint: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AgentPushContextPayload {
    pub context: String,
    pub metadata: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
pub struct ExportPayload {
    pub public: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct ConsolidatePayload {
    #[serde(default)]
    pub nightly: bool,
}

#[derive(Debug, Deserialize)]
pub struct SwarmConfig {
    pub agents: Vec<SwarmAgentConfig>,
}

#[derive(Debug, Deserialize)]
pub struct SwarmAgentConfig {
    pub name: String,
    pub provider: String,
    pub model: Option<String>,
    pub skills: Option<Vec<String>>,
    pub context: Option<HashMap<String, String>>,
    pub task: String,
}

/// Default limit.
pub fn default_limit() -> usize {
    10
}

/// Default token budget.
pub fn default_token_budget() -> usize {
    800
}

/// Default graph depth.
pub fn default_graph_depth() -> usize {
    3
}

/// Default graph limit.
pub fn default_graph_limit() -> usize {
    50
}

/// Default graph budget.
pub fn default_graph_budget() -> usize {
    1200
}

/// Default min degree.
pub fn default_min_degree() -> u64 {
    3
}

/// Default min complexity.
pub fn default_min_complexity() -> f32 {
    5.0
}

/// Default compaction threshold.
pub fn default_compaction_threshold() -> f64 {
    80.0
}

#[derive(Debug, Deserialize)]
pub struct LendSecretPayload {
    pub secret_name: String,
    #[serde(default)]
    pub secret_value: Option<String>,
    pub agent_id: String,
    pub ttl_seconds: u64,
}

#[derive(Debug, Deserialize)]
pub struct RevokeLeasePayload {
    /// Opaque lease id from `GET /secrets/leases`. Lease tokens are not accepted.
    pub lease_id: String,
}

#[derive(Debug, Deserialize)]
pub struct UsageUpdatePayload {
    pub provider: String,
    pub percentage: f32,
}

#[derive(Debug, Deserialize)]
pub struct UsageCooldownPayload {
    pub provider: String,
    pub minutes: i64,
}

#[derive(Debug, Deserialize)]
pub struct UsageTrackPayload {
    pub provider: String,
    pub tokens: usize,
    pub status: u16,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub is_cache_hit: bool,
}

#[derive(Debug, Deserialize)]
pub struct ExportPackPayload {
    pub topic: String,
    #[serde(default = "default_max_level_val")]
    pub max_level: usize,
}

/// Default max level val.
pub fn default_max_level_val() -> usize {
    3
}

#[derive(Debug, Deserialize)]
pub struct CreateTokenPayload {
    pub name: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub expires_at: Option<jiff::Timestamp>,
}

#[derive(Debug, Deserialize)]
pub struct CodeGraphViewParams {
    #[serde(default = "default_graph_view_mode")]
    pub mode: String,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default = "default_graph_view_depth")]
    pub depth: usize,
    #[serde(default = "default_graph_view_limit")]
    pub limit: usize,
    #[serde(default)]
    pub edge_type: Option<String>,
    #[serde(default = "default_graph_view_include_file_nodes")]
    pub include_file_nodes: bool,
    #[serde(default = "default_graph_view_min_degree")]
    pub min_degree: u64,
}

/// Default graph view mode.
pub fn default_graph_view_mode() -> String {
    "overview".to_string()
}

/// Default graph view depth.
pub fn default_graph_view_depth() -> usize {
    3
}

/// Default graph view limit.
pub fn default_graph_view_limit() -> usize {
    150
}

/// Default graph view include file nodes.
pub fn default_graph_view_include_file_nodes() -> bool {
    false
}

/// Default graph view min degree.
pub fn default_graph_view_min_degree() -> u64 {
    3
}
