//! Living Wiki MCP Tools.
//!
//! Exposes `wiki_read_page`, `wiki_get_backlinks`, `wiki_search_graph`, and `wiki_lint_status`
//! to AI agents via the Model Context Protocol.

use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::types::{MCPContent, MCPTextContent, MCPTool, MCPToolResult};
use crate::wiki::{WikiGraph, WikiLinter, WikiStorageEngine, WIKI_SQLITE_FILE};
use crate::workspace::WorkspaceContext;

/// Returns tool definitions for all living wiki MCP tools.
pub fn get_xavier_wiki_tools() -> Vec<MCPTool> {
    vec![
        MCPTool {
            name: "wiki_read_page".to_string(),
            description: "Read a compiled living wiki markdown entity or concept dossier"
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "page_id": {
                        "type": "string",
                        "description": "Identifier or filename of the entity or concept (e.g. 'calculate_tax' or 'entities/rust/calculate_tax.md')"
                    }
                },
                "required": ["page_id"]
            }),
        },
        MCPTool {
            name: "wiki_get_backlinks".to_string(),
            description:
                "Retrieve all wiki pages that reference or call this entity (incoming backlinks)"
                    .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "target_id": {
                        "type": "string",
                        "description": "Target entity or concept name to find backlinks for"
                    }
                },
                "required": ["target_id"]
            }),
        },
        MCPTool {
            name: "wiki_search_graph".to_string(),
            description: "Perform N-hop neighborhood graph exploration around a wiki entity"
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "root_id": {
                        "type": "string",
                        "description": "Central root entity identifier"
                    },
                    "depth": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 5,
                        "default": 2,
                        "description": "Maximum traversal depth hops"
                    }
                },
                "required": ["root_id"]
            }),
        },
        MCPTool {
            name: "wiki_lint_status".to_string(),
            description:
                "Run living wiki integrity linter to detect broken links, orphans, and code drift"
                    .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
        },
        MCPTool {
            name: "wiki_vram_status".to_string(),
            description:
                "Check status, node count, and resident byte size of the Living Wiki GPU/VRAM engine"
                    .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
        },
        MCPTool {
            name: "wiki_vram_search".to_string(),
            description:
                "Perform ultra-low-latency (<0.15ms) Graph-RAG neural and CSR graph traversal in VRAM"
                    .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "root_id": {
                        "type": "string",
                        "description": "Root entity identifier to anchor graph traversal"
                    },
                    "max_hops": {
                        "type": "integer",
                        "default": 2,
                        "description": "Maximum graph traversal hops"
                    }
                },
                "required": ["root_id"]
            }),
        },
    ]
}

/// Checks if a tool name belongs to the living wiki group.
pub fn is_wiki_tool(name: &str) -> bool {
    matches!(
        name,
        "wiki_read_page"
            | "wiki_get_backlinks"
            | "wiki_search_graph"
            | "wiki_lint_status"
            | "wiki_vram_status"
            | "wiki_vram_search"
    )
}

fn validate_wiki_page_id(page_id: &str) -> Result<()> {
    if page_id.is_empty()
        || page_id.contains('/')
        || page_id.contains('\\')
        || page_id.contains("..")
        || page_id.contains('\0')
        || Path::new(page_id).is_absolute()
    {
        return Err(anyhow!(
            "Invalid wiki page_id rejected (path traversal / separator / absolute path not allowed)"
        ));
    }
    Ok(())
}

fn resolve_wiki_ws_path(workspace: &WorkspaceContext, arguments: &Value) -> Result<PathBuf> {
    if let Some(repo_arg) = arguments
        .get("repo_path")
        .or_else(|| arguments.get("path"))
        .and_then(|v| v.as_str())
    {
        let p = PathBuf::from(repo_arg);
        let canon = p
            .canonicalize()
            .map_err(|e| anyhow!("Cannot resolve repo_path '{}': {}", repo_arg, e))?;
        let allowed_roots = super::tools_core::allowed_project_roots(workspace);
        if !allowed_roots.iter().any(|root| canon.starts_with(root)) {
            return Err(anyhow!(
                "repo_path outside allowed project roots rejected: {}",
                repo_arg
            ));
        }
        return Ok(canon);
    }

    let candidate_ws = PathBuf::from(&workspace.workspace_id);
    if candidate_ws.join(".xavier").join("wiki").exists()
        || candidate_ws.join(".xavier").join(WIKI_SQLITE_FILE).exists()
    {
        Ok(candidate_ws)
    } else if let Ok(cwd) = std::env::current_dir() {
        if cwd.join(".xavier").join("wiki").exists()
            || cwd.join(".xavier").join(WIKI_SQLITE_FILE).exists()
        {
            Ok(cwd)
        } else if candidate_ws.exists() {
            Ok(candidate_ws)
        } else {
            Ok(cwd)
        }
    } else if candidate_ws.exists() {
        Ok(candidate_ws)
    } else {
        Ok(PathBuf::from("."))
    }
}

/// Dispatches wiki tool execution.
pub async fn handle_wiki_tool(
    workspace: &WorkspaceContext,
    name: &str,
    arguments: Value,
) -> Result<Value> {
    let ws_path = resolve_wiki_ws_path(workspace, &arguments)?;

    let wiki_dir = ws_path.join(".xavier").join("wiki");
    let sqlite_path = ws_path.join(".xavier").join(WIKI_SQLITE_FILE);

    match name {
        "wiki_read_page" => {
            let page_id = arguments
                .get("page_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("Missing required 'page_id' argument"))?;
            validate_wiki_page_id(page_id)?;

            // Try SQLite container first
            if sqlite_path.exists() {
                if let Ok(storage) = WikiStorageEngine::open(&sqlite_path) {
                    if let Ok(Some(node)) = storage.get_node(page_id) {
                        return format_mcp_result(json!({
                            "found": true,
                            "source": "sqlite",
                            "stable_id": node.stable_id,
                            "title": node.title,
                            "kind": node.kind,
                            "content": node.markdown_content
                        }));
                    }
                }
            }

            // Fallback to disk .md file (strictly contained inside canonicalized wiki_dir)
            if let Ok(canon_wiki_dir) = wiki_dir.canonicalize() {
                let candidates = [
                    canon_wiki_dir.join(page_id),
                    canon_wiki_dir.join(format!("{page_id}.md")),
                    canon_wiki_dir.join("entities").join(page_id),
                    canon_wiki_dir
                        .join("entities")
                        .join(format!("{page_id}.md")),
                    canon_wiki_dir.join("concepts").join(page_id),
                    canon_wiki_dir
                        .join("concepts")
                        .join(format!("{page_id}.md")),
                ];

                for cand in &candidates {
                    if let Ok(canon_cand) = cand.canonicalize() {
                        if canon_cand.starts_with(&canon_wiki_dir) && canon_cand.is_file() {
                            let content = tokio::fs::read_to_string(&canon_cand).await?;
                            return format_mcp_result(json!({
                                "found": true,
                                "source": "filesystem",
                                "file_path": canon_cand.display().to_string(),
                                "content": content
                            }));
                        }
                    }
                }
            }

            format_mcp_result(json!({
                "found": false,
                "message": format!("Wiki page '{}' not found in {}", page_id, wiki_dir.display())
            }))
        }

        "wiki_get_backlinks" => {
            let target_id = arguments
                .get("target_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("Missing required 'target_id' argument"))?;

            if sqlite_path.exists() {
                let storage = Arc::new(WikiStorageEngine::open(&sqlite_path)?);
                let graph = WikiGraph::new(storage);
                let backlinks = graph.get_backlinks(target_id)?;
                format_mcp_result(json!({
                    "target_id": target_id,
                    "backlinks_count": backlinks.len(),
                    "backlinks": backlinks
                }))
            } else {
                format_mcp_result(json!({
                    "target_id": target_id,
                    "backlinks_count": 0,
                    "backlinks": [],
                    "message": "Wiki SQLite container not yet generated. Run 'xavier wiki compile'"
                }))
            }
        }

        "wiki_search_graph" => {
            let root_id = arguments
                .get("root_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("Missing required 'root_id' argument"))?;

            let depth = arguments.get("depth").and_then(|v| v.as_u64()).unwrap_or(2) as usize;

            // 1. Check resident VRAM engine first for sub-millisecond CSR traversal
            {
                let vram = workspace.workspace.wiki_vram.read().await;
                if vram.is_active() {
                    if let Some(&idx) = vram.node_to_idx().get(root_id) {
                        let start = std::time::Instant::now();
                        let traversed = vram.traverse_hops(&[idx], depth);
                        let duration_us = start.elapsed().as_micros();
                        let nodes: Vec<_> = traversed
                            .into_iter()
                            .filter_map(|(n_idx, hop)| {
                                vram.idx_to_node_name(n_idx).map(|name| {
                                    json!({
                                        "node_id": name,
                                        "hop": hop
                                    })
                                })
                            })
                            .collect();

                        return format_mcp_result(json!({
                            "source": "vram_csr_resident",
                            "root_id": root_id,
                            "traversal_time_us": duration_us,
                            "depth": depth,
                            "nodes_count": nodes.len(),
                            "nodes": nodes
                        }));
                    }
                }
            }

            // 2. Fallback to SQLite container
            if sqlite_path.exists() {
                let storage = Arc::new(WikiStorageEngine::open(&sqlite_path)?);
                let graph = WikiGraph::new(storage);
                let subgraph = graph.get_neighborhood(root_id, depth)?;
                format_mcp_result(json!(subgraph))
            } else {
                format_mcp_result(json!({
                    "root_id": root_id,
                    "nodes": [],
                    "edges": [],
                    "message": "Wiki SQLite container not found. Run 'xavier wiki compile'"
                }))
            }
        }

        "wiki_lint_status" => {
            let code_db_path = ws_path.join(".xavier").join("code_graph.db");
            let code_db = if code_db_path.exists() {
                code_graph::db::CodeGraphDB::new(&code_db_path).ok()
            } else {
                None
            };

            let report = WikiLinter::lint_wiki(&wiki_dir, code_db.as_ref())?;
            format_mcp_result(json!(report))
        }

        "wiki_vram_status" => {
            let vram = workspace.workspace.wiki_vram.read().await;
            format_mcp_result(json!({
                "active": vram.is_active(),
                "node_count": vram.node_count(),
                "estimated_vram_bytes": vram.vram_bytes(),
                "execution_plane": if vram.is_active() { "VRAM / In-Memory Resident" } else { "Unloaded (SQLite fallback)" }
            }))
        }

        "wiki_vram_search" => {
            let vram = workspace.workspace.wiki_vram.read().await;
            let root_id = arguments
                .get("root_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("Missing required 'root_id' argument"))?;
            let max_hops = arguments
                .get("max_hops")
                .and_then(|v| v.as_u64())
                .unwrap_or(2) as usize;

            if vram.is_active() {
                if let Some(&idx) = vram.node_to_idx().get(root_id) {
                    let start = std::time::Instant::now();
                    let traversed = vram.traverse_hops(&[idx], max_hops);
                    let duration_us = start.elapsed().as_micros();
                    let nodes: Vec<_> = traversed
                        .into_iter()
                        .filter_map(|(n_idx, hop)| {
                            vram.idx_to_node_name(n_idx).map(|name| {
                                json!({
                                    "node_id": name,
                                    "hop": hop
                                })
                            })
                        })
                        .collect();

                    return format_mcp_result(json!({
                        "source": "vram_csr_resident",
                        "root_id": root_id,
                        "traversal_time_us": duration_us,
                        "hops_applied": max_hops,
                        "nodes_count": nodes.len(),
                        "nodes": nodes
                    }));
                }
            }

            format_mcp_result(json!({
                "source": "vram_empty_fallback",
                "root_id": root_id,
                "message": "VRAM engine has 0 nodes loaded or root_id not found. Run 'xavier wiki compile' to populate."
            }))
        }

        _ => Err(anyhow!("Unknown wiki tool: {name}")),
    }
}

fn format_mcp_result(val: Value) -> Result<Value> {
    let pretty_str = serde_json::to_string_pretty(&val)?;
    Ok(serde_json::to_value(MCPToolResult {
        content: vec![MCPContent::Text(MCPTextContent {
            content_type: "text".to_string(),
            text: pretty_str,
        })],
        structured_content: Some(val),
        is_error: Some(false),
    })?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::RuntimeConfig;
    use crate::workspace::{WorkspaceConfig, WorkspaceState};
    use tempfile::TempDir;

    async fn mock_workspace(dir: &Path) -> WorkspaceContext {
        let state = WorkspaceState::new(
            WorkspaceConfig {
                id: format!("test-ws-{}", ulid::Ulid::new()),
                token: "test".to_string(),
                plan: crate::workspace::PlanTier::Personal,
                memory_backend: crate::memory::store::MemoryBackend::File,
                storage_limit_bytes: None,
                request_limit: None,
                request_unit_limit: None,
                embedding_provider_mode: crate::workspace::EmbeddingProviderMode::BringYourOwn,
                managed_google_embeddings: false,
                sync_policy: crate::workspace::SyncPolicy::LocalOnly,
                protocol: Default::default(),
                dedup: Default::default(),
            },
            RuntimeConfig::default(),
            dir.join("threads"),
        )
        .await
        .expect("WorkspaceState");

        WorkspaceContext {
            workspace_id: dir.display().to_string(),
            workspace: Arc::new(state),
        }
    }

    #[tokio::test]
    async fn test_handle_wiki_tool_vram_status() {
        let temp = TempDir::new().unwrap();
        let ws = mock_workspace(temp.path()).await;

        let res = handle_wiki_tool(&ws, "wiki_vram_status", json!({})).await;
        assert!(res.is_ok());
        let val = res.unwrap();
        let structured = &val["structuredContent"];
        assert_eq!(structured["node_count"], 0);
        assert_eq!(structured["active"], false);
    }

    #[tokio::test]
    async fn test_handle_wiki_tool_read_page_sqlite_and_fallback() {
        let temp = TempDir::new().unwrap();
        let wiki_dir = temp.path().join(".xavier").join("wiki");
        std::fs::create_dir_all(&wiki_dir).unwrap();
        let entities_dir = wiki_dir.join("entities");
        std::fs::create_dir_all(&entities_dir).unwrap();

        std::fs::write(
            entities_dir.join("test_entity.md"),
            "# Test Entity\nContent here",
        )
        .unwrap();

        let ws = mock_workspace(temp.path()).await;

        // 1. Read existing page on filesystem
        let res = handle_wiki_tool(&ws, "wiki_read_page", json!({ "page_id": "test_entity" }))
            .await
            .unwrap();
        assert_eq!(res["structuredContent"]["found"], true);
        assert_eq!(res["structuredContent"]["source"], "filesystem");

        // 2. Read missing page
        let res_missing =
            handle_wiki_tool(&ws, "wiki_read_page", json!({ "page_id": "nonexistent" }))
                .await
                .unwrap();
        assert_eq!(res_missing["structuredContent"]["found"], false);
    }

    #[tokio::test]
    async fn test_handle_wiki_tool_repo_path_override() {
        let ws_root = TempDir::new().unwrap();
        std::fs::create_dir(ws_root.path().join(".git")).unwrap();
        let sub_repo = ws_root.path().join("sub_repo");
        let wiki_dir = sub_repo.join(".xavier").join("wiki");
        std::fs::create_dir_all(&wiki_dir).unwrap();
        std::fs::write(wiki_dir.join("index.md"), "# Index").unwrap();

        let ws = mock_workspace(ws_root.path()).await;

        // When passing an allowed repo_path, it finds the index
        let res = handle_wiki_tool(
            &ws,
            "wiki_read_page",
            json!({
                "page_id": "index",
                "repo_path": sub_repo.display().to_string()
            }),
        )
        .await
        .unwrap();
        assert_eq!(res["structuredContent"]["found"], true);

        // Passing an unallowed repo_path outside allowed_project_roots must be rejected
        let outside_temp = TempDir::new().unwrap();
        let err = handle_wiki_tool(
            &ws,
            "wiki_read_page",
            json!({
                "page_id": "index",
                "repo_path": outside_temp.path().display().to_string()
            }),
        )
        .await
        .expect_err("outside repo_path must be rejected");
        assert!(err.to_string().contains("outside allowed project roots"));
    }

    #[tokio::test]
    async fn test_handle_wiki_tool_rejects_path_traversal() {
        let temp = TempDir::new().unwrap();
        let wiki_dir = temp.path().join(".xavier").join("wiki");
        std::fs::create_dir_all(&wiki_dir).unwrap();
        let ws = mock_workspace(temp.path()).await;

        for bad_id in [
            "/etc/passwd",
            "../../etc/passwd",
            "..\\..\\etc\\passwd",
            "entities/foo",
            "foo\0bar",
        ] {
            let err = handle_wiki_tool(&ws, "wiki_read_page", json!({ "page_id": bad_id }))
                .await
                .expect_err(&format!("must reject page_id={bad_id:?}"));
            assert!(
                err.to_string().contains("Invalid wiki page_id"),
                "unexpected error for {bad_id:?}: {err}"
            );
        }
    }
}
