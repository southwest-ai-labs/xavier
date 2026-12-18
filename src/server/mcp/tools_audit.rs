//! Live Read-Only MCP Tools for Xavier Information Audit & Data Research (SPEC-003).
//!
//! Compiled opt-in behind `#[cfg(feature = "v1-audit")]` and registered from
//! `src/server/mcp/server.rs` (`get_xavier_tools` & `handle_tool_call`).
//! Never mutates `apps/xavier/data` — all SQLite access uses `SQLITE_OPEN_READ_ONLY`.

// NOTE FOR INTEGRATOR: Verify this `MCPTool` import path matches `tools_wiki.rs:16`.
use super::types::MCPTool;
use serde_json::{json, Value};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use xavier_audit::{render_markdown_report, AuditMode, Severity};
use xavier_audit_bridge::{
    dispatch_mcp_audit_query, sqlite_reader::run_live_audit_from_disk, McpAuditRequest,
};

pub fn is_audit_tool(name: &str) -> bool {
    matches!(
        name,
        "audit_information_synthesis"
            | "audit_list_contradictions"
            | "audit_topology_map"
            | "audit_research_evidence_chain"
    )
}

pub fn get_xavier_audit_tools() -> Vec<MCPTool> {
    vec![
        MCPTool {
            name: "audit_information_synthesis".to_string(),
            description: "Genera un informe determinista de Auditoría de la Información (inventario de salud, clasificación orgánica, topología y hallazgos) en modo solo lectura sobre Xavier.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "scope": { "type": "string", "description": "Etiqueta del alcance de auditoría (ej. all, org:tripro, research:datos)" },
                    "mode": { "type": "string", "enum": ["enterprise", "research", "personal"], "default": "enterprise" },
                    "include_markdown": { "type": "boolean", "default": false }
                }
            }),
        },
        MCPTool {
            name: "audit_list_contradictions".to_string(),
            description: "Lista hallazgos de auditoría, contradicciones directas, staleness y brechas de integridad en modo solo lectura.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "severity": { "type": "string", "enum": ["critical", "high", "medium", "low", "all"], "default": "all" }
                }
            }),
        },
        MCPTool {
            name: "audit_topology_map".to_string(),
            description: "Devuelve el mapa de fuentes conectadas (SQLite, PageIndex, CodeGraph) y nodos Xavier por Anillo.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
        },
        MCPTool {
            name: "audit_research_evidence_chain".to_string(),
            description: "Devuelve la matriz de corroboración multi-fuente y cadena Claim -> Evidence para investigación con datos.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "subject": { "type": "string", "description": "Filtro opcional por sujeto o predicado" }
                }
            }),
        },
    ]
}

fn parse_mode(raw: Option<&str>) -> AuditMode {
    match raw.unwrap_or("enterprise").to_lowercase().as_str() {
        "research" | "data_research" => AuditMode::DataResearch,
        "personal" | "personal_workspace" => AuditMode::PersonalWorkspace,
        _ => AuditMode::EnterpriseInternal,
    }
}

fn parse_severity(raw: Option<&str>) -> Option<Severity> {
    match raw.unwrap_or("all").to_lowercase().as_str() {
        "critical" => Some(Severity::Critical),
        "high" => Some(Severity::High),
        "medium" => Some(Severity::Medium),
        "low" => Some(Severity::Low),
        _ => None,
    }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn handle_audit_tool(
    data_dir: &Path,
    workspace_dir: Option<&Path>,
    name: &str,
    arguments: Value,
) -> anyhow::Result<Value> {
    let scope = arguments
        .get("scope")
        .and_then(Value::as_str)
        .unwrap_or("all");
    let mode = parse_mode(arguments.get("mode").and_then(Value::as_str));
    let severity_filter = parse_severity(arguments.get("severity").and_then(Value::as_str));
    let subject_filter = arguments
        .get("subject")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let include_markdown = arguments
        .get("include_markdown")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let (metrics, report) =
        run_live_audit_from_disk(data_dir, None, workspace_dir, scope, mode, now_epoch_ms())
            .map_err(|e| anyhow::anyhow!("xavier-audit-bridge read-only error: {}", e))?;

    let payload = dispatch_mcp_audit_query(
        &McpAuditRequest {
            tool: name.to_string(),
            scope: Some(scope.to_string()),
            mode: Some(mode),
            severity_filter,
            subject_filter,
        },
        &report,
    )
    .map_err(|e| anyhow::anyhow!("{}", e))?;

    if name == "audit_information_synthesis" && include_markdown {
        Ok(json!({
            "report": payload,
            "store_health_metrics": metrics,
            "markdown": render_markdown_report(&report),
        }))
    } else {
        Ok(payload)
    }
}
