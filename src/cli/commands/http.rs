//! CLI commands for HTTP API calls (memory, recall, stats, session, export)
//!
//! These functions interact with the Xavier HTTP server to perform
//! memory operations and retrieve server statistics.

use crate::cli::commands::enums::CLI_HTTP_CLIENT;
use crate::cli::commands::spawn::load_spawn_memory;
use crate::cli::config::{
    auth_failed_error, auth_failed_message, classify_error_response, classify_transport_error,
    require_xavier_token, resolve_base_url, xavier_token, CliHttpOutcome,
};

use anyhow::Result;

/// Normalize HTTP `/memory/search` response JSON into the compact `xavier recall --json` schema.
pub(crate) fn format_recall_json_from_http(
    query: &str,
    resp_json: &serde_json::Value,
) -> serde_json::Value {
    let results: Vec<serde_json::Value> = resp_json["results"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    let id = item["id"].as_str().unwrap_or("mem");
                    let kind = item["kind"]
                        .as_str()
                        .or_else(|| item["metadata"]["kind"].as_str())
                        .unwrap_or("memory");
                    let content = item["content"]
                        .as_str()
                        .or_else(|| item["summary"].as_str())
                        .or_else(|| item["text"].as_str())
                        .unwrap_or("");
                    let score = item["score"].as_f64().unwrap_or(0.0);
                    let mut entry = serde_json::json!({
                        "id": id,
                        "kind": kind,
                        "content": content,
                        "score": score,
                    });
                    if let Some(path) = item["path"].as_str() {
                        entry["path"] = serde_json::json!(path);
                    }
                    if let Some(meta) = item.get("metadata") {
                        if !meta.is_null() {
                            entry["metadata"] = meta.clone();
                        }
                    }
                    entry
                })
                .collect()
        })
        .unwrap_or_default();

    let mut payload = serde_json::json!({
        "query": query,
        "count": results.len(),
        "offline": false,
        "results": results,
    });
    if let Some(search_mode) = resp_json["search_mode"].as_str() {
        payload["search_mode"] = serde_json::json!(search_mode);
    }
    if let Some(degraded) = resp_json["degraded"].as_bool() {
        payload["degraded"] = serde_json::json!(degraded);
    }
    payload
}

/// Normalize offline `MemoryDocument` results into the compact `xavier recall --json` schema.
pub(crate) fn format_recall_json_from_docs(
    query: &str,
    docs: &[xavier::memory::qmd_memory::MemoryDocument],
) -> serde_json::Value {
    let results: Vec<serde_json::Value> = docs
        .iter()
        .map(|doc| {
            let id = doc.id.as_deref().unwrap_or("mem");
            let kind = doc
                .metadata
                .get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("memory");
            let score = doc
                .metadata
                .get("score")
                .and_then(|v| v.as_f64())
                .unwrap_or(f64::from(doc.score));
            let mut entry = serde_json::json!({
                "id": id,
                "kind": kind,
                "content": doc.content,
                "score": score,
                "path": doc.path,
            });
            if !doc.metadata.is_null() {
                entry["metadata"] = doc.metadata.clone();
            }
            entry
        })
        .collect();

    serde_json::json!({
        "query": query,
        "count": results.len(),
        "offline": true,
        "results": results,
    })
}

fn print_offline_recall(
    query: &str,
    docs: &[xavier::memory::qmd_memory::MemoryDocument],
    json: bool,
) -> Result<()> {
    if json {
        let payload = format_recall_json_from_docs(query, docs);
        println!("{}", serde_json::to_string(&payload)?);
        return Ok(());
    }
    println!("Found {} results offline for \"{}\":", docs.len(), query);
    for (i, doc) in docs.iter().enumerate() {
        let content = &doc.content;
        let kind = doc
            .metadata
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        let score = doc
            .metadata
            .get("score")
            .and_then(|v| v.as_f64())
            .unwrap_or(1.0);
        let preview = if content.len() > 120 {
            format!("{}...", crate::memory::snippet::clip_chars(content, 120))
        } else {
            content.to_string()
        };
        println!("{:>3}. [{:>12}] σ={:.3}  {}", i + 1, kind, score, preview);
    }
    Ok(())
}

/// Search memories and display results with scores.
pub async fn recall_memories(
    query: &str,
    limit: usize,
    json: bool,
    options: crate::cli::types::CliSearchOptions,
) -> Result<()> {
    let token = xavier_token();
    let base_url = resolve_base_url();
    let url = format!("{}/memory/search", base_url);

    let clamped_limit = xavier::memory::search_coordinator::clamp_search_limit(Some(limit));
    let (filters, active_zones) = options.to_filters_and_zones()?;
    let body = options.to_http_search_body(query, clamped_limit, true)?;
    let offline_ok = options.offline_ok;
    let include_activity = options.include_activity;

    let client = CLI_HTTP_CLIENT.clone();

    let response = client
        .post(&url)
        .header("X-Xavier-Token", &token)
        .header(
            "X-Workspace-Id",
            crate::cli::utils::resolve_active_workspace(),
        )
        .json(&body)
        .send()
        .await;

    match response {
        Ok(resp) if resp.status().is_success() => {
            let resp_json: serde_json::Value = resp.json().await.unwrap_or_default();
            if json {
                let payload = format_recall_json_from_http(query, &resp_json);
                println!("{}", serde_json::to_string(&payload)?);
                return Ok(());
            }
            let results = resp_json["results"]
                .as_array()
                .map(|r| r.len())
                .unwrap_or(0);
            println!("Found {} results for \"{}\":", results, query);
            if let Some(items) = resp_json["results"].as_array() {
                for (i, item) in items.iter().enumerate() {
                    let content = item["content"].as_str().unwrap_or("(no content)");
                    let kind = item["kind"]
                        .as_str()
                        .or_else(|| item["metadata"]["kind"].as_str())
                        .unwrap_or("unknown");
                    let score = item["score"].as_f64().unwrap_or(0.0);
                    let preview = if content.len() > 120 {
                        format!("{}...", crate::memory::snippet::clip_chars(content, 120))
                    } else {
                        content.to_string()
                    };
                    println!("{:>3}. [{:>12}] σ={:.3}  {}", i + 1, kind, score, preview);
                }
            }
            Ok(())
        }
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            handle_offline_or_fail_inner(
                classify_error_response(status, body),
                offline_ok,
                "recall",
                json,
                |memory| async move {
                    let req = xavier::memory::search_coordinator::CoordinatedSearchRequest {
                        query: query.to_string(),
                        limit: Some(clamped_limit),
                        filters: Some(filters),
                        active_zones,
                        include_activity: include_activity.then_some(true),
                        ..Default::default()
                    };
                    match xavier::memory::search_coordinator::MemorySearchCoordinator::search(
                        &memory, None, req,
                    )
                    .await
                    {
                        Ok(res) => print_offline_recall(query, &res.docs, json),
                        Err(e) => {
                            if json {
                                eprintln!("❌ Local search failed: {}", e);
                            } else {
                                println!("❌ Local search failed: {}", e);
                            }
                            Err(anyhow::anyhow!("local offline search failed: {e}"))
                        }
                    }
                },
            )
            .await
        }
        Err(e) => {
            handle_offline_or_fail_inner(
                classify_transport_error(&e),
                offline_ok,
                "recall",
                json,
                |memory| async move {
                    let req = xavier::memory::search_coordinator::CoordinatedSearchRequest {
                        query: query.to_string(),
                        limit: Some(clamped_limit),
                        filters: Some(filters),
                        active_zones,
                        include_activity: include_activity.then_some(true),
                        ..Default::default()
                    };
                    match xavier::memory::search_coordinator::MemorySearchCoordinator::search(
                        &memory, None, req,
                    )
                    .await
                    {
                        Ok(res) => print_offline_recall(query, &res.docs, json),
                        Err(e) => {
                            if json {
                                eprintln!("❌ Local search failed: {}", e);
                            } else {
                                println!("❌ Local search failed: {}", e);
                            }
                            Err(anyhow::anyhow!("local offline search failed: {e}"))
                        }
                    }
                },
            )
            .await
        }
    }
}

/// Fetch and display server statistics.
pub async fn show_stats(offline_ok: bool) -> Result<()> {
    println!("Xavier CLI version: {}", env!("CARGO_PKG_VERSION"));

    let token = xavier_token();
    let base_url = resolve_base_url();
    let url = format!("{}/memory/stats", base_url);

    let client = CLI_HTTP_CLIENT.clone();

    let response = client
        .get(&url)
        .header("X-Xavier-Token", &token)
        .send()
        .await;

    match response {
        Ok(resp) if resp.status().is_success() => {
            let body: serde_json::Value = resp.json().await.unwrap_or_default();
            println!("\nXavier Server Statistics:");
            println!("{}", serde_json::to_string_pretty(&body)?);
            // No health gate here: `/memory/stats` answers `"status": "ok"` by
            // construction, so checking it for `unhealthy` was dead code. `xavier health`
            // is the command that carries the real health signal.
            Ok(())
        }
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            handle_offline_or_fail(
                classify_error_response(status, body),
                offline_ok,
                "stats",
                |memory| async move {
                    let usage = memory.usage().await;
                    println!("\nXavier Offline Statistics:");
                    println!("  Workspace: {}", memory.workspace_id());
                    println!("  Document Count: {}", usage.document_count);
                    println!("  Storage (Estimated Bytes): {}", usage.storage_bytes);
                    // Semantic/entity counters are workspace-layer state and are not
                    // reachable from this local store handle, so they are omitted rather
                    // than asserted: a guessed `unpopulated` is a claim nobody measured.
                    Ok(())
                },
            )
            .await
        }
        Err(e) => {
            handle_offline_or_fail(
                classify_transport_error(&e),
                offline_ok,
                "stats",
                |memory| async move {
                    let usage = memory.usage().await;
                    println!("\nXavier Offline Statistics:");
                    println!("  Workspace: {}", memory.workspace_id());
                    println!("  Document Count: {}", usage.document_count);
                    println!("  Storage (Estimated Bytes): {}", usage.storage_bytes);
                    Ok(())
                },
            )
            .await
        }
    }
}

async fn handle_offline_or_fail<F, Fut>(
    outcome: CliHttpOutcome,
    offline_ok: bool,
    op: &str,
    offline_fn: F,
) -> Result<()>
where
    F: FnOnce(std::sync::Arc<xavier::memory::qmd_memory::QmdMemory>) -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    handle_offline_or_fail_inner(outcome, offline_ok, op, false, offline_fn).await
}

async fn handle_offline_or_fail_inner<F, Fut>(
    outcome: CliHttpOutcome,
    offline_ok: bool,
    op: &str,
    log_to_stderr: bool,
    offline_fn: F,
) -> Result<()>
where
    F: FnOnce(std::sync::Arc<xavier::memory::qmd_memory::QmdMemory>) -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    let emit_diag = |msg: String| {
        if log_to_stderr {
            eprintln!("{msg}");
        } else {
            println!("{msg}");
        }
    };

    match outcome {
        CliHttpOutcome::AuthFailed { status } => {
            if offline_ok {
                eprintln!("{}", auth_failed_message(status));
                emit_diag(format!(
                    "⚠️ AUTH_FAILED but --offline-ok set. Falling back to local offline {op}..."
                ));
                match load_spawn_memory().await {
                    Ok(memory) => offline_fn(memory).await,
                    Err(e) => {
                        emit_diag(format!(
                            "❌ Failed to initialize local offline database store: {e}"
                        ));
                        Err(anyhow::anyhow!(
                            "offline fallback failed after AUTH_FAILED: {e}"
                        ))
                    }
                }
            } else {
                eprintln!("{}", auth_failed_message(status));
                Err(auth_failed_error(status))
            }
        }
        CliHttpOutcome::ConnectionRefused { detail } => {
            emit_diag(format!(
                "⚠️ CONNECTION_REFUSED ({detail}). Falling back to local offline {op}..."
            ));
            match load_spawn_memory().await {
                Ok(memory) => offline_fn(memory).await,
                Err(e) => {
                    emit_diag(format!(
                        "❌ Failed to initialize local offline database store: {e}"
                    ));
                    Err(anyhow::anyhow!(
                        "offline fallback failed after CONNECTION_REFUSED: {e}"
                    ))
                }
            }
        }
        CliHttpOutcome::HttpError { status, body } => {
            emit_diag(format!(
                "⚠️ Server HTTP {status} ({body}). Falling back to local offline {op}..."
            ));
            match load_spawn_memory().await {
                Ok(memory) => offline_fn(memory).await,
                Err(e) => {
                    emit_diag(format!(
                        "❌ Failed to initialize local offline database store: {e}"
                    ));
                    Err(anyhow::anyhow!(
                        "offline fallback failed after HTTP {status}: {e}"
                    ))
                }
            }
        }
    }
}

/// Re-index memories missing embeddings via the HTTP server.
pub async fn reindex_memories() -> Result<()> {
    let token = xavier_token();
    let base_url = resolve_base_url();
    let url = format!("{}/memory/reindex", base_url);

    let client = CLI_HTTP_CLIENT.clone();

    let response = client
        .post(&url)
        .header("X-Xavier-Token", &token)
        .header("Content-Type", "application/json")
        .json(&serde_json::json!({}))
        .send()
        .await;

    match response {
        Ok(resp) if resp.status().is_success() => {
            let body: serde_json::Value = resp.json().await.unwrap_or_default();
            println!("\nRe-index Complete:");
            println!("  Total: {}", body["total"].as_u64().unwrap_or(0));
            println!("  Re-indexed: {}", body["reindexed"].as_u64().unwrap_or(0));
            println!(
                "  Skipped (already embedded): {}",
                body["skipped"].as_u64().unwrap_or(0)
            );
            let errors = body["errors"].as_array().map(|a| a.len()).unwrap_or(0);
            if errors > 0 {
                println!("  Errors: {}", errors);
                for e in body["errors"].as_array().unwrap_or(&vec![]) {
                    println!("    - {}", e.as_str().unwrap_or("unknown"));
                }
            }
            println!("  Status: {}", body["status"].as_str().unwrap_or("unknown"));
            Ok(())
        }
        Ok(resp) => {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if crate::cli::config::is_auth_failure(status) {
                eprintln!("{}", auth_failed_message(status.as_u16()));
                Err(auth_failed_error(status.as_u16()))
            } else {
                println!("❌ Server error: {} {}", status, text);
                Err(anyhow::anyhow!("reindex failed with HTTP {status}"))
            }
        }
        Err(e) => {
            println!("❌ Failed to reach Xavier server: {}", e);
            Err(anyhow::anyhow!("reindex connection failed: {e}"))
        }
    }
}

/// Export a context pack (.xcp) for a given topic.
pub async fn export_context_pack(
    topic: &str,
    max_level: usize,
    out: &std::path::Path,
) -> Result<()> {
    let token = xavier_token();
    let base_url = resolve_base_url();
    let url = format!("{}/memory/export-pack", base_url);

    let body = serde_json::json!({
        "topic": topic,
        "max_level": max_level,
    });

    let client = CLI_HTTP_CLIENT.clone();

    let response = client
        .post(&url)
        .header("X-Xavier-Token", &token)
        .json(&body)
        .send()
        .await;

    match response {
        Ok(resp) => {
            if resp.status().is_success() {
                let json: serde_json::Value = resp.json().await.unwrap_or_default();
                let xml = json["xml"].as_str().unwrap_or_default();
                std::fs::write(out, xml)?;
                println!("✅ Context Pack exported to: {}", out.display());
                Ok(())
            } else {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                if crate::cli::config::is_auth_failure(status) {
                    eprintln!("{}", auth_failed_message(status.as_u16()));
                    Err(auth_failed_error(status.as_u16()))
                } else {
                    println!("❌ Export failed ({}): {}", status, text);
                    Err(anyhow::anyhow!("export-pack failed with HTTP {status}"))
                }
            }
        }
        Err(e) => {
            println!("❌ Error connecting to Xavier server: {}", e);
            Err(anyhow::anyhow!("export-pack connection failed: {e}"))
        }
    }
}

/// Save session context to Xavier memory.
pub async fn session_save(session_id: &str, content: &str) -> Result<()> {
    use crate::cli::security::secure_cli_input;

    let content = secure_cli_input("session content", content, 10_000_000)?;
    let token = require_xavier_token()?;
    let base_url = resolve_base_url();
    let url = format!("{}/memory/add", base_url);

    let body = serde_json::json!({
        "content": content,
        "path": format!("context/{}/save", session_id),
        "metadata": {
            "session_id": session_id,
            "kind": "session_save",
        }
    });

    let client = CLI_HTTP_CLIENT.clone();

    let response = client
        .post(&url)
        .header("X-Xavier-Token", &token)
        .json(&body)
        .send()
        .await;

    match response {
        Ok(resp) => {
            if resp.status().is_success() {
                println!("Session context saved successfully!");
                println!("Path: context/{}/save", session_id);
                Ok(())
            } else {
                let status = resp.status();
                if crate::cli::config::is_auth_failure(status) {
                    eprintln!("{}", auth_failed_message(status.as_u16()));
                    Err(auth_failed_error(status.as_u16()))
                } else {
                    println!("Failed to save session context: {}", status);
                    Err(anyhow::anyhow!("session-save failed with HTTP {status}"))
                }
            }
        }
        Err(e) => {
            println!("Error connecting to Xavier server: {}", e);
            println!("Configured endpoint: {}", base_url);
            println!("Is the server running? (xavier http)");
            Err(anyhow::anyhow!("session-save connection failed: {e}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::commands::enums::Command;
    use crate::cli::state::Cli;
    use clap::Parser;

    #[test]
    fn recall_cli_parses_json_flag_and_defaults_false() {
        let cli_json =
            Cli::try_parse_from(["xavier", "recall", "event bus", "--limit", "5", "--json"])
                .expect("recall --json should parse");
        match cli_json.cmd {
            Some(Command::Recall {
                query,
                limit,
                json,
                offline_ok,
                ..
            }) => {
                assert_eq!(query, "event bus");
                assert_eq!(limit, 5);
                assert!(json);
                assert!(!offline_ok);
            }
            other => panic!("expected Command::Recall, got {:?}", other),
        }

        let cli_default =
            Cli::try_parse_from(["xavier", "recall", "event bus"]).expect("recall should parse");
        match cli_default.cmd {
            Some(Command::Recall {
                query,
                limit,
                json,
                offline_ok,
                ..
            }) => {
                assert_eq!(query, "event bus");
                assert_eq!(limit, 10);
                assert!(!json);
                assert!(!offline_ok);
            }
            other => panic!("expected Command::Recall, got {:?}", other),
        }
    }

    #[test]
    fn search_and_recall_cli_parse_unified_filter_flags_and_build_body() {
        let search_cli = Cli::try_parse_from([
            "xavier",
            "search",
            "memory pipeline",
            "--max-results",
            "150",
            "--project",
            "xavier",
            "--agent-id",
            "agent-7",
            "--scope",
            "team",
            "--kinds",
            "decision,fact",
            "--path-prefix",
            "docs/adr",
            "--include-activity",
            "--active-zones",
            "atomic,global",
        ])
        .expect("search with unified flags should parse");

        let opts = match search_cli.cmd {
            Some(Command::Search {
                query,
                max_results,
                project,
                agent_id,
                scope,
                kinds,
                path_prefix,
                include_activity,
                active_zones,
                ..
            }) => {
                assert_eq!(query, "memory pipeline");
                assert_eq!(max_results, Some(150));
                assert_eq!(project.as_deref(), Some("xavier"));
                assert_eq!(agent_id.as_deref(), Some("agent-7"));
                assert_eq!(scope.as_deref(), Some("team"));
                assert_eq!(kinds, vec!["decision", "fact"]);
                assert_eq!(path_prefix.as_deref(), Some("docs/adr"));
                assert!(include_activity);
                assert_eq!(active_zones, vec!["atomic", "global"]);
                crate::cli::types::CliSearchOptions {
                    project,
                    agent_id,
                    scope,
                    kinds,
                    path_prefix,
                    include_activity,
                    active_zones,
                    ..Default::default()
                }
            }
            other => panic!("expected Command::Search, got {:?}", other),
        };

        let body = opts
            .to_http_search_body("memory pipeline", 150, true)
            .expect("build HTTP search body");
        assert_eq!(body["limit"], 100);
        assert_eq!(body["filters"]["project"], "xavier");
        assert_eq!(body["filters"]["agent_id"], "agent-7");
        assert_eq!(body["filters"]["scope"], "team");
        assert_eq!(body["filters"]["path_prefix"], "docs/adr");
        assert_eq!(body["filters"]["include_activity"], true);
        assert_eq!(body["include_activity"], true);
        assert_eq!(
            body["active_zones"],
            serde_json::json!(["atomic", "global"])
        );

        let recall_cli = Cli::try_parse_from([
            "xavier",
            "recall",
            "memory pipeline",
            "--project",
            "xavier",
            "--agent-id",
            "agent-7",
            "--scope",
            "team",
            "--kind",
            "decision",
            "--path-prefix",
            "docs/adr",
            "--include-activity",
            "--active-zone",
            "cluster",
        ])
        .expect("recall with unified flags should parse");
        match recall_cli.cmd {
            Some(Command::Recall {
                project,
                agent_id,
                scope,
                kinds,
                path_prefix,
                include_activity,
                active_zones,
                ..
            }) => {
                assert_eq!(project.as_deref(), Some("xavier"));
                assert_eq!(agent_id.as_deref(), Some("agent-7"));
                assert_eq!(scope.as_deref(), Some("team"));
                assert_eq!(kinds, vec!["decision"]);
                assert_eq!(path_prefix.as_deref(), Some("docs/adr"));
                assert!(include_activity);
                assert_eq!(active_zones, vec!["cluster"]);
            }
            other => panic!("expected Command::Recall, got {:?}", other),
        }
    }

    #[test]
    fn format_recall_json_from_http_emits_compact_results() {
        let raw = serde_json::json!({
            "results": [
                {
                    "id": "mem-1",
                    "path": "gestalt/decision/1",
                    "content": "Use xavier add --kind decision",
                    "metadata": { "kind": "decision" },
                    "score": 0.91,
                    "embedding": [0.1, 0.2, 0.3]
                }
            ]
        });
        let out = format_recall_json_from_http("decision", &raw);
        assert_eq!(out["query"], "decision");
        assert_eq!(out["count"], 1);
        assert_eq!(out["offline"], false);
        let first = &out["results"][0];
        assert_eq!(first["id"], "mem-1");
        assert_eq!(first["kind"], "decision");
        assert_eq!(first["content"], "Use xavier add --kind decision");
        assert!(first.get("embedding").is_none());
    }

    #[test]
    fn format_recall_json_from_docs_emits_offline_results() {
        let doc = xavier::memory::qmd_memory::MemoryDocument {
            id: Some("doc-42".to_string()),
            path: "gestalt/insight/42".to_string(),
            content: "Offline recalled memory".to_string(),
            metadata: serde_json::json!({ "kind": "insight", "score": 0.88 }),
            embedding: vec![0.4, 0.5],
            score: 0.88,
            ..Default::default()
        };
        let out = format_recall_json_from_docs("recalled", &[doc]);
        assert_eq!(out["query"], "recalled");
        assert_eq!(out["count"], 1);
        assert_eq!(out["offline"], true);
        let first = &out["results"][0];
        assert_eq!(first["id"], "doc-42");
        assert_eq!(first["kind"], "insight");
        assert_eq!(first["content"], "Offline recalled memory");
        assert!(first.get("embedding").is_none());
    }
}
