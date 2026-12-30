//! Memory storage schema definitions
//!
//! Provides the implementation and data structures for this module's
//! responsibilities within the Xavier cognitive memory system.
use anyhow::{anyhow, Result};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub use crate::domain::cycle_breaks::w30_01::{MemoryKind, MemoryLifecycleState};

impl MemoryLifecycleState {
    /// Parse a lifecycle state name.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "active" | "resumed" => Some(Self::Active),
            "archived" | "archive" => Some(Self::Archived),
            "paused" | "pause" => Some(Self::Paused),
            _ => None,
        }
    }

    /// As str.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Archived => "archived",
            Self::Paused => "paused",
        }
    }
}

/// Extract lifecycle state from memory metadata, defaulting to `Active`.
pub fn lifecycle_state_from_metadata(metadata: &Value) -> MemoryLifecycleState {
    metadata
        .get("lifecycle_state")
        .and_then(Value::as_str)
        .and_then(MemoryLifecycleState::parse)
        .unwrap_or(MemoryLifecycleState::Active)
}

/// True when `metadata` satisfies the lifecycle state filter (or is `Active` by default).
pub fn matches_lifecycle_filter(metadata: &Value, filters: Option<&MemoryQueryFilters>) -> bool {
    let state = lifecycle_state_from_metadata(metadata);
    match filters
        .and_then(|f| f.lifecycle_states.as_ref())
        .filter(|states| !states.is_empty())
    {
        Some(states) => states.contains(&state),
        None => state == MemoryLifecycleState::Active,
    }
}

impl MemoryKind {
    /// Parse.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "episodic" => Some(Self::Episodic),
            "semantic" => Some(Self::Semantic),
            "procedural" => Some(Self::Procedural),
            "belief" => Some(Self::Belief),
            "org" | "organization" => Some(Self::Org),
            "workspace" => Some(Self::Workspace),
            "user" => Some(Self::User),
            "agent" => Some(Self::Agent),
            "session" => Some(Self::Session),
            "event" => Some(Self::Event),
            "fact" => Some(Self::Fact),
            "decision" => Some(Self::Decision),
            "repo" | "repository" => Some(Self::Repo),
            "branch" => Some(Self::Branch),
            "file" => Some(Self::File),
            "symbol" => Some(Self::Symbol),
            "url" => Some(Self::Url),
            "task" => Some(Self::Task),
            "contact" => Some(Self::Contact),
            "meeting" => Some(Self::Meeting),
            "content_project" | "content-project" | "content project" => Some(Self::ContentProject),
            "video_asset" | "video-asset" | "video asset" => Some(Self::VideoAsset),
            "document" | "memory" | "note" => Some(Self::Document),
            "preference" => Some(Self::Preference),
            "context" => Some(Self::Context),
            "harness" => Some(Self::Harness),
            _ => None,
        }
    }

    /// As str.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Episodic => "episodic",
            Self::Semantic => "semantic",
            Self::Procedural => "procedural",
            Self::Belief => "belief",
            Self::Org => "org",
            Self::Workspace => "workspace",
            Self::User => "user",
            Self::Agent => "agent",
            Self::Session => "session",
            Self::Event => "event",
            Self::Fact => "fact",
            Self::Decision => "decision",
            Self::Repo => "repo",
            Self::Branch => "branch",
            Self::File => "file",
            Self::Symbol => "symbol",
            Self::Url => "url",
            Self::Task => "task",
            Self::Contact => "contact",
            Self::Meeting => "meeting",
            Self::ContentProject => "content_project",
            Self::VideoAsset => "video_asset",
            Self::Document => "document",
            Self::Preference => "preference",
            Self::Context => "context",
            Self::Harness => "harness",
        }
    }
}

pub use crate::domain::cycle_breaks::w30_01::EvidenceKind;

pub use crate::domain::cycle_breaks::w30_01::RetrievalScope;

impl RetrievalScope {
    /// To levels.
    pub fn to_levels(&self) -> Vec<MemoryLevel> {
        match self {
            Self::Global => vec![MemoryLevel::Belief, MemoryLevel::Extracted],
            Self::Zone => vec![MemoryLevel::Processed, MemoryLevel::Extracted],
            Self::Detailed => vec![MemoryLevel::Raw],
        }
    }
}

pub use crate::security::clearance::ClearanceLevel;
pub use xavier_core_logic::{ContextZone, MemoryLevel, RelationKind};

/// Parse zones from prompt.
pub fn parse_zones_from_prompt(prompt: &str) -> Vec<ContextZone> {
    let lowered = prompt.to_lowercase();
    let mut zones = Vec::new();

    if lowered.contains("detalle") || lowered.contains("atómico") || lowered.contains("atomic") {
        zones.push(ContextZone::Atomic);
    }
    if lowered.contains("resumen") || lowered.contains("cluster") || lowered.contains("agrupar") {
        zones.push(ContextZone::Cluster);
    }
    if lowered.contains("general") || lowered.contains("global") || lowered.contains("estrategia") {
        zones.push(ContextZone::Global);
    }
    if lowered.contains("relación")
        || lowered.contains("vínculo")
        || lowered.contains("grafo")
        || lowered.contains("belief")
    {
        zones.push(ContextZone::Relational);
    }

    if zones.is_empty() {
        // Default zones based on implicit intent if none specified
        zones.push(ContextZone::Atomic);
        zones.push(ContextZone::Cluster);
    }

    zones
}

impl EvidenceKind {
    /// Parse.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "source_turn" | "source-turn" | "turn" => Some(Self::SourceTurn),
            "session_summary" | "session-summary" => Some(Self::SessionSummary),
            "temporal_event" | "temporal-event" => Some(Self::TemporalEvent),
            "fact_atom" | "fact-atom" => Some(Self::FactAtom),
            "entity_state" | "entity-state" => Some(Self::EntityState),
            "summary_fact" | "summary-fact" => Some(Self::SummaryFact),
            "observation" => Some(Self::Observation),
            "user_prompt" | "user-prompt" | "prompt" => Some(Self::UserPrompt),
            "execution_trace" | "execution-trace" | "trace" => Some(Self::ExecutionTrace),
            _ => None,
        }
    }

    /// As str.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SourceTurn => "source_turn",
            Self::SessionSummary => "session_summary",
            Self::TemporalEvent => "temporal_event",
            Self::FactAtom => "fact_atom",
            Self::EntityState => "entity_state",
            Self::SummaryFact => "summary_fact",
            Self::Observation => "observation",
            Self::UserPrompt => "user_prompt",
            Self::ExecutionTrace => "execution_trace",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryNamespace {
    pub org_id: Option<String>,
    pub workspace_id: Option<String>,
    pub user_id: Option<String>,
    pub agent_id: Option<String>,
    pub session_id: Option<String>,
    pub project: Option<String>,
    pub scope: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryProvenance {
    pub source_app: Option<String>,
    pub source_type: Option<String>,
    pub repo_url: Option<String>,
    pub file_path: Option<String>,
    pub symbol: Option<String>,
    pub url: Option<String>,
    pub message_id: Option<String>,
    pub created_by: Option<String>,
    pub observed_at: Option<String>,
    pub recorded_at: Option<String>,
    pub topic_key: Option<String>,
    pub tool_name: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypedMemoryPayload {
    pub kind: Option<MemoryKind>,
    pub evidence_kind: Option<EvidenceKind>,
    pub namespace: Option<MemoryNamespace>,
    pub provenance: Option<MemoryProvenance>,
    pub cluster_id: Option<String>,
    pub level: Option<MemoryLevel>,
    pub zone: Option<ContextZone>,
    pub relation: Option<RelationKind>,
    pub clearance: Option<ClearanceLevel>,
}

pub use crate::domain::cycle_breaks::w30_01::FederatedSearchRequest;

impl Default for FederatedSearchRequest {
    fn default() -> Self {
        Self {
            local_dbs: Vec::new(),
            peer_nodes: Vec::new(),
            propagate_to_mesh: false,
            max_hops: 1,
        }
    }
}

pub use crate::domain::cycle_breaks::w30_01::MemoryQueryFilters;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedMemoryMetadata {
    pub kind: MemoryKind,
    pub evidence_kind: Option<EvidenceKind>,
    pub zone: ContextZone,
    pub clearance: ClearanceLevel,
    pub namespace: MemoryNamespace,
    pub provenance: MemoryProvenance,
}

/// Normalize metadata.
pub fn normalize_metadata(
    path: &str,
    metadata: Value,
    workspace_id: &str,
    typed: Option<&TypedMemoryPayload>,
) -> Result<Value> {
    let mut metadata = ensure_object(metadata);
    let resolved = resolve_metadata(path, &metadata, workspace_id, typed)?;
    metadata["kind"] = json!(resolved.kind.as_str());
    if let Some(evidence_kind) = resolved.evidence_kind {
        metadata["evidence_kind"] = json!(evidence_kind.as_str());
        if metadata.get("memory_kind").is_none() {
            metadata["memory_kind"] = json!(evidence_kind.as_str());
        }
    }
    metadata["zone"] = json!(resolved.zone.as_str());
    metadata["clearance"] = json!(resolved.clearance.as_str());
    metadata["namespace"] = serde_json::to_value(&resolved.namespace)?;
    if metadata.get("provenance").and_then(Value::as_str) != Some("session_import") {
        metadata["provenance"] = serde_json::to_value(&resolved.provenance)?;
    }
    metadata["updated_at"] = json!(Timestamp::now().to_string());
    Ok(metadata)
}

fn infer_zone_from_kind_and_level(kind: MemoryKind, level: Option<MemoryLevel>) -> ContextZone {
    match kind {
        MemoryKind::Belief => ContextZone::Relational,
        _ => match level {
            Some(MemoryLevel::Belief) => ContextZone::Relational,
            Some(MemoryLevel::Extracted) => ContextZone::Cluster,
            _ => ContextZone::Atomic,
        },
    }
}

/// Resolve metadata.
pub fn resolve_metadata(
    path: &str,
    metadata: &Value,
    workspace_id: &str,
    typed: Option<&TypedMemoryPayload>,
) -> Result<ResolvedMemoryMetadata> {
    let typed = typed.cloned().unwrap_or_default();
    let mut namespace = typed
        .namespace
        .or_else(|| {
            serde_json::from_value(metadata.get("namespace").cloned().unwrap_or(Value::Null)).ok()
        })
        .unwrap_or_default();
    if namespace.workspace_id.is_none() {
        namespace.workspace_id = Some(workspace_id.to_string());
    }
    overlay_namespace(&mut namespace, metadata);

    let mut provenance = typed
        .provenance
        .or_else(|| {
            serde_json::from_value(metadata.get("provenance").cloned().unwrap_or(Value::Null)).ok()
        })
        .unwrap_or_default();
    overlay_provenance(&mut provenance, metadata, path);
    sanitize_provenance_timestamps(&mut provenance); // auto-fix invalid timestamp slugs
    validate_timestamps(&provenance)?;

    let evidence_kind = typed
        .evidence_kind
        .or_else(|| parse_evidence_kind(metadata.get("evidence_kind")))
        .or_else(|| parse_evidence_kind(metadata.get("memory_kind")));
    let kind = typed
        .kind
        .or_else(|| parse_kind(metadata.get("kind")))
        .or_else(|| parse_kind(metadata.get("memory_type")))
        .or_else(|| parse_kind(metadata.get("type")))
        .or_else(|| infer_kind_from_evidence(evidence_kind))
        .or_else(|| infer_kind_from_path(path))
        .unwrap_or(MemoryKind::Document);

    let zone = typed
        .zone
        .or_else(|| {
            metadata
                .get("zone")
                .and_then(|v| v.as_str())
                .map(ContextZone::parse)
        })
        .unwrap_or_else(|| infer_zone_from_kind_and_level(kind, typed.level));

    let declared_clearance = typed
        .clearance
        .or_else(|| {
            metadata
                .get("clearance")
                .and_then(|v| v.as_str())
                .map(ClearanceLevel::parse)
        })
        // Política: sin nivel declarado ⇒ default_clearance() (Internal por defecto).
        .unwrap_or_else(crate::security::clearance::default_clearance);

    // Piso por namespace de segmento (F3.2): material escrito en
    // `segments/<seg-id>/...` no puede quedar por debajo del nivel del segmento,
    // aunque la metadata diga otra cosa (o no diga nada).
    let clearance = match crate::security::groups::segment_level_from_path(path) {
        Some(segment_level) => declared_clearance.max(segment_level),
        None => declared_clearance,
    };

    Ok(ResolvedMemoryMetadata {
        kind,
        evidence_kind,
        zone,
        clearance,
        namespace,
        provenance,
    })
}

/// Matches filters.
/// Path namespaces that hold auto-generated telemetry/observability records
/// (agent activity feeds, self-reflection "thinking loop" transcripts, etc).
/// These are high-volume, low-signal for general search and drown out
/// actual decisions/plans/docs unless explicitly requested.
pub const NOISE_PATH_PREFIXES: [&str; 2] = ["activity/", "gestalt/thinking/"];

/// True when `path` sits under a known telemetry/noise namespace.
pub fn is_noise_path(path: &str) -> bool {
    NOISE_PATH_PREFIXES
        .iter()
        .any(|prefix| path.starts_with(prefix))
}

/// True when metadata marks this record as an automatic activity/insight
/// event (e.g. `event_type` or `type` set by the Gestalt event bus / the
/// Xavier self-reflection loop) rather than user- or agent-authored content.
pub fn is_noise_metadata(metadata: &Value) -> bool {
    for key in ["event_type", "type"] {
        if let Some(value) = metadata.get(key).and_then(|v| v.as_str()) {
            if value.eq_ignore_ascii_case("activity") || value.eq_ignore_ascii_case("insight") {
                return true;
            }
        }
    }
    false
}

/// True when the record's content is an auto-emitted activity line
/// (`[activity] ...`), the format used by the Gestalt bus/opencode
/// session-update feed regardless of its path or metadata.
pub fn is_noise_content(content: &str) -> bool {
    content.trim_start().starts_with("[activity]")
}

/// Combined noise check used by search filtering (path + metadata only;
/// content is checked separately by callers that already hold the full
/// document, since this signature is shared with path/metadata-only sites).
pub fn is_noise_memory(path: &str, metadata: &Value) -> bool {
    is_noise_path(path) || is_noise_metadata(metadata)
}

/// Matches filters.
///
/// Telemetry/noise namespaces (see [`is_noise_memory`]) are excluded from
/// general search by default, independent of whether `filters` is `None` or
/// `Some` — the caller must opt in via `filters.include_activity = Some(true)`
/// to see them again.
pub fn matches_filters(
    path: &str,
    metadata: &Value,
    workspace_id: &str,
    filters: Option<&MemoryQueryFilters>,
) -> bool {
    matches_filters_resolving(path, metadata, workspace_id, filters).is_some()
}

/// Evaluates [`matches_filters`] and returns any [`ResolvedMemoryMetadata`]
/// already computed during filter evaluation so callers (such as lexical
/// scoring) can reuse it without running `resolve_metadata` a second time.
///
/// Returns `None` if the document is filtered out, `Some(None)` if it passed
/// without needing metadata resolution (`filters.is_none()`), or
/// `Some(Some(resolved))` if metadata was resolved to evaluate `filters`.
pub fn matches_filters_resolving(
    path: &str,
    metadata: &Value,
    workspace_id: &str,
    filters: Option<&MemoryQueryFilters>,
) -> Option<Option<ResolvedMemoryMetadata>> {
    let include_activity = filters.and_then(|f| f.include_activity).unwrap_or(false);
    if !include_activity && is_noise_memory(path, metadata) {
        return None;
    }

    if !matches_lifecycle_filter(metadata, filters) {
        return None;
    }

    if !matches_bitemporal_filters(metadata, None, filters) {
        return None;
    }

    let Some(filters) = filters else {
        return Some(None);
    };
    if filters.primary_only == Some(true) && metadata.get("source_path").is_some() {
        return None;
    }
    let resolved = resolve_metadata(path, metadata, workspace_id, None).ok()?;

    if let Some(kinds) = &filters.kinds {
        if !kinds.contains(&resolved.kind) {
            return None;
        }
    }

    if let Some(evidence_kinds) = &filters.evidence_kinds {
        if !resolved
            .evidence_kind
            .is_some_and(|evidence_kind| evidence_kinds.contains(&evidence_kind))
        {
            return None;
        }
    }

    if !matches_string_filter(
        filters.org_id.as_deref(),
        resolved.namespace.org_id.as_deref(),
    ) {
        return None;
    }
    if !matches_string_filter(
        filters.workspace_id.as_deref(),
        resolved.namespace.workspace_id.as_deref(),
    ) {
        return None;
    }
    if !matches_string_filter(
        filters.user_id.as_deref(),
        resolved.namespace.user_id.as_deref(),
    ) {
        return None;
    }
    if !matches_string_filter(
        filters.agent_id.as_deref(),
        resolved.namespace.agent_id.as_deref(),
    ) {
        return None;
    }
    if !matches_string_filter(
        filters.session_id.as_deref(),
        resolved.namespace.session_id.as_deref(),
    ) {
        return None;
    }
    if !matches_string_filter(
        filters.project.as_deref(),
        resolved.namespace.project.as_deref(),
    ) {
        return None;
    }
    if !matches_string_filter(
        filters.scope.as_deref(),
        resolved.namespace.scope.as_deref(),
    ) {
        return None;
    }
    if !matches_string_filter(
        filters.source_app.as_deref(),
        resolved.provenance.source_app.as_deref(),
    ) {
        return None;
    }
    if !matches_string_filter(
        filters.source_type.as_deref(),
        resolved.provenance.source_type.as_deref(),
    ) {
        return None;
    }
    if !matches_string_filter(
        filters.repo_url.as_deref(),
        resolved.provenance.repo_url.as_deref(),
    ) {
        return None;
    }
    if !matches_string_filter(
        filters.file_path.as_deref(),
        resolved.provenance.file_path.as_deref(),
    ) {
        return None;
    }
    if !matches_string_filter(
        filters.symbol.as_deref(),
        resolved.provenance.symbol.as_deref(),
    ) {
        return None;
    }
    if !matches_string_filter(filters.url.as_deref(), resolved.provenance.url.as_deref()) {
        return None;
    }
    if !matches_string_filter(
        filters.message_id.as_deref(),
        resolved.provenance.message_id.as_deref(),
    ) {
        return None;
    }
    if !matches_string_filter(
        filters.topic_key.as_deref(),
        resolved.provenance.topic_key.as_deref(),
    ) {
        return None;
    }

    if !matches_time_window(
        resolved.provenance.observed_at.as_deref(),
        filters.observed_after.as_deref(),
        filters.observed_before.as_deref(),
    ) {
        return None;
    }
    if !matches_time_window(
        resolved.provenance.recorded_at.as_deref(),
        filters.recorded_after.as_deref(),
        filters.recorded_before.as_deref(),
    ) {
        return None;
    }

    if let Some(cluster_ids) = &filters.cluster_ids {
        let actual_cluster = metadata.get("cluster_id").and_then(|v| v.as_str());
        if !actual_cluster.is_some_and(|cluster| cluster_ids.contains(&cluster.to_string())) {
            return None;
        }
    }

    if let Some(levels) = &filters.levels {
        let actual_level = metadata
            .get("level")
            .and_then(|v| v.as_str())
            .map(MemoryLevel::parse);
        if !actual_level.is_some_and(|level| levels.contains(&level)) {
            return None;
        }
    }

    if let Some(zones) = &filters.zones {
        if !zones.contains(&resolved.zone) {
            return None;
        }
    }

    if let Some(clearances) = &filters.clearances {
        if !clearances.contains(&resolved.clearance) {
            return None;
        }
    }

    // FIX A003: Path prefix filter with segment-aware matching
    // Ensures "docs/api" matches "docs/api/foo" but NOT "docs/apispec/foo"
    if let Some(path_prefix) = &filters.path_prefix {
        let prefix_segments: Vec<&str> = path_prefix.trim_end_matches('/').split('/').collect();
        let path_segments: Vec<&str> = path.trim_end_matches('/').split('/').collect();
        if path_segments.len() < prefix_segments.len() {
            return None;
        }
        for (i, prefix_seg) in prefix_segments.iter().enumerate() {
            if path_segments[i] != *prefix_seg {
                return None;
            }
        }
    }

    // QmdMemory callers apply these narrowing predicates before scoring and limits.
    if filters.fragments_only == Some(true)
        && !metadata
            .get("gestalt_context")
            .is_some_and(|value| value.is_string())
    {
        return None;
    }
    if let Some(tags_any) = filters.tags_any.as_ref().filter(|tags| !tags.is_empty()) {
        let has_tag = metadata
            .get("tags")
            .and_then(Value::as_array)
            .is_some_and(|doc_tags| {
                doc_tags
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|doc_tag| tags_any.iter().any(|wanted| wanted == doc_tag))
            });
        if !has_tag {
            return None;
        }
    }

    Some(Some(resolved))
}

fn ensure_object(metadata: Value) -> Value {
    match metadata {
        Value::Object(_) => metadata,
        Value::Null => json!({}),
        other => json!({ "legacy_metadata": other }),
    }
}

fn parse_kind(value: Option<&Value>) -> Option<MemoryKind> {
    value
        .and_then(|value| value.as_str())
        .and_then(MemoryKind::parse)
}

fn parse_evidence_kind(value: Option<&Value>) -> Option<EvidenceKind> {
    value
        .and_then(|value| value.as_str())
        .and_then(EvidenceKind::parse)
}

fn infer_kind_from_evidence(evidence_kind: Option<EvidenceKind>) -> Option<MemoryKind> {
    match evidence_kind {
        Some(EvidenceKind::TemporalEvent) => Some(MemoryKind::Event),
        Some(EvidenceKind::FactAtom)
        | Some(EvidenceKind::EntityState)
        | Some(EvidenceKind::SummaryFact)
        | Some(EvidenceKind::Observation) => Some(MemoryKind::Fact),
        Some(EvidenceKind::SourceTurn)
        | Some(EvidenceKind::SessionSummary)
        | Some(EvidenceKind::UserPrompt)
        | Some(EvidenceKind::ExecutionTrace) => Some(MemoryKind::Session),
        None => None,
    }
}

fn infer_kind_from_path(path: &str) -> Option<MemoryKind> {
    let lowered = path.to_ascii_lowercase();
    if lowered.contains("/repo") || lowered.starts_with("repo/") {
        Some(MemoryKind::Repo)
    } else if lowered.contains("/branch") || lowered.starts_with("branch/") {
        Some(MemoryKind::Branch)
    } else if lowered.contains("/symbol") || lowered.starts_with("symbol/") {
        Some(MemoryKind::Symbol)
    } else if lowered.contains("/session") || lowered.starts_with("session/") {
        Some(MemoryKind::Session)
    } else if lowered.contains("/task") || lowered.starts_with("task/") {
        Some(MemoryKind::Task)
    } else if lowered.contains("/meeting") || lowered.starts_with("meeting/") {
        Some(MemoryKind::Meeting)
    } else if lowered.contains("/url") || lowered.starts_with("url/") {
        Some(MemoryKind::Url)
    } else if lowered.contains('.') || lowered.contains("/file") || lowered.starts_with("file/") {
        Some(MemoryKind::File)
    } else {
        None
    }
}

fn overlay_namespace(namespace: &mut MemoryNamespace, metadata: &Value) {
    namespace.org_id = namespace
        .org_id
        .take()
        .or_else(|| string_value(metadata, "org_id"));
    namespace.workspace_id = namespace
        .workspace_id
        .take()
        .or_else(|| string_value(metadata, "workspace_id"));
    namespace.user_id = namespace
        .user_id
        .take()
        .or_else(|| string_value(metadata, "user_id"));
    namespace.agent_id = namespace
        .agent_id
        .take()
        .or_else(|| string_value(metadata, "agent_id"));
    namespace.session_id = namespace
        .session_id
        .take()
        .or_else(|| string_value(metadata, "session_id"));
    namespace.project = namespace
        .project
        .take()
        .or_else(|| string_value(metadata, "project"))
        .or_else(|| first_string(metadata, "projects"));
    namespace.scope = namespace
        .scope
        .take()
        .or_else(|| string_value(metadata, "scope"))
        .or_else(|| string_value(metadata, "gestalt_context"));
}

fn overlay_provenance(provenance: &mut MemoryProvenance, metadata: &Value, path: &str) {
    provenance.source_app = provenance
        .source_app
        .take()
        .or_else(|| string_value(metadata, "source_app"));
    provenance.source_type = provenance
        .source_type
        .take()
        .or_else(|| string_value(metadata, "source_type"))
        .or_else(|| string_value(metadata, "type"));
    provenance.repo_url = provenance
        .repo_url
        .take()
        .or_else(|| string_value(metadata, "repo_url"));
    provenance.file_path = provenance
        .file_path
        .take()
        .or_else(|| string_value(metadata, "file_path"))
        .or_else(|| string_value(metadata, "source_path"))
        .or_else(|| Some(path.to_string()));
    provenance.symbol = provenance
        .symbol
        .take()
        .or_else(|| string_value(metadata, "symbol"));
    provenance.url = provenance
        .url
        .take()
        .or_else(|| string_value(metadata, "url"));
    provenance.message_id = provenance
        .message_id
        .take()
        .or_else(|| string_value(metadata, "message_id"));
    provenance.created_by = provenance
        .created_by
        .take()
        .or_else(|| string_value(metadata, "created_by"));
    provenance.observed_at = provenance
        .observed_at
        .take()
        .or_else(|| string_value(metadata, "observed_at"))
        .or_else(|| string_value(metadata, "date"));
    provenance.recorded_at = provenance
        .recorded_at
        .take()
        .or_else(|| string_value(metadata, "recorded_at"));
    provenance.topic_key = provenance
        .topic_key
        .take()
        .or_else(|| string_value(metadata, "topic_key"));
    provenance.tool_name = provenance
        .tool_name
        .take()
        .or_else(|| string_value(metadata, "tool_name"));
}

/// Attempt to parse a timestamp string into a fixed ISO8601 string.
/// Returns None if the value is empty or cannot be parsed.
fn sanitize_timestamp(value: Option<&str>) -> Option<String> {
    let value = value?;
    if value.is_empty() {
        return None;
    }
    if let Ok(parsed) = value.parse::<Timestamp>() {
        return Some(parsed.to_string());
    }
    if let Ok(_parsed) = value.parse::<jiff::civil::Date>() {
        if let Ok(ts) = format!("{value}T00:00:00Z").parse::<Timestamp>() {
            return Some(ts.to_string());
        }
    }
    // Could not parse — auto-generate current timestamp as fallback
    Some(Timestamp::now().to_string())
}

fn validate_timestamps(provenance: &MemoryProvenance) -> Result<()> {
    for value in [&provenance.observed_at, &provenance.recorded_at]
        .into_iter()
        .flatten()
    {
        parse_time(value)?;
    }
    Ok(())
}

/// Sanitize timestamp fields in provenance, replacing unparseable slugs
/// with a server-generated ISO8601 timestamp.
pub fn sanitize_provenance_timestamps(provenance: &mut MemoryProvenance) {
    if let Some(fixed) = sanitize_timestamp(provenance.observed_at.as_deref()) {
        provenance.observed_at = Some(fixed);
    }
    if let Some(fixed) = sanitize_timestamp(provenance.recorded_at.as_deref()) {
        provenance.recorded_at = Some(fixed);
    }
}

fn parse_time(value: &str) -> Result<Timestamp> {
    if let Ok(parsed) = value.parse::<Timestamp>() {
        return Ok(parsed);
    }
    if let Ok(_parsed) = value.parse::<jiff::civil::Date>() {
        if let Ok(ts) = format!("{value}T00:00:00Z").parse::<Timestamp>() {
            return Ok(ts);
        }
    }
    Err(anyhow!("invalid timestamp value: {value}"))
}

/// Evaluates bi-temporal validity-window filters (`as_of`, `valid_at_after`,
/// `valid_at_before`, `invalid_at_after`, `invalid_at_before`, `include_invalidated`)
/// against a memory record's metadata (with optional `fallback_created_at`).
///
/// By default (when `include_invalidated` is not `true`, `as_of` is `None`, and
/// neither `invalid_at_after` nor `invalid_at_before` is set), invalidated records
/// (`expired_at IS NOT NULL` or `invalid_at <= now`) are excluded.
pub fn matches_bitemporal_filters(
    metadata: &Value,
    fallback_created_at: Option<Timestamp>,
    filters: Option<&MemoryQueryFilters>,
) -> bool {
    let now = Timestamp::now();
    let include_invalidated = filters.and_then(|f| f.include_invalidated).unwrap_or(false);
    let as_of = filters.and_then(|f| f.as_of.as_deref());
    let valid_at_after = filters.and_then(|f| f.valid_at_after.as_deref());
    let valid_at_before = filters.and_then(|f| f.valid_at_before.as_deref());
    let invalid_at_after = filters.and_then(|f| f.invalid_at_after.as_deref());
    let invalid_at_before = filters.and_then(|f| f.invalid_at_before.as_deref());
    let has_invalid_range = invalid_at_after.is_some() || invalid_at_before.is_some();

    let meta_valid_at = string_value(metadata, "valid_at")
        .or_else(|| string_value(metadata, "reference_time"))
        .or_else(|| string_value(metadata, "created_at"))
        .or_else(|| {
            metadata
                .get("provenance")
                .and_then(|p| string_value(p, "observed_at"))
        })
        .or_else(|| {
            metadata
                .get("provenance")
                .and_then(|p| string_value(p, "recorded_at"))
        })
        .or_else(|| fallback_created_at.map(|ts| ts.to_string()));
    let meta_invalid_at = string_value(metadata, "invalid_at");
    let meta_expired_at = string_value(metadata, "expired_at");

    if let Some(as_of_str) = as_of {
        let Ok(as_of_ts) = parse_time(as_of_str) else {
            return false;
        };
        if let Some(valid_str) = meta_valid_at.as_deref() {
            let Ok(valid_ts) = parse_time(valid_str) else {
                return false;
            };
            if valid_ts > as_of_ts {
                return false;
            }
        }
        if let Some(invalid_str) = meta_invalid_at.as_deref() {
            if let Ok(invalid_ts) = parse_time(invalid_str) {
                if invalid_ts <= as_of_ts {
                    return false;
                }
            }
        }
    } else if !include_invalidated && !has_invalid_range {
        if meta_expired_at.is_some() {
            return false;
        }
        if let Some(invalid_str) = meta_invalid_at.as_deref() {
            if let Ok(invalid_ts) = parse_time(invalid_str) {
                if invalid_ts <= now {
                    return false;
                }
            }
        }
    }

    if !matches_time_window(meta_valid_at.as_deref(), valid_at_after, valid_at_before) {
        return false;
    }
    if !matches_time_window(
        meta_invalid_at.as_deref(),
        invalid_at_after,
        invalid_at_before,
    ) {
        return false;
    }

    true
}

fn matches_time_window(value: Option<&str>, after: Option<&str>, before: Option<&str>) -> bool {
    if after.is_none() && before.is_none() {
        return true;
    }
    let Some(value) = value else {
        return false;
    };
    let Ok(moment) = parse_time(value) else {
        return false;
    };

    if let Some(after) = after {
        let Ok(after) = parse_time(after) else {
            return false;
        };
        if moment < after {
            return false;
        }
    }

    if let Some(before) = before {
        let Ok(before) = parse_time(before) else {
            return false;
        };
        if moment > before {
            return false;
        }
    }

    true
}

fn matches_string_filter(expected: Option<&str>, actual: Option<&str>) -> bool {
    let Some(expected) = expected else {
        return true;
    };
    actual.is_some_and(|actual| actual.eq_ignore_ascii_case(expected))
}

fn string_value(metadata: &Value, key: &str) -> Option<String> {
    metadata
        .get(key)
        .and_then(|value| value.as_str())
        .map(|value| value.to_string())
        .filter(|value| !value.trim().is_empty())
}

fn first_string(metadata: &Value, key: &str) -> Option<String> {
    metadata
        .get(key)
        .and_then(|value| value.as_array())
        .and_then(|values| values.first())
        .and_then(|value| value.as_str())
        .map(|value| value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_legacy_metadata_into_canonical_fields() {
        let metadata = normalize_metadata(
            "repo/xavier/src/lib.rs",
            json!({
                "memory_kind": "fact_atom",
                "session_id": "s-1",
                "user_id": "u-1",
                "source_app": "engram",
                "source_type": "observation",
                "file_path": "src/lib.rs"
            }),
            "workspace-a",
            None,
        )
        .expect("test assertion");

        assert_eq!(metadata["kind"], "fact");
        assert_eq!(metadata["evidence_kind"], "fact_atom");
        assert_eq!(metadata["namespace"]["workspace_id"], "workspace-a");
        assert_eq!(metadata["namespace"]["session_id"], "s-1");
        assert_eq!(metadata["provenance"]["source_app"], "engram");
    }

    #[test]
    fn filters_match_namespace_and_provenance() {
        let metadata = normalize_metadata(
            "docs/api",
            json!({
                "kind": "file",
                "namespace": {
                    "workspace_id": "ws-1",
                    "session_id": "session-42"
                },
                "provenance": {
                    "source_app": "openclaw",
                    "file_path": "memory/api.md"
                }
            }),
            "ws-1",
            None,
        )
        .expect("test assertion");

        assert!(matches_filters(
            "docs/api",
            &metadata,
            "ws-1",
            Some(&MemoryQueryFilters {
                kinds: Some(vec![MemoryKind::File]),
                session_id: Some("session-42".to_string()),
                source_app: Some("openclaw".to_string()),
                file_path: Some("memory/api.md".to_string()),
                ..MemoryQueryFilters::default()
            })
        ));
    }

    #[test]
    fn sanitizes_invalid_timestamp_values() {
        let metadata = normalize_metadata(
            "docs/api",
            json!({
                "provenance": {
                    "recorded_at": "not-a-date"
                }
            }),
            "ws-1",
            None,
        )
        .expect("test assertion");

        let recorded_at = metadata["provenance"]["recorded_at"]
            .as_str()
            .expect("test assertion");
        assert!(recorded_at.parse::<Timestamp>().is_ok());
        assert_ne!(recorded_at, "not-a-date");
    }

    // ── Política de nivel por defecto (F2.1) ────────────────────────────────

    #[test]
    fn resolve_metadata_defaults_clearance_to_internal() {
        // Sin nivel declarado ⇒ política (`Internal`), NO el viejo `TopSecret`.
        let resolved =
            resolve_metadata("docs/nota", &json!({}), "ws-1", None).expect("test assertion");
        assert_eq!(
            resolved.clearance,
            crate::security::clearance::default_clearance()
        );
        assert_eq!(resolved.clearance, ClearanceLevel::Internal);

        // Un nivel explícito se respeta.
        let explicit = resolve_metadata("docs/nota", &json!({"clearance": "secret"}), "ws-1", None)
            .expect("test assertion");
        assert_eq!(explicit.clearance, ClearanceLevel::Secret);
    }

    // ── Piso por namespace de segmento (F3.2) ───────────────────────────────

    #[test]
    fn resolve_metadata_applies_segment_namespace_floor() {
        // Sin declarar nivel, el namespace del segmento lo fija.
        let admin = resolve_metadata("segments/seg-admin/plan-10pct", &json!({}), "ws-1", None)
            .expect("test assertion");
        assert_eq!(
            admin.clearance,
            ClearanceLevel::TopSecret,
            "seg-admin exige TopSecret por el solo hecho de vivir en su namespace"
        );

        let ops = resolve_metadata("segments/seg-ops/nota", &json!({}), "ws-1", None)
            .expect("test assertion");
        assert_eq!(ops.clearance, ClearanceLevel::Confidential);

        // Intento de degradar por metadata: el namespace es piso, no techo.
        let downgrade = resolve_metadata(
            "segments/seg-admin/plan",
            &json!({"clearance": "unclassified"}),
            "ws-1",
            None,
        )
        .expect("test assertion");
        assert_eq!(
            downgrade.clearance,
            ClearanceLevel::TopSecret,
            "la metadata no puede rebajar el nivel del segmento"
        );

        // Declarar más alto sí se respeta (el piso no limita hacia arriba).
        let higher = resolve_metadata(
            "segments/seg-ops/plan",
            &json!({"clearance": "topsecret"}),
            "ws-1",
            None,
        )
        .expect("test assertion");
        assert_eq!(higher.clearance, ClearanceLevel::TopSecret);

        // Fuera de los namespaces conocidos, la política normal sigue igual.
        let normal = resolve_metadata("segments/otro/plan", &json!({}), "ws-1", None)
            .expect("test assertion");
        assert_eq!(normal.clearance, ClearanceLevel::Internal);

        let docs = resolve_metadata("docs/nota", &json!({}), "ws-1", None).expect("test assertion");
        assert_eq!(docs.clearance, ClearanceLevel::Internal);
    }

    #[test]
    fn matches_bitemporal_filters_default_as_of_and_ranges() {
        let active = json!({ "valid_at": "2026-01-10T00:00:00Z" });
        let invalidated = json!({
            "valid_at": "2026-01-01T00:00:00Z",
            "invalid_at": "2026-02-01T00:00:00Z",
            "expired_at": "2026-02-01T00:00:00Z"
        });

        assert!(matches_bitemporal_filters(&active, None, None));
        assert!(!matches_bitemporal_filters(&invalidated, None, None));

        let include_all = MemoryQueryFilters {
            include_invalidated: Some(true),
            ..Default::default()
        };
        assert!(matches_bitemporal_filters(
            &invalidated,
            None,
            Some(&include_all)
        ));

        let as_of_jan = MemoryQueryFilters {
            as_of: Some("2026-01-15T00:00:00Z".into()),
            ..Default::default()
        };
        assert!(matches_bitemporal_filters(
            &invalidated,
            None,
            Some(&as_of_jan)
        ));

        let as_of_mar = MemoryQueryFilters {
            as_of: Some("2026-03-01T00:00:00Z".into()),
            ..Default::default()
        };
        assert!(!matches_bitemporal_filters(
            &invalidated,
            None,
            Some(&as_of_mar)
        ));

        let invalid_range = MemoryQueryFilters {
            invalid_at_after: Some("2026-01-15T00:00:00Z".into()),
            invalid_at_before: Some("2026-02-15T00:00:00Z".into()),
            ..Default::default()
        };
        assert!(matches_bitemporal_filters(
            &invalidated,
            None,
            Some(&invalid_range)
        ));
    }
}
