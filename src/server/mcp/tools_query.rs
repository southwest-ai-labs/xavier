//! Declarative multi-tool read pipeline (`xavier_query`) for compact MCP usage (ADR-057).

use std::time::Instant;

use futures_util::future::join_all;
use serde_json::{json, Value};

use super::tools_memory::{render_memory_body, validate_search_query, MCP_SEARCH_TIMEOUT};
use super::types::{MCPTool, MCPToolResult, McpToolError};
use crate::memory::hybrid_retrieval::RequestedSearchMode;
use crate::memory::schema::MemoryQueryFilters;
use crate::memory::search_coordinator::{CoordinatedSearchRequest, MemorySearchCoordinator};
use crate::memory::snippet::extract_query_window;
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
        description: "Recall project decisions at task start or scope change. Use memory.search with project, query, optional literal anchor, limit 3. Reuse IDs. Up to 8 concurrent reads share one results budget.".to_string(),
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
                            "symbol": { "type": "string", "description": "Required by codegraph.explore" },
                            "limit": { "type": "integer", "minimum": 1, "maximum": 50 },
                            "project": { "type": "string", "description": "memory.search namespace, e.g. xavier" },
                            "path_prefix": { "type": "string", "description": "Decision path, e.g. projects/xavier/decisions/" },
                            "anchor": { "type": "string", "description": "memory.search literal in path or body" },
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

#[derive(Clone, Copy, Default, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
enum OutputFormat {
    Ids,
    #[default]
    Snippet,
    Full,
}

pub async fn handle_query_tool(
    state: AppState,
    workspace: WorkspaceContext,
    claims: Option<&crate::security::auth::Claims>,
    arguments: Value,
) -> anyhow::Result<Value> {
    let started = Instant::now();
    let steps = arguments["steps"]
        .as_array()
        .ok_or_else(|| McpToolError::validation("Missing steps array"))?;
    if steps.is_empty() || steps.len() > MAX_QUERY_STEPS {
        return Err(anyhow::Error::new(McpToolError::validation(format!(
            "'steps' must contain between 1 and {MAX_QUERY_STEPS} entries"
        ))));
    }
    let format = arguments
        .get("format")
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()
        .map_err(|_| McpToolError::validation("Expected ids, snippet or full"))?
        .unwrap_or_default();
    let size = |key: &str, default: usize| arguments[key].as_u64().map_or(default, |v| v as usize);
    let budget_chars =
        size("budget_chars", DEFAULT_BUDGET_CHARS).clamp(MIN_BUDGET_CHARS, MAX_BUDGET_CHARS);
    let snippet_chars = size("snippet_chars", DEFAULT_SNIPPET_CHARS).clamp(60, 1000);
    let mut aliases = std::collections::HashSet::new();
    let mut pending = Vec::new();
    for (idx, step) in steps.iter().enumerate() {
        let alias = step["as"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("step_{idx}"));
        if !aliases.insert(alias.clone()) || alias.trim().is_empty() || alias.len() > 64 {
            return Err(McpToolError::validation(
                "Expected unique, nonempty step names up to 64 bytes",
            )
            .into());
        }
        let op = step["op"].as_str().unwrap_or("");
        let fut = run_step(&state, &workspace, claims, step, format, snippet_chars);
        pending.push(async move {
            let entry = match fut.await {
                Ok(data) => json!({"ok":true,"op":op,"data":data}),
                Err(e) => json!({"ok":false,"op":op,"error":e.to_string()}),
            };
            (alias, entry)
        });
    }
    let mut results = serde_json::Map::new();
    let mut used = 2; // braces
    let mut truncated = false;
    for (alias, mut entry) in join_all(pending).await {
        let overhead =
            serde_json::to_string(&alias)?.chars().count() + 1 + usize::from(!results.is_empty());
        loop {
            let size = overhead + entry.to_string().chars().count();
            if used + size <= budget_chars {
                results.insert(alias, entry);
                used += size;
                break;
            }
            truncated = true;
            if let Some(items) = entry
                .pointer_mut("/data/items")
                .and_then(Value::as_array_mut)
                .filter(|a| a.len() > 1)
            {
                items.pop();
                let count = items.len();
                entry["data"]["count"] = json!(count);
            } else if entry.get("data").is_some() {
                entry = json!({"ok":false, "op":entry["op"], "error":"budget exceeded"});
            } else {
                break;
            }
            entry["truncated"] = json!(true);
        }
    }
    let payload = json!({
        "results": results, "budget_chars": budget_chars, "budget_used_chars": used,
        "truncated": truncated, "elapsed_ms": started.elapsed().as_millis() as u64,
    });
    Ok(serde_json::to_value(MCPToolResult::structured(
        payload, false,
    ))?)
}

async fn run_step(
    state: &AppState,
    workspace: &WorkspaceContext,
    claims: Option<&crate::security::auth::Claims>,
    step: &Value,
    format: OutputFormat,
    chars: usize,
) -> anyhow::Result<Value> {
    let required = |key: &str| {
        step[key]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Expected nonempty '{key}'"))
    };
    let limit = step["limit"].as_u64().unwrap_or(5).clamp(1, 50) as usize;
    let clearance = super::tools_memory::caller_clearance();
    let op = required("op")?;
    let optional = |key: &str| step.get(key).map(|_| required(key)).transpose();
    let project = optional("project")?;
    let path_prefix = optional("path_prefix")?;
    let anchor = optional("anchor")?;
    if op != "memory.search" && (project.is_some() || path_prefix.is_some() || anchor.is_some()) {
        anyhow::bail!("Scope filters apply only to memory.search");
    }
    let (name, args) = match op {
        "memory.search" => {
            let query = required("query")?;
            let search_mode = RequestedSearchMode::parse(step["mode"].as_str().unwrap_or("hybrid"))
                .ok_or_else(|| anyhow::anyhow!("Invalid mode"))?;
            validate_search_query(query)?;
            if let Some(term) = anchor {
                validate_search_query(term)?;
            }
            let request = CoordinatedSearchRequest {
                query: query.into(),
                limit: Some(limit),
                fetch_limit: Some(limit * 3),
                filters: Some(MemoryQueryFilters {
                    project: project.map(str::to_owned),
                    path_prefix: path_prefix.map(str::to_owned),
                    ..Default::default()
                }),
                infer_zones: false,
                primary_only: Some(false),
                search_mode,
                requester_clearance: clearance,
                record_access: false,
                ..Default::default()
            };
            let memory = workspace.workspace.memory.clone();
            let runtime = tokio::runtime::Handle::current();
            let task = tokio::task::spawn_blocking(move || {
                runtime.block_on(MemorySearchCoordinator::search(&memory, None, request))
            });
            let mut res = tokio::time::timeout(MCP_SEARCH_TIMEOUT, task).await???;
            res.docs
                .retain(|d| !d.path.starts_with("gestalt/bus/executions/"));
            if let Some(term) = anchor {
                let needle = term.to_lowercase();
                res.docs.retain(|d| {
                    d.path.to_lowercase().contains(&needle)
                        || d.content.to_lowercase().contains(&needle)
                });
            }
            let items: Vec<_> = super::tools_memory::dedupe_near_duplicate_docs(res.docs)
                .into_iter()
                .take(limit)
                .map(|doc| {
                    let mut hit = json!({"id":doc.id,"path":doc.path,"score":doc.score});
                    match format {
                        OutputFormat::Ids => (),
                        OutputFormat::Snippet => {
                            let excerpt =
                                extract_query_window(&doc.content, anchor.unwrap_or(query), chars);
                            hit["snippet"] =
                                json!(render_memory_body(&doc.metadata, &excerpt, usize::MAX));
                        }
                        OutputFormat::Full => {
                            hit["content"] =
                                json!(render_memory_body(&doc.metadata, &doc.content, usize::MAX))
                        }
                    }
                    hit
                })
                .collect();
            return Ok(
                json!({"count":items.len(),"items":items,"mode":res.search_mode.as_str(),"degraded":res.degraded}),
            );
        }
        "memory.get" => {
            let got = crate::server::memory_service::get_memory(
                workspace,
                Some(clearance),
                required("id")?,
            )
            .await?;
            let body = match format {
                OutputFormat::Ids => None,
                OutputFormat::Snippet => render_memory_body(
                    &got.metadata,
                    crate::memory::snippet::clip_chars(&got.content, chars),
                    usize::MAX,
                ),
                OutputFormat::Full => render_memory_body(&got.metadata, &got.content, usize::MAX),
            };
            return Ok(json!({"id":got.id,"path":got.path,"revision":got.revision,"body":body}));
        }
        "pageindex.search" => (
            "pageindex_search",
            json!({"query":required("query")?,"limit":limit}),
        ),
        "codegraph.explore" => (
            "codegraph_explore",
            json!({"query":required("symbol")?,"limit":limit}),
        ),
        "audit.contradictions" => ("audit_list_contradictions", json!({})),
        _ => anyhow::bail!("Unsupported xavier_query operation"),
    };
    // Fixed read-only targets reuse transport policy and workspace resolution.
    let mut reply = Box::pin(super::server::handle_tool_call(
        state.clone(),
        workspace.clone(),
        claims,
        name,
        args,
    ))
    .await?;
    if reply["isError"] == true {
        let data = &reply["structuredContent"];
        let message = data["error"]["message"]
            .as_str()
            .or_else(|| data["error"].as_str())
            .or_else(|| data["message"].as_str())
            .or_else(|| reply["content"][0]["text"].as_str())
            .unwrap_or("failed");
        anyhow::bail!("{name}: {message}");
    }
    Ok(match reply.get_mut("structuredContent") {
        Some(data) => data.take(),
        None => reply,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::clearance::ClearanceLevel;
    use crate::server::mcp::tools_memory::{with_mcp_caller, McpCaller};

    #[tokio::test]
    async fn xavier_query_runs_parallel_steps_enforces_clearance_and_respects_budget() {
        let (state, workspace) = crate::server::mcp::tests::test_state().await;
        let memory = &workspace.workspace.memory;
        let visible_id = memory
            .add_document_typed(
                "notes/adr-057".into(),
                "ADR-057 introduces xavier_query with snippet projection and compact MCP surface."
                    .into(),
                json!({ "clearance": "internal", "namespace": {"project":"xavier"} }),
                None,
            )
            .await
            .expect("seed visible");
        let secret_id = memory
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
                { "as": "denied", "op": "memory.get", "id": secret_id },
                { "as": "scoped", "op":"memory.search","query":"ADR-057","project":"xavier","anchor":"XAVIER_QUERY" },
                { "as": "other", "op":"memory.search","query":"ADR-057","project":"other" },
                { "as": "absent", "op":"memory.search","query":"ADR-057","anchor":"ADR-058" },
                { "as": "path", "op":"memory.search","query":"ADR-057","path_prefix":"note" },
                { "as": "huge", "op":"memory.search","query":"x".repeat(8193) }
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
        assert_eq!(
            sc["budget_used_chars"],
            sc["results"].to_string().chars().count()
        );
        assert_eq!(
            sc["results"]["scoped"]["data"]["items"][0]["id"],
            visible_id
        );
        assert_eq!(sc["results"]["huge"]["ok"], false);
        for alias in ["other", "absent", "path"] {
            assert_eq!(sc["results"][alias]["data"]["count"], 0);
        }
    }

    #[tokio::test]
    async fn overflow_does_not_turn_errors_into_successes() {
        let (state, ws) = crate::server::mcp::tests::test_state().await;
        let args = json!({"budget_chars":256,"steps":[
            {"op":"x".repeat(400)}, {"op":"memory.get","as":"quoted\""}
        ]});
        let out = handle_query_tool(state, ws, None, args).await.unwrap();
        let sc = &out["structuredContent"];
        assert_eq!(sc["truncated"], true);
        assert!(sc["results"].get("step_0").is_none());
        assert_eq!(sc["results"]["quoted\""]["ok"], false);
        assert_eq!(
            sc["budget_used_chars"],
            sc["results"].to_string().chars().count()
        );
    }

    #[test]
    fn compact_mcp_surface_advertises_minimal_tool_set() {
        use crate::server::mcp::server::{tools_for_surface, COMPACT_MCP_TOOLS};
        let compact = tools_for_surface(false, true);
        let full = tools_for_surface(false, false);
        assert_eq!(compact.len(), 6);
        for name in COMPACT_MCP_TOOLS {
            assert!(compact.iter().any(|t| t.name == *name));
        }
        assert!(full.len() > compact.len() * 5);
    }
}
