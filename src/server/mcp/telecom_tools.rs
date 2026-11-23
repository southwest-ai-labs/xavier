//! MCP Tools Extension for Telecom Messaging and Room Management (#2395 / WAVE-27.17)

use crate::server::mcp::types::MCPTool;

#[cfg(feature = "experimental-telecom")]
use serde_json::{json, Value};
#[cfg(feature = "experimental-telecom")]
use std::sync::Arc;
#[cfg(feature = "experimental-telecom")]
use tokio::sync::RwLock;

#[cfg(feature = "experimental-telecom")]
use crate::server::mcp::types::{MCPToolResult, McpToolError};
#[cfg(feature = "experimental-telecom")]
use crate::telecom::mcp_tools::TelecomMcpRegistry;

/// Returns the expanded suite of Telecom MCP Tools.
#[cfg(feature = "experimental-telecom")]
pub fn register_telecom_mcp_tools() -> Vec<MCPTool> {
    vec![
        MCPTool {
            name: "telecom_send_packet".to_string(),
            description:
                "Store a text message for a telecom room on this node. Payloads are saved as plain text locally; no end-to-end encryption is applied on this path"
                    .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "room_id": { "type": "string", "description": "Target room identifier" },
                    "payload": { "type": "string", "description": "Message payload text or hex data" },
                    "recipient": { "type": "string", "description": "Optional recipient node ID" }
                },
                "required": ["room_id", "payload"]
            }),
        },
        MCPTool {
            name: "telecom_list_peers".to_string(),
            description: "List discovered and connected peer nodes in the telecom mesh".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "description": "Max peers to return (default: 20)" }
                }
            }),
        },
        MCPTool {
            name: "telecom_create_group".to_string(),
            description: "Create a multi-peer telecom group room with specific clearance level"
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "group_name": { "type": "string", "description": "Human-readable name of the group room" },
                    "clearance": { "type": "string", "description": "Clearance requirement (e.g. Public, Internal, Confidential, Secret)" },
                    "initial_members": { "type": "array", "items": { "type": "string" }, "description": "Initial member node IDs" }
                },
                "required": ["group_name", "clearance"]
            }),
        },
        MCPTool {
            name: "telecom_get_chat_history".to_string(),
            description:
                "Retrieve chronological chat history and delivery receipts from a telecom room"
                    .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "room_id": { "type": "string", "description": "Target room ID" },
                    "limit": { "type": "integer", "description": "Max messages to retrieve (default: 50)" }
                },
                "required": ["room_id"]
            }),
        },
    ]
}

/// Stubbed out when experimental-telecom feature is disabled.
#[cfg(not(feature = "experimental-telecom"))]
pub fn register_telecom_mcp_tools() -> Vec<MCPTool> {
    Vec::new()
}

/// Dispatches an expanded telecom tool execution.
#[cfg(feature = "experimental-telecom")]
pub async fn handle_telecom_tool(
    name: &str,
    arguments: Value,
    registry: Option<Arc<RwLock<TelecomMcpRegistry>>>,
) -> anyhow::Result<Value> {
    let registry = registry.ok_or_else(|| anyhow::anyhow!("telecom backend unavailable"))?;
    let res = match registry
        .read()
        .await
        .execute_telecom_tool(name, arguments)
        .await
    {
        Ok(res) => res,
        Err(err) => {
            let msg = err.to_string();
            if name == "telecom_get_chat_history" && msg.contains("unknown room:") {
                return Err(anyhow::Error::new(McpToolError::not_found(msg)));
            }
            return Err(err.into());
        }
    };
    Ok(serde_json::to_value(MCPToolResult::structured(res, false))?)
}

/// Stubbed out when experimental-telecom feature is disabled.
#[cfg(not(feature = "experimental-telecom"))]
pub async fn handle_telecom_tool(
    name: &str,
    _arguments: serde_json::Value,
    _registry: Option<()>,
) -> anyhow::Result<serde_json::Value> {
    anyhow::bail!(
        "telecom tool '{name}' is unavailable because experimental-telecom feature is disabled"
    );
}

#[cfg(all(test, feature = "experimental-telecom"))]
mod tests {
    use super::*;

    #[test]
    fn test_register_telecom_mcp_tools() {
        let tools = register_telecom_mcp_tools();
        assert_eq!(tools.len(), 4);
        let names: Vec<String> = tools.into_iter().map(|t| t.name).collect();
        assert!(names.contains(&"telecom_send_packet".to_string()));
        assert!(names.contains(&"telecom_list_peers".to_string()));
        assert!(names.contains(&"telecom_create_group".to_string()));
        assert!(names.contains(&"telecom_get_chat_history".to_string()));
    }

    #[tokio::test]
    async fn test_send_packet_without_backend_returns_error() {
        let send_args = json!({
            "room_id": "test-room",
            "payload": "encrypted-msg",
            "recipient": "node-b"
        });
        let res = handle_telecom_tool("telecom_send_packet", send_args, None).await;
        assert!(res.is_err());
        assert_eq!(res.unwrap_err().to_string(), "telecom backend unavailable");
    }

    #[tokio::test]
    async fn test_list_peers_without_backend_returns_error() {
        let res = handle_telecom_tool("telecom_list_peers", json!({}), None).await;
        assert!(res.is_err());
        assert_eq!(res.unwrap_err().to_string(), "telecom backend unavailable");
    }

    #[tokio::test]
    async fn test_create_group_accepts_call_without_initial_members() {
        let registry = Arc::new(RwLock::new(TelecomMcpRegistry::new()));
        let group_args = json!({
            "group_name": "Ops War Room",
            "clearance": "Confidential"
        });
        let group_res =
            handle_telecom_tool("telecom_create_group", group_args, Some(registry.clone()))
                .await
                .unwrap();
        assert!(group_res.get("structuredContent").is_some());

        let rooms = registry
            .read()
            .await
            .execute_telecom_tool("telecom_list_rooms", json!({}))
            .await
            .unwrap();
        assert!(rooms["rooms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r == "Ops War Room"));
    }
}
