//! Shared in-process memory CRUD and prune service used by both REST (`/v1/memories/*`)
//! and MCP (`:8100` JSON-RPC / STDIO) handlers so validation, clearance enforcement,
//! and entity graph cascade cleanup follow a single execution path.

use crate::memory::schema::{
    EvidenceKind, MemoryKind, MemoryNamespace, MemoryProvenance, TypedMemoryPayload,
};
use crate::security::clearance::ClearanceLevel;
use crate::workspace::WorkspaceContext;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Domain error returned by shared memory service operations.
#[derive(Debug, Clone, thiserror::Error)]
pub enum MemoryServiceError {
    #[error("{0}")]
    Validation(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    Internal(String),
}

/// Shared input for updating an existing memory document.
#[derive(Debug, Clone, Default)]
pub struct MemoryUpdateRequest {
    pub id: String,
    pub content: Option<String>,
    pub path: Option<String>,
    pub metadata: Option<Value>,
    pub user_id: Option<String>,
    pub kind: Option<MemoryKind>,
    pub evidence_kind: Option<EvidenceKind>,
    pub namespace: Option<MemoryNamespace>,
    pub provenance: Option<MemoryProvenance>,
    pub clearance: Option<ClearanceLevel>,
}

/// Shared output of a memory update operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryUpdateResult {
    pub id: String,
    pub path: String,
    pub revision: u64,
}

/// Shared output of a memory delete operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryDeleteResult {
    pub id: String,
    pub path: String,
}

/// Shared input for pruning memories.
#[derive(Debug, Clone)]
pub struct MemoryPruneRequest {
    pub kind: Option<String>,
    pub path_prefix: Option<String>,
    pub older_than_days: i64,
    pub dry_run: bool,
}

/// Shared output of a memory prune operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryPruneResult {
    pub matched: usize,
    pub deleted: usize,
    pub dry_run: bool,
}

/// Validate a memory ID for safe ASCII identifier characters.
pub fn validate_memory_id(id: &str) -> Result<(), MemoryServiceError> {
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(MemoryServiceError::Validation(
            "Invalid memory ID".to_string(),
        ));
    }
    Ok(())
}

/// Extract the effective last-accessed timestamp for a `MemoryDocument`.
pub fn get_doc_last_accessed(doc: &crate::memory::qmd_memory::MemoryDocument) -> jiff::Timestamp {
    if let Some(last_accessed_val) = doc
        .metadata
        .get("last_accessed_at")
        .and_then(|v| v.as_str())
    {
        if let Ok(parsed) = last_accessed_val.parse::<jiff::Timestamp>() {
            return parsed;
        }
    }
    if let Some(updated_at_val) = doc.metadata.get("updated_at").and_then(|v| v.as_str()) {
        if let Ok(parsed) = updated_at_val.parse::<jiff::Timestamp>() {
            return parsed;
        }
    }
    if let Some(created_at_val) = doc.metadata.get("created_at").and_then(|v| v.as_str()) {
        if let Ok(parsed) = created_at_val.parse::<jiff::Timestamp>() {
            return parsed;
        }
    }
    jiff::Timestamp::now()
}

/// Update an existing memory document in-process, incrementing its revision and
/// reindexing all memory layers (including the entity graph).
pub async fn update_memory(
    workspace: &WorkspaceContext,
    caller_clearance: Option<ClearanceLevel>,
    req: MemoryUpdateRequest,
) -> Result<MemoryUpdateResult, MemoryServiceError> {
    validate_memory_id(&req.id)?;

    let existing = workspace
        .workspace
        .memory
        .get(&req.id)
        .await
        .map_err(|e| MemoryServiceError::Internal(e.to_string()))?
        .ok_or_else(|| MemoryServiceError::NotFound(format!("Memory not found: {}", req.id)))?;

    if let Some(ceiling) = caller_clearance {
        let existing_level = crate::security::clearance::level_from_metadata(&existing.metadata);
        if existing_level > ceiling {
            return Err(MemoryServiceError::Forbidden(
                "Memory clearance exceeds caller clearance".to_string(),
            ));
        }
    }

    let content = match req.content {
        Some(text) if text.is_empty() => {
            return Err(MemoryServiceError::Validation(
                "content cannot be empty".to_string(),
            ));
        }
        Some(text) => text,
        None => existing.content.clone(),
    };

    let path = req
        .path
        .clone()
        .or_else(|| req.user_id.clone())
        .unwrap_or_else(|| existing.path.clone());

    let mut metadata = existing.metadata.clone();
    if let Some(extra) = req.metadata {
        if let (Some(target), Some(source)) = (metadata.as_object_mut(), extra.as_object()) {
            for (key, value) in source {
                target.insert(key.clone(), value.clone());
            }
        } else {
            metadata = extra;
        }
    }

    let mut namespace = req.namespace;
    if let Some(uid) = req.user_id {
        metadata["user_id"] = serde_json::json!(uid);
        if namespace
            .as_ref()
            .and_then(|value| value.user_id.as_ref())
            .is_none()
        {
            let mut value = namespace.unwrap_or_default();
            value.user_id = metadata
                .get("user_id")
                .and_then(|entry| entry.as_str())
                .map(|entry| entry.to_string());
            namespace = Some(value);
        }
    }

    let typed = TypedMemoryPayload {
        kind: req.kind,
        clearance: req.clearance,
        evidence_kind: req.evidence_kind,
        namespace,
        provenance: req.provenance,
        ..Default::default()
    };

    if let Some(ceiling) = caller_clearance {
        let resolved = crate::memory::schema::resolve_metadata(
            &path,
            &metadata,
            &workspace.workspace_id,
            Some(&typed),
        )
        .map_err(|e| MemoryServiceError::Validation(e.to_string()))?;
        crate::security::clearance::check_write_clearance(resolved.clearance, ceiling)
            .map_err(|msg| MemoryServiceError::Forbidden(msg.to_string()))?;
    }

    let next_revision = existing
        .metadata
        .get("revision")
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        + 1;

    match workspace
        .workspace
        .update_primary_memory(&req.id, path.clone(), content, metadata, Some(typed))
        .await
    {
        Ok(Some(updated_id)) => Ok(MemoryUpdateResult {
            id: updated_id,
            path,
            revision: next_revision,
        }),
        Ok(None) => Err(MemoryServiceError::NotFound(format!(
            "Memory not found: {}",
            req.id
        ))),
        Err(error) => Err(MemoryServiceError::Internal(error.to_string())),
    }
}

/// Delete a memory document in-process and remove its references from the entity graph.
pub async fn delete_memory(
    workspace: &WorkspaceContext,
    caller_clearance: Option<ClearanceLevel>,
    id: &str,
) -> Result<MemoryDeleteResult, MemoryServiceError> {
    validate_memory_id(id)?;

    if let Some(ceiling) = caller_clearance {
        let existing = workspace
            .workspace
            .memory
            .get(id)
            .await
            .map_err(|e| MemoryServiceError::Internal(e.to_string()))?
            .ok_or_else(|| MemoryServiceError::NotFound(format!("Memory not found: {id}")))?;
        let existing_level = crate::security::clearance::level_from_metadata(&existing.metadata);
        if existing_level > ceiling {
            return Err(MemoryServiceError::Forbidden(
                "Memory clearance exceeds caller clearance".to_string(),
            ));
        }
    }

    match workspace.workspace.memory.delete(id).await {
        Ok(Some(doc)) => {
            let memory_id = doc.id.clone().unwrap_or_else(|| doc.path.clone());
            if let Err(error) = workspace.workspace.remove_memory_entities(&memory_id).await {
                tracing::warn!(%error, memory_id = %memory_id, "failed to remove entity graph memory index");
            }
            Ok(MemoryDeleteResult {
                id: memory_id,
                path: doc.path,
            })
        }
        Ok(None) => Err(MemoryServiceError::NotFound(format!(
            "Memory not found: {id}"
        ))),
        Err(error) => Err(MemoryServiceError::Internal(error.to_string())),
    }
}

/// Prune matching memories by kind, path prefix, or age. When `dry_run` is false,
/// deletes all matching memories and cleans their entity graph entries.
pub async fn prune_memories(
    workspace: &WorkspaceContext,
    caller_clearance: Option<ClearanceLevel>,
    req: MemoryPruneRequest,
) -> Result<MemoryPruneResult, MemoryServiceError> {
    let kind = req.kind.filter(|s| !s.trim().is_empty());
    let path_prefix = req.path_prefix.filter(|s| !s.trim().is_empty());
    let older_than_days = req.older_than_days;
    let dry_run = req.dry_run;

    if kind.is_none() && path_prefix.is_none() && older_than_days <= 0 {
        return Err(MemoryServiceError::Validation(
            "At least one filter required".to_string(),
        ));
    }

    let memory = &workspace.workspace.memory;
    memory
        .ensure_loaded()
        .await
        .map_err(|e| MemoryServiceError::Internal(e.to_string()))?;
    let docs = std::sync::Arc::clone(&memory.docs).read_owned().await;

    let (matched_ids, clearance_violation) = tokio::task::spawn_blocking(move || {
        let threshold = jiff::Timestamp::now()
            .checked_sub(jiff::Span::new().hours(older_than_days.max(0) * 24))
            .unwrap_or(jiff::Timestamp::UNIX_EPOCH);
        let mut ids = Vec::new();
        let mut violation = false;
        for doc in docs.iter() {
            if let Some(ref k) = kind {
                let doc_kind = doc
                    .metadata
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if !doc_kind.eq_ignore_ascii_case(k) {
                    continue;
                }
            }
            if let Some(ref prefix) = path_prefix {
                if !doc.path.starts_with(prefix) {
                    continue;
                }
            }
            if older_than_days > 0 && get_doc_last_accessed(doc) >= threshold {
                continue;
            }
            if let Some(ceiling) = caller_clearance {
                if crate::security::clearance::level_from_metadata(&doc.metadata) > ceiling {
                    violation = true;
                    continue;
                }
            }
            ids.push(doc.id.clone().unwrap_or_else(|| doc.path.clone()));
        }
        (ids, violation)
    })
    .await
    .map_err(|e| MemoryServiceError::Internal(format!("memory_prune scan task failed: {e}")))?;

    if clearance_violation {
        return Err(MemoryServiceError::Forbidden(
            "Memory clearance exceeds caller clearance".to_string(),
        ));
    }

    let matched = matched_ids.len();
    let deleted = if !dry_run && !matched_ids.is_empty() {
        let count = workspace
            .workspace
            .memory
            .delete_many(&matched_ids)
            .await
            .map_err(|err| {
                tracing::error!(error = %err, matched, "Failed to batch prune memories");
                MemoryServiceError::Internal(err.to_string())
            })?;
        for memory_id in &matched_ids {
            if let Err(error) = workspace.workspace.remove_memory_entities(memory_id).await {
                tracing::warn!(%error, memory_id = %memory_id, "failed to remove entity graph memory index during prune");
            }
        }
        count
    } else {
        0
    };

    Ok(MemoryPruneResult {
        matched,
        deleted,
        dry_run,
    })
}
