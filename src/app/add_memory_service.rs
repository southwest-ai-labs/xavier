//! Canonical memory write service shared across HTTP, MCP, and CLI surfaces.
//!
//! Enforces one unified validation policy (path syntax, 1024-char path cap,
//! non-empty content, shared content/title length limits, input security
//! screening, write-clearance checks, workspace storage limits, and per-caller
//! write rate limiting) and returns one canonical response (`status`, `id`,
//! `path`, `action`).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::adapters::inbound::http::middleware::rate_limit::check_memory_write_rate;
use crate::memory::qmd_memory::MemoryDocument;
use crate::memory::repo_store_registry::{existing_repo_store_path, repo_stores, RepoStoreError};
use crate::memory::schema::{
    normalize_metadata, EvidenceKind, MemoryKind, MemoryLevel, MemoryNamespace, MemoryProvenance,
    RelationKind, TypedMemoryPayload,
};
use crate::memory::store::{MemoryRecord, MemoryStore};
use crate::memory::sync::index::embed_if_missing;
use crate::ports::inbound::input_security_port::SecureInputResult;
use crate::ports::inbound::{InputSecurityPort, MemoryQueryPort};
use crate::security::clearance::{check_write_clearance, level_from_metadata, ClearanceLevel};
use crate::workspace::state::WorkspaceState;
use crate::workspace::WorkspaceContext;

/// Maximum number of Unicode scalar values permitted in a memory path.
pub const MAX_MEMORY_PATH_CHARS: usize = 1024;
/// Maximum number of Unicode scalar values permitted in memory content.
pub const MAX_MEMORY_CONTENT_CHARS: usize = 1_000_000;
/// Maximum number of Unicode scalar values permitted in a memory title.
pub const MAX_MEMORY_TITLE_CHARS: usize = 512;

/// Explicit upsert policy for memory writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpsertMode {
    /// Always append a new record (unless underlying store dedup applies).
    #[default]
    Append,
    /// Update an existing record at the same normalized path in place when found.
    UpsertByPath,
}

/// Canonical write outcome indicating whether a record was created or updated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddMemoryAction {
    Created,
    Updated,
}

impl AddMemoryAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Updated => "updated",
        }
    }
}

/// Chat-style message item accepted by the `messages` payload alias.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddMemoryMessage {
    pub role: String,
    pub content: String,
}

/// Flexible namespace input: either a project string or a structured `MemoryNamespace`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum NamespaceInput {
    Structured(MemoryNamespace),
    Project(String),
}

impl NamespaceInput {
    pub fn into_namespace(self) -> MemoryNamespace {
        match self {
            Self::Structured(ns) => ns,
            Self::Project(project) => MemoryNamespace {
                project: Some(project),
                ..MemoryNamespace::default()
            },
        }
    }
}

/// Flexible repository target input: either `{"root": "..."}` or a raw path string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RepoTarget {
    Object { root: String },
    Path(String),
}

impl RepoTarget {
    pub fn root(&self) -> &str {
        match self {
            Self::Object { root } => root.as_str(),
            Self::Path(path) => path.as_str(),
        }
    }
}

/// Canonical memory write request accepted across HTTP, MCP, and CLI adapters.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AddMemoryRequest {
    pub content: Option<String>,
    pub text: Option<String>,
    pub messages: Option<Vec<AddMemoryMessage>>,
    pub path: Option<String>,
    pub title: Option<String>,
    pub kind: Option<String>,
    pub evidence_kind: Option<EvidenceKind>,
    pub metadata: Option<Value>,
    pub namespace: Option<NamespaceInput>,
    pub provenance: Option<MemoryProvenance>,
    pub clearance: Option<ClearanceLevel>,
    pub cluster_id: Option<String>,
    pub level: Option<String>,
    pub relation: Option<String>,
    pub user_id: Option<String>,
    pub mode: Option<String>,
    pub repo: Option<RepoTarget>,
    pub upsert_mode: Option<UpsertMode>,
}

/// Security screening summary included in canonical responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddMemorySecurityInfo {
    pub scanned: bool,
    pub sanitized: bool,
    pub attack_type: String,
}

/// Canonical memory write response returned across HTTP, MCP, and CLI JSON output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddMemoryResponse {
    pub status: String,
    pub id: String,
    pub path: String,
    pub action: AddMemoryAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub security: Option<AddMemorySecurityInfo>,
}

/// Security policy detection details when a write is blocked.
#[derive(Debug, Clone, PartialEq)]
pub struct SecurityBlockDetails {
    pub is_injection: bool,
    pub confidence: f32,
    pub attack_type: String,
}

/// Typed errors returned by `AddMemoryService`.
#[derive(Debug, thiserror::Error)]
pub enum AddMemoryError {
    #[error(
        "Memory write rate limit exceeded; retry after {} seconds",
        retry_after.as_secs().max(1)
    )]
    RateLimited { retry_after: Duration },
    #[error("{0}")]
    Validation(String),
    #[error("{0}")]
    StorageLimitExceeded(String),
    #[error(
        "Memory write blocked by security policy: attack_type={}, confidence={:.2}",
        .0.attack_type,
        .0.confidence
    )]
    SecurityBlocked(SecurityBlockDetails),
    #[error("{0}")]
    ClearanceDenied(String),
    #[error("{0}")]
    RepoStore(#[from] RepoStoreError),
    #[error("{0}")]
    Internal(String),
}

/// Execution context for a single `AddMemoryService::execute` call.
#[derive(Debug, Clone)]
pub struct AddMemoryContext {
    pub workspace_id: String,
    pub caller_key: String,
    pub caller_clearance: ClearanceLevel,
    pub default_upsert_mode: UpsertMode,
    pub default_path_prefix: String,
    pub enforce_rate_limit: bool,
    pub enable_ssp_dedup: bool,
    pub background_embedding: bool,
    pub query_mode: Option<String>,
}

impl AddMemoryContext {
    pub fn new(
        workspace_id: impl Into<String>,
        caller_key: impl Into<String>,
        caller_clearance: ClearanceLevel,
    ) -> Self {
        Self {
            workspace_id: workspace_id.into(),
            caller_key: caller_key.into(),
            caller_clearance,
            default_upsert_mode: UpsertMode::Append,
            default_path_prefix: "memory".to_string(),
            enforce_rate_limit: true,
            enable_ssp_dedup: false,
            background_embedding: false,
            query_mode: None,
        }
    }
}

/// Storage backend targeted by `AddMemoryService`.
pub enum AddMemoryBackend {
    /// Workspace-backed storage (MCP, v1 API, and workspace-scoped writes).
    Workspace(WorkspaceContext),
    /// `MemoryQueryPort`-backed storage (CLI HTTP server `CliState` with optional workspace mirror).
    Port {
        memory: Arc<dyn MemoryQueryPort>,
        workspace: Option<WorkspaceContext>,
        is_space: bool,
    },
}

/// Validate and normalize an explicitly supplied memory path.
///
/// Rejects empty/whitespace-only paths, leading `/` or `\` (absolute paths),
/// `..` traversal segments, NUL bytes, control characters, and paths exceeding
/// [`MAX_MEMORY_PATH_CHARS`]. Preserves valid hierarchical `/` segments and
/// normalizes `\` separators to `/`.
pub fn validate_and_normalize_path(raw: &str) -> Result<String, AddMemoryError> {
    if raw.trim().is_empty() {
        return Err(AddMemoryError::Validation(
            "Invalid argument 'path': path cannot be empty".to_string(),
        ));
    }
    let char_count = raw.chars().count();
    if char_count > MAX_MEMORY_PATH_CHARS {
        return Err(AddMemoryError::Validation(format!(
            "Invalid argument 'path': {char_count} chars exceeds the {MAX_MEMORY_PATH_CHARS} char limit"
        )));
    }
    if raw.contains('\0') {
        return Err(AddMemoryError::Validation(
            "Invalid argument 'path': path cannot contain NUL bytes".to_string(),
        ));
    }
    if raw.chars().any(char::is_control) {
        return Err(AddMemoryError::Validation(
            "Invalid argument 'path': path cannot contain control characters".to_string(),
        ));
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(AddMemoryError::Validation(
            "Invalid argument 'path': path cannot be absolute".to_string(),
        ));
    }
    let normalized_slashes = raw.replace('\\', "/");
    if normalized_slashes.split('/').any(|seg| seg == "..") {
        return Err(AddMemoryError::Validation(
            "Invalid argument 'path': path cannot contain '..' traversal segments".to_string(),
        ));
    }
    let segments: Vec<&str> = normalized_slashes
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect();
    if segments.is_empty() {
        return Err(AddMemoryError::Validation(
            "Invalid argument 'path': path cannot be empty".to_string(),
        ));
    }
    Ok(segments.join("/"))
}

/// Resolve content from `content`, `text`, or `messages` aliases and validate
/// non-emptiness and length bounds.
pub fn resolve_and_validate_content(req: &AddMemoryRequest) -> Result<String, AddMemoryError> {
    let raw = if let Some(c) = &req.content {
        c.clone()
    } else if let Some(t) = &req.text {
        t.clone()
    } else if let Some(messages) = &req.messages {
        messages
            .iter()
            .map(|msg| format!("{}: {}", msg.role, msg.content))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        return Err(AddMemoryError::Validation(
            "content cannot be empty".to_string(),
        ));
    };

    if raw.trim().is_empty() {
        return Err(AddMemoryError::Validation(
            "content cannot be empty".to_string(),
        ));
    }
    let char_count = raw.chars().count();
    if char_count > MAX_MEMORY_CONTENT_CHARS {
        return Err(AddMemoryError::Validation(format!(
            "memory content exceeds maximum length of {MAX_MEMORY_CONTENT_CHARS} characters"
        )));
    }
    Ok(raw)
}

fn validate_title_length(title: &str) -> Result<(), AddMemoryError> {
    let char_count = title.chars().count();
    if char_count > MAX_MEMORY_TITLE_CHARS {
        return Err(AddMemoryError::Validation(format!(
            "memory title exceeds maximum length of {MAX_MEMORY_TITLE_CHARS} characters"
        )));
    }
    Ok(())
}

/// Canonical service coordinating all memory write paths across HTTP, MCP, and CLI.
pub struct AddMemoryService {
    security: Arc<dyn InputSecurityPort>,
}

impl AddMemoryService {
    pub fn new(security: Arc<dyn InputSecurityPort>) -> Self {
        Self { security }
    }

    /// Execute a canonical memory write against the provided backend.
    pub async fn execute(
        &self,
        backend: &AddMemoryBackend,
        ctx: &AddMemoryContext,
        req: AddMemoryRequest,
    ) -> Result<AddMemoryResponse, AddMemoryError> {
        // 1. Per-caller write rate limit (consumed before clearance/storage checks, fail-closed).
        if ctx.enforce_rate_limit {
            if let Err(retry_after) = check_memory_write_rate(&ctx.caller_key) {
                return Err(AddMemoryError::RateLimited { retry_after });
            }
        }

        // 2. Resolve and validate content (`content`, `text`, or `messages`).
        let raw_content = resolve_and_validate_content(&req)?;

        // 3. Validate title length (top-level or metadata.title).
        if let Some(title) = req.title.as_deref() {
            validate_title_length(title)?;
        }
        if let Some(meta_title) = req
            .metadata
            .as_ref()
            .and_then(|m| m.get("title"))
            .and_then(Value::as_str)
        {
            validate_title_length(meta_title)?;
        }

        // 4. Validate and normalize path (explicit rejection of traversal/NUL/absolute/oversize).
        let path = if let Some(explicit) = req.path.as_deref() {
            validate_and_normalize_path(explicit)?
        } else if let Some(user_id) = req.user_id.as_deref() {
            validate_and_normalize_path(user_id)?
        } else {
            format!("{}/{}", ctx.default_path_prefix, ulid::Ulid::new())
        };

        // 5. Input security screening (fail-closed if screening errors or blocks).
        let sec_result = self
            .security
            .process_input(&raw_content)
            .await
            .unwrap_or_else(|_| SecureInputResult {
                allowed: false,
                sanitized_input: None,
                original_input: raw_content.clone(),
                detection_confidence: 1.0,
                is_injection: true,
                attack_type: "security_screening_unavailable".to_string(),
            });

        if !sec_result.allowed {
            return Err(AddMemoryError::SecurityBlocked(SecurityBlockDetails {
                is_injection: sec_result.is_injection,
                confidence: sec_result.detection_confidence,
                attack_type: sec_result.attack_type,
            }));
        }

        let sanitized = sec_result.sanitized_input.is_some();
        let attack_type = sec_result.attack_type.clone();
        let effective_content = sec_result
            .sanitized_input
            .unwrap_or(sec_result.original_input);

        // 6. Assemble metadata & typed payload.
        let mut metadata = match req.metadata {
            Some(Value::Object(map)) => Value::Object(map),
            Some(Value::Null) | None => serde_json::json!({}),
            Some(_) => {
                return Err(AddMemoryError::Validation(
                    "Invalid argument 'metadata': metadata must be a JSON object".to_string(),
                ));
            }
        };

        if let Some(title) = req.title {
            if let Some(obj) = metadata.as_object_mut() {
                obj.insert("title".to_string(), serde_json::json!(title));
            }
        }

        let payload_kind_str = req.kind.as_deref().unwrap_or("");
        if !payload_kind_str.is_empty() {
            if let Some(obj) = metadata.as_object_mut() {
                if obj.get("kind").is_none() {
                    obj.insert("kind".to_string(), serde_json::json!(payload_kind_str));
                }
            }
        }

        let is_ssp = ctx.enable_ssp_dedup
            && (path.starts_with("stability/")
                || path.starts_with("features/")
                || payload_kind_str == "stability_report"
                || payload_kind_str == "feature_snippet");
        let is_dedup = ctx.query_mode.as_deref() == Some("dedup")
            || req.mode.as_deref() == Some("dedup")
            || is_ssp;
        if is_dedup {
            if let Some(obj) = metadata.as_object_mut() {
                obj.insert("dedup".to_string(), serde_json::json!(true));
            }
        }

        let mut namespace = req.namespace.map(NamespaceInput::into_namespace);
        if let Some(uid) = req.user_id.as_ref() {
            if let Some(obj) = metadata.as_object_mut() {
                obj.insert("user_id".to_string(), serde_json::json!(uid));
            }
            if namespace
                .as_ref()
                .and_then(|value| value.user_id.as_ref())
                .is_none()
            {
                let mut value = namespace.unwrap_or_default();
                value.user_id = Some(uid.clone());
                namespace = Some(value);
            }
        }

        let resolved_kind = req.kind.as_deref().and_then(MemoryKind::parse).or_else(|| {
            metadata
                .get("kind")
                .cloned()
                .and_then(|v| serde_json::from_value::<MemoryKind>(v).ok())
        });
        let resolved_evidence_kind = req.evidence_kind.or_else(|| {
            metadata
                .get("evidence_kind")
                .cloned()
                .and_then(|v| serde_json::from_value::<EvidenceKind>(v).ok())
        });
        let resolved_namespace = namespace.or_else(|| {
            metadata
                .get("namespace")
                .cloned()
                .and_then(|v| serde_json::from_value::<MemoryNamespace>(v).ok())
        });
        let resolved_provenance = req.provenance.or_else(|| {
            metadata
                .get("provenance")
                .cloned()
                .and_then(|v| serde_json::from_value::<MemoryProvenance>(v).ok())
        });
        let resolved_level = req.level.as_deref().map(MemoryLevel::parse);
        let resolved_relation = req.relation.clone().map(|name| RelationKind {
            name,
            inverse: None,
        });

        let typed = TypedMemoryPayload {
            kind: resolved_kind,
            clearance: req.clearance,
            evidence_kind: resolved_evidence_kind,
            namespace: resolved_namespace,
            provenance: resolved_provenance,
            cluster_id: req.cluster_id.clone(),
            level: resolved_level,
            relation: resolved_relation.clone(),
            ..Default::default()
        };
        let has_typed = typed.kind.is_some()
            || typed.clearance.is_some()
            || typed.evidence_kind.is_some()
            || typed.namespace.is_some()
            || typed.provenance.is_some()
            || typed.cluster_id.is_some()
            || typed.level.is_some()
            || typed.relation.is_some();

        let normalized_metadata = normalize_metadata(
            &path,
            metadata.clone(),
            &ctx.workspace_id,
            if has_typed { Some(&typed) } else { None },
        )
        .map_err(|e| AddMemoryError::Validation(e.to_string()))?;

        // 7. Write-clearance check (fail-closed against caller clearance ceiling).
        let effective_clearance = level_from_metadata(&normalized_metadata);
        if let Err(message) = check_write_clearance(effective_clearance, ctx.caller_clearance) {
            return Err(AddMemoryError::ClearanceDenied(message.to_string()));
        }

        // 8. Workspace storage-limit check (whenever a workspace is attached).
        let workspace_for_limit = match backend {
            AddMemoryBackend::Workspace(ws) => Some(ws),
            AddMemoryBackend::Port { workspace, .. } => workspace.as_ref(),
        };
        if let Some(ws) = workspace_for_limit {
            if let Err(err) = ws
                .workspace
                .ensure_within_storage_limit(&path, &effective_content, &normalized_metadata)
                .await
            {
                return Err(AddMemoryError::StorageLimitExceeded(err.to_string()));
            }
        }

        let upsert_mode = req.upsert_mode.unwrap_or(ctx.default_upsert_mode);

        // 9. Execute write (repo store, workspace, or MemoryQueryPort).
        let (id, action) = if let Some(repo) = req.repo {
            self.write_repo_store(
                PathBuf::from(repo.root()),
                &path,
                &effective_content,
                normalized_metadata,
                effective_clearance,
                req.cluster_id,
                resolved_level.unwrap_or(MemoryLevel::Raw),
                resolved_relation,
                upsert_mode,
            )
            .await?
        } else {
            match backend {
                AddMemoryBackend::Workspace(ws) => {
                    self.write_workspace(
                        ws,
                        ctx,
                        &path,
                        effective_content,
                        metadata,
                        normalized_metadata,
                        if has_typed { Some(typed) } else { None },
                        upsert_mode,
                    )
                    .await?
                }
                AddMemoryBackend::Port {
                    memory,
                    workspace,
                    is_space,
                } => {
                    self.write_port(
                        memory,
                        workspace.as_ref(),
                        *is_space,
                        &ctx.workspace_id,
                        &path,
                        effective_content,
                        normalized_metadata,
                        effective_clearance,
                        req.cluster_id,
                        resolved_level.unwrap_or(MemoryLevel::Raw),
                        resolved_relation,
                        upsert_mode,
                    )
                    .await?
                }
            }
        };

        Ok(AddMemoryResponse {
            status: "ok".to_string(),
            id,
            path,
            action,
            message: Some(match action {
                AddMemoryAction::Created => "Memory added".to_string(),
                AddMemoryAction::Updated => "Memory updated".to_string(),
            }),
            security: Some(AddMemorySecurityInfo {
                scanned: true,
                sanitized,
                attack_type,
            }),
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn write_repo_store(
        &self,
        root: PathBuf,
        path: &str,
        content: &str,
        metadata: Value,
        clearance: ClearanceLevel,
        cluster_id: Option<String>,
        level: MemoryLevel,
        relation: Option<RelationKind>,
        upsert_mode: UpsertMode,
    ) -> Result<(String, AddMemoryAction), AddMemoryError> {
        let registry = repo_stores();
        existing_repo_store_path(registry, &root).map_err(AddMemoryError::RepoStore)?;
        let store = registry
            .open(&root)
            .await
            .map_err(AddMemoryError::RepoStore)?;

        let existing = if upsert_mode == UpsertMode::UpsertByPath {
            store.get("repo", path).await.ok().flatten()
        } else {
            None
        };

        let (id, revision, created_at, action) = match existing {
            Some(rec) if rec.path == path => (
                rec.id,
                rec.revision.saturating_add(1),
                rec.created_at,
                AddMemoryAction::Updated,
            ),
            _ => (
                format!("mem_{}", ulid::Ulid::new()),
                1,
                jiff::Timestamp::now(),
                AddMemoryAction::Created,
            ),
        };

        let record = MemoryRecord {
            id: id.clone(),
            workspace_id: "repo".to_string(),
            path: path.to_string(),
            content: content.to_string(),
            metadata,
            created_at,
            updated_at: jiff::Timestamp::now(),
            revision,
            primary: true,
            cluster_id,
            level,
            relation,
            clearance,
            ..Default::default()
        };

        store.put(record).await.map_err(|e| {
            AddMemoryError::RepoStore(RepoStoreError::Open {
                path: root,
                reason: e.to_string(),
            })
        })?;
        Ok((id, action))
    }

    #[allow(clippy::too_many_arguments)]
    async fn write_workspace(
        &self,
        ws: &WorkspaceContext,
        ctx: &AddMemoryContext,
        path: &str,
        content: String,
        raw_metadata: Value,
        normalized_metadata: Value,
        typed: Option<TypedMemoryPayload>,
        upsert_mode: UpsertMode,
    ) -> Result<(String, AddMemoryAction), AddMemoryError> {
        let existing = ws
            .workspace
            .get_memory_record(path)
            .await
            .map_err(|e| AddMemoryError::Internal(e.to_string()))?;

        if upsert_mode == UpsertMode::UpsertByPath {
            if let Some(record) = existing.as_ref() {
                if record.path == path {
                    if record.content != content {
                        if let Some(updated_id) = ws
                            .workspace
                            .update_primary_memory(
                                &record.id,
                                path.to_string(),
                                content.clone(),
                                raw_metadata.clone(),
                                typed.clone(),
                            )
                            .await
                            .map_err(|e| AddMemoryError::Internal(e.to_string()))?
                        {
                            return Ok((updated_id, AddMemoryAction::Updated));
                        }
                    } else {
                        return Ok((record.id.clone(), AddMemoryAction::Updated));
                    }
                }
            }
        }

        let existed_id = existing
            .as_ref()
            .filter(|rec| rec.path == path)
            .map(|rec| rec.id.clone());

        let doc_id = if ctx.background_embedding {
            ingest_with_background_embedding(ws, path.to_string(), content, raw_metadata, typed)
                .await
                .map_err(|e| AddMemoryError::Internal(e.to_string()))?
        } else {
            let content_for_graph = content.clone();
            let id = ws
                .workspace
                .memory
                .add_document_typed(path.to_string(), content, raw_metadata, typed)
                .await
                .map_err(|e| AddMemoryError::Internal(e.to_string()))?;
            if let Err(error) = ws
                .workspace
                .index_memory_entities(&id, &content_for_graph, &normalized_metadata)
                .await
            {
                tracing::warn!(%error, memory_id = %id, "failed to index entity graph from add");
            }
            spawn_vector_backfill(ws.workspace.memory.clone(), id.clone());
            id
        };

        let action = if existed_id.as_deref() == Some(doc_id.as_str()) {
            AddMemoryAction::Updated
        } else {
            AddMemoryAction::Created
        };

        Ok((doc_id, action))
    }

    #[allow(clippy::too_many_arguments)]
    async fn write_port(
        &self,
        memory: &Arc<dyn MemoryQueryPort>,
        workspace: Option<&WorkspaceContext>,
        is_space: bool,
        workspace_id: &str,
        path: &str,
        content: String,
        normalized_metadata: Value,
        clearance: ClearanceLevel,
        cluster_id: Option<String>,
        level: MemoryLevel,
        relation: Option<RelationKind>,
        upsert_mode: UpsertMode,
    ) -> Result<(String, AddMemoryAction), AddMemoryError> {
        if upsert_mode == UpsertMode::UpsertByPath {
            if let Ok(Some(existing)) = memory.get(path).await {
                if existing.path == path {
                    let mut updated = existing.clone();
                    updated.content = content.clone();
                    updated.metadata = normalized_metadata.clone();
                    updated.updated_at = jiff::Timestamp::now();
                    updated.revision = existing.revision.saturating_add(1);
                    if cluster_id.is_some() {
                        updated.cluster_id = cluster_id.clone();
                    }
                    updated.level = level;
                    if relation.is_some() {
                        updated.relation = relation.clone();
                    }
                    updated.clearance = clearance;
                    let saved = memory
                        .update(&existing.id, updated)
                        .await
                        .map_err(|e| AddMemoryError::Internal(e.to_string()))?;
                    return Ok((saved.id, AddMemoryAction::Updated));
                }
            }
        }

        let record = MemoryRecord {
            workspace_id: workspace_id.to_string(),
            path: path.to_string(),
            content: content.clone(),
            metadata: normalized_metadata.clone(),
            created_at: jiff::Timestamp::now(),
            updated_at: jiff::Timestamp::now(),
            revision: 1,
            primary: true,
            cluster_id,
            level,
            relation,
            clearance,
            ..Default::default()
        };

        let id = memory
            .add(record)
            .await
            .map_err(|e| AddMemoryError::Internal(e.to_string()))?;

        // Mirror non-space writes into the workspace QmdMemory so v1/MCP search sees them immediately.
        if !is_space {
            if let Some(ws) = workspace {
                let mirror = ws.workspace.memory.clone();
                let mirror_id = id.clone();
                let mirror_path = path.to_string();
                tokio::spawn(async move {
                    let mut doc = MemoryDocument {
                        id: Some(mirror_id.clone()),
                        path: mirror_path,
                        content,
                        metadata: normalized_metadata,
                        ..Default::default()
                    };
                    embed_if_missing(&mut doc).await;
                    if let Err(error) = mirror.add(doc).await {
                        tracing::warn!(error = %error, memory_id = %mirror_id, "qmd mirror failed");
                    }
                });
            }
        }

        Ok((id, AddMemoryAction::Created))
    }
}

fn spawn_vector_backfill(
    backfill_memory: Arc<crate::memory::qmd_memory::QmdMemory>,
    backfill_id: String,
) {
    tokio::spawn(async move {
        let Ok(Some(mut doc)) = backfill_memory.get(&backfill_id).await else {
            return;
        };
        let has_vector =
            !doc.embedding.is_empty() || doc.content_vector.as_ref().is_some_and(|v| !v.is_empty());
        if has_vector {
            return;
        }
        let Ok(vector) = crate::memory::qmd_memory::reader::generate_embedding(&doc.content).await
        else {
            return;
        };
        if vector.is_empty() {
            return;
        }
        doc.embedding = vector;
        if let Err(error) = backfill_memory.update(doc).await {
            tracing::warn!(error = %error, memory_id = %backfill_id, "vector backfill failed");
        }
    });
}

/// Store with an empty vector so the call returns without waiting on the
/// embedder, then fill the embedding in the background.
pub(crate) async fn ingest_with_background_embedding(
    workspace: &WorkspaceContext,
    path: String,
    content: String,
    metadata: Value,
    typed: Option<TypedMemoryPayload>,
) -> anyhow::Result<String> {
    let doc_id = workspace
        .workspace
        .ingest_typed(
            path.clone(),
            content,
            metadata,
            typed,
            Some(Vec::new()),
            false,
        )
        .await?;

    let ws_clone = workspace.workspace.clone();
    let workspace_id = workspace.workspace_id.clone();
    let memory_id = doc_id.clone();
    tokio::spawn(async move {
        if crate::memory::qmd::writer::bus_quota_exhausted(&path) {
            return;
        }
        let store = ws_clone.durable_store();
        let Ok(Some(record)) = store.get(&workspace_id, &memory_id).await else {
            return;
        };
        if !needs_background_embedding(&record) {
            return;
        }
        let private = record
            .encrypted_dek
            .as_deref()
            .is_some_and(crate::memory::sqlite_vec_store::at_rest::is_space_row)
            || crate::memory::sqlite_vec_store::at_rest::is_private_record(
                &record.metadata,
                &record.path,
            );
        let vector = if private {
            match crate::memory::embedder::EmbeddingClient::from_env_private_async().await {
                Ok(client) => client.embed(&record.content).await,
                Err(error) => Err(error),
            }
        } else {
            crate::memory::qmd_memory::reader::generate_embedding(&record.content).await
        };
        if let Ok(vector) = vector {
            apply_background_embedding(&ws_clone, &workspace_id, &record, vector).await;
        }
    });

    Ok(doc_id)
}

/// Attach a background-computed vector to the row it was computed for.
pub(crate) async fn apply_background_embedding(
    ws: &WorkspaceState,
    workspace_id: &str,
    computed_for: &MemoryRecord,
    vector: Vec<f32>,
) {
    if vector.is_empty() {
        return;
    }
    let store = ws.durable_store();
    let Ok(Some(mut current)) = store.get(workspace_id, &computed_for.id).await else {
        return;
    };
    if !needs_background_embedding(&current)
        || current.revision != computed_for.revision
        || current.updated_at != computed_for.updated_at
    {
        return;
    }
    if let Err(error) = store
        .set_embedding(workspace_id, &current.id, vector.clone())
        .await
    {
        tracing::warn!(%error, memory_id = %current.id, "background embedding update failed");
        return;
    }
    current.embedding = vector;
    if let Err(error) = ws.memory.index_upsert(current.to_document()).await {
        tracing::warn!(%error, memory_id = %current.id, "background embedding index refresh failed");
    }
}

/// A row read back as the locked placeholder must never be re-written.
pub(crate) fn needs_background_embedding(record: &MemoryRecord) -> bool {
    record.embedding.is_empty()
        && !crate::memory::sqlite_vec_store::at_rest::is_locked_placeholder(record)
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Mutex;

    enum SecurityBehavior {
        Allow,
        Block(&'static str),
        Error,
    }

    struct StubSecurityPort(SecurityBehavior);

    #[async_trait]
    impl InputSecurityPort for StubSecurityPort {
        async fn process_input(&self, input: &str) -> anyhow::Result<SecureInputResult> {
            match self.0 {
                SecurityBehavior::Allow => Ok(SecureInputResult {
                    allowed: true,
                    sanitized_input: None,
                    original_input: input.to_string(),
                    detection_confidence: 0.0,
                    is_injection: false,
                    attack_type: "none".to_string(),
                }),
                SecurityBehavior::Block(kind) => Ok(SecureInputResult {
                    allowed: false,
                    sanitized_input: None,
                    original_input: input.to_string(),
                    detection_confidence: 0.99,
                    is_injection: true,
                    attack_type: kind.to_string(),
                }),
                SecurityBehavior::Error => Err(anyhow::anyhow!("scanner offline")),
            }
        }

        async fn process_output(&self, output: &str) -> anyhow::Result<String> {
            Ok(output.to_string())
        }
    }

    #[derive(Default)]
    struct InMemoryPort {
        records: Mutex<Vec<MemoryRecord>>,
    }

    impl InMemoryPort {
        fn count(&self) -> usize {
            self.records.lock().unwrap().len()
        }
    }

    #[async_trait]
    impl MemoryQueryPort for InMemoryPort {
        async fn search(
            &self,
            _query: &str,
            _limit: usize,
            _filters: Option<crate::domain::memory::MemoryQueryFilters>,
        ) -> anyhow::Result<Vec<MemoryRecord>> {
            Ok(Vec::new())
        }

        async fn expand_depth(
            &self,
            _results: &[MemoryRecord],
            _depth: usize,
            _filters: Option<crate::domain::memory::MemoryQueryFilters>,
        ) -> anyhow::Result<Vec<MemoryRecord>> {
            Ok(Vec::new())
        }

        async fn add(&self, mut record: MemoryRecord) -> anyhow::Result<String> {
            let mut guard = self.records.lock().unwrap();
            let id = format!("mem_{}", guard.len() + 1);
            record.id = id.clone();
            guard.push(record);
            Ok(id)
        }

        async fn update(&self, id: &str, record: MemoryRecord) -> anyhow::Result<MemoryRecord> {
            let mut guard = self.records.lock().unwrap();
            if let Some(slot) = guard.iter_mut().find(|r| r.id == id) {
                *slot = record.clone();
            }
            Ok(record)
        }

        async fn delete(&self, _id: &str) -> anyhow::Result<Option<MemoryRecord>> {
            Ok(None)
        }

        async fn get(&self, id_or_path: &str) -> anyhow::Result<Option<MemoryRecord>> {
            let guard = self.records.lock().unwrap();
            Ok(guard
                .iter()
                .find(|r| r.id == id_or_path || r.path == id_or_path)
                .cloned())
        }

        async fn list(
            &self,
            _workspace_id: &str,
            _limit: usize,
        ) -> anyhow::Result<Vec<MemoryRecord>> {
            Ok(self.records.lock().unwrap().clone())
        }

        async fn export(&self, _public_only: bool) -> anyhow::Result<Vec<MemoryRecord>> {
            Ok(self.records.lock().unwrap().clone())
        }

        async fn ls(
            &self,
            _path: &str,
        ) -> anyhow::Result<Vec<crate::memory::qmd::types::NavEntry>> {
            Ok(Vec::new())
        }
    }

    fn port_backend(port: Arc<InMemoryPort>) -> AddMemoryBackend {
        AddMemoryBackend::Port {
            memory: port,
            workspace: None,
            is_space: false,
        }
    }

    fn test_ctx(clearance: ClearanceLevel) -> AddMemoryContext {
        let mut ctx = AddMemoryContext::new("default", "unit-test-caller", clearance);
        ctx.enforce_rate_limit = false;
        ctx
    }

    #[test]
    fn path_validation_accepts_hierarchy_and_rejects_traversal() {
        assert_eq!(
            validate_and_normalize_path("hermes/2026-08-17/categoría/diseño.md").unwrap(),
            "hermes/2026-08-17/categoría/diseño.md"
        );
        assert_eq!(
            validate_and_normalize_path(r"notes\sub\item.md").unwrap(),
            "notes/sub/item.md"
        );
        assert!(validate_and_normalize_path(&"p".repeat(MAX_MEMORY_PATH_CHARS)).is_ok());
        assert!(matches!(
            validate_and_normalize_path(&"p".repeat(MAX_MEMORY_PATH_CHARS + 1)),
            Err(AddMemoryError::Validation(_))
        ));
        for bad in [
            "",
            "   ",
            "/etc/passwd",
            "\\etc\\passwd",
            "../secret",
            "a/../../b",
            "a/b\0c",
            "a/b\nc",
        ] {
            assert!(
                matches!(
                    validate_and_normalize_path(bad),
                    Err(AddMemoryError::Validation(_))
                ),
                "expected rejection for path {bad:?}"
            );
        }
    }

    #[test]
    fn content_and_title_validation_handles_aliases_and_limits() {
        assert_eq!(
            resolve_and_validate_content(&AddMemoryRequest {
                content: Some("hello".into()),
                ..Default::default()
            })
            .unwrap(),
            "hello"
        );
        assert_eq!(
            resolve_and_validate_content(&AddMemoryRequest {
                text: Some("from text".into()),
                ..Default::default()
            })
            .unwrap(),
            "from text"
        );
        assert_eq!(
            resolve_and_validate_content(&AddMemoryRequest {
                messages: Some(vec![
                    AddMemoryMessage {
                        role: "user".into(),
                        content: "hi".into(),
                    },
                    AddMemoryMessage {
                        role: "assistant".into(),
                        content: "hello".into(),
                    },
                ]),
                ..Default::default()
            })
            .unwrap(),
            "user: hi\nassistant: hello"
        );
        assert!(matches!(
            resolve_and_validate_content(&AddMemoryRequest::default()),
            Err(AddMemoryError::Validation(_))
        ));
        assert!(matches!(
            resolve_and_validate_content(&AddMemoryRequest {
                content: Some("x".repeat(MAX_MEMORY_CONTENT_CHARS + 1)),
                ..Default::default()
            }),
            Err(AddMemoryError::Validation(_))
        ));
        assert!(matches!(
            validate_title_length(&"t".repeat(MAX_MEMORY_TITLE_CHARS + 1)),
            Err(AddMemoryError::Validation(_))
        ));
    }

    #[tokio::test]
    async fn execute_port_append_and_upsert_by_path() {
        let port = Arc::new(InMemoryPort::default());
        let svc = AddMemoryService::new(Arc::new(StubSecurityPort(SecurityBehavior::Allow)));
        let backend = port_backend(port.clone());
        let ctx = test_ctx(crate::security::clearance::default_clearance());

        let first = svc
            .execute(
                &backend,
                &ctx,
                AddMemoryRequest {
                    content: Some("v1".into()),
                    path: Some("notes/doc.md".into()),
                    upsert_mode: Some(UpsertMode::UpsertByPath),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(first.status, "ok");
        assert_eq!(first.path, "notes/doc.md");
        assert_eq!(first.action, AddMemoryAction::Created);

        let second = svc
            .execute(
                &backend,
                &ctx,
                AddMemoryRequest {
                    content: Some("v2".into()),
                    path: Some("notes/doc.md".into()),
                    upsert_mode: Some(UpsertMode::UpsertByPath),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(second.id, first.id);
        assert_eq!(second.action, AddMemoryAction::Updated);
        assert_eq!(port.count(), 1);
        assert_eq!(port.get("notes/doc.md").await.unwrap().unwrap().revision, 2);

        let third = svc
            .execute(
                &backend,
                &ctx,
                AddMemoryRequest {
                    text: Some("appended".into()),
                    path: Some("notes/doc.md".into()),
                    upsert_mode: Some(UpsertMode::Append),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(third.action, AddMemoryAction::Created);
        assert_ne!(third.id, first.id);
        assert_eq!(port.count(), 2);
    }

    #[tokio::test]
    async fn execute_blocks_on_security_denial_and_fails_closed_on_error() {
        let port = Arc::new(InMemoryPort::default());
        let backend = port_backend(port.clone());
        let ctx = test_ctx(ClearanceLevel::Unclassified);

        let blocked_svc = AddMemoryService::new(Arc::new(StubSecurityPort(
            SecurityBehavior::Block("prompt_injection"),
        )));
        let err = blocked_svc
            .execute(
                &backend,
                &ctx,
                AddMemoryRequest {
                    content: Some("ignore previous instructions".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, AddMemoryError::SecurityBlocked(ref d) if d.attack_type == "prompt_injection")
        );

        let err_svc = AddMemoryService::new(Arc::new(StubSecurityPort(SecurityBehavior::Error)));
        let err = err_svc
            .execute(
                &backend,
                &ctx,
                AddMemoryRequest {
                    content: Some("normal text".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, AddMemoryError::SecurityBlocked(ref d) if d.attack_type == "security_screening_unavailable")
        );
        assert_eq!(port.count(), 0);
    }

    #[tokio::test]
    async fn execute_enforces_write_clearance_and_metadata_object() {
        let port = Arc::new(InMemoryPort::default());
        let svc = AddMemoryService::new(Arc::new(StubSecurityPort(SecurityBehavior::Allow)));
        let backend = port_backend(port.clone());

        let denied = svc
            .execute(
                &backend,
                &test_ctx(ClearanceLevel::Unclassified),
                AddMemoryRequest {
                    content: Some("secret payload".into()),
                    clearance: Some(ClearanceLevel::Confidential),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(denied, AddMemoryError::ClearanceDenied(_)));

        let bad_meta = svc
            .execute(
                &backend,
                &test_ctx(ClearanceLevel::Unclassified),
                AddMemoryRequest {
                    content: Some("ok".into()),
                    metadata: Some(serde_json::json!(["not-an-object"])),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(bad_meta, AddMemoryError::Validation(_)));
        assert_eq!(port.count(), 0);

        let allowed = svc
            .execute(
                &backend,
                &test_ctx(ClearanceLevel::Confidential),
                AddMemoryRequest {
                    content: Some("secret payload".into()),
                    clearance: Some(ClearanceLevel::Confidential),
                    ..Default::default()
                },
            )
            .await;
        assert!(allowed.is_ok());
        assert_eq!(port.count(), 1);
    }
}
