//! Shared workspace-aware memory get and delete service.
//!
//! Unifies key validation (plain IDs and safe slash-delimited paths while
//! blocking path traversal), `WorkspaceContext` scoping, `ClearanceLevel`
//! enforcement, `sections`/`range` slicing, search index eviction, and
//! entity graph cleanup across HTTP and MCP entry points.

use crate::memory::qmd_memory::{MemoryDocument, QmdMemory};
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
    let key = raw.trim();
    if key.is_empty() {
        return Err(MemoryLifecycleError::InvalidKey(
            "Invalid memory ID".to_string(),
        ));
    }

    if key.starts_with('/') || key.ends_with('/') || key.contains('\\') || key.contains('\0') {
        return Err(MemoryLifecycleError::InvalidKey(
            "Invalid memory ID".to_string(),
        ));
    }

    let lower = key.to_ascii_lowercase();
    if lower.contains("%2e") || lower.contains("%2f") || lower.contains("%5c") {
        return Err(MemoryLifecycleError::InvalidKey(
            "Invalid memory ID".to_string(),
        ));
    }

    for segment in key.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(MemoryLifecycleError::InvalidKey(
                "Invalid memory ID".to_string(),
            ));
        }
        if !segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '@'))
        {
            return Err(MemoryLifecycleError::InvalidKey(
                "Invalid memory ID".to_string(),
            ));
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
            current_content = line.to_string();
            current_content.push('\n');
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
        let mut joined_content = String::new();
        for idx_str in s.split(',') {
            if let Ok(idx) = idx_str.trim().parse::<usize>() {
                if idx > 0 && idx <= sections_list.len() {
                    joined_content.push_str(&sections_list[idx - 1].1);
                }
            }
        }
        final_content = joined_content;
    }

    if let Some(ref r) = options.range {
        let content_chars: Vec<char> = final_content.chars().collect();
        let total_chars = content_chars.len();
        let mut parts = r.split('-');
        let start = parts
            .next()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        let end = parts
            .next()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(total_chars);
        let start = start.min(total_chars);
        let end = end.min(total_chars).max(start);
        final_content = content_chars[start..end].iter().collect();
    }

    final_content
}

fn embedding_status_of_doc(doc: &MemoryDocument) -> &'static str {
    let vector_len = doc.embedding.len() + doc.content_vector.as_ref().map_or(0, Vec::len);
    if vector_len > 0 {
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
        return Err(MemoryLifecycleError::NotFound(format!(
            "Memory not found: {key}"
        )));
    };

    if options.primary_only && !is_primary_memory(&resolved.metadata) {
        return Err(MemoryLifecycleError::NotFound(format!(
            "Memory not found: {key}"
        )));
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
        return Err(MemoryLifecycleError::NotFound(format!(
            "Memory not found: {key}"
        )));
    };

    check_clearance(requester, resolved.clearance)?;

    // Delete via QmdMemory first (evicts in-memory search index, invalidates cache, and deletes from store).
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
        return Err(MemoryLifecycleError::NotFound(format!(
            "Memory not found: {key}"
        )));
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

/// Fallback read helper for lightweight non-space CLI test harnesses without `WorkspaceContext`.
pub async fn get_memory_from_qmd(
    qmd: &QmdMemory,
    workspace_id: &str,
    requester: ClearanceLevel,
    raw_key: &str,
    options: &MemoryGetOptions,
) -> Result<MemoryLifecycleGetResult, MemoryLifecycleError> {
    let key = validate_memory_key(raw_key)?;

    let Some(doc) = qmd
        .get(&key)
        .await
        .map_err(|e| MemoryLifecycleError::Internal(e.to_string()))?
    else {
        return Err(MemoryLifecycleError::NotFound(format!(
            "Memory not found: {key}"
        )));
    };

    if options.primary_only && !is_primary_memory(&doc.metadata) {
        return Err(MemoryLifecycleError::NotFound(format!(
            "Memory not found: {key}"
        )));
    }

    check_clearance(requester, level_from_metadata(&doc.metadata))?;

    let embedding_status = embedding_status_of_doc(&doc);
    let content = slice_memory_content(&doc.content, &options.slice);

    Ok(MemoryLifecycleGetResult {
        id: doc.id.unwrap_or_else(|| key.clone()),
        path: doc.path,
        content,
        metadata: doc.metadata,
        revision: 1,
        primary: true,
        embedding_status,
        workspace_id: workspace_id.to_string(),
    })
}

/// Fallback delete helper for lightweight non-space CLI test harnesses without `WorkspaceContext`.
pub async fn delete_memory_from_qmd(
    qmd: &QmdMemory,
    workspace_id: &str,
    requester: ClearanceLevel,
    raw_key: &str,
) -> Result<MemoryLifecycleDeleteResult, MemoryLifecycleError> {
    let key = validate_memory_key(raw_key)?;

    let Some(doc) = qmd
        .get(&key)
        .await
        .map_err(|e| MemoryLifecycleError::Internal(e.to_string()))?
    else {
        return Err(MemoryLifecycleError::NotFound(format!(
            "Memory not found: {key}"
        )));
    };

    check_clearance(requester, level_from_metadata(&doc.metadata))?;

    let Some(removed) = qmd
        .delete(&key)
        .await
        .map_err(|e| MemoryLifecycleError::Internal(e.to_string()))?
    else {
        return Err(MemoryLifecycleError::NotFound(format!(
            "Memory not found: {key}"
        )));
    };

    Ok(MemoryLifecycleDeleteResult {
        id: removed.id.unwrap_or(key),
        path: removed.path,
        workspace_id: workspace_id.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_memory_key_accepts_plain_ids_and_safe_slash_paths() {
        assert_eq!(
            validate_memory_key("mem-123_abc.v1").unwrap(),
            "mem-123_abc.v1"
        );
        assert_eq!(
            validate_memory_key("notes/arch/decision-01").unwrap(),
            "notes/arch/decision-01"
        );
        assert_eq!(
            validate_memory_key("  gestalt/agent-1/ctx/item  ").unwrap(),
            "gestalt/agent-1/ctx/item"
        );
    }

    #[test]
    fn validate_memory_key_blocks_traversal_and_invalid_segments() {
        for bad in [
            "",
            "   ",
            "..",
            ".",
            "../secret",
            "notes/../secret",
            "notes/./secret",
            "/leading/slash",
            "trailing/slash/",
            "double//slash",
            "back\\slash",
            "encoded%2fslash",
            "encoded%2Fslash",
            "encoded%2e%2e/secret",
            "encoded%5csecret",
            "has space/path",
            "bad\0null",
        ] {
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
        let sliced = slice_memory_content(
            md,
            &MemorySliceOptions {
                sections: Some("2".to_string()),
                range: Some("0-16".to_string()),
            },
        );
        assert_eq!(sliced, "# Details\nSecond");
    }

    async fn make_temp_workspace(id: &str) -> (tempfile::TempDir, WorkspaceContext) {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut config = crate::workspace::WorkspaceConfig {
            id: id.to_string(),
            token: format!("tok-{id}"),
            plan: crate::workspace::PlanTier::Personal,
            memory_backend: crate::memory::store::MemoryBackend::File,
            storage_limit_bytes: Some(10 * 1024 * 1024),
            request_limit: Some(10_000),
            request_unit_limit: Some(20_000),
            embedding_provider_mode: crate::workspace::EmbeddingProviderMode::BringYourOwn,
            managed_google_embeddings: false,
            sync_policy: crate::workspace::SyncPolicy::CloudMirror,
            protocol: Default::default(),
            dedup: crate::settings::types::DedupSettings::default(),
        };
        config.protocol.storage.backend = crate::memory::store::MemoryBackend::File;
        let ws_state = crate::workspace::WorkspaceState::new_for_space(
            config,
            crate::agents::RuntimeConfig::default(),
            dir.path().join("workspace"),
            dir.path().join("store"),
        )
        .await
        .expect("WorkspaceState::new_for_space");
        let ctx = WorkspaceContext {
            workspace_id: id.to_string(),
            workspace: std::sync::Arc::new(ws_state),
        };
        (dir, ctx)
    }

    #[tokio::test]
    async fn parity_workspace_isolation_clearance_slicing_and_entity_cleanup() {
        use axum::body::Body;
        use axum::http::{Method, Request, StatusCode};
        use axum::routing::get;
        use axum::{Extension, Router};
        use tower::ServiceExt;

        let (_dir_a, ws_a) = make_temp_workspace("ws-parity-a").await;
        let (_dir_b, ws_b) = make_temp_workspace("ws-parity-b").await;

        let md_content = "# Intro\nAlpha overview\n# Details\nBravo lifecycle body\n";
        let slash_path = "notes/arch/lifecycle";
        let id_a = ws_a
            .workspace
            .memory
            .add_document_typed_with_embedding(
                slash_path.to_string(),
                md_content.to_string(),
                serde_json::json!({ "clearance": "INTERNAL", "entity": "LifecycleService" }),
                None,
                Some(Vec::new()),
            )
            .await
            .expect("seed slash-path memory in ws_a");
        ws_a.workspace
            .index_memory_entities(
                &id_a,
                "Alice uses Xavier LifecycleService in workspace A.",
                &serde_json::json!({}),
            )
            .await
            .expect("index entities for doc_a");

        let secret_path = "classified/secret-note";
        let id_secret = ws_a
            .workspace
            .memory
            .add_document_typed_with_embedding(
                secret_path.to_string(),
                "Top secret payload".to_string(),
                serde_json::json!({ "clearance": "SECRET" }),
                None,
                Some(Vec::new()),
            )
            .await
            .expect("seed secret memory in ws_a");

        // 1. Workspace isolation: ws_b cannot read or delete ws_a's memory.
        assert!(matches!(
            get_memory(
                &ws_b,
                ClearanceLevel::TopSecret,
                &id_a,
                &MemoryGetOptions::default()
            )
            .await,
            Err(MemoryLifecycleError::NotFound(_))
        ));
        assert!(matches!(
            delete_memory(&ws_b, ClearanceLevel::TopSecret, slash_path).await,
            Err(MemoryLifecycleError::NotFound(_))
        ));

        // 2. Build v1 router for ws_a with Internal clearance.
        let v1_router = |clearance: ClearanceLevel| {
            Router::new()
                .route(
                    "/v1/memories/{id}",
                    get(crate::server::v1_api::v1_memories_get)
                        .delete(crate::server::v1_api::v1_memories_delete),
                )
                .layer(Extension(clearance))
                .layer(Extension(ws_a.clone()))
        };

        // 3. Plain ID + percent-encoded slash path + query fallback + sections/range slicing on v1.
        let expected_slice = "# Details\nBravo ";
        for uri in [
            format!("/v1/memories/{id_a}?sections=2&range=0-16"),
            "/v1/memories/notes%2Farch%2Flifecycle?sections=2&range=0-16".to_string(),
            "/v1/memories/_?path=notes/arch/lifecycle&sections=2&range=0-16".to_string(),
        ] {
            let resp = v1_router(ClearanceLevel::Internal)
                .oneshot(Request::builder().uri(&uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "uri={uri}");
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            let json: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(json["status"], "ok", "uri={uri} body={json}");
            assert_eq!(json["memory"]["id"], id_a, "uri={uri}");
            assert_eq!(json["memory"]["memory"], expected_slice, "uri={uri}");
        }

        // 4. Traversal rejection on v1.
        for bad_uri in [
            "/v1/memories/notes%2F..%2Fsecret",
            "/v1/memories/_?path=notes/../secret",
            "/v1/memories/_?path=%2e%2e/secret",
        ] {
            let resp = v1_router(ClearanceLevel::TopSecret)
                .oneshot(Request::builder().uri(bad_uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            let json: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(json["status"], "error", "bad_uri={bad_uri} body={json}");
            assert_eq!(json["code"], "BAD_REQUEST", "bad_uri={bad_uri}");
        }

        // 5. Clearance denial on v1 GET and DELETE (and record survives denied DELETE).
        let get_denied = v1_router(ClearanceLevel::Internal)
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/memories/{id_secret}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(get_denied.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["code"], "FORBIDDEN", "{json}");

        let del_denied = v1_router(ClearanceLevel::Internal)
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri(format!("/v1/memories/{id_secret}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(del_denied.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["code"], "FORBIDDEN", "{json}");
        assert!(
            get_memory(
                &ws_a,
                ClearanceLevel::Secret,
                &id_secret,
                &MemoryGetOptions::default()
            )
            .await
            .is_ok(),
            "denied DELETE must not remove the memory"
        );

        // 6. MCP parity: slash-path + slicing + typed ToolErrorKind::Forbidden on clearance denial.
        let (mcp_state, _) = crate::server::mcp::tests::test_state().await;
        let mcp_err = crate::server::mcp::tools_memory::with_mcp_caller(
            crate::server::mcp::tools_memory::McpCaller {
                clearance: ClearanceLevel::Internal,
                space: None,
            },
            crate::server::mcp::tools_memory::handle_memory_update(
                &mcp_state,
                &ws_a,
                "get_memory",
                &serde_json::json!({ "id": secret_path }),
            ),
        )
        .await
        .expect_err("MCP get_memory must deny secret record to Internal caller");
        let typed = mcp_err
            .downcast_ref::<crate::server::mcp::types::McpToolError>()
            .expect("MCP clearance denial must be a typed McpToolError");
        assert_eq!(
            typed.kind,
            crate::server::mcp::types::ToolErrorKind::Forbidden
        );

        let mcp_ok = crate::server::mcp::tools_memory::with_mcp_caller(
            crate::server::mcp::tools_memory::McpCaller {
                clearance: ClearanceLevel::Internal,
                space: None,
            },
            crate::server::mcp::tools_memory::handle_memory_update(
                &mcp_state,
                &ws_a,
                "get_memory",
                &serde_json::json!({
                    "id": slash_path,
                    "sections": "2",
                    "range": "0-16"
                }),
            ),
        )
        .await
        .expect("MCP get_memory with slash path and slicing");
        let mcp_text = mcp_ok["content"][0]["text"].as_str().unwrap();
        assert!(
            mcp_text.contains(expected_slice),
            "MCP get_memory must match sliced content: {mcp_text}"
        );

        // 7. MCP memoryfragment_delete remains gated (not silently enabled).
        assert!(
            !crate::server::mcp::server::advertised_tools(false)
                .iter()
                .any(|t| t.name == "memoryfragment_delete"),
            "memoryfragment_delete must remain unadvertised without stakeholder approval"
        );

        // 8. Delete by slash path on v1 evicts search index and cleans up entity graph.
        let del_ok = v1_router(ClearanceLevel::Internal)
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri("/v1/memories/notes%2Farch%2Flifecycle")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(del_ok.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["status"], "ok", "{json}");

        assert!(
            ws_a.workspace.memory.get(&id_a).await.unwrap().is_none(),
            "deleted memory must be evicted from search index"
        );
        let remaining_entities = ws_a.workspace.entity_graph.all_entities().await;
        assert!(
            remaining_entities.iter().all(|e| e.memory_count == 0),
            "entity graph must decrement memory_count to 0 for deleted memory"
        );
    }
}
