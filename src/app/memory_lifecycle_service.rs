//! Shared workspace-aware memory get and delete service.
//!
//! Unifies key validation (plain IDs and safe slash-delimited paths while
//! blocking path traversal), `WorkspaceContext` scoping, `ClearanceLevel`
//! enforcement, `sections`/`range` slicing, search index eviction, and
//! entity graph cleanup across HTTP and MCP entry points.

use crate::memory::qmd_memory::MemoryDocument;
use crate::security::clearance::{can_access, level_from_metadata, ClearanceLevel};
use crate::workspace::WorkspaceContext;
use serde_json::Value;
use thiserror::Error;

/// Typed errors returned by the shared memory lifecycle service.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MemoryLifecycleError {
    #[error("{0}")]
    InvalidKey(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    Internal(String),
}

/// Optional content slicing parameters shared across read surfaces.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemorySliceOptions {
    pub sections: Option<String>,
    pub range: Option<String>,
}

/// Options controlling shared memory lookup behavior.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryGetOptions {
    /// When true, exclude derived/secondary records (those with `metadata.source_path`).
    pub primary_only: bool,
    pub slice: MemorySliceOptions,
}

/// Result of a workspace-scoped, clearance-checked memory read.
#[derive(Debug, Clone)]
pub struct MemoryLifecycleGetResult {
    pub id: String,
    pub path: String,
    pub content: String,
    pub metadata: Value,
    pub revision: u64,
    pub primary: bool,
    pub embedding_status: &'static str,
    pub workspace_id: String,
}

/// Result of a workspace-scoped, clearance-checked memory delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryLifecycleDeleteResult {
    pub id: String,
    pub path: String,
    pub workspace_id: String,
}

/// Whether metadata represents a primary memory (not a derived chunk with `source_path`).
pub fn is_primary_memory(metadata: &Value) -> bool {
    metadata.get("source_path").is_none()
}

/// Validate and normalize a memory ID or slash-delimited relative path.
///
/// Accepts plain IDs (`abc-123_4.v1`) and relative slash-delimited paths
/// (`notes/arch/v1`) while rejecting empty keys, leading/trailing slashes,
/// empty segments (`//`), `.` / `..` traversal segments, backslashes,
/// control characters, and percent-encoded separators/dots (`%2e`, `%2f`, `%5c`).
pub fn validate_memory_key(raw: &str) -> Result<String, MemoryLifecycleError> {
    let invalid = || MemoryLifecycleError::InvalidKey("Invalid memory ID".to_string());
    let key = raw.trim();
    if key.is_empty()
        || key.starts_with('/')
        || key.ends_with('/')
        || key.contains('\\')
        || key.contains('\0')
    {
        return Err(invalid());
    }
    let lower = key.to_ascii_lowercase();
    if lower.contains("%2e") || lower.contains("%2f") || lower.contains("%5c") {
        return Err(invalid());
    }
    for segment in key.split('/') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || !segment
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '@'))
        {
            return Err(invalid());
        }
    }
    Ok(key.to_string())
}

/// Split markdown content into `(title, section_text)` pairs by `#` headings.
pub fn split_markdown_by_sections(content: &str) -> Vec<(String, String)> {
    let mut sections = Vec::new();
    let mut current_title = "Introduction".to_string();
    let mut current_content = String::new();
    for line in content.lines() {
        if line.starts_with('#') {
            if !current_content.trim().is_empty() {
                sections.push((current_title.clone(), current_content.clone()));
            }
            current_title = line.trim_start_matches('#').trim().to_string();
            current_content = format!("{line}\n");
        } else {
            current_content.push_str(line);
            current_content.push('\n');
        }
    }
    if !current_content.trim().is_empty() {
        sections.push((current_title, current_content));
    }
    if sections.is_empty() && !content.trim().is_empty() {
        sections.push(("General".to_string(), content.to_string()));
    }
    sections
}

/// Apply optional 1-based `sections` selection and `start-end` character `range` slicing.
pub fn slice_memory_content(content: &str, options: &MemorySliceOptions) -> String {
    let mut final_content = content.to_string();
    if let Some(ref s) = options.sections {
        let sections_list = split_markdown_by_sections(&final_content);
        let mut joined = String::new();
        for idx_str in s.split(',') {
            if let Ok(idx) = idx_str.trim().parse::<usize>() {
                if idx > 0 && idx <= sections_list.len() {
                    joined.push_str(&sections_list[idx - 1].1);
                }
            }
        }
        final_content = joined;
    }
    if let Some(ref r) = options.range {
        let chars: Vec<char> = final_content.chars().collect();
        let total = chars.len();
        let mut parts = r.split('-');
        let start = parts
            .next()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0)
            .min(total);
        let end = parts
            .next()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(total)
            .min(total)
            .max(start);
        final_content = chars[start..end].iter().collect();
    }
    final_content
}

fn embedding_status_of_doc(doc: &MemoryDocument) -> &'static str {
    if !doc.embedding.is_empty() || doc.content_vector.as_ref().is_some_and(|v| !v.is_empty()) {
        "indexed"
    } else {
        "pending"
    }
}

fn check_clearance(
    requester: ClearanceLevel,
    doc_level: ClearanceLevel,
) -> Result<(), MemoryLifecycleError> {
    if !can_access(requester, doc_level) {
        return Err(MemoryLifecycleError::Forbidden(
            "Access denied by classification clearance".to_string(),
        ));
    }
    Ok(())
}

fn not_found(key: &str) -> MemoryLifecycleError {
    MemoryLifecycleError::NotFound(format!("Memory not found: {key}"))
}

struct ResolvedMemory {
    id: String,
    path: String,
    content: String,
    metadata: Value,
    revision: u64,
    primary: bool,
    clearance: ClearanceLevel,
    embedding_status: &'static str,
}

async fn resolve_from_workspace(
    workspace: &WorkspaceContext,
    key: &str,
) -> Result<Option<ResolvedMemory>, MemoryLifecycleError> {
    let record_opt = workspace
        .workspace
        .get_memory_record(key)
        .await
        .map_err(|e| MemoryLifecycleError::Internal(e.to_string()))?;

    if let Some(record) = record_opt {
        let mut embedding_status = if !record.embedding.is_empty() {
            "indexed"
        } else {
            "pending"
        };
        if embedding_status == "pending" {
            if let Ok(Some(doc)) = workspace.workspace.memory.get(key).await {
                embedding_status = embedding_status_of_doc(&doc);
            }
        }
        let clearance = record.clearance.max(level_from_metadata(&record.metadata));
        return Ok(Some(ResolvedMemory {
            id: record.id,
            path: record.path,
            content: record.content,
            metadata: record.metadata,
            revision: record.revision,
            primary: record.primary,
            clearance,
            embedding_status,
        }));
    }

    let doc_opt = workspace
        .workspace
        .memory
        .get(key)
        .await
        .map_err(|e| MemoryLifecycleError::Internal(e.to_string()))?;

    Ok(doc_opt.map(|doc| {
        let embedding_status = embedding_status_of_doc(&doc);
        let clearance = level_from_metadata(&doc.metadata);
        let primary = is_primary_memory(&doc.metadata);
        ResolvedMemory {
            id: doc.id.unwrap_or_else(|| key.to_string()),
            path: doc.path,
            content: doc.content,
            metadata: doc.metadata,
            revision: 1,
            primary,
            clearance,
            embedding_status,
        }
    }))
}

/// Workspace-scoped, clearance-checked memory lookup with optional slicing.
pub async fn get_memory(
    workspace: &WorkspaceContext,
    requester: ClearanceLevel,
    raw_key: &str,
    options: &MemoryGetOptions,
) -> Result<MemoryLifecycleGetResult, MemoryLifecycleError> {
    let key = validate_memory_key(raw_key)?;
    let Some(resolved) = resolve_from_workspace(workspace, &key).await? else {
        return Err(not_found(&key));
    };
    if options.primary_only && !is_primary_memory(&resolved.metadata) {
        return Err(not_found(&key));
    }
    check_clearance(requester, resolved.clearance)?;
    let content = slice_memory_content(&resolved.content, &options.slice);
    Ok(MemoryLifecycleGetResult {
        id: resolved.id,
        path: resolved.path,
        content,
        metadata: resolved.metadata,
        revision: resolved.revision,
        primary: resolved.primary,
        embedding_status: resolved.embedding_status,
        workspace_id: workspace.workspace_id.clone(),
    })
}

/// Workspace-scoped, clearance-checked memory deletion with index eviction and entity cleanup.
pub async fn delete_memory(
    workspace: &WorkspaceContext,
    requester: ClearanceLevel,
    raw_key: &str,
) -> Result<MemoryLifecycleDeleteResult, MemoryLifecycleError> {
    let key = validate_memory_key(raw_key)?;
    let Some(resolved) = resolve_from_workspace(workspace, &key).await? else {
        return Err(not_found(&key));
    };
    check_clearance(requester, resolved.clearance)?;

    let deleted = if let Some(doc) = workspace
        .workspace
        .memory
        .delete(&key)
        .await
        .map_err(|e| MemoryLifecycleError::Internal(e.to_string()))?
    {
        Some((doc.id.unwrap_or_else(|| resolved.id.clone()), doc.path))
    } else if let Some(record) = workspace
        .workspace
        .delete_memory_record(&key)
        .await
        .map_err(|e| MemoryLifecycleError::Internal(e.to_string()))?
    {
        Some((record.id, record.path))
    } else {
        None
    };

    let Some((deleted_id, deleted_path)) = deleted else {
        return Err(not_found(&key));
    };

    let entity_key = if !deleted_id.is_empty() {
        deleted_id.as_str()
    } else {
        deleted_path.as_str()
    };
    if let Err(error) = workspace.workspace.remove_memory_entities(entity_key).await {
        tracing::warn!(%error, memory_id = %entity_key, "failed to remove entity graph memory index");
    }

    Ok(MemoryLifecycleDeleteResult {
        id: deleted_id,
        path: deleted_path,
        workspace_id: workspace.workspace_id.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{qmd_memory::QmdMemory, store::InMemoryMemoryStore};
    use crate::workspace::WorkspaceState;
    use std::sync::Arc;
    use tokio::sync::RwLock;

    #[test]
    fn validate_memory_key_rules() {
        for (raw, want) in [
            ("mem-123_abc.v1", "mem-123_abc.v1"),
            ("notes/arch/decision-01", "notes/arch/decision-01"),
            ("  gestalt/agent-1/ctx/item  ", "gestalt/agent-1/ctx/item"),
        ] {
            assert_eq!(validate_memory_key(raw).unwrap(), want);
        }
        let bad_cases = " |..|.|../s|a/../b|a/./b|/a|a/|a//b|a\\b|a%2fb|a%2Fb|%2e%2e/s|%5cs|a b/c";
        for bad in bad_cases.split('|').chain(["", "bad\0null"]) {
            assert!(
                matches!(
                    validate_memory_key(bad),
                    Err(MemoryLifecycleError::InvalidKey(_))
                ),
                "expected InvalidKey for {bad:?}"
            );
        }
    }

    #[test]
    fn slice_memory_content_applies_sections_and_range() {
        let md = "# Intro\nHello world\n# Details\nSecond section body\n";
        let opts = MemorySliceOptions {
            sections: Some("2".into()),
            range: Some("0-16".into()),
        };
        assert_eq!(slice_memory_content(md, &opts), "# Details\nSecond");
    }

    async fn make_temp_workspace(id: &str) -> (tempfile::TempDir, WorkspaceContext) {
        let dir = tempfile::tempdir().unwrap();
        let store: Arc<dyn crate::memory::store::MemoryStore> =
            Arc::new(InMemoryMemoryStore::default());
        let mem = Arc::new(QmdMemory::new_with_workspace(
            Arc::new(RwLock::new(Vec::new())),
            id,
        ));
        mem.set_store(Arc::clone(&store)).await;
        let ws = WorkspaceState::new_minimal(id.into(), dir.path().into(), mem, store).await;
        let ctx = WorkspaceContext {
            workspace_id: id.into(),
            workspace: Arc::new(ws),
        };
        (dir, ctx)
    }

    async fn seed(ws: &WorkspaceContext, path: &str, body: &str, clearance: &str) -> String {
        ws.workspace
            .memory
            .add_document_typed_with_embedding(
                path.into(),
                body.into(),
                serde_json::json!({ "clearance": clearance }),
                None,
                Some(Vec::new()),
            )
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn workspace_isolation_clearance_slicing_and_entity_cleanup() {
        let (_da, ws_a) = make_temp_workspace("ws-lifecycle-a").await;
        let (_db, ws_b) = make_temp_workspace("ws-lifecycle-b").await;
        let slash = "notes/arch/lifecycle";
        let md = "# Intro\nAlpha overview\n# Details\nBravo lifecycle body\n";
        let id_a = seed(&ws_a, slash, md, "INTERNAL").await;
        ws_a.workspace
            .index_memory_entities(
                &id_a,
                "Alice uses Xavier LifecycleService.",
                &serde_json::json!({}),
            )
            .await
            .unwrap();
        let id_secret = seed(&ws_a, "classified/secret-note", "Top secret", "SECRET").await;

        let opts = MemoryGetOptions::default();
        assert!(matches!(
            get_memory(&ws_b, ClearanceLevel::TopSecret, &id_a, &opts).await,
            Err(MemoryLifecycleError::NotFound(_))
        ));
        assert!(matches!(
            delete_memory(&ws_b, ClearanceLevel::TopSecret, slash).await,
            Err(MemoryLifecycleError::NotFound(_))
        ));

        let slice_opts = MemoryGetOptions {
            primary_only: true,
            slice: MemorySliceOptions {
                sections: Some("2".into()),
                range: Some("0-16".into()),
            },
        };
        let sliced = get_memory(&ws_a, ClearanceLevel::Internal, slash, &slice_opts)
            .await
            .unwrap();
        assert_eq!(
            (sliced.id.as_str(), sliced.content.as_str()),
            (id_a.as_str(), "# Details\nBravo ")
        );

        assert!(matches!(
            get_memory(&ws_a, ClearanceLevel::Internal, &id_secret, &opts).await,
            Err(MemoryLifecycleError::Forbidden(_))
        ));
        assert!(matches!(
            delete_memory(&ws_a, ClearanceLevel::Internal, &id_secret).await,
            Err(MemoryLifecycleError::Forbidden(_))
        ));
        assert!(get_memory(&ws_a, ClearanceLevel::Secret, &id_secret, &opts)
            .await
            .is_ok());

        let deleted = delete_memory(&ws_a, ClearanceLevel::Internal, slash)
            .await
            .unwrap();
        assert_eq!(deleted.id, id_a);
        assert!(ws_a.workspace.memory.get(&id_a).await.unwrap().is_none());
        let entities = ws_a.workspace.entity_graph.all_entities().await;
        assert!(entities.iter().all(|e| e.memory_count == 0));
    }
}
