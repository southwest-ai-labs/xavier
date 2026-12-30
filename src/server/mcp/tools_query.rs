//! Declarative multi-tool read pipeline (`xavier_query`) for compact MCP usage (ADR-057).

use std::time::Instant;

use futures_util::future::join_all;
use serde_json::{json, Value};

use super::types::{MCPTool, MCPToolResult, McpToolError};
use crate::memory::hybrid_retrieval::RequestedSearchMode;
use crate::memory::search_coordinator::{CoordinatedSearchRequest, MemorySearchCoordinator};
use crate::memory::snippet::{clip_smart_boundary, extract_query_window};
use crate::workspace::WorkspaceContext;
use crate::AppState;

pub const MAX_QUERY_STEPS: usize = 8;
pub const DEFAULT_BUDGET_CHARS: usize = 6_000;
pub const MIN_BUDGET_CHARS: usize = 256;
pub const MAX_BUDGET_CHARS: usize = 16_384;
pub const DEFAULT_SNIPPET_CHARS: usize = 240;

pub fn get_query_tools() -> Vec<MCPTool> {
    vec![MCPTool {
        name: "xavier_query".to_string(),
        description: "Run up to 8 read-only Xavier operations (memory.search, memory.get, pageindex.search, codegraph.explore, audit.contradictions) in one parallel call with snippet projection and a shared character budget.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "steps": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_QUERY_STEPS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "as": { "type": "string", "description": "Output key for this step" },
                            "op": {
                                "type": "string",
                                "enum": ["memory.search", "memory.get", "pageindex.search", "codegraph.explore", "audit.contradictions"]
                            },
                            "query": { "type": "string" },
                            "id": { "type": "string" },
                            "symbol": { "type": "string" },
                            "limit": { "type": "integer", "minimum": 1, "maximum": 50 },
                            "depth": { "type": "integer", "minimum": 0, "maximum": 2 },
                            "mode": { "type": "string", "enum": ["hybrid", "bm25", "semantic"] }
                        },
                        "required": ["op"]
                    }
                },
                "format": { "type": "string", "enum": ["ids", "snippet", "full"], "default": "snippet" },
                "budget_chars": { "type": "integer", "minimum": MIN_BUDGET_CHARS, "maximum": MAX_BUDGET_CHARS, "default": DEFAULT_BUDGET_CHARS },
                "snippet_chars": { "type": "integer", "minimum": 60, "maximum": 1000, "default": DEFAULT_SNIPPET_CHARS }
            },
            "required": ["steps"]
        }),
    }]
}

pub fn is_query_tool(name: &str) -> bool {
    name == "xavier_query"
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutputFormat {
    Ids,
    Snippet,
    Full,
}

impl OutputFormat {
    fn parse(raw: Option<&str>) -> Result<Self, McpToolError> {
        match raw.unwrap_or("snippet") {
            "ids" => Ok(Self::Ids),
            "snippet" => Ok(Self::Snippet),
            "full" => Ok(Self::Full),
            other => Err(McpToolError::validation(format!(
                "Invalid 'format': '{other}' (expected ids | snippet | full)"
            ))),
        }
    }
}

pub async fn handle_query_tool(
    state: AppState,
    workspace: WorkspaceContext,
    claims: Option<&crate::security::auth::Claims>,
    arguments: Value,
) -> anyhow::Result<Value> {
    let started = Instant::now();
    let steps = arguments
        .get("steps")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            anyhow::Error::new(McpToolError::validation(
                "Missing required array argument 'steps'",
            ))
        })?;
    if steps.is_empty() || steps.len() > MAX_QUERY_STEPS {
        return Err(anyhow::Error::new(McpToolError::validation(format!(
            "'steps' must contain between 1 and {MAX_QUERY_STEPS} entries"
        ))));
    }
    let format = OutputFormat::parse(arguments.get("format").and_then(Value::as_str))
        .map_err(anyhow::Error::new)?;
    let budget_chars = arguments
        .get("budget_chars")
        .and_then(Value::as_u64)
        .map(|v| v as usize)
        .unwrap_or(DEFAULT_BUDGET_CHARS)
        .clamp(MIN_BUDGET_CHARS, MAX_BUDGET_CHARS);
    let snippet_chars = arguments
        .get("snippet_chars")
        .and_then(Value::as_u64)
        .map(|v| v as usize)
        .unwrap_or(DEFAULT_SNIPPET_CHARS)
        .clamp(60, 1000);
    let caller_level = super::tools_memory::caller_clearance();
    let claims_owned = claims.cloned();

    let futs = steps.iter().enumerate().map(|(idx, step)| {
        let state = state.clone();
        let workspace = workspace.clone();
        let claims_owned = claims_owned.clone();
        let step = step.clone();
        async move {
            let alias = step
                .get("as")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("step_{idx}"));
            let op = step.get("op").and_then(Value::as_str).unwrap_or("");
            let res = run_step(
                &state,
                &workspace,
                claims_owned.as_ref(),
                op,
                &step,
                format,
                snippet_chars,
                caller_level,
            )
            .await;
            (alias, op.to_string(), res)
        }
    });

    let completed = join_all(futs).await;
    let mut results = serde_json::Map::new();
    let mut used_chars = 0usize;
    let mut truncated = false;

    for (alias, op, outcome) in completed {
        let entry = match outcome {
            Ok(data) => json!({ "ok": true, "op": op, "data": data }),
            Err(err) => json!({ "ok": false, "op": op, "error": err }),
        };
        let serialized = serde_json::to_string(&entry).unwrap_or_default();
        let len = serialized.chars().count();
        if used_chars + len > budget_chars {
            truncated = true;
            let remaining = budget_chars.saturating_sub(used_chars);
            if remaining >= 64 {
                let preview = clip_smart_boundary(&serialized, remaining.saturating_sub(32));
                results.insert(
                    alias,
                    json!({ "ok": true, "op": op, "truncated": true, "preview": preview }),
                );
                used_chars = budget_chars;
            }
            continue;
        }
        used_chars += len;
        results.insert(alias, entry);
    }

    let payload = json!({
        "results": results,
        "budget_chars": budget_chars,
        "budget_used_chars": used_chars,
        "truncated": truncated,
        "elapsed_ms": started.elapsed().as_millis() as u64,
    });
    Ok(serde_json::to_value(MCPToolResult::structured(
        payload, false,
    ))?)
}

#[allow(clippy::too_many_arguments)]
async fn run_step(
    state: &AppState,
    workspace: &WorkspaceContext,
    claims: Option<&crate::security::auth::Claims>,
    op: &str,
    step: &Value,
    format: OutputFormat,
    snippet_chars: usize,
    caller_level: crate::security::clearance::ClearanceLevel,
) -> Result<Value, String> {
    match op {
        "memory.search" => {
            let query = step
                .get("query")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| "memory.search requires non-empty 'query'".to_string())?;
            let limit = step
                .get("limit")
                .and_then(Value::as_u64)
                .map(|v| (v as usize).clamp(1, 50))
                .unwrap_or(5);
            let search_mode = step
                .get("mode")
                .and_then(Value::as_str)
                .and_then(RequestedSearchMode::parse)
                .unwrap_or_default();
            let res = MemorySearchCoordinator::search(
                &workspace.workspace.memory,
                None,
                CoordinatedSearchRequest {
                    query: query.to_string(),
                    limit: Some(limit),
                    infer_zones: false,
                    primary_only: Some(false),
                    search_mode,
                    requester_clearance: caller_level,
                    record_access: false,
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| e.to_string())?;
            let items: Vec<Value> = res
                .docs
                .into_iter()
                .map(|doc| match format {
                    OutputFormat::Ids => json!({
                        "id": doc.id.unwrap_or_default(),
                        "path": doc.path,
                        "score": doc.score,
                    }),
                    OutputFormat::Snippet => json!({
                        "id": doc.id.unwrap_or_default(),
                        "path": doc.path,
                        "score": doc.score,
                        "snippet": clip_smart_boundary(
                            &extract_query_window(&doc.content, query, snippet_chars),
                            snippet_chars,
                        ),
                    }),
                    OutputFormat::Full => json!({
                        "id": doc.id.unwrap_or_default(),
                        "path": doc.path,
                        "score": doc.score,
                        "content": doc.content,
                    }),
                })
                .collect();
            Ok(json!({
                "count": items.len(),
                "mode": res.search_mode.as_str(),
                "degraded": res.degraded,
                "items": items,
            }))
        }
        "memory.get" => {
            let id = step
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| "memory.get requires non-empty 'id'".to_string())?;
            let got = crate::server::memory_service::get_memory(workspace, Some(caller_level), id)
                .await
                .map_err(|e| e.to_string())?;
            let body = match format {
                OutputFormat::Ids => Value::Null,
                OutputFormat::Snippet => json!(clip_smart_boundary(&got.content, snippet_chars)),
                OutputFormat::Full => json!(got.content),
            };
            Ok(json!({
                "id": got.id,
                "path": got.path,
                "revision": got.revision,
                "body": body,
            }))
        }
        "pageindex.search" => {
            #[cfg(feature = "pageindex")]
            {
                let args = json!({
                    "query": step.get("query").and_then(Value::as_str).unwrap_or(""),
                    "limit": step.get("limit").and_then(Value::as_u64).unwrap_or(5),
                });
                super::tools_pageindex::handle_pageindex_tool(
                    workspace,
                    claims.map(|c| &c.role),
                    "pageindex_search",
                    args,
                )
                .await
                .map_err(|e| e.to_string())
            }
            #[cfg(not(feature = "pageindex"))]
            {
                let _ = claims;
                Err("pageindex feature is disabled".to_string())
            }
        }
        "codegraph.explore" => {
            let args = json!({
                "symbol": step.get("symbol").and_then(Value::as_str).unwrap_or(""),
                "depth": step.get("depth").and_then(Value::as_u64).unwrap_or(1),
            });
            super::tools_core::handle_core_tool(
                state.clone(),
                workspace.clone(),
                claims,
                "codegraph_explore",
                args,
            )
            .await
            .map_err(|e| e.to_string())
        }
        "audit.contradictions" => {
            #[cfg(feature = "v1-audit")]
            {
                let data_dir = crate::settings::XavierSettings::resolve_data_dir();
                super::tools_audit::handle_audit_tool(
                    &data_dir,
                    None,
                    "audit_list_contradictions",
                    json!({ "limit": step.get("limit").and_then(Value::as_u64).unwrap_or(10) }),
                )
                .map_err(|e| e.to_string())
            }
            #[cfg(not(feature = "v1-audit"))]
            {
                Err("v1-audit feature is disabled".to_string())
            }
        }
        other => Err(format!("Unsupported xavier_query op '{other}'")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::clearance::ClearanceLevel;
    use crate::server::mcp::tools_memory::{with_mcp_caller, McpCaller};

    #[tokio::test]
    async fn xavier_query_runs_parallel_steps_enforces_clearance_and_respects_budget() {
        let (state, workspace) = crate::server::mcp::tests::test_state().await;
        let visible_id = workspace
            .workspace
            .memory
            .add_document_typed(
                "notes/adr-057".into(),
                "ADR-057 introduces xavier_query with snippet projection and compact MCP surface."
                    .into(),
                json!({ "clearance": "internal" }),
                None,
            )
            .await
            .expect("seed visible");
        let secret_id = workspace
            .workspace
            .memory
            .add_document_typed(
                "notes/secret-adr".into(),
                "ADR-057 top secret launch codes should stay hidden.".into(),
                json!({ "clearance": "secret" }),
                None,
            )
            .await
            .expect("seed secret");

        let args = json!({
            "format": "snippet",
            "budget_chars": 2000,
            "snippet_chars": 120,
            "steps": [
                { "as": "hits", "op": "memory.search", "query": "ADR-057", "limit": 5 },
                { "as": "doc", "op": "memory.get", "id": visible_id },
                { "as": "denied", "op": "memory.get", "id": secret_id }
            ]
        });

        let out = with_mcp_caller(
            McpCaller {
                space: None,
                clearance: ClearanceLevel::Internal,
            },
            handle_query_tool(state, workspace, None, args),
        )
        .await
        .expect("xavier_query");
        let sc = &out["structuredContent"];
        assert_eq!(sc["results"]["hits"]["ok"], true);
        let hits = sc["results"]["hits"]["data"]["items"].as_array().unwrap();
        assert_eq!(hits.len(), 1, "secret memory must be filtered by clearance");
        assert_eq!(sc["results"]["doc"]["ok"], true);
        assert_eq!(sc["results"]["denied"]["ok"], false);
        assert!(sc["budget_used_chars"].as_u64().unwrap() <= 2000);
    }

    #[test]
    #[serial_test::serial]
    fn compact_mcp_surface_advertises_minimal_tool_set() {
        let prev = std::env::var("XAVIER_MCP_SURFACE").ok();
        std::env::set_var("XAVIER_MCP_SURFACE", "compact");
        let compact = crate::server::mcp::server::advertised_tools(false);
        std::env::set_var("XAVIER_MCP_SURFACE", "full");
        let full = crate::server::mcp::server::advertised_tools(false);
        match prev {
            Some(v) => std::env::set_var("XAVIER_MCP_SURFACE", v),
            None => std::env::remove_var("XAVIER_MCP_SURFACE"),
        }
        assert!(compact.len() <= 6 && compact.iter().any(|t| t.name == "xavier_query"));
        assert!(full.len() > compact.len() * 5);
    }
}
