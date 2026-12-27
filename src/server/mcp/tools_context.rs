//! Context-related MCP tools
//!
//! Provides tools for saving, restoring, and searching optimized context,
//! as well as reporting token savings and packaging GitHub issues into PreciseChange context packages.

use super::types::*;
use crate::codebase::conversations_db::{validate_session_id, SnapshotError, SnapshotScope};
use crate::codebase::issue_context::assemble_package;
use crate::codebase::snapshot::SnapshotManager;
use crate::context::skill_controller::telemetry::{SkillStage, UsageEvent};
use crate::context::skill_registry::build_skill_registry;
use crate::context::{
    ContextBudgetConfig, ContextBuilder, ContextBuilderConfig, ContextDocument, ContextLevel,
    Orchestrator,
};
use crate::memory::schema::MemoryQueryFilters;
use crate::observability::token_accounting::TRACKER;
use crate::workspace::WorkspaceContext;
use crate::AppState;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// Upper bound for the session existence lookups in `xavier_context_restore`.
const SESSION_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
/// Default and maximum result count of `xavier_context_search`.
const CONTEXT_SEARCH_DEFAULT_LIMIT: u64 = 10;
const CONTEXT_SEARCH_MAX_LIMIT: u64 = 100;

/// Sealed context snapshots are opt-in: `XAVIER_CONTEXT_SNAPSHOTS=1`. Read on every call.
fn context_snapshots_enabled() -> bool {
    std::env::var("XAVIER_CONTEXT_SNAPSHOTS").is_ok_and(|v| v.trim() == "1")
}

/// Input schema of `xavier_context_restore`. `checkpoint_id` is advertised only
/// while snapshots are enabled.
fn restore_input_schema() -> Value {
    let mut properties = json!({
        "session_id": { "type": "string", "description": "Session identifier" },
        "depth": { "type": "string", "enum": ["shallow", "medium", "deep"], "default": "medium" }
    });
    if context_snapshots_enabled() {
        properties["checkpoint_id"] = json!({
            "type": "string",
            "description": "Checkpoint id from xavier_context_save; restores its sealed transcript"
        });
    }
    json!({
        "type": "object",
        "properties": properties,
        "required": ["session_id"]
    })
}

/// Get xavier context tools.
pub fn get_xavier_context_tools() -> Vec<MCPTool> {
    vec![
        MCPTool {
            name: "xavier_context_save".to_string(),
            description: "Save current session context as a checkpoint in Xavier".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Session identifier" },
                    "name": { "type": "string", "description": "Optional name for the checkpoint" }
                },
                "required": ["session_id"]
            }),
        },
        MCPTool {
            name: "xavier_context_restore".to_string(),
            description: "Retrieve an optimized context block for a session (wraps regenerate)"
                .to_string(),
            input_schema: restore_input_schema(),
        },
        MCPTool {
            name: "xavier_context_search".to_string(),
            description: "Search within saved session contexts".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query" },
                    "session_id": { "type": "string", "description": "Optional session filter" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "default": 10, "description": "Maximum number of results" }
                },
                "required": ["query"]
            }),
        },
        MCPTool {
            name: "xavier_token_savings".to_string(),
            description: "Report token savings achieved through Xavier context regeneration"
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
        },
        MCPTool {
            name: "xavier_issue_context_package".to_string(),
            description: "Analyze a GitHub issue (title, body, repo) and produce a PreciseChange context package"
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "issue_id": { "type": "string", "description": "GitHub issue ID or number" },
                    "title": { "type": "string", "description": "Issue title" },
                    "body": { "type": "string", "description": "Issue body / description text" },
                    "repo": { "type": "string", "description": "Repository identifier (e.g. owner/repo)" },
                    "repo_path": { "type": "string", "description": "Path to local repository root (defaults to current dir)" }
                },
                "required": ["issue_id", "title", "body"]
            }),
        },
        MCPTool {
            name: "xavier_run_command".to_string(),
            description: "Execute a shell command via Xavier RTK Kernel Proxy with output condensation and token savings tracking".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Command line to execute" },
                    "cwd": { "type": "string", "description": "Optional working directory" },
                    "session_id": { "type": "string", "description": "Optional session ID for token accounting" }
                },
                "required": ["command"]
            }),
        },
        MCPTool {
            name: "xavier_dispatch_skill".to_string(),
            description: "Dispatch a task to the best skill".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task": { "type": "string", "description": "Task to match a skill" },
                    "max_tokens": { "type": "integer", "description": "Token budget, default 4000" },
                    "project": { "type": "string", "description": "Optional project filter" }
                },
                "required": ["task"]
            }),
        },
        MCPTool {
            name: "xavier_skill_list".to_string(),
            description: "List indexed skills with costs".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
        },
        MCPTool {
            name: "xavier_skill_usage".to_string(),
            description: "Read skill lifecycle counts and harness acknowledgment coverage".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "Optional workspace id; counts only events stored for it" }
                }
            }),
        },
        MCPTool {
            name: "xavier_skill_ack".to_string(),
            description: "Acknowledge that a delivered skill was invoked or completed (idempotent)".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "skill_name": { "type": "string", "description": "Skill name from the registry" },
                    "stage": { "type": "string", "enum": ["invoked", "completed"] },
                    "dispatch_id": { "type": "string", "description": "Id returned by xavier_dispatch_skill; names one delivery and replaces task_id" },
                    "task_id": { "type": "string", "description": "Opaque task identifier, never task text (required without dispatch_id)" },
                    "tool": { "type": "string", "description": "Harness identifier" },
                    "project": { "type": "string", "description": "Optional opaque project id, default 'default'; with dispatch_id it must match the delivering workspace" },
                    "outcome": { "type": "string", "description": "Bounded outcome label, default ok" }
                },
                "required": ["skill_name", "stage"]
            }),
        },
    ]
}

/// Checkpoints of one session, newest first.
async fn session_checkpoints(
    workspace: &WorkspaceContext,
    session_id: &str,
) -> anyhow::Result<Vec<crate::codebase::conversations_db::Checkpoint>> {
    let all = workspace
        .workspace
        .conversations_db
        .list_checkpoints(10_000)
        .await?;
    Ok(all
        .into_iter()
        .filter(|c| c.session_id.as_deref() == Some(session_id))
        .collect())
}

/// A checkpoint id is a canonical lowercase hyphenated UUID, the form the server mints.
fn is_canonical_checkpoint_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id)
}

/// Scope of a snapshot call: the server-fixed workspace, its config id and the
/// database project. Caller arguments never choose these.
fn snapshot_scope(
    workspace: &WorkspaceContext,
    session_id: &str,
) -> Result<SnapshotScope, SnapshotError> {
    SnapshotScope::new(
        &workspace.workspace_id,
        &workspace.workspace.config().id,
        workspace.workspace.conversations_db.project_id(),
        session_id,
    )
}

/// The tool reply for a failed snapshot call. Every failure is a tool error, and
/// no inner text (in particular the store's) reaches the caller.
fn snapshot_error_reply(
    error: SnapshotError,
    session_id: &str,
    checkpoint_id: &str,
) -> anyhow::Result<Value> {
    let text = match error {
        SnapshotError::InvalidScope | SnapshotError::ScopeMismatch => {
            "Error: context snapshots are unavailable for this workspace".to_string()
        }
        SnapshotError::Disabled => "Error: context snapshots are disabled".to_string(),
        SnapshotError::NotMember => format!(
            "Error: session {session_id} has no conversation thread in this workspace; nothing saved"
        ),
        SnapshotError::Empty => {
            format!("Error: session {session_id} has no messages; nothing saved")
        }
        SnapshotError::TooLarge => format!(
            "Error: session {session_id} transcript exceeds 65536 bytes; nothing saved"
        ),
        SnapshotError::SourceUnreadable => format!(
            "Error: session {session_id} messages could not be read; nothing saved"
        ),
        SnapshotError::NoSealKey => {
            "Error: no sealing key is configured; context snapshots require one".to_string()
        }
        SnapshotError::KeyUnavailable => {
            "Error: sealing key unavailable; nothing was read or stored".to_string()
        }
        SnapshotError::Missing => {
            format!("Error: no snapshot {checkpoint_id} for session {session_id}")
        }
        SnapshotError::Oversized
        | SnapshotError::Tampered
        | SnapshotError::ClearUnderSealPolicy => {
            format!("Error: snapshot {checkpoint_id} failed verification; nothing restored")
        }
        SnapshotError::WeakerThanPolicy | SnapshotError::TierMismatch => format!(
            "Error: snapshot {checkpoint_id} was sealed under a different key tier; re-save it"
        ),
        SnapshotError::Db(_) => {
            tracing::warn!("context snapshot store failed");
            format!("Error: context store unavailable for session {session_id}")
        }
    };
    super::server::mcp_text_result(text, true)
}

/// Save with snapshots enabled: a sealed transcript captured atomically with
/// its checkpoint row.
async fn save_snapshot(
    workspace: &WorkspaceContext,
    session_id: &str,
    name: Option<&str>,
) -> anyhow::Result<Value> {
    let scope = match snapshot_scope(workspace, session_id) {
        Ok(scope) => scope,
        Err(error) => return snapshot_error_reply(error, session_id, ""),
    };
    match workspace
        .workspace
        .conversations_db
        .create_checkpoint_with_snapshot(&scope, name)
        .await
    {
        Ok(saved) => super::server::mcp_text_result(
            format!(
                "Context saved for session {session_id}. Checkpoint ID: {}\nSnapshot tier: {}",
                saved.checkpoint_id,
                saved.tier.as_str()
            ),
            false,
        ),
        Err(error) => snapshot_error_reply(error, session_id, ""),
    }
}

/// Restore by checkpoint id: the transcript as it was saved, clipped to the
/// depth budget. Never reads the live thread, memory or orchestrator.
async fn restore_snapshot(
    workspace: &WorkspaceContext,
    session_id: &str,
    depth: &str,
    token_budget: usize,
    checkpoint_id: &str,
) -> anyhow::Result<Value> {
    let scope = match snapshot_scope(workspace, session_id) {
        Ok(scope) => scope,
        Err(error) => return snapshot_error_reply(error, session_id, checkpoint_id),
    };
    let loaded = match workspace
        .workspace
        .conversations_db
        .load_checkpoint_snapshot(&scope, checkpoint_id)
        .await
    {
        Ok(loaded) => loaded,
        Err(error) => return snapshot_error_reply(error, session_id, checkpoint_id),
    };
    let checkpoints = match session_checkpoints(workspace, session_id).await {
        Ok(checkpoints) => checkpoints,
        Err(_) => {
            return super::server::mcp_text_result(
                format!("Error: context store unavailable for session {session_id}"),
                true,
            )
        }
    };

    // Budget: 4 characters per token, the estimator's own ratio.
    let max_chars = token_budget * 4;
    let original_tokens = crate::context::estimate_tokens(&loaded.body);
    let context: String = loaded.body.chars().take(max_chars).collect();
    let truncated = loaded.body.chars().count() > max_chars;
    let optimized_tokens = crate::context::estimate_tokens(&context);
    let savings_percentage = if original_tokens > 0 {
        (original_tokens as f32 - optimized_tokens as f32) / original_tokens as f32 * 100.0
    } else {
        0.0
    };

    let result = json!({
        "status": "ok",
        "session_id": session_id,
        "depth": depth,
        "context": context,
        "checkpoints": checkpoints
            .iter()
            .take(20)
            .map(|c| json!({
                "id": c.id,
                "name": c.name,
                "created_at": c.created_at.to_string(),
            }))
            .collect::<Vec<_>>(),
        "token_usage": {
            "original": original_tokens,
            "optimized": optimized_tokens,
            "savings_percentage": format!("{:.1}%", savings_percentage)
        },
        "source": "snapshot",
        "checkpoint_id": checkpoint_id,
        "snapshot_tier": loaded.tier.as_str(),
        "truncated": truncated,
    });
    super::server::mcp_text_result(serde_json::to_string_pretty(&result)?, false)
}

/// Tool error for a rejected argument.
fn invalid_argument(message: impl std::fmt::Display) -> anyhow::Result<Value> {
    super::server::mcp_text_result(format!("Error: invalid argument: {message}"), true)
}

/// A required, non-blank string argument.
fn required_text<'a>(arguments: &'a Value, key: &str) -> Result<&'a str, String> {
    match arguments.get(key).and_then(Value::as_str) {
        Some(value) if !value.trim().is_empty() => Ok(value),
        _ => Err(format!("{key} must be a non-empty string")),
    }
}

/// An optional positive integer argument; absent or null yields `None`.
fn optional_positive_int(arguments: &Value, key: &str) -> Result<Option<u64>, String> {
    match arguments.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => match value.as_u64() {
            Some(n) if n > 0 => Ok(Some(n)),
            _ => Err(format!("{key} must be a positive integer")),
        },
    }
}

/// Canonical repository root: no `..` segments, must be an existing directory
/// contained within the workspace's allowed project roots.
fn resolve_repo_root(
    workspace: &WorkspaceContext,
    repo_path: &str,
) -> Result<std::path::PathBuf, String> {
    if Path::new(repo_path)
        .components()
        .any(|c| c == std::path::Component::ParentDir)
    {
        return Err("repo_path must not contain '..' segments".to_string());
    }
    let canon = match std::fs::canonicalize(repo_path) {
        Ok(path) if path.is_dir() => path,
        Ok(_) => return Err("repo_path must be a directory".to_string()),
        Err(e) => return Err(format!("repo_path cannot be resolved: {e}")),
    };
    let allowed_roots = super::tools_core::allowed_project_roots(workspace);
    #[cfg(test)]
    let mut allowed_roots = allowed_roots;
    #[cfg(test)]
    if let Ok(tmp) = std::env::temp_dir().canonicalize() {
        allowed_roots.push(tmp);
    }
    #[cfg(test)]
    if let Ok(cwd) = std::env::current_dir().and_then(|d| d.canonicalize()) {
        allowed_roots.push(cwd);
    }
    if !allowed_roots.iter().any(|root| canon.starts_with(root)) {
        return Err(format!(
            "repo_path outside allowed project roots rejected: {repo_path}"
        ));
    }
    Ok(canon)
}

/// Build an invoked/completed ack event from MCP arguments (opaque ids only).
fn build_ack_event(arguments: &Value) -> Result<UsageEvent, String> {
    use sha2::Digest;
    let text = |key: &str| {
        arguments
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::to_string)
    };
    let stage = match text("stage").as_deref() {
        Some("invoked") => SkillStage::Invoked,
        Some("completed") => SkillStage::Completed,
        _ => return Err("'stage' must be 'invoked' or 'completed'".to_string()),
    };
    let Some(skill_name) = text("skill_name") else {
        return Err("'skill_name' is required, with 'task_id' or 'dispatch_id'".to_string());
    };
    // D12: opaque, bounded identifiers only; no free text reaches the telemetry DB.
    let opaque = |v: &str, max: usize| {
        !v.is_empty()
            && v.len() <= max
            && v.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.:/".contains(c))
    };
    if !opaque(&skill_name, 128) {
        return Err("'skill_name' must be an opaque id ([A-Za-z0-9-_.:/], max 128)".to_string());
    }
    // The key names the delivery: a dispatch id (the stored row decides the
    // workspace later) or the legacy opaque task id.
    let key = match (arguments.get("dispatch_id"), text("task_id")) {
        (Some(Value::String(id)), None) => {
            if !is_dispatch_id(id) {
                return Err(
                    "'dispatch_id' must be a dispatch id returned by xavier_dispatch_skill"
                        .to_string(),
                );
            }
            id.clone()
        }
        (Some(_), Some(_)) => {
            return Err("pass either 'dispatch_id' or 'task_id', not both".to_string())
        }
        (Some(_), None) => return Err("'dispatch_id' must be a string".to_string()),
        (None, Some(task_id)) => {
            if !opaque(&task_id, 128) {
                return Err(
                    "'task_id' must be an opaque id ([A-Za-z0-9-_.:/], max 128)".to_string()
                );
            }
            task_id
        }
        (None, None) => return Err("'task_id' or 'dispatch_id' is required".to_string()),
    };
    if let Some(outcome) = text("outcome") {
        if !(1..=32).contains(&outcome.len())
            || !outcome.chars().all(|c| c.is_ascii_lowercase() || c == '_')
        {
            return Err("'outcome' must be a short label ([a-z_], max 32)".to_string());
        }
    }
    let event_id = crate::crypto::hex_encode(sha2::Sha256::digest(
        format!("{key}:{skill_name}:{}", stage.as_str()).as_bytes(),
    ));
    let mut event = UsageEvent::new(
        event_id,
        text("project").unwrap_or_else(|| "default".to_string()),
        key,
        text("tool").unwrap_or_else(|| "mcp-harness".to_string()),
        skill_name,
        stage,
    );
    if let Some(outcome) = text("outcome") {
        event.outcome = outcome;
    }
    Ok(event)
}

/// A dispatch id is a canonical lowercase UUID v4, the form the dispatcher mints.
fn is_dispatch_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|uuid| {
        uuid.to_string() == id && uuid.get_version() == Some(uuid::Version::Random)
    })
}

/// Why an acknowledgment was not recorded: the caller's input was refused, or
/// the telemetry store failed.
#[derive(Debug)]
pub(crate) enum AckError {
    Rejected(String),
    Storage(String),
}

/// Validate and record one acknowledgment (MCP `xavier_skill_ack` and
/// `POST /api/skill/ack` both use this). A `dispatch_id` goes through the
/// stored Delivered row; a legacy `task_id` goes through the unchanged path.
pub(crate) fn record_skill_ack(
    db: &Path,
    arguments: &Value,
) -> Result<crate::context::skill_controller::telemetry::Outcome, AckError> {
    use crate::context::skill_dispatcher::{record_ack, record_dispatch_ack, SkillUsageError};
    let event = build_ack_event(arguments).map_err(AckError::Rejected)?;
    let classify = |error: SkillUsageError| match error {
        SkillUsageError::Telemetry(_) | SkillUsageError::Database(_) => {
            AckError::Storage(error.to_string())
        }
        other => AckError::Rejected(other.to_string()),
    };
    if arguments.get("dispatch_id").is_some() {
        let project = arguments.get("project").and_then(Value::as_str);
        return record_dispatch_ack(db, &event, project).map_err(classify);
    }
    if let Some(parent) = db.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    record_ack(db, &event).map_err(classify)
}

/// Handle context tool.
pub async fn handle_context_tool(
    state: AppState,
    workspace: WorkspaceContext,
    name: &str,
    arguments: Value,
) -> anyhow::Result<Value> {
    match name {
        "xavier_context_save" => {
            let session_id = match required_text(&arguments, "session_id") {
                Ok(session_id) => session_id,
                Err(message) => return invalid_argument(message),
            };
            if let Err(message) = validate_session_id(session_id) {
                return invalid_argument(message);
            }
            let name = arguments.get("name").and_then(|v| v.as_str());
            if name.is_some_and(|n| n.chars().count() > 200) {
                return invalid_argument("name must be at most 200 chars");
            }
            if context_snapshots_enabled() {
                return save_snapshot(&workspace, session_id, name).await;
            }

            let checkpoint = workspace
                .workspace
                .conversations_db
                .create_checkpoint(
                    Some(&workspace.workspace_id),
                    Some(session_id),
                    None,
                    name,
                    Some("context_save"),
                )
                .await?;

            super::server::mcp_text_result(
                format!(
                    "Context saved for session {}. Checkpoint ID: {}",
                    session_id, checkpoint.id
                ),
                false,
            )
        }
        "xavier_context_restore" => {
            let session_id = match required_text(&arguments, "session_id") {
                Ok(session_id) => session_id,
                Err(message) => return invalid_argument(message),
            };
            if let Err(message) = validate_session_id(session_id) {
                return invalid_argument(message);
            }
            let depth = match arguments.get("depth") {
                None | Some(Value::Null) => "medium",
                Some(value) => match value.as_str() {
                    Some(depth @ ("shallow" | "medium" | "deep")) => depth,
                    _ => return invalid_argument("depth must be one of shallow, medium, deep"),
                },
            };

            let (level, token_budget) = match depth {
                "shallow" => (ContextLevel::Minimal, 150),
                "deep" => (ContextLevel::Maximum, 2400),
                _ => (ContextLevel::Medium, 800),
            };

            // checkpoint_id: null counts as absent. A present id is served from
            // the sealed snapshot only, and is refused while snapshots are off.
            let checkpoint_id = match arguments.get("checkpoint_id") {
                None | Some(Value::Null) => None,
                Some(Value::String(id)) if is_canonical_checkpoint_id(id) => Some(id.as_str()),
                Some(_) => {
                    return invalid_argument("checkpoint_id must be a canonical lowercase UUID")
                }
            };
            if let Some(checkpoint_id) = checkpoint_id {
                if !context_snapshots_enabled() {
                    return super::server::mcp_text_result(
                        "Error: context snapshots are disabled".to_string(),
                        true,
                    );
                }
                return restore_snapshot(
                    &workspace,
                    session_id,
                    depth,
                    token_budget,
                    checkpoint_id,
                )
                .await;
            }

            // Cheap, bounded existence check first: unknown sessions must not
            // reach the expensive fallback below.
            match tokio::time::timeout(
                SESSION_LOOKUP_TIMEOUT,
                workspace.workspace.session_has_context(session_id),
            )
            .await
            {
                Ok(Ok(true)) => {}
                Ok(Ok(false)) => {
                    return super::server::mcp_text_result(
                        format!("no saved context for session {}", session_id),
                        true,
                    );
                }
                Ok(Err(e)) => {
                    return super::server::mcp_text_result(
                        format!("Error: context store unavailable for session {session_id}: {e}"),
                        true,
                    );
                }
                Err(_) => {
                    return super::server::mcp_text_result(
                        format!(
                            "Error: session lookup for {session_id} timed out after {}s",
                            SESSION_LOOKUP_TIMEOUT.as_secs()
                        ),
                        true,
                    );
                }
            }

            // Fetch session history
            let messages = match workspace
                .workspace
                .conversations_db
                .get_thread_messages(session_id)
                .await
            {
                Ok(messages) => messages,
                Err(e) => {
                    return super::server::mcp_text_result(
                        format!("Error: context store unavailable for session {session_id}: {e}"),
                        true,
                    );
                }
            };

            let own_ids: std::collections::HashSet<String> =
                messages.iter().map(|m| m.id.clone()).collect();
            let has_messages = !messages.is_empty();
            let checkpoints = match session_checkpoints(&workspace, session_id).await {
                Ok(c) => c,
                Err(e) => {
                    return super::server::mcp_text_result(
                        format!("Error: context store unavailable for session {session_id}: {e}"),
                        true,
                    );
                }
            };

            let original_token_count: usize = messages
                .iter()
                .map(|m| {
                    let tokens = m.tokens.unwrap_or(0) as usize;
                    if tokens > 0 {
                        tokens
                    } else {
                        crate::context::estimate_tokens(&m.content)
                    }
                })
                .sum();

            let context_docs: Vec<ContextDocument> = messages
                .into_iter()
                .map(|m| {
                    let token_count = m.tokens.unwrap_or(0) as usize;
                    let token_count = if token_count > 0 {
                        token_count
                    } else {
                        crate::context::estimate_tokens(&m.content)
                    };
                    ContextDocument::new(m.id, session_id, m.role, m.content)
                        .with_token_count(token_count)
                        .with_created_at(m.created_at)
                })
                .collect();

            // Use Orchestrator
            let mut budget_config = ContextBudgetConfig::default();
            match level {
                ContextLevel::Minimal => {
                    budget_config.session_start_min_tokens = token_budget;
                    budget_config.session_start_min_docs = 2;
                }
                ContextLevel::Medium => {
                    budget_config.session_start_med_tokens = token_budget;
                    budget_config.session_start_med_docs = 5;
                }
                ContextLevel::Maximum => {
                    budget_config.session_start_max_tokens = token_budget;
                    budget_config.session_start_max_docs = 10;
                }
            }

            let orchestrator = Orchestrator::with_budgets(budget_config).with_memory(
                Arc::clone(&workspace.workspace.memory),
                Some(Arc::clone(&workspace.workspace.belief_graph)),
            );

            let plan = orchestrator
                .session_start(session_id, "restore context", &context_docs)
                .await;
            let mut selected_docs = orchestrator.execute(&plan, &context_docs, session_id).await;
            // Only the session's own messages count as its history.
            selected_docs.retain(|d| own_ids.contains(&d.id));

            // Build optimized context
            let builder_config = ContextBuilderConfig::default();
            let builder = ContextBuilder::new(builder_config);
            let mut context_string = builder.build(level, &selected_docs, &[], &[]);
            if !has_messages {
                context_string
                    .push_str("# Recent Messages\n(no messages recorded for this session)\n");
            }

            // Use unified honest estimator
            let optimized_token_count = crate::context::estimate_tokens(&context_string);

            let savings_percentage = if original_token_count > 0 {
                (original_token_count as f32 - optimized_token_count as f32)
                    / original_token_count as f32
                    * 100.0
            } else {
                0.0
            };

            TRACKER
                .track(
                    session_id.to_string(),
                    original_token_count,
                    optimized_token_count,
                    0.01,
                )
                .await;

            let result = json!({
                "status": "ok",
                "session_id": session_id,
                "depth": depth,
                "context": context_string,
                "checkpoints": checkpoints
                    .iter()
                    .take(20)
                    .map(|c| json!({
                        "id": c.id,
                        "name": c.name,
                        "created_at": c.created_at.to_string(),
                    }))
                    .collect::<Vec<_>>(),
                "token_usage": {
                    "original": original_token_count,
                    "optimized": optimized_token_count,
                    "savings_percentage": format!("{:.1}%", savings_percentage)
                }
            });

            super::server::mcp_text_result(serde_json::to_string_pretty(&result)?, false)
        }
        "xavier_context_search" => {
            let query = match arguments.get("query") {
                Some(Value::String(q)) => q.as_str(),
                Some(_) => {
                    return Err(anyhow::Error::new(McpToolError::validation(
                        "query must be a string",
                    )))
                }
                None => "",
            };
            let session_id = match arguments.get("session_id") {
                None | Some(Value::Null) => None,
                Some(Value::String(sid)) => Some(sid.as_str()),
                Some(_) => return invalid_argument("session_id must be a string"),
            };
            let limit = match optional_positive_int(&arguments, "limit") {
                Ok(limit) => limit.unwrap_or(CONTEXT_SEARCH_DEFAULT_LIMIT),
                Err(message) => return invalid_argument(message),
            };
            if limit > CONTEXT_SEARCH_MAX_LIMIT {
                return invalid_argument(format!(
                    "limit must be between 1 and {CONTEXT_SEARCH_MAX_LIMIT}"
                ));
            }

            let filters = session_id.map(|sid| MemoryQueryFilters {
                session_id: Some(sid.to_string()),
                ..Default::default()
            });

            let results = workspace
                .workspace
                .memory
                .search_filtered(query, limit as usize, filters.as_ref())
                .await?;

            let needle = query.trim().to_lowercase();
            let checkpoint_hits: Vec<_> = if needle.is_empty() {
                Vec::new()
            } else {
                workspace
                    .workspace
                    .conversations_db
                    .list_checkpoints(10_000)
                    .await?
                    .into_iter()
                    .filter(|c| session_id.is_none_or(|sid| c.session_id.as_deref() == Some(sid)))
                    .filter(|c| {
                        c.id.to_lowercase().contains(&needle)
                            || c.name
                                .as_deref()
                                .is_some_and(|n| n.to_lowercase().contains(&needle))
                    })
                    .take(limit as usize)
                    .collect()
            };

            let structured_checkpoints: Vec<Value> = checkpoint_hits
                .iter()
                .map(|c| {
                    json!({
                        "id": c.id,
                        "name": c.name,
                        "session_id": c.session_id,
                        "created_at": c.created_at,
                    })
                })
                .collect();

            let mut structured_results = Vec::with_capacity(results.len());
            let mut output = String::new();
            for c in &checkpoint_hits {
                output.push_str(&format!(
                    "--- Checkpoint ---\nID: {}\nName: {}\nSession: {}\nCreated: {}\n\n",
                    c.id,
                    c.name.as_deref().unwrap_or(""),
                    c.session_id.as_deref().unwrap_or(""),
                    c.created_at
                ));
            }
            for (i, doc) in results.iter().enumerate() {
                let snippet = if doc.content.len() > 200 {
                    format!(
                        "{}...",
                        crate::memory::snippet::clip_chars(&doc.content, 200)
                    )
                } else {
                    doc.content.clone()
                };
                let redacted_meta = super::metadata_redact::public_metadata(&doc.metadata);
                let meta_preview = match &redacted_meta {
                    Value::Object(m) => {
                        let entries: Vec<String> = m
                            .iter()
                            .take(4)
                            .map(|(k, v)| format!("{}: {}", k, v))
                            .collect();
                        entries.join(", ")
                    }
                    _ => String::new(),
                };
                structured_results.push(json!({
                    "id": doc.id.clone().unwrap_or_default(),
                    "path": doc.path,
                    "content": doc.content,
                    "snippet": snippet,
                    "score": doc.score,
                    "metadata": redacted_meta,
                }));
                output.push_str(&format!(
                    "--- Result {} ---\nPath: {}\nMetadata: {}\nSnippet: {}\n\n",
                    i + 1,
                    doc.path,
                    meta_preview,
                    snippet
                ));
            }

            if output.is_empty() {
                output = format!("No context found for query: {}", query);
            }

            let structured = json!({
                "query": query,
                "limit": limit,
                "count": structured_results.len(),
                "results": structured_results,
                "checkpoints": structured_checkpoints,
            });
            Ok(serde_json::to_value(MCPToolResult {
                content: vec![MCPContent::Text(MCPTextContent {
                    content_type: "text".to_string(),
                    text: output,
                })],
                structured_content: Some(structured),
                is_error: Some(false),
            })?)
        }
        "xavier_token_savings" => {
            let stats = TRACKER.get_stats().await;
            let search_stats = crate::observability::token_accounting::SEARCH_STATS.snapshot();
            let combined = json!({
                "execution_and_restore": stats,
                "search_progressive_disclosure": search_stats,
            });
            super::server::mcp_text_result(serde_json::to_string_pretty(&combined)?, false)
        }
        "xavier_run_command" => {
            let command = arguments
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let cwd = arguments.get("cwd").and_then(|v| v.as_str());
            let session_id = arguments.get("session_id").and_then(|v| v.as_str());

            if command.is_empty() {
                return super::server::mcp_text_result(
                    "Error: 'command' argument cannot be empty",
                    true,
                );
            }

            // Fail-closed cwd validation: a caller-controlled working
            // directory must exist and be a real directory (symlinks
            // resolved). Rejects traversal into non-directories instead of
            // silently falling back to the server cwd.
            let cwd_canonical: Option<String> = match cwd {
                Some(dir) => match std::fs::canonicalize(dir) {
                    Ok(p) if p.is_dir() => Some(p.to_string_lossy().into_owned()),
                    _ => {
                        return super::server::mcp_text_result(
                            "Error: 'cwd' must be an existing directory",
                            true,
                        );
                    }
                },
                None => None,
            };

            let result = crate::kernel::runner::execute_rtk_command_bounded(
                command,
                cwd_canonical.as_deref(),
                session_id,
            )
            .await?;
            let json_res = serde_json::to_string_pretty(&result)?;
            super::server::mcp_text_result(json_res, result.exit_code != 0)
        }
        "xavier_issue_context_package" => {
            let issue_id = match arguments.get("issue_id") {
                Some(Value::String(id)) => id.as_str(),
                Some(_) => {
                    return Err(anyhow::Error::new(McpToolError::validation(
                        "issue_id must be a string",
                    )))
                }
                None => "",
            };
            let title = match required_text(&arguments, "title") {
                Ok(title) => title,
                Err(message) => return invalid_argument(message),
            };
            let Some(body) = arguments.get("body").and_then(Value::as_str) else {
                return invalid_argument("body must be a string");
            };
            let repo = arguments
                .get("repo")
                .and_then(|v| v.as_str())
                .unwrap_or("owner/repo");
            let repo_path_str = arguments
                .get("repo_path")
                .and_then(|v| v.as_str())
                .unwrap_or(".");

            let repo_root = match resolve_repo_root(&workspace, repo_path_str) {
                Ok(root) => root,
                Err(message) => return invalid_argument(message),
            };
            let repo_root = repo_root.as_path();
            let snapshot_manager = SnapshotManager::new(repo_root);

            let package = assemble_package(
                issue_id,
                title,
                repo,
                body,
                &state.code_db,
                &snapshot_manager,
                repo_root,
            )?;

            super::server::mcp_text_result(serde_json::to_string_pretty(&package)?, false)
        }
        "xavier_dispatch_skill" => {
            use crate::context::skill_dispatcher::{SkillDispatchRequest, SkillDispatcher};

            let task = arguments.get("task").and_then(|v| v.as_str()).unwrap_or("");
            if task.is_empty() {
                return super::server::mcp_text_result(
                    serde_json::to_string(&json!({
                        "ok": false,
                        "error": "'task' argument cannot be empty",
                    }))?,
                    true,
                );
            }
            let max_tokens = match optional_positive_int(&arguments, "max_tokens") {
                Ok(max_tokens) => max_tokens.map_or(4000, |v| v as usize),
                Err(message) => return invalid_argument(message),
            };
            let project = arguments
                .get("project")
                .and_then(|v| v.as_str())
                .map(str::to_string);

            let registry = build_skill_registry(Path::new(&workspace.workspace_id)).await;
            let memory = workspace.workspace.memory.clone();
            let dispatcher = SkillDispatcher::new(registry, Some(memory))
                .with_clearance(super::tools_memory::caller_clearance())
                .with_telemetry_db(crate::api::skills::skill_usage_db_path());
            match dispatcher
                .dispatch(&SkillDispatchRequest {
                    task: task.to_string(),
                    model_hint: None,
                    max_tokens: Some(max_tokens),
                    project,
                })
                .await
            {
                Ok(result) => {
                    let mut payload = json!({
                        "ok": true,
                        "skill_name": result.skill_name,
                        "skill_description": result.skill_description,
                        "confidence": result.confidence,
                        "context_pack": {
                            "system_instructions": result.context_pack.system_instructions,
                            "composition": result.context_pack.composition,
                            "relevant_memories": result.context_pack.relevant_memories,
                            "prior_decisions": result.context_pack.prior_decisions,
                            "total_tokens": result.context_pack.total_tokens,
                        },
                        "estimated_savings_pct": result.estimated_savings_pct,
                        "hidden_by_clearance": result.hidden_by_clearance,
                    });
                    // Present only when the Delivered row was stored (see the dispatcher).
                    if let Some(id) = &result.dispatch_id {
                        payload["dispatch_id"] = json!(id);
                    }
                    super::server::mcp_text_result(serde_json::to_string_pretty(&payload)?, false)
                }
                // Fail-open: empty-skill verdict, never a throw across MCP.
                Err(e) => super::server::mcp_text_result(
                    serde_json::to_string(&json!({
                        "ok": false,
                        "skill_name": "_none",
                        "confidence": 0.0,
                        "error": format!("{e}"),
                    }))?,
                    true,
                ),
            }
        }
        "xavier_skill_usage" => {
            let workspace = match arguments.get("workspace") {
                None | Some(Value::Null) => None,
                Some(Value::String(workspace)) => Some(workspace.clone()),
                Some(_) => return invalid_argument("'workspace' must be a string"),
            };
            let summary = tokio::task::spawn_blocking(move || {
                crate::api::skills::usage_summary_for(
                    &crate::api::skills::skill_usage_db_path(),
                    workspace.as_deref(),
                )
            })
            .await?;
            match summary {
                Ok(summary) => {
                    super::server::mcp_text_result(serde_json::to_string_pretty(&summary)?, false)
                }
                Err(error) => super::server::mcp_text_result(
                    serde_json::to_string(&json!({"error": error}))?,
                    true,
                ),
            }
        }
        "xavier_skill_ack" => {
            let outcome = tokio::task::spawn_blocking(move || {
                record_skill_ack(&crate::api::skills::skill_usage_db_path(), &arguments)
            })
            .await?;
            match outcome {
                Ok(outcome) => super::server::mcp_text_result(
                    serde_json::to_string(
                        &json!({"ok": true, "recorded": outcome.applied, "affected": outcome.affected}),
                    )?,
                    false,
                ),
                Err(AckError::Rejected(error) | AckError::Storage(error)) => {
                    super::server::mcp_text_result(
                        serde_json::to_string(&json!({"ok": false, "error": error}))?,
                        true,
                    )
                }
            }
        }
        "xavier_skill_list" => {
            let registry = build_skill_registry(Path::new(&workspace.workspace_id)).await;
            let (visible, _) = crate::security::clearance::split_by_clearance(
                super::tools_memory::caller_clearance(),
                registry.list(),
                |name| registry.clearance_of(name),
            );
            let skills: Vec<Value> = visible
                .into_iter()
                .filter_map(|name| {
                    registry.get(name).map(|s| {
                        json!({
                            "name": s.name,
                            "description": s.description,
                            "domains": s.domains,
                            "token_cost": s.token_cost,
                        })
                    })
                })
                .collect();
            let mut payload = json!({
                "ok": true,
                "count": skills.len(),
                "skills": skills,
            });
            if payload["count"] == 0 {
                payload["hint"] = crate::context::skill_registry::NO_SKILLS_HINT.into();
            }
            super::server::mcp_text_result(serde_json::to_string_pretty(&payload)?, false)
        }
        _ => Err(anyhow::anyhow!("Unknown context tool: {}", name)),
    }
}

#[cfg(test)]
mod tests {
    use super::handle_context_tool;
    use crate::workspace::WorkspaceContext;
    use axum::response::IntoResponse;
    use serde_json::{json, Value};
    use std::path::Path;
    use tokio::sync::MutexGuard;

    /// Points `HOME` at a throwaway directory and clears `XAVIER_SKILL_STORE`
    /// so only the test fixture is scanned, and restores both previous values
    /// on drop so a failing assertion cannot leak overrides into sibling tests.
    struct IsolatedHome {
        _lock: MutexGuard<'static, ()>,
        _home: tempfile::TempDir,
        previous_home: Option<std::ffi::OsString>,
        previous_store: Option<std::ffi::OsString>,
    }

    impl IsolatedHome {
        async fn acquire() -> Self {
            let lock = crate::context::skill_registry::env_lock().lock().await;
            let home = tempfile::tempdir().expect("temp HOME");
            let previous_home = std::env::var_os("HOME");
            let previous_store = std::env::var_os("XAVIER_SKILL_STORE");
            std::env::set_var("HOME", home.path());
            std::env::remove_var("XAVIER_SKILL_STORE");
            Self {
                _lock: lock,
                _home: home,
                previous_home,
                previous_store,
            }
        }
    }

    impl Drop for IsolatedHome {
        fn drop(&mut self) {
            match self.previous_home.take() {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
            match self.previous_store.take() {
                Some(value) => std::env::set_var("XAVIER_SKILL_STORE", value),
                None => std::env::remove_var("XAVIER_SKILL_STORE"),
            }
        }
    }

    /// Write a fixture skill in real store shape: `<root>/skills/<name>/SKILL.md`.
    fn write_fixture_skill(root: &Path, name: &str, description: &str) {
        let dir = root.join("skills").join(name);
        std::fs::create_dir_all(&dir).expect("fixture skill dir");
        std::fs::write(
            dir.join("SKILL.md"),
            format!(
                "---\nname: {name}\ndescription: \"{description}\"\nvisibility: public\n---\n\n# {name}\n\nFixture body.\n"
            ),
        )
        .expect("fixture SKILL.md");
    }

    fn mcp_payload(out: &Value) -> Value {
        let text = out["content"][0]["text"]
            .as_str()
            .expect("mcp text content");
        serde_json::from_str(text).expect("tool payload is JSON")
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn skill_usage_cli_rest_mcp_agree() {
        crate::isolate_test_process!();
        let _home = IsolatedHome::acquire().await;
        let temp = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("XAVIER_DATA_DIR");
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(value) => std::env::set_var("XAVIER_DATA_DIR", value),
                    None => std::env::remove_var("XAVIER_DATA_DIR"),
                }
            }
        }
        let _restore = Restore(previous);
        std::env::set_var("XAVIER_DATA_DIR", temp.path());
        let db = crate::api::skills::skill_usage_db_path();
        crate::api::skills::seed_usage_fixture(&db);
        let cli = crate::api::skills::usage_summary_blocking(&db).unwrap();
        let response = crate::api::skills::skill_usage().await;
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        let rest: Value = serde_json::from_slice(&body).unwrap();
        let (state, workspace) = crate::server::mcp::tests::test_state().await;
        let claims = crate::security::auth::Claims::new(
            "fixture-reader".into(),
            "fixture@example.invalid".into(),
            crate::security::auth::UserRole::Readonly,
            jiff::Span::new().hours(1),
        );
        let listing = super::super::session::dispatch_mcp_value(
            state.clone(),
            workspace.clone(),
            Some(&claims),
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(listing.get("error").is_none());
        let tool = listing["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "xavier_skill_usage")
            .unwrap();
        assert_eq!(
            tool["inputSchema"]["properties"]["workspace"]["type"], "string",
            "the usage filter is optional and declared"
        );
        assert_eq!(tool["inputSchema"]["required"], Value::Null);
        let response = super::super::session::dispatch_mcp_value(
            state,
            workspace,
            Some(&claims),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {"name": "xavier_skill_usage", "arguments": {}}}),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(response.get("error").is_none(), "{response}");
        let output = &response["result"];
        assert_eq!(output["isError"], false);
        assert_eq!(cli, rest);
        assert_eq!(cli, mcp_payload(output));
    }

    /// Skill names of a listing payload, sorted.
    ///
    /// `SkillRegistry::list` walks a `HashMap`, so the per-instance order is not
    /// stable; both surfaces must agree on the same skills and the same count.
    fn sorted_skill_names(payload: &Value) -> Vec<String> {
        let mut names: Vec<String> = payload["skills"]
            .as_array()
            .expect("skills array")
            .iter()
            .filter_map(|skill| skill["name"].as_str().map(str::to_string))
            .collect();
        names.sort();
        names
    }

    async fn rest_skill_list(workspace: &WorkspaceContext) -> Value {
        let response =
            crate::api::skills::list_skills(axum::extract::Extension(workspace.clone()), None)
                .await
                .into_response();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("rest body");
        serde_json::from_slice(&body).expect("rest payload is JSON")
    }

    const CONFIDENTIAL_SKILL: &str = "confidential-mesh-design";
    const CONFIDENTIAL_DESCRIPTION: &str = "Confidential distributed mesh consensus architecture";
    const CONFIDENTIAL_TASK: &str = "distributed mesh consensus architecture";

    fn write_confidential_skill(root: &Path) {
        write_fixture_skill(root, CONFIDENTIAL_SKILL, CONFIDENTIAL_DESCRIPTION);
        let path = root
            .join("skills")
            .join(CONFIDENTIAL_SKILL)
            .join("SKILL.md");
        let bytes = std::fs::read_to_string(&path).expect("fixture bytes");
        std::fs::write(
            path,
            bytes.replace("visibility: public", "clearance: confidential"),
        )
        .expect("confidential fixture");
    }

    async fn skill_session_call(
        state: &crate::AppState,
        workspace: &WorkspaceContext,
        role: crate::security::auth::UserRole,
        name: &str,
        arguments: Value,
    ) -> Value {
        let claims = crate::security::auth::Claims::new(
            "skill-fixture".into(),
            "skill-fixture@example.invalid".into(),
            role,
            jiff::Span::new().minutes(5),
        );
        // HTTP establishes this identity before entering the JSON-RPC dispatcher.
        let output = super::super::tools_memory::with_mcp_caller(
            super::super::tools_memory::McpCaller {
                space: None,
                clearance: crate::security::clearance::role_clearance(role),
            },
            super::super::session::dispatch_mcp_value(
                state.clone(),
                workspace.clone(),
                Some(&claims),
                json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                    "params": {"name": name, "arguments": arguments}}),
            ),
        )
        .await
        .expect("session dispatch")
        .expect("session response");
        assert!(output.get("error").is_none(), "{output}");
        assert_eq!(output["result"]["isError"], false, "{output}");
        mcp_payload(&output["result"])
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn skill_clearance_mcp_session_list_filters_low_role() {
        crate::isolate_test_process!();
        use crate::security::auth::UserRole;

        let _home = IsolatedHome::acquire().await;
        let work = tempfile::tempdir().expect("workspace");
        write_confidential_skill(work.path());
        write_fixture_skill(work.path(), "public-reference", "Public fixture reference");
        let (state, mut workspace) = crate::server::mcp::tests::test_state().await;
        workspace.workspace_id = work.path().to_string_lossy().into_owned();

        let low = skill_session_call(
            &state,
            &workspace,
            UserRole::Readonly,
            "xavier_skill_list",
            json!({}),
        )
        .await;
        assert_eq!(sorted_skill_names(&low), vec!["public-reference"]);
        assert_eq!(low["count"], 1);
        assert!(!low.to_string().contains(CONFIDENTIAL_SKILL));
        assert!(!low.to_string().contains(CONFIDENTIAL_DESCRIPTION));
        for role in [UserRole::User, UserRole::Admin] {
            let allowed =
                skill_session_call(&state, &workspace, role, "xavier_skill_list", json!({})).await;
            assert_eq!(allowed["count"], 2);
            assert!(sorted_skill_names(&allowed).contains(&CONFIDENTIAL_SKILL.to_string()));
            assert!(allowed.to_string().contains(CONFIDENTIAL_DESCRIPTION));
        }
        let local = crate::server::mcp_stdio::dispatch_stdio_value(
            state,
            workspace,
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {"name": "xavier_skill_list", "arguments": {}}}),
        )
        .await
        .expect("local dispatch")
        .expect("local response");
        assert!(local.get("error").is_none(), "{local}");
        assert_eq!(mcp_payload(&local["result"])["count"], 2);
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn skill_clearance_mcp_session_dispatch_filters_low_role() {
        crate::isolate_test_process!();
        use crate::security::auth::UserRole;

        let _home = IsolatedHome::acquire().await;
        let work = tempfile::tempdir().expect("workspace");
        write_confidential_skill(work.path());
        let (state, mut workspace) = crate::server::mcp::tests::test_state().await;
        workspace.workspace_id = work.path().to_string_lossy().into_owned();
        let arguments = json!({"task": CONFIDENTIAL_TASK});
        let low = skill_session_call(
            &state,
            &workspace,
            UserRole::Readonly,
            "xavier_dispatch_skill",
            arguments.clone(),
        )
        .await;
        assert_eq!(low["skill_name"], "_none");
        assert_eq!(low["hidden_by_clearance"], 1);
        assert_eq!(low["context_pack"]["system_instructions"], "");
        assert_eq!(low["context_pack"]["composition"], "");
        assert!(!low.to_string().contains(CONFIDENTIAL_DESCRIPTION));
        for role in [UserRole::User, UserRole::Admin] {
            let allowed = skill_session_call(
                &state,
                &workspace,
                role,
                "xavier_dispatch_skill",
                arguments.clone(),
            )
            .await;
            assert_eq!(allowed["skill_name"], CONFIDENTIAL_SKILL);
            assert_eq!(allowed["hidden_by_clearance"], 0);
            assert!(!allowed["context_pack"]["system_instructions"]
                .as_str()
                .unwrap()
                .is_empty());
        }
        let local = crate::server::mcp_stdio::dispatch_stdio_value(
            state,
            workspace,
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {"name": "xavier_dispatch_skill", "arguments": arguments}}),
        )
        .await
        .expect("local dispatch")
        .expect("local response");
        assert!(local.get("error").is_none(), "{local}");
        assert_eq!(
            mcp_payload(&local["result"])["skill_name"],
            CONFIDENTIAL_SKILL
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn skill_clearance_mcp_missing_identity_defaults_unclassified() {
        crate::isolate_test_process!();

        let _home = IsolatedHome::acquire().await;
        let work = tempfile::tempdir().expect("workspace");
        write_confidential_skill(work.path());
        let (state, mut workspace) = crate::server::mcp::tests::test_state().await;
        workspace.workspace_id = work.path().to_string_lossy().into_owned();
        let listing = handle_context_tool(
            state.clone(),
            workspace.clone(),
            "xavier_skill_list",
            json!({}),
        )
        .await
        .expect("anonymous list");
        assert_eq!(mcp_payload(&listing)["count"], 0);
        let dispatch = handle_context_tool(
            state.clone(),
            workspace.clone(),
            "xavier_dispatch_skill",
            json!({"task": CONFIDENTIAL_TASK}),
        )
        .await
        .expect("anonymous dispatch");
        assert_eq!(mcp_payload(&dispatch)["skill_name"], "_none");
        assert_eq!(mcp_payload(&dispatch)["hidden_by_clearance"], 1);
        let anonymous = super::super::session::dispatch_mcp_value(
            state,
            workspace,
            None,
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {"name": "xavier_skill_list", "arguments": {}}}),
        )
        .await
        .expect("anonymous session")
        .expect("anonymous response");
        assert!(anonymous.get("error").is_some(), "{anonymous}");
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn empty_skill_list_explains_how_to_configure_the_store() {
        crate::isolate_test_process!();
        let _home = IsolatedHome::acquire().await;
        let work = tempfile::tempdir().expect("temp workspace");
        let (state, mut workspace) = crate::server::mcp::tests::test_state().await;
        workspace.workspace_id = work.path().to_string_lossy().into_owned();

        let rest = rest_skill_list(&workspace).await;
        let out = handle_context_tool(
            state.clone(),
            workspace.clone(),
            "xavier_skill_list",
            json!({}),
        )
        .await
        .expect("mcp skill list");
        for payload in [&rest, &mcp_payload(&out)] {
            assert_eq!(payload["count"], 0);
            assert!(payload["hint"]
                .as_str()
                .is_some_and(|hint| hint.contains("XAVIER_SKILL_STORE")));
        }

        write_fixture_skill(work.path(), "alpha", "Fixture skill for the hint test");
        assert!(rest_skill_list(&workspace).await.get("hint").is_none());
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_mcp_skill_list_matches_rest_on_same_fixture() {
        crate::isolate_test_process!();
        let _home = IsolatedHome::acquire().await;
        let work = tempfile::tempdir().expect("temp workspace");
        for (name, description) in [
            ("alpha", "First fixture skill for parity"),
            ("beta", "Second fixture skill for parity"),
            ("gamma", "Third fixture skill for parity"),
        ] {
            write_fixture_skill(work.path(), name, description);
        }

        let (state, mut workspace) = crate::server::mcp::tests::test_state().await;
        workspace.workspace_id = work.path().to_string_lossy().into_owned();

        let rest = rest_skill_list(&workspace).await;
        let out = handle_context_tool(state, workspace, "xavier_skill_list", json!({}))
            .await
            .expect("mcp skill list never throws");
        let mcp = mcp_payload(&out);

        assert_eq!(rest["ok"], true);
        assert_eq!(mcp["ok"], true);
        assert_eq!(mcp["count"], 3, "isolated fixture is the only skill source");
        assert_eq!(
            mcp["count"], rest["count"],
            "MCP and REST must report the same skill count"
        );
        // SkillRegistry::list order is unspecified, so parity is asserted on the sorted set.
        assert_eq!(
            sorted_skill_names(&mcp),
            sorted_skill_names(&rest),
            "MCP and REST must report the same skills in the same listing"
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_live_composition_hash_matches_composer_without_files() {
        crate::isolate_test_process!();
        use crate::context::skill_controller::composer::{
            self, CompositionInput, CompositionScope, Evidence, SkillEntry,
        };
        use crate::context::skill_registry::build_skill_registry;
        use sha2::{Digest, Sha256};
        use std::sync::Arc;

        let home = IsolatedHome::acquire().await;
        let work = tempfile::tempdir().expect("temp workspace");
        let previous_cwd = std::env::current_dir().expect("cwd");
        struct CwdGuard(std::path::PathBuf);
        impl Drop for CwdGuard {
            fn drop(&mut self) {
                std::env::set_current_dir(&self.0).expect("restore cwd");
            }
        }
        let _cwd = CwdGuard(previous_cwd);
        std::env::set_current_dir(work.path()).expect("fixture cwd");
        let task = "Design distributed mesh consensus protocols and architecture";
        write_fixture_skill(work.path(), "mesh-architect", task);
        let skill_path = work.path().join("skills/mesh-architect/SKILL.md");
        let skill_text = std::fs::read_to_string(&skill_path).expect("fixture bytes");
        std::fs::write(
            &skill_path,
            skill_text.replacen("---\n", "---\nvisibility: public\n", 1),
        )
        .expect("public fixture skill");
        let (state, mut workspace) = crate::server::mcp::tests::test_state().await;
        let document = crate::memory::qmd_memory::MemoryDocument {
            id: Some("m-live".to_string()),
            path: "sessions/m-live".to_string(),
            content: "distributed mesh consensus architecture evidence".to_string(),
            metadata: json!({"kind": "observation", "namespace": {"workspace_id": "ws-live"}}),
            ..Default::default()
        };
        let memory = Arc::new(crate::memory::qmd_memory::QmdMemory::new_with_workspace(
            Arc::new(tokio::sync::RwLock::new(vec![document])),
            "ws-live",
        ));
        let store = Arc::new(crate::memory::store::InMemoryMemoryStore::default());
        workspace.workspace = Arc::new(
            crate::workspace::WorkspaceState::new_minimal(
                "ws-live".to_string(),
                work.path().to_path_buf(),
                memory,
                store,
            )
            .await,
        );
        workspace.workspace_id = work.path().to_string_lossy().into_owned();
        let registry = build_skill_registry(work.path()).await;
        let skill = registry.get("mesh-architect").expect("fixture skill");
        let scope = CompositionScope::new("ws-live", None).expect("scope");
        let expected = composer::compose(
            &scope,
            &CompositionInput {
                task_id: composer::task_fingerprint("ws-live", task),
                task: task.to_string(),
                skills: vec![SkillEntry {
                    name: skill.name.clone(),
                    content_hash: skill.content_hash.clone(),
                }],
                evidence: vec![Evidence::new(
                    "m-live",
                    "ws-live",
                    "memory",
                    "distributed mesh consensus architecture evidence",
                )],
                memory_available: true,
                graph_revision: None,
            },
            4000,
        )
        .expect("composition");
        let output = handle_context_tool(
            state,
            workspace,
            "xavier_dispatch_skill",
            json!({"task": task}),
        )
        .await
        .expect("live dispatch");
        let payload = mcp_payload(&output);
        assert_eq!(payload["ok"], true);
        let live = payload["context_pack"]["composition"]
            .as_str()
            .expect("live composition");
        assert_eq!(
            Sha256::digest(live.as_bytes()),
            Sha256::digest(expected.markdown.as_bytes())
        );
        assert_eq!(live, expected.markdown);
        let file_content = tokio::task::spawn_blocking(move || {
            let published_root = tempfile::tempdir().expect("file delivery fixture");
            let journal_root = tempfile::tempdir().expect("journal fixture");
            let journal = crate::context::skill_controller::state::Journal::new(
                journal_root.path().to_path_buf(),
            )
            .expect("journal");
            let published = crate::context::skill_controller::lease::publish_task_skill(
                &journal,
                published_root.path(),
                "live-fixture",
                &expected.markdown,
            )
            .expect("file publication");
            std::fs::read(published.skill_path).expect("published bytes")
        })
        .await
        .expect("file fixture worker");
        assert_eq!(
            Sha256::digest(live.as_bytes()),
            Sha256::digest(&file_content)
        );
        for root in [work.path(), home._home.path()] {
            assert!(!root.join(".agents").exists());
            assert!(!root.join(".claude").exists());
        }
    }

    #[test]
    fn test_mcp_context_tools_own_no_registry_constructor() {
        crate::isolate_test_process!();
        let source = include_str!("tools_context.rs");
        let production = source
            .split("#[cfg(test)]\nmod tests")
            .next()
            .expect("split always yields a head");
        assert!(
            !production.contains("fn build_skill_registry"),
            "MCP must not re-declare a registry constructor; the shared one is the single site"
        );
        assert!(
            production.contains("skill_registry::build_skill_registry"),
            "MCP must build the registry through the shared constructor"
        );
    }

    fn tool_text(out: &Value) -> &str {
        out["content"][0]["text"]
            .as_str()
            .expect("mcp text content")
    }

    fn assert_tool_error(out: &Value, needle: &str) {
        assert_eq!(out["isError"], true, "{out}");
        assert!(tool_text(out).contains(needle), "{out}");
    }

    /// A workspace whose memory holds exactly `documents`.
    async fn workspace_with_documents(
        documents: Vec<crate::memory::qmd_memory::MemoryDocument>,
    ) -> (crate::AppState, WorkspaceContext, tempfile::TempDir) {
        use std::sync::Arc;
        let work = tempfile::tempdir().expect("workspace dir");
        let (state, mut workspace) = crate::server::mcp::tests::test_state().await;
        let project_id = format!("ws-context-{}", ulid::Ulid::new());
        let memory = Arc::new(crate::memory::qmd_memory::QmdMemory::new_with_workspace(
            Arc::new(tokio::sync::RwLock::new(documents)),
            &project_id,
        ));
        let store = Arc::new(crate::memory::store::InMemoryMemoryStore::default());
        let conversations_db = crate::codebase::conversations_db::ConversationsDb::open_at(
            &project_id,
            &work.path().join("conversations.db"),
        )
        .await
        .expect("fixture conversations database");
        let mut minimal = crate::workspace::WorkspaceState::new_minimal(
            project_id,
            work.path().to_path_buf(),
            memory,
            store,
        )
        .await;
        minimal.conversations_db = Arc::new(conversations_db);
        workspace.workspace = Arc::new(minimal);
        (state, workspace, work)
    }

    fn session_document(
        id: &str,
        session: &str,
        metadata: Value,
    ) -> crate::memory::qmd_memory::MemoryDocument {
        crate::memory::qmd_memory::MemoryDocument {
            id: Some(id.to_string()),
            path: format!("sessions/{session}/{id}"),
            content: format!("context window checkpoint notes {id}"),
            metadata,
            ..Default::default()
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn restore_unknown_session_fast_error() {
        crate::isolate_test_process!();
        let (state, workspace) = crate::server::mcp::tests::test_state().await;
        let started = std::time::Instant::now();
        let out = handle_context_tool(
            state.clone(),
            workspace,
            "xavier_context_restore",
            json!({"session_id": "never-saved-session"}),
        )
        .await
        .expect("unknown session is a tool error");
        assert_tool_error(&out, "no saved context for session never-saved-session");
        assert!(started.elapsed() < std::time::Duration::from_secs(10));

        // A conversation store that cannot serve queries is reported as a tool
        // error, not a protocol error.
        let (_, mut workspace, work) = workspace_with_documents(Vec::new()).await;
        let mut inner = crate::workspace::WorkspaceState::new_minimal(
            "ws-unavailable".to_string(),
            work.path().to_path_buf(),
            std::sync::Arc::clone(&workspace.workspace.memory),
            std::sync::Arc::new(crate::memory::store::InMemoryMemoryStore::default()),
        )
        .await;
        inner.conversations_db = std::sync::Arc::new(
            crate::codebase::conversations_db::ConversationsDb::open_disabled("unavailable")
                .expect("disabled handle"),
        );
        workspace.workspace = std::sync::Arc::new(inner);
        let out = handle_context_tool(
            state,
            workspace,
            "xavier_context_restore",
            json!({"session_id": "never-saved-session"}),
        )
        .await
        .expect("store failure is a tool error");
        assert_tool_error(&out, "context store unavailable");
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn restore_rejects_unknown_depth() {
        crate::isolate_test_process!();
        let (state, workspace) = crate::server::mcp::tests::test_state().await;
        for depth in [json!("extreme"), json!(3), json!("")] {
            let out = handle_context_tool(
                state.clone(),
                workspace.clone(),
                "xavier_context_restore",
                json!({"session_id": "any-session", "depth": depth}),
            )
            .await
            .expect("bad depth is a tool error");
            assert_tool_error(&out, "depth must be one of shallow, medium, deep");
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn save_rejects_empty_session_id() {
        crate::isolate_test_process!();
        let (state, workspace) = crate::server::mcp::tests::test_state().await;
        for arguments in [
            json!({}),
            json!({"session_id": ""}),
            json!({"session_id": "   "}),
            json!({"session_id": 42}),
        ] {
            let out = handle_context_tool(
                state.clone(),
                workspace.clone(),
                "xavier_context_save",
                arguments.clone(),
            )
            .await
            .expect("bad session_id is a tool error");
            assert_tool_error(&out, "session_id must be a non-empty string");
        }
        let out = handle_context_tool(
            state,
            workspace,
            "xavier_context_save",
            json!({"session_id": "valid-session"}),
        )
        .await
        .expect("valid save");
        assert_eq!(out["isError"], false, "{out}");
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn context_session_semantics_handler_level() {
        crate::isolate_test_process!();
        crate::codebase::connection_manager::ConnectionManager::global().shutdown();
        let (state, workspace, _work) = workspace_with_documents(Vec::new()).await;
        let call = |name: &'static str, args: Value| {
            let (s, w) = (state.clone(), workspace.clone());
            async move {
                handle_context_tool(s, w, name, args)
                    .await
                    .expect("tool result")
            }
        };
        for bad in ["../../x", "a..b", &"s".repeat(129), "bad id"] {
            let out = call("xavier_context_save", json!({"session_id": bad})).await;
            assert_tool_error(&out, "invalid argument");
            let out = call("xavier_context_restore", json!({"session_id": bad})).await;
            assert_tool_error(&out, "invalid argument");
        }
        let out = call(
            "xavier_context_save",
            json!({"session_id": "s1", "name": "n".repeat(201)}),
        )
        .await;
        assert_tool_error(&out, "name must be at most 200");

        for (sid, name) in [("sess-a", "first"), ("sess-b", "second")] {
            let out = call(
                "xavier_context_save",
                json!({"session_id": sid, "name": name}),
            )
            .await;
            assert_eq!(out["isError"], false, "{out}");
        }
        for (sid, mine, other) in [("sess-a", "first", "second"), ("sess-b", "second", "first")] {
            let out = call("xavier_context_restore", json!({"session_id": sid})).await;
            assert_eq!(out["isError"], false, "{out}");
            let payload: Value = serde_json::from_str(tool_text(&out)).expect("json");
            let cps = payload["checkpoints"].as_array().expect("checkpoints");
            assert_eq!(cps.len(), 1, "{payload}");
            assert_eq!(cps[0]["name"], mine);
            assert!(!payload.to_string().contains(other));
            assert!(payload["context"]
                .as_str()
                .unwrap()
                .contains("no messages recorded for this session"));
        }

        let out = call("xavier_context_search", json!({"query": "first"})).await;
        assert_eq!(out["isError"], false, "{out}");
        assert!(tool_text(&out).contains("Name: first"), "{out}");
        let out = call(
            "xavier_context_search",
            json!({"query": "first", "session_id": "sess-b"}),
        )
        .await;
        assert!(!tool_text(&out).contains("Name: first"), "{out}");
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn dispatch_rejects_bad_max_tokens() {
        crate::isolate_test_process!();
        let _home = IsolatedHome::acquire().await;
        let work = tempfile::tempdir().expect("workspace");
        let (state, mut workspace) = crate::server::mcp::tests::test_state().await;
        workspace.workspace_id = work.path().to_string_lossy().into_owned();
        for max_tokens in [json!(0), json!(-1), json!(1.5), json!("4000"), json!(true)] {
            let out = handle_context_tool(
                state.clone(),
                workspace.clone(),
                "xavier_dispatch_skill",
                json!({"task": "summarize notes", "max_tokens": max_tokens}),
            )
            .await
            .expect("bad max_tokens is a tool error");
            assert_tool_error(&out, "max_tokens must be a positive integer");
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn issue_context_rejects_bad_repo_path() {
        crate::isolate_test_process!();
        let (state, workspace) = crate::server::mcp::tests::test_state().await;
        let root = tempfile::tempdir().expect("repo root");
        let file = root.path().join("file.txt");
        std::fs::write(&file, "x").expect("fixture file");
        let base = json!({"issue_id": "1", "title": "Title", "body": "Body"});
        let with = |key: &str, value: Value| {
            let mut arguments = base.clone();
            arguments[key] = value;
            arguments
        };
        let cases = [
            (
                with(
                    "repo_path",
                    json!(format!("{}/sub/../..", root.path().display())),
                ),
                "repo_path must not contain '..' segments",
            ),
            (
                with("repo_path", json!(file.to_string_lossy())),
                "repo_path must be a directory",
            ),
            (
                with(
                    "repo_path",
                    json!(root.path().join("missing").to_string_lossy()),
                ),
                "repo_path cannot be resolved",
            ),
            (
                json!({"issue_id": "1", "body": "Body", "repo_path": root.path()}),
                "title must be a non-empty string",
            ),
            (
                json!({"issue_id": "1", "title": "Title", "repo_path": root.path()}),
                "body must be a string",
            ),
        ];
        for (arguments, needle) in cases {
            let out = handle_context_tool(
                state.clone(),
                workspace.clone(),
                "xavier_issue_context_package",
                arguments.clone(),
            )
            .await
            .unwrap_or_else(|e| panic!("{arguments} must be a tool error, got {e}"));
            assert_tool_error(&out, needle);
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn context_search_output_has_no_internal_metadata() {
        crate::isolate_test_process!();
        let (state, workspace, _work) = workspace_with_documents(vec![session_document(
            "doc-1",
            "s-1",
            json!({
                "content_iv": "iv-fixture-value",
                "encrypted_dek": "dek-fixture-value",
                "session_id": "s-1",
                "title": "checkpoint",
            }),
        )])
        .await;
        let out = handle_context_tool(
            state,
            workspace,
            "xavier_context_search",
            json!({"query": "checkpoint notes"}),
        )
        .await
        .expect("search");
        assert_eq!(out["isError"], false, "{out}");
        let text = tool_text(&out);
        assert!(text.contains("--- Result 1 ---"), "{text}");
        assert!(text.contains("title"), "{text}");
        for internal in [
            "content_iv",
            "encrypted_dek",
            "iv-fixture-value",
            "dek-fixture-value",
        ] {
            assert!(!text.contains(internal), "{internal} leaked: {text}");
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn context_search_rejects_non_string_session_id() {
        crate::isolate_test_process!();
        let (state, workspace, _work) = workspace_with_documents(vec![
            session_document("doc-a", "s-a", json!({"session_id": "s-a"})),
            session_document("doc-b", "s-b", json!({"session_id": "s-b"})),
        ])
        .await;
        for session_id in [json!(42), json!(["s-a"]), json!({"id": "s-a"})] {
            let out = handle_context_tool(
                state.clone(),
                workspace.clone(),
                "xavier_context_search",
                json!({"query": "checkpoint notes", "session_id": session_id}),
            )
            .await
            .expect("bad session_id is a tool error");
            assert_tool_error(&out, "session_id must be a string");
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn context_search_limit_bounds() {
        crate::isolate_test_process!();
        let documents = (0..3)
            .map(|i| session_document(&format!("doc-{i}"), "s-1", json!({"session_id": "s-1"})))
            .collect();
        let (state, workspace, _work) = workspace_with_documents(documents).await;
        for limit in [json!(0), json!(101), json!(-1), json!(2.5), json!("5")] {
            let out = handle_context_tool(
                state.clone(),
                workspace.clone(),
                "xavier_context_search",
                json!({"query": "checkpoint notes", "limit": limit}),
            )
            .await
            .expect("bad limit is a tool error");
            assert_eq!(out["isError"], true, "{limit}: {out}");
            assert!(tool_text(&out).contains("limit must be"), "{out}");
        }
        let out = handle_context_tool(
            state.clone(),
            workspace.clone(),
            "xavier_context_search",
            json!({"query": "checkpoint notes", "limit": 1}),
        )
        .await
        .expect("bounded search");
        assert_eq!(out["isError"], false, "{out}");
        assert!(tool_text(&out).contains("--- Result 1 ---"), "{out}");
        assert!(!tool_text(&out).contains("--- Result 2 ---"), "{out}");
        let out = handle_context_tool(
            state,
            workspace,
            "xavier_context_search",
            json!({"query": "checkpoint notes", "limit": 100}),
        )
        .await
        .expect("maximum limit");
        assert!(tool_text(&out).contains("--- Result 3 ---"), "{out}");
    }

    #[test]
    fn skill_ack_rejects_free_text_and_unknown_stage() {
        use super::build_ack_event;
        let ok = json!({"skill_name": "trace-audit", "stage": "invoked", "task_id": "t-1"});
        let first = build_ack_event(&ok).expect("valid ack");
        assert_eq!(first.event_id, build_ack_event(&ok).unwrap().event_id);
        assert_eq!(first.workspace_id, "default");

        for bad in [
            json!({"skill_name": "trace-audit", "stage": "selected", "task_id": "t-1"}),
            json!({"skill_name": "trace-audit", "stage": "invoked"}),
            json!({"skill_name": "trace-audit", "stage": "invoked", "task_id": "fix the login bug please"}),
            json!({"skill_name": "", "stage": "invoked", "task_id": "t-1"}),
            json!({"skill_name": "trace-audit", "stage": "invoked", "task_id": "t-1", "outcome": "Free Text!"}),
        ] {
            assert!(build_ack_event(&bad).is_err(), "accepted {bad}");
        }
    }

    /// Restores `XAVIER_DATA_DIR` on drop, so the usage database of a test lands
    /// in its own tempdir and the override never leaks into sibling tests.
    struct DataDirOverride(Option<std::ffi::OsString>);

    impl DataDirOverride {
        fn set(dir: &std::path::Path) -> Self {
            let previous = std::env::var_os("XAVIER_DATA_DIR");
            std::env::set_var("XAVIER_DATA_DIR", dir);
            Self(previous)
        }
    }

    impl Drop for DataDirOverride {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => std::env::set_var("XAVIER_DATA_DIR", value),
                None => std::env::remove_var("XAVIER_DATA_DIR"),
            }
        }
    }

    /// (stage, task_id, workspace_id) of every stored row, read without
    /// creating the database; empty while none exists.
    fn stored_usage_rows(db: &std::path::Path) -> Vec<(String, String, String)> {
        if !db.exists() {
            return Vec::new();
        }
        let conn =
            rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT stage, task_id, workspace_id FROM skill_usage_events ORDER BY event_id",
            )
            .unwrap();
        stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .unwrap()
        .map(|row| row.unwrap())
        .collect()
    }

    /// Dispatch id from the MCP skill tool path: a real dispatcher whose memory
    /// is authorized to `ws-a`, with telemetry in the usage database.
    async fn stored_dispatch_id(db: &std::path::Path, root: &std::path::Path) -> String {
        use crate::context::skill_dispatcher::{SkillDispatchRequest, SkillDispatcher};
        use crate::memory::qmd_memory::QmdMemory;
        let skills = root.join("skills").join("trace-audit");
        std::fs::create_dir_all(&skills).unwrap();
        std::fs::write(
            skills.join("SKILL.md"),
            "---\nname: trace-audit\ndescription: \"Audit the failed traces of a run\"\n---\n\nContent",
        )
        .unwrap();
        let mut registry =
            crate::context::skill_registry::SkillRegistry::new(vec![root.join("skills")]);
        registry.reindex().await.unwrap();
        let memory = std::sync::Arc::new(QmdMemory::new_with_workspace(
            std::sync::Arc::new(tokio::sync::RwLock::new(Vec::new())),
            "ws-a",
        ));
        SkillDispatcher::new(registry, Some(memory))
            .with_telemetry_db(db.to_path_buf())
            .dispatch(&SkillDispatchRequest {
                task: "audit the failed traces".to_string(),
                model_hint: None,
                max_tokens: Some(4000),
                project: None,
            })
            .await
            .unwrap()
            .dispatch_id
            .expect("the Delivered row is stored, so the dispatch has an id")
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn skill_ack_by_dispatch_id_is_scoped_and_rejects_misuse_without_writes() {
        crate::isolate_test_process!();
        let _home = IsolatedHome::acquire().await;
        let temp = tempfile::tempdir().unwrap();
        let _data_dir = DataDirOverride::set(temp.path());
        let db = crate::api::skills::skill_usage_db_path();
        let id = stored_dispatch_id(&db, temp.path()).await;
        let (state, workspace) = crate::server::mcp::tests::test_state().await;
        let ack = |args: Value| {
            let (state, workspace) = (state.clone(), workspace.clone());
            async move {
                handle_context_tool(state, workspace, "xavier_skill_ack", args)
                    .await
                    .expect("ack is a tool result")
            }
        };

        // Positive control: the dispatch id is accepted and the stored ack
        // takes the workspace of the Delivered row (ws-a), not a caller value.
        let accepted = ack(json!({
            "skill_name": "trace-audit",
            "stage": "invoked",
            "dispatch_id": id,
            "tool": "mcp-test"
        }))
        .await;
        assert_eq!(accepted["isError"], false, "{accepted}");
        let before = stored_usage_rows(&db);
        assert!(
            before
                .iter()
                .any(|row| row.0 == "invoked" && row.2 == "ws-a"),
            "{before:?}"
        );

        // Cross-workspace: a caller project must match the delivering workspace.
        let cross = ack(json!({
            "skill_name": "trace-audit",
            "stage": "completed",
            "dispatch_id": id,
            "project": "ws-b"
        }))
        .await;
        assert_eq!(cross["isError"], true, "{cross}");

        // Misuse: only invoked and completed are acknowledgments.
        for stage in ["delivered", "selected"] {
            let out = ack(json!({
                "skill_name": "trace-audit",
                "stage": stage,
                "dispatch_id": id
            }))
            .await;
            assert_eq!(out["isError"], true, "{stage}: {out}");
        }

        // Unknown dispatch id: an error, not a silent accept.
        let unknown = ack(json!({
            "skill_name": "trace-audit",
            "stage": "invoked",
            "dispatch_id": "00000000-0000-4000-8000-000000000000"
        }))
        .await;
        assert_eq!(unknown["isError"], true, "{unknown}");
        assert_eq!(
            stored_usage_rows(&db),
            before,
            "rejected acks must write nothing"
        );

        // Legacy task_id acknowledgments keep working unchanged.
        let legacy = ack(json!({
            "skill_name": "trace-audit",
            "stage": "completed",
            "task_id": "legacy-task-1"
        }))
        .await;
        assert_eq!(legacy["isError"], false, "{legacy}");

        // The MCP usage tool honours the workspace filter.
        let usage = handle_context_tool(
            state,
            workspace,
            "xavier_skill_usage",
            json!({"workspace": "ws-b"}),
        )
        .await
        .expect("usage is a tool result");
        assert_eq!(mcp_payload(&usage)["skills"], json!([]), "{usage}");
    }

    // ---- Context snapshots (XAVIER_CONTEXT_SNAPSHOTS) ---------------------

    const GATE_ENV: &str = "XAVIER_CONTEXT_SNAPSHOTS";
    const SESSION: &str = "session-a";
    const SESSION_B: &str = "session-b";
    const SNAPSHOT_WS: &str = "ws-snapshots";
    const SNAPSHOT_DB: &str = "conversations.db";

    /// Pins the snapshot gate, the data dir and the node record key for one
    /// test, and restores the previous values on drop. Tests using it are serial.
    struct SnapshotEnv {
        dir: tempfile::TempDir,
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl SnapshotEnv {
        fn new(gate: bool, record_key: Option<String>) -> Self {
            use crate::memory::sqlite_vec_store::at_rest;
            let saved = [GATE_ENV, at_rest::DATA_DIR_ENV, at_rest::RECORD_KEY_ENV]
                .into_iter()
                .map(|key| (key, std::env::var_os(key)))
                .collect();
            let dir = tempfile::tempdir().unwrap();
            std::env::set_var(at_rest::DATA_DIR_ENV, dir.path());
            match record_key {
                Some(hex) => std::env::set_var(at_rest::RECORD_KEY_ENV, hex),
                None => std::env::remove_var(at_rest::RECORD_KEY_ENV),
            }
            let env = Self { dir, saved };
            env.set_gate(gate);
            env
        }

        fn path(&self) -> &Path {
            self.dir.path()
        }

        fn db_path(&self) -> std::path::PathBuf {
            self.dir.path().join(SNAPSHOT_DB)
        }

        fn set_gate(&self, on: bool) {
            if on {
                std::env::set_var(GATE_ENV, "1");
            } else {
                std::env::remove_var(GATE_ENV);
            }
        }
    }

    impl Drop for SnapshotEnv {
        fn drop(&mut self) {
            crate::memory::sqlite_vec_store::at_rest::lock_default_space();
            for (key, value) in self.saved.drain(..) {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    fn record_key_hex() -> String {
        "5a".repeat(32)
    }

    /// Workspace `SNAPSHOT_WS` whose conversations live in a file-backed
    /// database inside `env`.
    async fn snapshot_workspace(
        env: &SnapshotEnv,
    ) -> (crate::AppState, WorkspaceContext, tempfile::TempDir) {
        let (state, mut workspace, work) = workspace_with_documents(Vec::new()).await;
        let mut inner = crate::workspace::WorkspaceState::new_minimal(
            SNAPSHOT_WS.to_string(),
            work.path().to_path_buf(),
            std::sync::Arc::clone(&workspace.workspace.memory),
            std::sync::Arc::new(crate::memory::store::InMemoryMemoryStore::default()),
        )
        .await;
        inner.conversations_db = std::sync::Arc::new(
            crate::codebase::conversations_db::ConversationsDb::open_at(
                SNAPSHOT_WS,
                &env.db_path(),
            )
            .await
            .expect("file-backed conversations db"),
        );
        workspace.workspace = std::sync::Arc::new(inner);
        workspace.workspace_id = SNAPSHOT_WS.to_string();
        (state, workspace, work)
    }

    /// Thread `session` in the snapshot workspace, with one user message per text.
    async fn seed_thread(
        workspace: &WorkspaceContext,
        env: &SnapshotEnv,
        session: &str,
        texts: &[&str],
    ) {
        let db = &workspace.workspace.conversations_db;
        db.create_schema().await.unwrap();
        rusqlite::Connection::open(env.db_path())
            .unwrap()
            .execute(
                "INSERT INTO conversation_threads (id, project_id, started_at, updated_at)
                 VALUES (?1, ?2, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                rusqlite::params![session, SNAPSHOT_WS],
            )
            .unwrap();
        for text in texts {
            db.store_message(session, "user", text, None, None, None, None, None)
                .await
                .unwrap();
        }
    }

    async fn append_message(workspace: &WorkspaceContext, session: &str, text: &str) {
        workspace
            .workspace
            .conversations_db
            .store_message(session, "user", text, None, None, None, None, None)
            .await
            .unwrap();
    }

    async fn call(
        state: &crate::AppState,
        workspace: &WorkspaceContext,
        name: &str,
        args: Value,
    ) -> Value {
        handle_context_tool(state.clone(), workspace.clone(), name, args)
            .await
            .expect("tool result")
    }

    /// The checkpoint id in a save reply (`... Checkpoint ID: {cid}\n...`).
    fn checkpoint_id_of(saved: &Value) -> String {
        tool_text(saved)
            .rsplit("Checkpoint ID: ")
            .next()
            .and_then(|rest| rest.lines().next())
            .expect("checkpoint id in save reply")
            .to_string()
    }

    fn table_exists(db: &Path, table: &str) -> bool {
        rusqlite::Connection::open(db)
            .unwrap()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                rusqlite::params![table],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn restore_has_checkpoint_id() -> bool {
        super::get_xavier_context_tools()
            .into_iter()
            .find(|tool| tool.name == "xavier_context_restore")
            .expect("restore tool")
            .input_schema["properties"]
            .get("checkpoint_id")
            .is_some()
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn gate_off_byte_identical() {
        crate::isolate_test_process!();
        let env = SnapshotEnv::new(false, None);
        let (state, workspace, _work) = snapshot_workspace(&env).await;
        seed_thread(&workspace, &env, "gate-off", &["alpha"]).await;

        let saved = call(
            &state,
            &workspace,
            "xavier_context_save",
            json!({"session_id": "gate-off"}),
        )
        .await;
        assert_eq!(saved["isError"], false, "{saved}");
        let cid = checkpoint_id_of(&saved);
        assert_eq!(
            tool_text(&saved),
            format!("Context saved for session gate-off. Checkpoint ID: {cid}")
        );

        let restored = call(
            &state,
            &workspace,
            "xavier_context_restore",
            json!({"session_id": "gate-off"}),
        )
        .await;
        assert_eq!(restored["isError"], false, "{restored}");
        let payload: Value = serde_json::from_str(tool_text(&restored)).unwrap();
        let mut keys: Vec<&str> = payload
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "checkpoints",
                "context",
                "depth",
                "session_id",
                "status",
                "token_usage"
            ]
        );

        // Gate off: no checkpoint_id in the schema, and no snapshot table.
        assert!(!restore_has_checkpoint_id());
        assert!(!table_exists(&env.db_path(), "checkpoint_snapshots"));

        // Gate on: the same schema advertises checkpoint_id.
        env.set_gate(true);
        assert!(restore_has_checkpoint_id());
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn gate_off_checkpoint_id_is_disabled_error() {
        crate::isolate_test_process!();
        let env = SnapshotEnv::new(false, None);
        let (state, workspace, _work) = snapshot_workspace(&env).await;
        seed_thread(&workspace, &env, "off-session", &["canary-live alpha"]).await;

        let out = call(
            &state,
            &workspace,
            "xavier_context_restore",
            json!({
                "session_id": "off-session",
                "checkpoint_id": uuid::Uuid::new_v4().to_string()
            }),
        )
        .await;
        assert_tool_error(&out, "Error: context snapshots are disabled");
        assert!(!tool_text(&out).contains("canary-live"), "{out}");

        // A null checkpoint_id counts as absent: the live restore runs.
        let live = call(
            &state,
            &workspace,
            "xavier_context_restore",
            json!({"session_id": "off-session", "checkpoint_id": null}),
        )
        .await;
        assert_eq!(live["isError"], false, "{live}");
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn restore_snapshot_is_point_in_time() {
        crate::isolate_test_process!();
        let env = SnapshotEnv::new(true, Some(record_key_hex()));
        let (state, workspace, _work) = snapshot_workspace(&env).await;
        seed_thread(&workspace, &env, SESSION, &["canary-one alpha"]).await;

        let saved = call(
            &state,
            &workspace,
            "xavier_context_save",
            json!({"session_id": SESSION}),
        )
        .await;
        assert_eq!(saved["isError"], false, "{saved}");
        assert!(
            tool_text(&saved).ends_with("\nSnapshot tier: node"),
            "{saved}"
        );
        let cid = checkpoint_id_of(&saved);

        // The live transcript moves on after the save.
        append_message(&workspace, SESSION, "canary-two beta").await;
        let restored = call(
            &state,
            &workspace,
            "xavier_context_restore",
            json!({"session_id": SESSION, "checkpoint_id": cid}),
        )
        .await;
        assert_eq!(restored["isError"], false, "{restored}");
        let payload: Value = serde_json::from_str(tool_text(&restored)).unwrap();
        assert_eq!(payload["source"], "snapshot", "{payload}");
        assert_eq!(payload["checkpoint_id"], cid.as_str());
        assert_eq!(payload["snapshot_tier"], "node");
        assert_eq!(payload["truncated"], false);
        let context = payload["context"].as_str().unwrap();
        assert!(context.contains("canary-one alpha"), "{context}");
        assert!(!context.contains("canary-two"), "{context}");
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn restore_corrupt_no_live_fallback() {
        crate::isolate_test_process!();
        let env = SnapshotEnv::new(true, Some(record_key_hex()));
        let (state, workspace, _work) = snapshot_workspace(&env).await;
        seed_thread(&workspace, &env, SESSION, &["canary-one alpha"]).await;
        let saved = call(
            &state,
            &workspace,
            "xavier_context_save",
            json!({"session_id": SESSION}),
        )
        .await;
        let cid = checkpoint_id_of(&saved);

        // Replace the sealed blob with one that fails authentication.
        rusqlite::Connection::open(env.db_path())
            .unwrap()
            .execute(
                "UPDATE checkpoint_snapshots SET context_sealed = ?2 WHERE checkpoint_id = ?1",
                rusqlite::params![cid, format!("xsn1:{}", "0".repeat(200))],
            )
            .unwrap();
        append_message(&workspace, SESSION, "canary-two beta").await;

        let out = call(
            &state,
            &workspace,
            "xavier_context_restore",
            json!({"session_id": SESSION, "checkpoint_id": cid}),
        )
        .await;
        assert_tool_error(
            &out,
            &format!("Error: snapshot {cid} failed verification; nothing restored"),
        );
        assert!(!tool_text(&out).contains("canary-"), "{out}");
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn restore_error_mapping_table() {
        crate::isolate_test_process!();

        // A malformed checkpoint id is an argument error.
        {
            let env = SnapshotEnv::new(true, Some(record_key_hex()));
            let (state, workspace, _work) = snapshot_workspace(&env).await;
            for bad in ["not-a-uuid", "123E4567-E89B-42D3-A456-426614174000"] {
                let out = call(
                    &state,
                    &workspace,
                    "xavier_context_restore",
                    json!({"session_id": SESSION, "checkpoint_id": bad}),
                )
                .await;
                assert_tool_error(&out, "checkpoint_id must be a canonical lowercase UUID");
            }
        }

        // Unknown id and another session's id produce the same reply shape.
        {
            let env = SnapshotEnv::new(true, Some(record_key_hex()));
            let (state, workspace, _work) = snapshot_workspace(&env).await;
            seed_thread(&workspace, &env, SESSION, &["alpha"]).await;
            seed_thread(&workspace, &env, SESSION_B, &["beta"]).await;
            let saved = call(
                &state,
                &workspace,
                "xavier_context_save",
                json!({"session_id": SESSION}),
            )
            .await;
            let cid = checkpoint_id_of(&saved);
            let unknown = uuid::Uuid::new_v4().to_string();
            let out = call(
                &state,
                &workspace,
                "xavier_context_restore",
                json!({"session_id": SESSION, "checkpoint_id": unknown}),
            )
            .await;
            assert_eq!(
                tool_text(&out),
                format!("Error: no snapshot {unknown} for session {SESSION}")
            );
            let out = call(
                &state,
                &workspace,
                "xavier_context_restore",
                json!({"session_id": SESSION_B, "checkpoint_id": cid}),
            )
            .await;
            assert_eq!(
                tool_text(&out),
                format!("Error: no snapshot {cid} for session {SESSION_B}")
            );
        }

        // A checkpoint saved before the feature has no snapshot row.
        {
            let env = SnapshotEnv::new(true, Some(record_key_hex()));
            let (state, workspace, _work) = snapshot_workspace(&env).await;
            let legacy = workspace
                .workspace
                .conversations_db
                .create_checkpoint(
                    Some(SNAPSHOT_WS),
                    Some("legacy-session"),
                    None,
                    None,
                    Some("context_save"),
                )
                .await
                .unwrap();
            let out = call(
                &state,
                &workspace,
                "xavier_context_restore",
                json!({"session_id": "legacy-session", "checkpoint_id": legacy.id}),
            )
            .await;
            assert_eq!(
                tool_text(&out),
                format!(
                    "Error: no snapshot {} for session legacy-session",
                    legacy.id
                )
            );
        }

        // No key anywhere: the restore refuses before reading.
        {
            let env = SnapshotEnv::new(true, None);
            let (state, workspace, _work) = snapshot_workspace(&env).await;
            let out = call(
                &state,
                &workspace,
                "xavier_context_restore",
                json!({"session_id": SESSION, "checkpoint_id": uuid::Uuid::new_v4().to_string()}),
            )
            .await;
            assert_tool_error(
                &out,
                "Error: no sealing key is configured; context snapshots require one",
            );
        }

        // A key path that cannot be read.
        {
            let env = SnapshotEnv::new(true, None);
            let (state, workspace, _work) = snapshot_workspace(&env).await;
            let key_path = crate::memory::sqlite_vec_store::at_rest::record_key_path();
            std::fs::create_dir_all(key_path.parent().unwrap()).unwrap();
            std::fs::create_dir(&key_path).unwrap();
            let out = call(
                &state,
                &workspace,
                "xavier_context_restore",
                json!({"session_id": SESSION, "checkpoint_id": uuid::Uuid::new_v4().to_string()}),
            )
            .await;
            assert_tool_error(
                &out,
                "Error: sealing key unavailable; nothing was read or stored",
            );
        }

        // Node-sealed snapshot after a keystore appears: a weaker tier than the policy.
        {
            let env = SnapshotEnv::new(true, Some(record_key_hex()));
            let (state, workspace, _work) = snapshot_workspace(&env).await;
            seed_thread(&workspace, &env, SESSION, &["alpha"]).await;
            let saved = call(
                &state,
                &workspace,
                "xavier_context_save",
                json!({"session_id": SESSION}),
            )
            .await;
            let cid = checkpoint_id_of(&saved);
            crate::memory::sqlite_vec_store::at_rest::create_default_keystore().unwrap();
            let out = call(
                &state,
                &workspace,
                "xavier_context_restore",
                json!({"session_id": SESSION, "checkpoint_id": cid}),
            )
            .await;
            assert_tool_error(
                &out,
                &format!("Error: snapshot {cid} was sealed under a different key tier; re-save it"),
            );
        }

        // Default-space snapshot after the keystore is gone: a different tier.
        {
            let env = SnapshotEnv::new(true, Some(record_key_hex()));
            let (state, workspace, _work) = snapshot_workspace(&env).await;
            seed_thread(&workspace, &env, SESSION, &["alpha"]).await;
            crate::memory::sqlite_vec_store::at_rest::create_default_keystore().unwrap();
            let saved = call(
                &state,
                &workspace,
                "xavier_context_save",
                json!({"session_id": SESSION}),
            )
            .await;
            assert_eq!(saved["isError"], false, "{saved}");
            let cid = checkpoint_id_of(&saved);
            std::fs::remove_file(crate::memory::sqlite_vec_store::at_rest::default_keystore_path())
                .unwrap();
            let out = call(
                &state,
                &workspace,
                "xavier_context_restore",
                json!({"session_id": SESSION, "checkpoint_id": cid}),
            )
            .await;
            assert_tool_error(
                &out,
                &format!("Error: snapshot {cid} was sealed under a different key tier; re-save it"),
            );
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn save_gate_on_errors_are_iserror() {
        crate::isolate_test_process!();
        let env = SnapshotEnv::new(true, Some(record_key_hex()));
        let (state, workspace, _work) = snapshot_workspace(&env).await;

        // No conversation thread for the session.
        let out = call(
            &state,
            &workspace,
            "xavier_context_save",
            json!({"session_id": "no-thread-session"}),
        )
        .await;
        assert_tool_error(
            &out,
            "Error: session no-thread-session has no conversation thread in this workspace; nothing saved",
        );

        // A thread with no messages.
        seed_thread(&workspace, &env, "empty-session", &[]).await;
        let out = call(
            &state,
            &workspace,
            "xavier_context_save",
            json!({"session_id": "empty-session"}),
        )
        .await;
        assert_tool_error(
            &out,
            "Error: session empty-session has no messages; nothing saved",
        );

        // One message whose serialized body is 65537 bytes: 74 bytes of envelope
        // around a 36-byte id, plus the content.
        let oversized = "a".repeat(65_463);
        seed_thread(&workspace, &env, "big-session", &[oversized.as_str()]).await;
        let out = call(
            &state,
            &workspace,
            "xavier_context_save",
            json!({"session_id": "big-session"}),
        )
        .await;
        assert_tool_error(
            &out,
            "Error: session big-session transcript exceeds 65536 bytes; nothing saved",
        );

        // A workspace id that differs from the config id.
        let mut other = workspace.clone();
        other.workspace_id = "other-ws".to_string();
        let out = call(
            &state,
            &other,
            "xavier_context_save",
            json!({"session_id": SESSION}),
        )
        .await;
        assert_tool_error(
            &out,
            "Error: context snapshots are unavailable for this workspace",
        );

        // No key configured. The first conversation write on a fresh database
        // provisions a node key file, so remove it to leave no key at all.
        let keyless = SnapshotEnv::new(true, None);
        let (state, workspace, _keyless_work) = snapshot_workspace(&keyless).await;
        seed_thread(&workspace, &keyless, SESSION, &["alpha"]).await;
        let key_file = crate::memory::sqlite_vec_store::at_rest::record_key_path();
        if key_file.exists() {
            std::fs::remove_file(&key_file).unwrap();
        }
        let out = call(
            &state,
            &workspace,
            "xavier_context_save",
            json!({"session_id": SESSION}),
        )
        .await;
        assert_tool_error(
            &out,
            "Error: no sealing key is configured; context snapshots require one",
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn restore_budget_clip() {
        crate::isolate_test_process!();
        let env = SnapshotEnv::new(true, Some(record_key_hex()));
        let (state, workspace, _work) = snapshot_workspace(&env).await;
        // Multibyte text: a byte-based clip would split characters.
        let long = format!("{} end", "é".repeat(3_000));
        seed_thread(&workspace, &env, SESSION, &[long.as_str()]).await;
        let saved = call(
            &state,
            &workspace,
            "xavier_context_save",
            json!({"session_id": SESSION}),
        )
        .await;
        let cid = checkpoint_id_of(&saved);

        let out = call(
            &state,
            &workspace,
            "xavier_context_restore",
            json!({"session_id": SESSION, "depth": "shallow", "checkpoint_id": cid}),
        )
        .await;
        assert_eq!(out["isError"], false, "{out}");
        let payload: Value = serde_json::from_str(tool_text(&out)).unwrap();
        assert_eq!(payload["source"], "snapshot");
        assert_eq!(payload["truncated"], true);
        let context = payload["context"].as_str().unwrap();
        // Shallow budget: 150 tokens, at 4 chars per token.
        assert!(
            context.chars().count() <= 600,
            "{}",
            context.chars().count()
        );
        assert!(crate::context::estimate_tokens(context) <= 150);
    }
}
