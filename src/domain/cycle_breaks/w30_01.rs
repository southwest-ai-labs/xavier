//! Pure memory contracts for ADR-033 Wave 0.

use serde::{Deserialize, Serialize};
use xavier_core_logic::{ClearanceLevel, ContextZone, MemoryLevel, RelationKind};

pub use super::w30_12::{MemoryRecord, MemoryRevision};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    Episodic,
    Semantic,
    Procedural,
    Belief,
    Org,
    Workspace,
    User,
    Agent,
    Session,
    Event,
    Fact,
    Decision,
    Repo,
    Branch,
    File,
    Symbol,
    Url,
    Task,
    Contact,
    Meeting,
    ContentProject,
    VideoAsset,
    Document,
    Harness,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    SourceTurn,
    SessionSummary,
    TemporalEvent,
    FactAtom,
    EntityState,
    SummaryFact,
    Observation,
    UserPrompt,
    ExecutionTrace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetrievalScope {
    Global,
    Zone,
    Detailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederatedSearchRequest {
    #[serde(default)]
    pub local_dbs: Vec<String>,
    #[serde(default)]
    pub peer_nodes: Vec<String>,
    #[serde(default)]
    pub propagate_to_mesh: bool,
    #[serde(default = "default_max_hops")]
    pub max_hops: u8,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryQueryFilters {
    pub kinds: Option<Vec<MemoryKind>>,
    pub evidence_kinds: Option<Vec<EvidenceKind>>,
    pub org_id: Option<String>,
    pub workspace_id: Option<String>,
    pub user_id: Option<String>,
    pub agent_id: Option<String>,
    pub session_id: Option<String>,
    pub project: Option<String>,
    pub scope: Option<String>,
    pub retrieval_scope: Option<RetrievalScope>,
    pub source_app: Option<String>,
    pub source_type: Option<String>,
    pub repo_url: Option<String>,
    pub file_path: Option<String>,
    pub symbol: Option<String>,
    pub url: Option<String>,
    pub message_id: Option<String>,
    pub topic_key: Option<String>,
    pub observed_after: Option<String>,
    pub observed_before: Option<String>,
    pub recorded_after: Option<String>,
    pub recorded_before: Option<String>,
    pub cluster_ids: Option<Vec<String>>,
    pub levels: Option<Vec<MemoryLevel>>,
    pub zones: Option<Vec<ContextZone>>,
    pub clearances: Option<Vec<ClearanceLevel>>,
    #[serde(default)]
    pub path_prefix: Option<String>,
    /// When `false` (the default), general search excludes telemetry/noise
    /// namespaces (`activity/*`, `gestalt/thinking/*`, and records tagged
    /// as automatic activity/insight events). Callers that explicitly want
    /// that telemetry back (e.g. an activity dashboard) set this to `true`.
    #[serde(default)]
    pub include_activity: Option<bool>,
    /// When `Some(true)`, only documents carrying a string `gestalt_context`
    /// metadata marker (memory fragments) match. Narrowing only.
    #[serde(default)]
    pub fragments_only: Option<bool>,
    /// When `Some(true)`, documents derived from another one (`source_path`
    /// metadata) do not match. Narrowing only.
    #[serde(default)]
    pub primary_only: Option<bool>,
    /// When non-empty, a document must carry at least one of these tags in its
    /// `tags` metadata array. Narrowing only.
    #[serde(default)]
    pub tags_any: Option<Vec<String>>,
    #[serde(default)]
    pub federated: Option<FederatedSearchRequest>,
}

impl MemoryQueryFilters {
    /// Returns `true` when every filter field is unset (equal to `Self::default()`).
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

fn default_max_hops() -> u8 {
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_query_filters_is_empty_covers_all_fields() {
        let empty = MemoryQueryFilters::default();
        assert!(empty.is_empty());

        // Exhaustive destructuring guarantees this test stays in sync if fields are added.
        let MemoryQueryFilters {
            kinds: _,
            evidence_kinds: _,
            org_id: _,
            workspace_id: _,
            user_id: _,
            agent_id: _,
            session_id: _,
            project: _,
            scope: _,
            retrieval_scope: _,
            source_app: _,
            source_type: _,
            repo_url: _,
            file_path: _,
            symbol: _,
            url: _,
            message_id: _,
            topic_key: _,
            observed_after: _,
            observed_before: _,
            recorded_after: _,
            recorded_before: _,
            cluster_ids: _,
            levels: _,
            zones: _,
            clearances: _,
            path_prefix: _,
            include_activity: _,
            fragments_only: _,
            primary_only: _,
            tags_any: _,
            federated: _,
        } = &empty;

        let cases: Vec<(&str, MemoryQueryFilters)> = vec![
            (
                "kinds",
                MemoryQueryFilters {
                    kinds: Some(vec![MemoryKind::Fact]),
                    ..Default::default()
                },
            ),
            (
                "evidence_kinds",
                MemoryQueryFilters {
                    evidence_kinds: Some(vec![EvidenceKind::FactAtom]),
                    ..Default::default()
                },
            ),
            (
                "org_id",
                MemoryQueryFilters {
                    org_id: Some("org-1".into()),
                    ..Default::default()
                },
            ),
            (
                "workspace_id",
                MemoryQueryFilters {
                    workspace_id: Some("ws-1".into()),
                    ..Default::default()
                },
            ),
            (
                "user_id",
                MemoryQueryFilters {
                    user_id: Some("u-1".into()),
                    ..Default::default()
                },
            ),
            (
                "agent_id",
                MemoryQueryFilters {
                    agent_id: Some("a-1".into()),
                    ..Default::default()
                },
            ),
            (
                "session_id",
                MemoryQueryFilters {
                    session_id: Some("s-1".into()),
                    ..Default::default()
                },
            ),
            (
                "project",
                MemoryQueryFilters {
                    project: Some("proj".into()),
                    ..Default::default()
                },
            ),
            (
                "scope",
                MemoryQueryFilters {
                    scope: Some("scope".into()),
                    ..Default::default()
                },
            ),
            (
                "retrieval_scope",
                MemoryQueryFilters {
                    retrieval_scope: Some(RetrievalScope::Zone),
                    ..Default::default()
                },
            ),
            (
                "source_app",
                MemoryQueryFilters {
                    source_app: Some("cli".into()),
                    ..Default::default()
                },
            ),
            (
                "source_type",
                MemoryQueryFilters {
                    source_type: Some("note".into()),
                    ..Default::default()
                },
            ),
            (
                "repo_url",
                MemoryQueryFilters {
                    repo_url: Some("https://github.com/org/repo".into()),
                    ..Default::default()
                },
            ),
            (
                "file_path",
                MemoryQueryFilters {
                    file_path: Some("src/lib.rs".into()),
                    ..Default::default()
                },
            ),
            (
                "symbol",
                MemoryQueryFilters {
                    symbol: Some("MyStruct".into()),
                    ..Default::default()
                },
            ),
            (
                "url",
                MemoryQueryFilters {
                    url: Some("https://example.com".into()),
                    ..Default::default()
                },
            ),
            (
                "message_id",
                MemoryQueryFilters {
                    message_id: Some("msg-1".into()),
                    ..Default::default()
                },
            ),
            (
                "topic_key",
                MemoryQueryFilters {
                    topic_key: Some("topic-1".into()),
                    ..Default::default()
                },
            ),
            (
                "observed_after",
                MemoryQueryFilters {
                    observed_after: Some("2026-01-01T00:00:00Z".into()),
                    ..Default::default()
                },
            ),
            (
                "observed_before",
                MemoryQueryFilters {
                    observed_before: Some("2026-12-31T23:59:59Z".into()),
                    ..Default::default()
                },
            ),
            (
                "recorded_after",
                MemoryQueryFilters {
                    recorded_after: Some("2026-01-01T00:00:00Z".into()),
                    ..Default::default()
                },
            ),
            (
                "recorded_before",
                MemoryQueryFilters {
                    recorded_before: Some("2026-12-31T23:59:59Z".into()),
                    ..Default::default()
                },
            ),
            (
                "cluster_ids",
                MemoryQueryFilters {
                    cluster_ids: Some(vec!["c-1".into()]),
                    ..Default::default()
                },
            ),
            (
                "levels",
                MemoryQueryFilters {
                    levels: Some(vec![MemoryLevel::Raw]),
                    ..Default::default()
                },
            ),
            (
                "zones",
                MemoryQueryFilters {
                    zones: Some(vec![ContextZone::Atomic]),
                    ..Default::default()
                },
            ),
            (
                "clearances",
                MemoryQueryFilters {
                    clearances: Some(vec![ClearanceLevel::Internal]),
                    ..Default::default()
                },
            ),
            (
                "path_prefix",
                MemoryQueryFilters {
                    path_prefix: Some("docs/".into()),
                    ..Default::default()
                },
            ),
            (
                "include_activity",
                MemoryQueryFilters {
                    include_activity: Some(false),
                    ..Default::default()
                },
            ),
            (
                "fragments_only",
                MemoryQueryFilters {
                    fragments_only: Some(true),
                    ..Default::default()
                },
            ),
            (
                "primary_only",
                MemoryQueryFilters {
                    primary_only: Some(true),
                    ..Default::default()
                },
            ),
            (
                "tags_any",
                MemoryQueryFilters {
                    tags_any: Some(vec!["tag-a".into()]),
                    ..Default::default()
                },
            ),
            (
                "federated",
                MemoryQueryFilters {
                    federated: Some(FederatedSearchRequest {
                        local_dbs: vec![],
                        peer_nodes: vec![],
                        propagate_to_mesh: false,
                        max_hops: 1,
                    }),
                    ..Default::default()
                },
            ),
            (
                "empty_cluster_ids_vec",
                MemoryQueryFilters {
                    cluster_ids: Some(vec![]),
                    ..Default::default()
                },
            ),
        ];

        for (field, filters) in cases {
            assert!(
                !filters.is_empty(),
                "MemoryQueryFilters with '{field}' set must not be empty"
            );
        }
    }
}
