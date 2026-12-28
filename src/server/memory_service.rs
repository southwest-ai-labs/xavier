//! Shared in-process memory CRUD and prune service for REST (`/v1/memories/*`) and MCP handlers.

use crate::memory::{
    qmd_memory::MemoryDocument,
    schema::{
        resolve_metadata, EvidenceKind, MemoryKind, MemoryNamespace, MemoryProvenance,
        TypedMemoryPayload,
    },
};
use crate::security::clearance::{check_write_clearance, level_from_metadata, ClearanceLevel};
use crate::workspace::WorkspaceContext;
use jiff::{Span, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;

type Result<T> = std::result::Result<T, MemoryServiceError>;
use MemoryServiceError as E;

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryUpdateResult {
    pub id: String,
    pub path: String,
    pub revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryDeleteResult {
    pub id: String,
    pub path: String,
}

#[derive(Debug, Clone)]
pub struct MemoryPruneRequest {
    pub kind: Option<String>,
    pub path_prefix: Option<String>,
    pub older_than_days: i64,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryPruneResult {
    pub matched: usize,
    pub deleted: usize,
    pub dry_run: bool,
}

fn internal(e: impl ToString) -> E {
    E::Internal(e.to_string())
}
fn not_found(id: &str) -> E {
    E::NotFound(format!("Memory not found: {id}"))
}

pub fn validate_memory_id(id: &str) -> Result<()> {
    let valid = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-');
    if id.is_empty() || !id.bytes().all(valid) {
        return Err(E::Validation("Invalid memory ID".into()));
    }
    Ok(())
}

pub fn get_doc_last_accessed(doc: &MemoryDocument) -> Timestamp {
    ["last_accessed_at", "updated_at", "created_at"]
        .into_iter()
        .find_map(|k| doc.metadata[k].as_str()?.parse().ok())
        .unwrap_or_else(Timestamp::now)
}

fn check_clearance(metadata: &Value, ceiling: Option<ClearanceLevel>) -> Result<()> {
    if ceiling.is_some_and(|c| level_from_metadata(metadata) > c) {
        return Err(E::Forbidden(
            "Memory clearance exceeds caller clearance".into(),
        ));
    }
    Ok(())
}

async fn load_memory(ws: &WorkspaceContext, id: &str) -> Result<MemoryDocument> {
    ws.workspace
        .memory
        .get(id)
        .await
        .map_err(internal)?
        .ok_or_else(|| not_found(id))
}

pub async fn update_memory(
    ws: &WorkspaceContext,
    caller_clearance: Option<ClearanceLevel>,
    req: MemoryUpdateRequest,
) -> Result<MemoryUpdateResult> {
    validate_memory_id(&req.id)?;
    let existing = load_memory(ws, &req.id).await?;
    check_clearance(&existing.metadata, caller_clearance)?;
    let content = match req.content {
        Some(t) if t.is_empty() => return Err(E::Validation("content cannot be empty".into())),
        Some(t) => t,
        None => existing.content,
    };
    let path = req
        .path
        .or_else(|| req.user_id.clone())
        .unwrap_or(existing.path);
    let revision = existing.metadata["revision"].as_u64().unwrap_or(1) + 1;
    let mut metadata = existing.metadata;
    if let Some(extra) = req.metadata {
        match (metadata.as_object_mut(), extra.as_object()) {
            (Some(t), Some(s)) => t.extend(s.iter().map(|(k, v)| (k.clone(), v.clone()))),
            _ => metadata = extra,
        }
    }
    let mut namespace = req.namespace;
    if let Some(uid) = req.user_id {
        metadata["user_id"] = uid.clone().into();
        let ns = namespace.get_or_insert_with(Default::default);
        ns.user_id.get_or_insert(uid);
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
        let resolved = resolve_metadata(&path, &metadata, &ws.workspace_id, Some(&typed))
            .map_err(|e| E::Validation(e.to_string()))?;
        check_write_clearance(resolved.clearance, ceiling).map_err(|m| E::Forbidden(m.into()))?;
    }
    let id = ws
        .workspace
        .update_primary_memory(&req.id, path.clone(), content, metadata, Some(typed))
        .await
        .map_err(internal)?
        .ok_or_else(|| not_found(&req.id))?;
    Ok(MemoryUpdateResult { id, path, revision })
}

pub async fn delete_memory(
    ws: &WorkspaceContext,
    caller_clearance: Option<ClearanceLevel>,
    id: &str,
) -> Result<MemoryDeleteResult> {
    validate_memory_id(id)?;
    if caller_clearance.is_some() {
        check_clearance(&load_memory(ws, id).await?.metadata, caller_clearance)?;
    }
    let doc = ws
        .workspace
        .memory
        .delete(id)
        .await
        .map_err(internal)?
        .ok_or_else(|| not_found(id))?;
    let id = doc.id.unwrap_or_else(|| doc.path.clone());
    if let Err(error) = ws.workspace.remove_memory_entities(&id).await {
        tracing::warn!(%error, memory_id = %id, "failed to remove entity graph memory index");
    }
    Ok(MemoryDeleteResult { id, path: doc.path })
}

pub async fn prune_memories(
    ws: &WorkspaceContext,
    caller_clearance: Option<ClearanceLevel>,
    req: MemoryPruneRequest,
) -> Result<MemoryPruneResult> {
    let kind = req.kind.filter(|s| !s.trim().is_empty());
    let path_prefix = req.path_prefix.filter(|s| !s.trim().is_empty());
    if kind.is_none() && path_prefix.is_none() && req.older_than_days <= 0 {
        return Err(E::Validation("At least one filter required".into()));
    }
    let memory = &ws.workspace.memory;
    memory.ensure_loaded().await.map_err(internal)?;
    let docs = std::sync::Arc::clone(&memory.docs).read_owned().await;
    let older_than_days = req.older_than_days;

    let matched_ids = tokio::task::spawn_blocking(move || -> Result<Vec<String>> {
        let threshold = Timestamp::now()
            .checked_sub(Span::new().hours(older_than_days.max(0) * 24))
            .unwrap_or(Timestamp::UNIX_EPOCH);
        let mut ids = Vec::new();
        let (kind, prefix) = (kind.as_deref(), path_prefix.as_deref());
        for doc in docs.iter() {
            let dk = doc.metadata["kind"].as_str().unwrap_or("");
            let skip = kind.is_some_and(|k| !dk.eq_ignore_ascii_case(k))
                || prefix.is_some_and(|p| !doc.path.starts_with(p))
                || (older_than_days > 0 && get_doc_last_accessed(doc) >= threshold);
            if skip {
                continue;
            }
            check_clearance(&doc.metadata, caller_clearance)?;
            ids.push(doc.id.clone().unwrap_or_else(|| doc.path.clone()));
        }
        Ok(ids)
    })
    .await
    .map_err(|e| E::Internal(format!("memory_prune scan task failed: {e}")))??;

    let (matched, dry_run) = (matched_ids.len(), req.dry_run);
    let deleted = if !dry_run && !matched_ids.is_empty() {
        let count = memory.delete_many(&matched_ids).await.map_err(|err| {
            tracing::error!(error = %err, matched, "Failed to batch prune memories");
            internal(err)
        })?;
        for id in &matched_ids {
            if let Err(error) = ws.workspace.remove_memory_entities(id).await {
                tracing::warn!(%error, memory_id = %id, "failed to remove entity graph memory index during prune");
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
