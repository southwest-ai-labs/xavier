//! MCP stdio transport server
//!
//! Provides the implementation and data structures for this module's
//! responsibilities within the Xavier cognitive memory system.
use crate::server::mcp::auth::validate_stdio_connection;
use crate::server::mcp::session::dispatch_mcp_value;
use crate::{workspace::WorkspaceContext, AppState};
use anyhow::Result;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const MAX_STDIO_LINE_BYTES: usize = 4 * 1024 * 1024;

/// Run stdio loop.
pub async fn run_stdio_loop(state: AppState, workspace: WorkspaceContext) -> Result<()> {
    validate_stdio_connection()?;

    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();
    let mut buf = Vec::with_capacity(4096);

    loop {
        buf.clear();
        let n = read_bounded_line(&mut stdin, &mut buf, MAX_STDIO_LINE_BYTES).await?;
        if n == 0 {
            break;
        }
        if buf.len() > MAX_STDIO_LINE_BYTES {
            let err_resp = serde_json::json!({
                "jsonrpc": "2.0",
                "id": serde_json::Value::Null,
                "error": {
                    "code": -32700,
                    "message": "Parse error: stdio line exceeds maximum size"
                }
            });
            let output = serde_json::to_vec(&err_resp)?;
            stdout.write_all(&output).await?;
            stdout.write_all(b"\n").await?;
            stdout.flush().await?;
            continue;
        }

        let input = match std::str::from_utf8(&buf) {
            Ok(s) => s.trim(),
            Err(_) => {
                let err_resp = serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": serde_json::Value::Null,
                    "error": {
                        "code": -32700,
                        "message": "Parse error: invalid UTF-8"
                    }
                });
                let output = serde_json::to_vec(&err_resp)?;
                stdout.write_all(&output).await?;
                stdout.write_all(b"\n").await?;
                stdout.flush().await?;
                continue;
            }
        };
        if input.is_empty() {
            continue;
        }

        let payload = match serde_json::from_str(input) {
            Ok(payload) => payload,
            Err(e) => {
                let err_resp = serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": serde_json::Value::Null,
                    "error": {
                        "code": -32700,
                        "message": format!("Parse error: {e}")
                    }
                });
                let output = serde_json::to_vec(&err_resp)?;
                stdout.write_all(&output).await?;
                stdout.write_all(b"\n").await?;
                stdout.flush().await?;
                continue;
            }
        };

        let Some(response) = dispatch_stdio_value(state.clone(), workspace.clone(), payload)
            .await
            .ok()
            .flatten()
        else {
            continue;
        };

        let output = serde_json::to_vec(&response)?;
        stdout.write_all(&output).await?;
        stdout.write_all(b"\n").await?;
        stdout.flush().await?;
    }

    Ok(())
}

async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<usize> {
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(total);
        }
        if let Some(newline_pos) = available.iter().position(|&b| b == b'\n') {
            let take = newline_pos + 1;
            if buf.len() <= max_bytes {
                let room = (max_bytes + 1).saturating_sub(buf.len());
                buf.extend_from_slice(&available[..take.min(room)]);
            }
            reader.consume(take);
            total += take;
            return Ok(total);
        }
        let len = available.len();
        if buf.len() <= max_bytes {
            let room = (max_bytes + 1).saturating_sub(buf.len());
            buf.extend_from_slice(&available[..len.min(room)]);
        }
        reader.consume(len);
        total += len;
    }
}

static STDIO_PROJECT_ROOT: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Record the repository the local client started `xavier mcp` in. The client
/// chose that directory, so project tools may read and write inside it.
pub fn set_stdio_project_root(root: std::path::PathBuf) {
    let _ = STDIO_PROJECT_ROOT.set(root);
}

/// Repository of the local stdio client; `None` on network transports.
pub(crate) fn stdio_project_root() -> Option<&'static std::path::Path> {
    STDIO_PROJECT_ROOT.get().map(std::path::PathBuf::as_path)
}

/// Subject of the local stdio identity; it carries no root credential.
pub(crate) const STDIO_LOCAL_SUBJECT: &str = "stdio_local";

pub async fn dispatch_stdio_value(
    state: AppState,
    workspace: WorkspaceContext,
    payload: serde_json::Value,
) -> Result<Option<serde_json::Value>, String> {
    let claims = crate::security::auth::Claims::new(
        STDIO_LOCAL_SUBJECT.to_string(),
        "local@xavier".to_string(),
        crate::security::auth::UserRole::Admin,
        jiff::Span::new().hours(1),
    );
    // The local stdio identity carries no space token, so its ceiling is the
    // role clearance the HTTP transport would apply to the same claims.
    let caller = crate::server::mcp::tools_memory::McpCaller {
        space: None,
        clearance: crate::security::clearance::role_clearance(claims.role),
    };
    let write_key = crate::adapters::inbound::http::middleware::rate_limit::memory_write_caller_key(
        None,
        None,
        Some(claims.sub.as_str()),
        None,
    );
    crate::server::mcp::tools_memory::with_memory_write_caller_key(
        write_key,
        crate::server::mcp::tools_memory::with_mcp_caller(
            caller,
            dispatch_mcp_value(state, workspace, Some(&claims), payload),
        ),
    )
    .await
}
