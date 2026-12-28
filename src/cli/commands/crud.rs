//! Top-level CLI CRUD, history, and JSON import commands:
//! `xavier list`, `xavier get`, `xavier update`, `xavier delete`,
//! `xavier history`, and `xavier import`.

use std::io::{self, Write};
use std::path::PathBuf;

use anyhow::{bail, Context, Result};

use crate::cli::commands::enums::CLI_HTTP_CLIENT;
use crate::cli::commands::http::handle_offline_or_fail_inner;
use crate::cli::config::{
    auth_failed_error, auth_failed_message, classify_error_response, classify_transport_error,
    is_auth_failure, require_xavier_token, resolve_base_url, xavier_token,
};
use xavier::server::v1_api::{
    slice_memory_content, V1MemoryHistoryResponse, V1MemoryListResponse, V1MemoryResponse,
    V1PaginationMetadata,
};
use xavier::server::v1_import::{parse_import_json, V1ImportFormat, V1ImportResponse};

/// Extract an error message from an API JSON payload that returned HTTP 200
/// via `ApiError::into_ok_response()`.
fn extract_embedded_api_error(val: &serde_json::Value) -> Option<String> {
    if let Some(err) = val.get("error") {
        if let Some(msg) = err.get("message").and_then(|v| v.as_str()) {
            let code = err.get("code").and_then(|v| v.as_str()).unwrap_or("ERROR");
            return Some(format!("{code}: {msg}"));
        }
        if let Some(msg) = err.as_str() {
            return Some(msg.to_string());
        }
    }
    if val.get("status").and_then(|v| v.as_str()) == Some("error") {
        let msg = val
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("request failed");
        return Some(msg.to_string());
    }
    None
}

fn format_preview(content: &str, max_chars: usize) -> String {
    let single_line = content.replace(['\n', '\r'], " ");
    let trimmed = single_line.trim();
    if trimmed.chars().count() > max_chars {
        format!(
            "{}...",
            crate::memory::snippet::clip_chars(trimmed, max_chars)
        )
    } else {
        trimmed.to_string()
    }
}

fn print_list_human(resp: &V1MemoryListResponse, offline: bool) {
    let mode = if offline { " (offline)" } else { "" };
    println!(
        "Memories{} — showing {} of {} (offset={}, limit={}):",
        mode,
        resp.memories.len(),
        resp.pagination.total,
        resp.pagination.offset,
        resp.pagination.limit
    );
    if resp.memories.is_empty() {
        println!("  (no memories found)");
        return;
    }
    for (idx, item) in resp.memories.iter().enumerate() {
        let path = item.user_id.as_deref().unwrap_or("-");
        let kind = item
            .metadata
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("memory");
        println!(
            "{:>3}. {}  [{}]  {}",
            resp.pagination.offset + idx + 1,
            item.id,
            kind,
            path
        );
        println!("     {}", format_preview(&item.memory, 100));
    }
}

/// Handle `xavier list`.
pub async fn handle_list(
    limit: usize,
    offset: usize,
    workspace: Option<String>,
    path: Option<String>,
    json: bool,
    offline_ok: bool,
) -> Result<()> {
    let token = xavier_token();
    let base_url = resolve_base_url();
    let mut url = format!(
        "{}/v1/memories/list?limit={}&offset={}",
        base_url, limit, offset
    );
    if let Some(ref ws) = workspace {
        url.push_str("&workspace=");
        url.push_str(&urlencoding::encode(ws));
    }
    if let Some(ref p) = path {
        url.push_str("&path=");
        url.push_str(&urlencoding::encode(p));
    }

    let client = CLI_HTTP_CLIENT.clone();
    let response = client
        .get(&url)
        .header("X-Xavier-Token", &token)
        .send()
        .await;

    let run_offline = |memory: std::sync::Arc<xavier::memory::qmd_memory::QmdMemory>,
                       workspace: Option<String>,
                       path: Option<String>| async move {
        let current_ws = memory.workspace_id().to_string();
        let (total, memories) = memory
            .with_documents(|docs| {
                let mut total = 0usize;
                let mut out = Vec::with_capacity(limit.min(docs.len()));
                for doc in docs {
                    if doc
                        .metadata
                        .get("source_path")
                        .and_then(|v| v.as_str())
                        .is_some()
                    {
                        continue;
                    }
                    if let Some(ref prefix) = path {
                        if !doc.path.starts_with(prefix.as_str()) {
                            continue;
                        }
                    }
                    if let Some(ref ws_filter) = workspace {
                        let doc_ws = doc
                            .metadata
                            .get("workspace_id")
                            .and_then(|v| v.as_str())
                            .or_else(|| {
                                doc.metadata
                                    .get("namespace")
                                    .and_then(|n| n.get("workspace_id"))
                                    .and_then(|v| v.as_str())
                            })
                            .unwrap_or(current_ws.as_str());
                        if doc_ws != ws_filter.as_str() {
                            continue;
                        }
                    }
                    if total >= offset && out.len() < limit {
                        let vector_len =
                            doc.embedding.len() + doc.content_vector.as_ref().map_or(0, Vec::len);
                        out.push(V1MemoryResponse {
                            id: doc.id.clone().unwrap_or_default(),
                            memory: doc.content.clone(),
                            path: doc.path.clone(),
                            user_id: Some(doc.path.clone()),
                            score: None,
                            metadata: doc.metadata.clone(),
                            embedding_status: if vector_len > 0 {
                                "indexed".to_string()
                            } else {
                                "pending".to_string()
                            },
                        });
                    }
                    total += 1;
                }
                (total, out)
            })
            .await;

        let payload = V1MemoryListResponse {
            memories,
            pagination: V1PaginationMetadata {
                total,
                limit,
                offset,
            },
        };
        if json {
            println!("{}", serde_json::to_string_pretty(&payload)?);
        } else {
            print_list_human(&payload, true);
        }
        Ok(())
    };

    match response {
        Ok(resp) if resp.status().is_success() => {
            let list_resp: V1MemoryListResponse = resp
                .json()
                .await
                .context("failed to parse /v1/memories/list response")?;
            if json {
                println!("{}", serde_json::to_string_pretty(&list_resp)?);
            } else {
                print_list_human(&list_resp, false);
            }
            Ok(())
        }
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            handle_offline_or_fail_inner(
                classify_error_response(status, body),
                offline_ok,
                "list",
                json,
                move |memory| run_offline(memory, workspace, path),
            )
            .await
        }
        Err(err) => {
            handle_offline_or_fail_inner(
                classify_transport_error(&err),
                offline_ok,
                "list",
                json,
                move |memory| run_offline(memory, workspace, path),
            )
            .await
        }
    }
}

fn print_get_human(mem: &V1MemoryResponse, offline: bool) {
    let mode = if offline { " (offline)" } else { "" };
    println!("Memory {}{}:", mem.id, mode);
    if let Some(ref path) = mem.user_id {
        println!("  Path: {}", path);
    }
    if let Some(kind) = mem.metadata.get("kind").and_then(|v| v.as_str()) {
        println!("  Kind: {}", kind);
    }
    if !mem.embedding_status.is_empty() {
        println!("  Embedding: {}", mem.embedding_status);
    }
    println!("\n{}", mem.memory);
}

/// Handle `xavier get <id>`.
pub async fn handle_get(
    id: String,
    sections: Option<String>,
    range: Option<String>,
    json: bool,
    offline_ok: bool,
) -> Result<()> {
    let token = xavier_token();
    let base_url = resolve_base_url();
    let mut query_parts: Vec<String> = Vec::new();
    if let Some(ref s) = sections {
        query_parts.push(format!("sections={}", urlencoding::encode(s)));
    }
    if let Some(ref r) = range {
        query_parts.push(format!("range={}", urlencoding::encode(r)));
    }

    let client = CLI_HTTP_CLIENT.clone();
    let url = if query_parts.is_empty() {
        format!("{}/v1/memories/{}", base_url, id)
    } else {
        format!("{}/v1/memories/{}?{}", base_url, id, query_parts.join("&"))
    };
    let response = client
        .get(&url)
        .header("X-Xavier-Token", &token)
        .send()
        .await;

    let id_clone = id.clone();
    let sections_clone = sections.clone();
    let range_clone = range.clone();
    let run_offline = |memory: std::sync::Arc<xavier::memory::qmd_memory::QmdMemory>| async move {
        let Some(doc) = memory.get(&id_clone).await? else {
            bail!("Memory not found: {id_clone}");
        };
        let final_content = slice_memory_content(
            &doc.content,
            sections_clone.as_deref(),
            range_clone.as_deref(),
        );
        let vector_len = doc.embedding.len() + doc.content_vector.as_ref().map_or(0, Vec::len);
        let mem = V1MemoryResponse {
            id: doc.id.unwrap_or(id_clone),
            memory: final_content,
            path: doc.path.clone(),
            user_id: Some(doc.path),
            score: None,
            metadata: doc.metadata,
            embedding_status: if vector_len > 0 {
                "indexed".to_string()
            } else {
                "pending".to_string()
            },
        };
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "status": "ok",
                    "offline": true,
                    "memory": mem,
                }))?
            );
        } else {
            print_get_human(&mem, true);
        }
        Ok(())
    };

    match response {
        Ok(resp) if resp.status().is_success() => {
            let body: serde_json::Value = resp
                .json()
                .await
                .context("failed to parse /v1/memories/{id} response")?;
            if let Some(err_msg) = extract_embedded_api_error(&body) {
                bail!("Failed to get memory '{}': {}", id, err_msg);
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&body)?);
            } else {
                let mem: V1MemoryResponse = serde_json::from_value(
                    body.get("memory").cloned().unwrap_or_else(|| body.clone()),
                )
                .context("unexpected memory payload shape")?;
                print_get_human(&mem, false);
            }
            Ok(())
        }
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            handle_offline_or_fail_inner(
                classify_error_response(status, body),
                offline_ok,
                "get",
                json,
                run_offline,
            )
            .await
        }
        Err(err) => {
            handle_offline_or_fail_inner(
                classify_transport_error(&err),
                offline_ok,
                "get",
                json,
                run_offline,
            )
            .await
        }
    }
}

/// Handle `xavier update <id>`.
pub async fn handle_update(
    id: String,
    content: Option<String>,
    content_flag: Option<String>,
    path: Option<String>,
    kind: Option<String>,
    metadata_raw: Option<String>,
    json: bool,
) -> Result<()> {
    let text = content.or(content_flag);
    let metadata: Option<serde_json::Value> = match metadata_raw {
        Some(raw) => {
            let parsed: serde_json::Value = serde_json::from_str(&raw).map_err(|err| {
                anyhow::anyhow!(
                    "Invalid --metadata JSON at line {}, column {}: {}",
                    err.line(),
                    err.column(),
                    err
                )
            })?;
            if !parsed.is_object() {
                bail!("--metadata must be a JSON object");
            }
            Some(parsed)
        }
        None => None,
    };

    if text.is_none() && path.is_none() && kind.is_none() && metadata.is_none() {
        bail!("Nothing to update: provide content, --path, --kind, or --metadata");
    }

    let token = require_xavier_token()?;
    let base_url = resolve_base_url();
    let mut payload = serde_json::Map::new();
    if let Some(t) = text {
        payload.insert("text".to_string(), serde_json::json!(t));
    }
    if let Some(p) = path {
        payload.insert("path".to_string(), serde_json::json!(p));
    }
    if let Some(k) = kind {
        payload.insert("kind".to_string(), serde_json::json!(k));
    }
    if let Some(m) = metadata {
        payload.insert("metadata".to_string(), m);
    }

    let client = CLI_HTTP_CLIENT.clone();
    let url = format!("{}/v1/memories/{}", base_url, id);
    let resp = client
        .put(&url)
        .header("X-Xavier-Token", &token)
        .json(&serde_json::Value::Object(payload))
        .send()
        .await
        .with_context(|| format!("failed to connect to Xavier server at {base_url}"))?;

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        if is_auth_failure(status) {
            eprintln!("{}", auth_failed_message(status.as_u16()));
            return Err(auth_failed_error(status.as_u16()));
        }
        bail!("Update failed (HTTP {}): {}", status, body);
    }

    let body: serde_json::Value = resp
        .json()
        .await
        .context("failed to parse update response")?;
    if let Some(err_msg) = extract_embedded_api_error(&body) {
        bail!("Update failed for '{}': {}", id, err_msg);
    }

    if json {
        println!("{}", serde_json::to_string_pretty(&body)?);
    } else {
        let updated_id = body["id"].as_str().unwrap_or(&id);
        println!("✅ Updated memory {}", updated_id);
    }
    Ok(())
}

/// Handle `xavier delete <id>`.
pub async fn handle_delete(id: String, yes: bool, json: bool) -> Result<()> {
    if !yes {
        eprint!("Delete memory '{}'? [y/N]: ", id);
        io::stderr().flush().ok();
        let mut answer = String::new();
        io::stdin()
            .read_line(&mut answer)
            .context("failed to read confirmation from stdin (use --yes to skip prompt)")?;
        let trimmed = answer.trim().to_ascii_lowercase();
        if trimmed != "y" && trimmed != "yes" {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "status": "cancelled",
                        "id": id,
                    }))?
                );
            } else {
                println!("Cancelled deletion of memory '{}'.", id);
            }
            return Ok(());
        }
    }

    let token = require_xavier_token()?;
    let base_url = resolve_base_url();
    let client = CLI_HTTP_CLIENT.clone();
    let url = format!("{}/v1/memories/{}", base_url, id);
    let resp = client
        .delete(&url)
        .header("X-Xavier-Token", &token)
        .send()
        .await
        .with_context(|| format!("failed to connect to Xavier server at {base_url}"))?;

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        if is_auth_failure(status) {
            eprintln!("{}", auth_failed_message(status.as_u16()));
            return Err(auth_failed_error(status.as_u16()));
        }
        bail!("Delete failed (HTTP {}): {}", status, body);
    }

    let body: serde_json::Value = resp
        .json()
        .await
        .context("failed to parse delete response")?;
    if let Some(err_msg) = extract_embedded_api_error(&body) {
        bail!("Delete failed for '{}': {}", id, err_msg);
    }

    if json {
        println!("{}", serde_json::to_string_pretty(&body)?);
    } else {
        println!("✅ Deleted memory {}", id);
    }
    Ok(())
}

fn print_history_human(resp: &V1MemoryHistoryResponse, offline: bool) {
    let mode = if offline { " (offline)" } else { "" };
    println!(
        "History for {} ({}){} — {} revision(s):",
        resp.id,
        resp.path,
        mode,
        resp.revisions.len()
    );
    if resp.revisions.is_empty() {
        println!("  (no revisions recorded)");
        return;
    }
    for rev in &resp.revisions {
        println!(
            "  rev {:>3}  {}  path={}",
            rev.revision, rev.recorded_at, rev.path
        );
        println!("          {}", format_preview(&rev.content, 120));
    }
}

/// Handle `xavier history <id>`.
pub async fn handle_history(id: String, json: bool, offline_ok: bool) -> Result<()> {
    let token = xavier_token();
    let base_url = resolve_base_url();
    let client = CLI_HTTP_CLIENT.clone();
    let url = format!("{}/v1/memories/{}/history", base_url, id);
    let response = client
        .get(&url)
        .header("X-Xavier-Token", &token)
        .send()
        .await;

    let id_clone = id.clone();
    let run_offline = |memory: std::sync::Arc<xavier::memory::qmd_memory::QmdMemory>| async move {
        let Some(store) = memory.store().await else {
            bail!("Local offline store is not attached");
        };
        let Some(record) = store.get(memory.workspace_id(), &id_clone).await? else {
            bail!("Memory not found: {id_clone}");
        };
        if record.metadata.get("locked").and_then(|v| v.as_bool()) == Some(true) {
            bail!("Encrypted memory revisions cannot be decrypted: key unavailable");
        }
        for rev in &record.revisions {
            if rev
                .metadata
                .get("sealed_revisions")
                .and_then(|v| v.as_bool())
                == Some(true)
            {
                bail!("Encrypted memory revisions are still sealed: key unavailable");
            }
        }
        let mut revisions = record.revisions;
        revisions.sort_by(|a, b| {
            a.revision
                .cmp(&b.revision)
                .then_with(|| a.recorded_at.cmp(&b.recorded_at))
        });
        let history = V1MemoryHistoryResponse {
            status: "ok".to_string(),
            id: record.id,
            path: record.path,
            revision: record.revision,
            revisions,
        };
        if json {
            println!("{}", serde_json::to_string_pretty(&history)?);
        } else {
            print_history_human(&history, true);
        }
        Ok(())
    };

    match response {
        Ok(resp) if resp.status().is_success() => {
            let history: V1MemoryHistoryResponse = resp
                .json()
                .await
                .context("failed to parse /v1/memories/{id}/history response")?;
            if json {
                println!("{}", serde_json::to_string_pretty(&history)?);
            } else {
                print_history_human(&history, false);
            }
            Ok(())
        }
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            handle_offline_or_fail_inner(
                classify_error_response(status, body),
                offline_ok,
                "history",
                json,
                run_offline,
            )
            .await
        }
        Err(err) => {
            handle_offline_or_fail_inner(
                classify_transport_error(&err),
                offline_ok,
                "history",
                json,
                run_offline,
            )
            .await
        }
    }
}

/// Handle `xavier import <file>`.
pub async fn handle_import(file: PathBuf, format: String, dry_run: bool, json: bool) -> Result<()> {
    let requested_format = V1ImportFormat::parse_flag(&format).map_err(anyhow::Error::msg)?;
    let raw = std::fs::read_to_string(&file)
        .with_context(|| format!("cannot read import file '{}'", file.display()))?;

    // Validate syntax and every record before sending any mutation request.
    let (batch, records) = parse_import_json(&raw, requested_format).map_err(anyhow::Error::msg)?;

    let token = require_xavier_token()?;
    let base_url = resolve_base_url();
    let client = CLI_HTTP_CLIENT.clone();
    let url = format!("{}/v1/memories/import", base_url);

    let req_body = serde_json::json!({
        "format": batch.detected_format.as_str(),
        "dry_run": dry_run,
        "records": records,
    });

    let resp = client
        .post(&url)
        .header("X-Xavier-Token", &token)
        .json(&req_body)
        .send()
        .await
        .with_context(|| format!("failed to connect to Xavier server at {base_url}"))?;

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        if is_auth_failure(status) {
            eprintln!("{}", auth_failed_message(status.as_u16()));
            return Err(auth_failed_error(status.as_u16()));
        }
        bail!("Import failed (HTTP {}): {}", status, body);
    }

    let summary: V1ImportResponse = resp
        .json()
        .await
        .context("failed to parse /v1/memories/import response")?;

    if json {
        println!("{}", serde_json::to_string_pretty(&summary)?);
    } else {
        let prefix = if summary.dry_run {
            "🔍 Dry-run import preview"
        } else {
            "✅ Import complete"
        };
        println!(
            "{} (format={}, total={}): {} created, {} updated, {} skipped",
            prefix,
            summary.format,
            summary.total,
            summary.created,
            summary.updated,
            summary.skipped,
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::commands::enums::Command;
    use crate::cli::state::Cli;
    use clap::Parser;

    #[test]
    fn cli_parses_list_get_update_delete_history_import() {
        let list_cli = Cli::try_parse_from([
            "xavier",
            "list",
            "--limit",
            "25",
            "--offset",
            "5",
            "--workspace",
            "ws-alpha",
            "--path",
            "docs/",
            "--json",
            "--offline-ok",
        ])
        .expect("list should parse");
        match list_cli.cmd {
            Some(Command::List {
                limit,
                offset,
                workspace,
                path,
                json,
                offline_ok,
            }) => {
                assert_eq!(limit, 25);
                assert_eq!(offset, 5);
                assert_eq!(workspace.as_deref(), Some("ws-alpha"));
                assert_eq!(path.as_deref(), Some("docs/"));
                assert!(json);
                assert!(offline_ok);
            }
            other => panic!("expected Command::List, got {:?}", other),
        }

        let get_cli = Cli::try_parse_from([
            "xavier",
            "get",
            "mem-123",
            "--sections",
            "1,2",
            "--range",
            "0-200",
            "--json",
            "--offline-ok",
        ])
        .expect("get should parse");
        match get_cli.cmd {
            Some(Command::Get {
                id,
                sections,
                range,
                json,
                offline_ok,
            }) => {
                assert_eq!(id, "mem-123");
                assert_eq!(sections.as_deref(), Some("1,2"));
                assert_eq!(range.as_deref(), Some("0-200"));
                assert!(json);
                assert!(offline_ok);
            }
            other => panic!("expected Command::Get, got {:?}", other),
        }

        let update_cli = Cli::try_parse_from([
            "xavier",
            "update",
            "mem-123",
            "updated body",
            "--kind",
            "decision",
            "--metadata",
            r#"{"tag":"v2"}"#,
            "--json",
        ])
        .expect("update should parse");
        match update_cli.cmd {
            Some(Command::Update {
                id,
                content,
                content_flag,
                path,
                kind,
                metadata,
                json,
            }) => {
                assert_eq!(id, "mem-123");
                assert_eq!(content.as_deref(), Some("updated body"));
                assert!(content_flag.is_none());
                assert!(path.is_none());
                assert_eq!(kind.as_deref(), Some("decision"));
                assert_eq!(metadata.as_deref(), Some(r#"{"tag":"v2"}"#));
                assert!(json);
            }
            other => panic!("expected Command::Update, got {:?}", other),
        }

        let delete_cli = Cli::try_parse_from(["xavier", "delete", "mem-123", "--yes", "--json"])
            .expect("delete should parse");
        match delete_cli.cmd {
            Some(Command::Delete { id, yes, json }) => {
                assert_eq!(id, "mem-123");
                assert!(yes);
                assert!(json);
            }
            other => panic!("expected Command::Delete, got {:?}", other),
        }

        let history_cli =
            Cli::try_parse_from(["xavier", "history", "mem-123", "--json", "--offline-ok"])
                .expect("history should parse");
        match history_cli.cmd {
            Some(Command::History {
                id,
                json,
                offline_ok,
            }) => {
                assert_eq!(id, "mem-123");
                assert!(json);
                assert!(offline_ok);
            }
            other => panic!("expected Command::History, got {:?}", other),
        }

        let import_cli = Cli::try_parse_from([
            "xavier",
            "import",
            "backup.json",
            "--format",
            "mem0",
            "--dry-run",
            "--json",
        ])
        .expect("import should parse");
        match import_cli.cmd {
            Some(Command::Import {
                file,
                format,
                dry_run,
                json,
            }) => {
                assert_eq!(file, PathBuf::from("backup.json"));
                assert_eq!(format, "mem0");
                assert!(dry_run);
                assert!(json);
            }
            other => panic!("expected Command::Import, got {:?}", other),
        }
    }

    #[test]
    fn import_parser_reports_line_column_on_malformed_json() {
        let bad_json = "[\n  {\"path\": \"a\", \"content\": }\n]";
        let err = parse_import_json(bad_json, V1ImportFormat::Auto)
            .expect_err("malformed JSON should fail");
        assert!(
            err.contains("line 2"),
            "expected actionable line number in error, got: {err}"
        );
    }

    #[test]
    fn import_parser_reports_record_index_on_invalid_record() {
        let bad_records = r#"[
            {"memory": "valid first entry", "user_id": "alice"},
            {"user_id": "bob"}
        ]"#;
        let err = parse_import_json(bad_records, V1ImportFormat::Auto)
            .expect_err("missing memory field should fail");
        assert!(
            err.contains("record #2"),
            "expected actionable record index in error, got: {err}"
        );
    }
}
