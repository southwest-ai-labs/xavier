//! Shared MCP client profile registry, atomic config installer, canonical skill installer,
//! and read-only Panel UI setup payload generator.

use crate::cli::config::{resolve_base_url, resolve_mcp_port};
use anyhow::{anyhow, bail, Context, Result};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::NamedTempFile;

/// Embedded fallback for the canonical cognitive memory skill so `xavier mcp install --with-skill`
/// and `xavier skills install` work even when run outside the Xavier source repository.
const EMBEDDED_COGNITIVE_MEMORY_SKILL: &str =
    include_str!("../../skills/xavier-cognitive-memory/SKILL.md");

/// Supported MCP client identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum McpClientId {
    Claude,
    ClaudeDesktop,
    Cursor,
    Windsurf,
    Cline,
    Codex,
    Opencode,
    Vscode,
    Generic,
}

impl McpClientId {
    /// The eight supported coding editors (excluding `Generic`).
    pub const ALL_EDITORS: [McpClientId; 8] = [
        McpClientId::Claude,
        McpClientId::ClaudeDesktop,
        McpClientId::Cursor,
        McpClientId::Windsurf,
        McpClientId::Cline,
        McpClientId::Codex,
        McpClientId::Opencode,
        McpClientId::Vscode,
    ];

    /// Canonical CLI slug for this client.
    pub fn slug(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::ClaudeDesktop => "claude-desktop",
            Self::Cursor => "cursor",
            Self::Windsurf => "windsurf",
            Self::Cline => "cline",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
            Self::Vscode => "vscode",
            Self::Generic => "generic",
        }
    }

    /// Human-readable display name.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::ClaudeDesktop => "Claude Desktop",
            Self::Cursor => "Cursor",
            Self::Windsurf => "Windsurf",
            Self::Cline => "Cline",
            Self::Codex => "Codex",
            Self::Opencode => "OpenCode",
            Self::Vscode => "VS Code",
            Self::Generic => "Generic",
        }
    }

    /// Parse a client name or common alias (case-insensitive).
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" | "claudecode" => Ok(Self::Claude),
            "claude-desktop" | "claude_desktop" | "claudedesktop" => Ok(Self::ClaudeDesktop),
            "cursor" => Ok(Self::Cursor),
            "windsurf" => Ok(Self::Windsurf),
            "cline" => Ok(Self::Cline),
            "codex" => Ok(Self::Codex),
            "opencode" | "open-code" => Ok(Self::Opencode),
            "vscode" | "vs-code" | "code" => Ok(Self::Vscode),
            "generic" => Ok(Self::Generic),
            other => bail!(
                "Unknown MCP client '{other}'. Supported clients: claude, claude-desktop, cursor, windsurf, cline, codex, opencode, vscode, generic, all"
            ),
        }
    }

    /// Expand a list of client names (including `all`) into a deduplicated ordered list.
    pub fn resolve_selection(inputs: &[String]) -> Result<Vec<Self>> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for raw in inputs {
            for part in raw.split(',') {
                let trimmed = part.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if trimmed.eq_ignore_ascii_case("all") {
                    for editor in Self::ALL_EDITORS {
                        if seen.insert(editor) {
                            out.push(editor);
                        }
                    }
                } else {
                    let id = Self::parse(trimmed)?;
                    if seen.insert(id) {
                        out.push(id);
                    }
                }
            }
        }
        if out.is_empty() {
            bail!("At least one --client value is required (e.g. --client cursor,claude or --client all)");
        }
        Ok(out)
    }
}

/// Transport mode for generated MCP client configurations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpTransport {
    Http,
    Stdio,
}

impl McpTransport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Stdio => "stdio",
        }
    }
}

/// Configuration file format for an editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConfigFormat {
    Json,
    Toml,
}

impl ConfigFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Toml => "toml",
        }
    }
}

/// Target operating system for deterministic path resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetOs {
    MacOs,
    Linux,
    Windows,
}

impl TargetOs {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

/// Host directory roots used to resolve editor config and skill paths.
#[derive(Debug, Clone)]
pub struct HostPaths {
    pub home: PathBuf,
    pub app_data: Option<PathBuf>,
}

impl HostPaths {
    pub fn from_env() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(dirs::home_dir)
            .ok_or_else(|| anyhow!("Could not determine home directory"))?;
        let app_data = std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(dirs::config_dir);
        Ok(Self { home, app_data })
    }

    fn windows_appdata(&self) -> PathBuf {
        self.app_data
            .clone()
            .unwrap_or_else(|| self.home.join("AppData").join("Roaming"))
    }
}

/// Profile metadata describing how to configure a specific MCP client.
#[derive(Debug, Clone, Copy)]
pub struct ClientProfile {
    pub id: McpClientId,
    pub format: ConfigFormat,
    pub top_level_key: &'static str,
    pub default_transport: McpTransport,
    pub display_path: Option<&'static str>,
}

impl ClientProfile {
    /// Look up the profile for a client identifier.
    pub fn for_client(id: McpClientId) -> Self {
        match id {
            McpClientId::Claude => Self {
                id,
                format: ConfigFormat::Json,
                top_level_key: "mcpServers",
                default_transport: McpTransport::Http,
                display_path: Some("~/.claude.json"),
            },
            McpClientId::ClaudeDesktop => Self {
                id,
                format: ConfigFormat::Json,
                top_level_key: "mcpServers",
                default_transport: McpTransport::Stdio,
                display_path: Some("~/Library/Application Support/Claude/claude_desktop_config.json"),
            },
            McpClientId::Cursor => Self {
                id,
                format: ConfigFormat::Json,
                top_level_key: "mcpServers",
                default_transport: McpTransport::Http,
                display_path: Some("~/.cursor/mcp.json"),
            },
            McpClientId::Windsurf => Self {
                id,
                format: ConfigFormat::Json,
                top_level_key: "mcpServers",
                default_transport: McpTransport::Http,
                display_path: Some("~/.codeium/windsurf/mcp_config.json"),
            },
            McpClientId::Cline => Self {
                id,
                format: ConfigFormat::Json,
                top_level_key: "mcpServers",
                default_transport: McpTransport::Http,
                display_path: Some("~/.config/Code/User/globalStorage/saoudrizwan.claude-dev/settings/cline_mcp_settings.json"),
            },
            McpClientId::Codex => Self {
                id,
                format: ConfigFormat::Toml,
                top_level_key: "mcp_servers",
                default_transport: McpTransport::Http,
                display_path: Some("~/.codex/config.toml"),
            },
            McpClientId::Opencode => Self {
                id,
                format: ConfigFormat::Json,
                top_level_key: "mcp",
                default_transport: McpTransport::Http,
                display_path: Some("~/.config/opencode/opencode.json"),
            },
            McpClientId::Vscode => Self {
                id,
                format: ConfigFormat::Json,
                top_level_key: "servers",
                default_transport: McpTransport::Http,
                display_path: Some("~/.config/Code/User/mcp.json"),
            },
            McpClientId::Generic => Self {
                id,
                format: ConfigFormat::Json,
                top_level_key: "mcpServers",
                default_transport: McpTransport::Http,
                display_path: None,
            },
        }
    }

    /// Resolve the OS-specific configuration file path for this client.
    pub fn config_path(self, os: TargetOs, paths: &HostPaths) -> Option<PathBuf> {
        match self.id {
            McpClientId::Claude => Some(paths.home.join(".claude.json")),
            McpClientId::ClaudeDesktop => Some(match os {
                TargetOs::MacOs => paths
                    .home
                    .join("Library")
                    .join("Application Support")
                    .join("Claude")
                    .join("claude_desktop_config.json"),
                TargetOs::Linux => paths
                    .home
                    .join(".config")
                    .join("Claude")
                    .join("claude_desktop_config.json"),
                TargetOs::Windows => paths
                    .windows_appdata()
                    .join("Claude")
                    .join("claude_desktop_config.json"),
            }),
            McpClientId::Cursor => Some(paths.home.join(".cursor").join("mcp.json")),
            McpClientId::Windsurf => Some(
                paths
                    .home
                    .join(".codeium")
                    .join("windsurf")
                    .join("mcp_config.json"),
            ),
            McpClientId::Cline => Some(match os {
                TargetOs::MacOs => paths
                    .home
                    .join("Library")
                    .join("Application Support")
                    .join("Code")
                    .join("User")
                    .join("globalStorage")
                    .join("saoudrizwan.claude-dev")
                    .join("settings")
                    .join("cline_mcp_settings.json"),
                TargetOs::Linux => paths
                    .home
                    .join(".config")
                    .join("Code")
                    .join("User")
                    .join("globalStorage")
                    .join("saoudrizwan.claude-dev")
                    .join("settings")
                    .join("cline_mcp_settings.json"),
                TargetOs::Windows => paths
                    .windows_appdata()
                    .join("Code")
                    .join("User")
                    .join("globalStorage")
                    .join("saoudrizwan.claude-dev")
                    .join("settings")
                    .join("cline_mcp_settings.json"),
            }),
            McpClientId::Codex => Some(paths.home.join(".codex").join("config.toml")),
            McpClientId::Opencode => Some(match os {
                TargetOs::MacOs | TargetOs::Linux => paths
                    .home
                    .join(".config")
                    .join("opencode")
                    .join("opencode.json"),
                TargetOs::Windows => paths
                    .windows_appdata()
                    .join("opencode")
                    .join("opencode.json"),
            }),
            McpClientId::Vscode => Some(match os {
                TargetOs::MacOs => paths
                    .home
                    .join("Library")
                    .join("Application Support")
                    .join("Code")
                    .join("User")
                    .join("mcp.json"),
                TargetOs::Linux => paths
                    .home
                    .join(".config")
                    .join("Code")
                    .join("User")
                    .join("mcp.json"),
                TargetOs::Windows => paths
                    .windows_appdata()
                    .join("Code")
                    .join("User")
                    .join("mcp.json"),
            }),
            McpClientId::Generic => None,
        }
    }

    /// Resolve the canonical skill destination path for this client.
    pub fn skill_path(self, skill_name: &str, os: TargetOs, paths: &HostPaths) -> Option<PathBuf> {
        let base = match self.id {
            McpClientId::Claude | McpClientId::ClaudeDesktop => paths.home.join(".claude"),
            McpClientId::Cursor => paths.home.join(".cursor"),
            McpClientId::Windsurf => paths.home.join(".codeium").join("windsurf"),
            McpClientId::Cline => paths.home.join(".cline"),
            McpClientId::Codex => paths.home.join(".codex"),
            McpClientId::Opencode => match os {
                TargetOs::MacOs | TargetOs::Linux => paths.home.join(".config").join("opencode"),
                TargetOs::Windows => paths.windows_appdata().join("opencode"),
            },
            McpClientId::Vscode => paths.home.join(".copilot"),
            McpClientId::Generic => return None,
        };
        Some(base.join("skills").join(skill_name).join("SKILL.md"))
    }

    /// Return the JSON entry object for the `xavier` server (for JSON-based clients).
    pub fn json_entry(self, transport: McpTransport, mcp_url: Option<&str>) -> Value {
        let effective_url = mcp_url.unwrap_or("http://127.0.0.1:8100/mcp");
        match (self.id, transport) {
            (McpClientId::Opencode, McpTransport::Http) => json!({
                "type": "remote",
                "url": effective_url,
                "enabled": true,
                "oauth": false,
                "headers": {
                    "Authorization": "Bearer {env:XAVIER_TOKEN}"
                }
            }),
            (McpClientId::Opencode, McpTransport::Stdio) => json!({
                "type": "local",
                "command": ["xavier", "mcp"],
                "enabled": true,
                "environment": {
                    "XAVIER_TOKEN": "{env:XAVIER_TOKEN}",
                    "XAVIER_WORKSPACE_DIR": "."
                }
            }),
            (McpClientId::Vscode, McpTransport::Http) => json!({
                "type": "http",
                "url": effective_url,
                "headers": {
                    "Authorization": "Bearer ${env:XAVIER_TOKEN}"
                }
            }),
            (McpClientId::Vscode, McpTransport::Stdio) => json!({
                "type": "stdio",
                "command": "xavier",
                "args": ["mcp"],
                "env": {
                    "XAVIER_TOKEN": "${env:XAVIER_TOKEN}",
                    "XAVIER_WORKSPACE_DIR": "."
                }
            }),
            (_, McpTransport::Http) => json!({
                "type": "http",
                "url": effective_url,
                "headers": {
                    "Authorization": "Bearer ${XAVIER_TOKEN}"
                }
            }),
            (_, McpTransport::Stdio) => json!({
                "command": "xavier",
                "args": ["mcp"],
                "env": {
                    "XAVIER_TOKEN": "${XAVIER_TOKEN}",
                    "XAVIER_WORKSPACE_DIR": "."
                }
            }),
        }
    }

    /// Return the TOML table body for `[mcp_servers.xavier]` (Codex).
    pub fn toml_section_body(self, transport: McpTransport, mcp_url: Option<&str>) -> String {
        let effective_url = mcp_url.unwrap_or("http://127.0.0.1:8100/mcp");
        match transport {
            McpTransport::Http => format!(
                "url = {}\nbearer_token_env_var = \"XAVIER_TOKEN\"\n",
                json!(effective_url)
            ),
            McpTransport::Stdio => "command = \"xavier\"\nargs = [\"mcp\"]\n".to_string(),
        }
    }

    /// Render a standalone snippet (pretty JSON or TOML) for display or copying.
    pub fn render_snippet(self, transport: McpTransport, mcp_url: Option<&str>) -> String {
        if transport == McpTransport::Http && mcp_url.is_none() {
            return String::new();
        }
        match self.format {
            ConfigFormat::Toml => {
                format!(
                    "[mcp_servers.xavier]\n{}",
                    self.toml_section_body(transport, mcp_url)
                )
            }
            ConfigFormat::Json => {
                let entry = self.json_entry(transport, mcp_url);
                let wrapper = json!({
                    self.top_level_key: {
                        "xavier": entry
                    }
                });
                serde_json::to_string_pretty(&wrapper).unwrap_or_else(|_| wrapper.to_string())
            }
        }
    }

    /// CLI command that auto-configures this client and installs the canonical skill.
    pub fn cli_install_command(self) -> String {
        format!(
            "xavier mcp install --client {} --with-skill",
            self.id.slug()
        )
    }
}

/// Validate a configuration document according to its expected format.
pub fn validate_config_content(content: &str, format: ConfigFormat) -> Result<()> {
    match format {
        ConfigFormat::Json => {
            let value: Value =
                serde_json::from_str(content).context("Invalid JSON configuration")?;
            if !value.is_object() {
                bail!("JSON configuration root must be an object");
            }
        }
        ConfigFormat::Toml => {
            let _: toml::Value = toml::from_str(content).context("Invalid TOML configuration")?;
        }
    }
    Ok(())
}

/// Merge a `xavier` entry into an existing JSON config while preserving all unrelated keys.
pub fn merge_json_config(
    existing: Option<&str>,
    top_level_key: &str,
    entry: Value,
) -> Result<String> {
    let mut root = match existing {
        Some(raw) if !raw.trim().is_empty() => {
            let parsed: Value = serde_json::from_str(raw)
                .context("Existing JSON configuration is malformed; refusing to overwrite")?;
            if !parsed.is_object() {
                bail!("Existing JSON configuration root must be a JSON object");
            }
            parsed
        }
        _ => json!({}),
    };

    let root_obj = root
        .as_object_mut()
        .ok_or_else(|| anyhow!("JSON root is not an object"))?;

    let servers_val = root_obj
        .entry(top_level_key.to_string())
        .or_insert_with(|| json!({}));

    let servers_obj = servers_val.as_object_mut().ok_or_else(|| {
        anyhow!("Expected '{top_level_key}' in existing JSON config to be an object")
    })?;

    servers_obj.insert("xavier".to_string(), entry);

    let mut rendered = serde_json::to_string_pretty(&root)?;
    rendered.push('\n');
    validate_config_content(&rendered, ConfigFormat::Json)?;
    Ok(rendered)
}

/// Merge a `[mcp_servers.xavier]` section into an existing TOML config while preserving
/// comments, formatting, and all unrelated keys/tables.
pub fn merge_toml_config(existing: Option<&str>, section_body: &str) -> Result<String> {
    let header = "[mcp_servers.xavier]";
    let raw = existing.unwrap_or("");

    if !raw.trim().is_empty() {
        let _: toml::Value = toml::from_str(raw)
            .context("Existing TOML configuration is malformed; refusing to overwrite")?;
    }

    let formatted_section = format!("{header}\n{}", section_body.trim_end());

    let merged = if raw.trim().is_empty() {
        format!("{formatted_section}\n")
    } else {
        let lines: Vec<&str> = raw.lines().collect();
        let mut start_idx: Option<usize> = None;
        let mut end_idx: Option<usize> = None;

        for (i, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            if start_idx.is_none() {
                if trimmed == header {
                    start_idx = Some(i);
                }
            } else if trimmed.starts_with('[') && trimmed.ends_with(']') {
                end_idx = Some(i);
                break;
            }
        }

        if let Some(start) = start_idx {
            let end = end_idx.unwrap_or(lines.len());
            let mut out_lines: Vec<String> = Vec::with_capacity(lines.len() + 4);
            for line in &lines[..start] {
                out_lines.push((*line).to_string());
            }
            for line in formatted_section.lines() {
                out_lines.push(line.to_string());
            }
            if end < lines.len() {
                out_lines.push(String::new());
                for line in &lines[end..] {
                    out_lines.push((*line).to_string());
                }
            }
            let mut joined = out_lines.join("\n");
            joined.push('\n');
            joined
        } else {
            let mut out = raw.trim_end_matches('\n').to_string();
            out.push_str("\n\n");
            out.push_str(&formatted_section);
            out.push('\n');
            out
        }
    };

    validate_config_content(&merged, ConfigFormat::Toml)?;
    Ok(merged)
}

/// Build a unique timestamped backup path alongside `target`.
fn backup_path_for(target: &Path) -> PathBuf {
    let ts = jiff::Timestamp::now()
        .strftime("%Y%m%dT%H%M%SZ")
        .to_string();
    let file_name = target
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "config".to_string());
    let candidate = target.with_file_name(format!("{file_name}.bak.{ts}"));
    if !candidate.exists() {
        return candidate;
    }
    let nanos = jiff::Timestamp::now().as_nanosecond();
    target.with_file_name(format!("{file_name}.bak.{ts}.{nanos}"))
}

/// Atomically write `content` to `target` with timestamped backup and automatic rollback on failure.
pub fn write_config_atomically(
    target: &Path,
    content: &str,
    format: ConfigFormat,
) -> Result<Option<PathBuf>> {
    validate_config_content(content, format)?;

    let parent = target
        .parent()
        .ok_or_else(|| anyhow!("Target path '{}' has no parent directory", target.display()))?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("Failed to create directory '{}'", parent.display()))?;

    let backup = if target.exists() {
        let bak = backup_path_for(target);
        std::fs::copy(target, &bak).with_context(|| {
            format!(
                "Failed to create backup '{}' before writing '{}'",
                bak.display(),
                target.display()
            )
        })?;
        Some(bak)
    } else {
        None
    };

    let write_result = (|| -> Result<()> {
        let mut tmp = NamedTempFile::new_in(parent).with_context(|| {
            format!("Failed to create temporary file in '{}'", parent.display())
        })?;
        tmp.write_all(content.as_bytes())
            .context("Failed to write merged configuration to temporary file")?;
        tmp.as_file()
            .sync_all()
            .context("Failed to sync temporary configuration file")?;
        tmp.persist(target).map_err(|e| {
            anyhow!(
                "Failed to persist config to '{}': {}",
                target.display(),
                e.error
            )
        })?;

        let written = std::fs::read_to_string(target)
            .with_context(|| format!("Failed to re-read '{}' after write", target.display()))?;
        validate_config_content(&written, format)?;
        Ok(())
    })();

    if let Err(err) = write_result {
        if let Some(ref bak) = backup {
            let _ = std::fs::copy(bak, target);
        }
        return Err(err);
    }

    Ok(backup)
}

/// Render a readable unified-style diff for `--dry-run` output.
pub fn render_simple_diff(path: &Path, old: Option<&str>, new: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!("--- {}\n", path.display()));
    out.push_str(&format!("+++ {} (merged)\n", path.display()));

    let old_lines: Vec<&str> = old.map(|s| s.lines().collect()).unwrap_or_default();
    let new_lines: Vec<&str> = new.lines().collect();

    if old_lines.is_empty() {
        for line in &new_lines {
            out.push_str(&format!("+{line}\n"));
        }
        return out;
    }

    let mut i = 0;
    let mut j = 0;
    while i < old_lines.len() || j < new_lines.len() {
        if i < old_lines.len() && j < new_lines.len() && old_lines[i] == new_lines[j] {
            out.push_str(&format!(" {}\n", old_lines[i]));
            i += 1;
            j += 1;
        } else if j < new_lines.len() && !old_lines[i..].contains(&new_lines[j]) {
            out.push_str(&format!("+{}\n", new_lines[j]));
            j += 1;
        } else if i < old_lines.len() {
            out.push_str(&format!("-{}\n", old_lines[i]));
            i += 1;
        } else {
            out.push_str(&format!("+{}\n", new_lines[j]));
            j += 1;
        }
    }
    out
}

/// Resolve the active MCP endpoint URL from current CLI/env/settings configuration.
pub fn resolve_active_mcp_url() -> (String, Option<String>) {
    let base = resolve_base_url().trim_end_matches('/').to_string();
    let port = resolve_mcp_port(None);
    if port == 0 {
        return (base, None);
    }
    let mcp_url = Url::parse(&base)
        .ok()
        .and_then(|mut parsed| {
            parsed.set_port(Some(port)).ok()?;
            parsed.set_path("/mcp");
            Some(parsed.to_string())
        })
        .unwrap_or_else(|| format!("http://127.0.0.1:{port}/mcp"));
    (base, Some(mcp_url))
}

/// Non-secret token source status.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TokenStatusInfo {
    pub configured: bool,
    pub source: String,
    pub reference: Option<String>,
}

/// Inspect `XAVIER_TOKEN` configuration without ever returning the raw secret.
pub fn resolve_token_status() -> TokenStatusInfo {
    if std::env::var("XAVIER_TOKEN").is_ok_and(|v| !v.trim().is_empty()) {
        TokenStatusInfo {
            configured: true,
            source: "env".to_string(),
            reference: Some("XAVIER_TOKEN".to_string()),
        }
    } else if !xavier::security::auth::resolve_xavier_token()
        .trim()
        .is_empty()
    {
        TokenStatusInfo {
            configured: true,
            source: "vault".to_string(),
            reference: Some("vault:xavier/XAVIER_TOKEN".to_string()),
        }
    } else {
        TokenStatusInfo {
            configured: false,
            source: "unset".to_string(),
            reference: None,
        }
    }
}

/// Result of probing daemon health and live MCP handshake.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonProbeResult {
    pub daemon_online: bool,
    pub health_status: String,
    pub mcp_verified: bool,
    pub mcp_detail: String,
}

/// Probe daemon `/health` and, if reachable, perform a live MCP JSON-RPC `initialize` handshake.
pub async fn probe_daemon_and_mcp(
    base_url: &str,
    mcp_url: Option<&str>,
    token: &str,
) -> DaemonProbeResult {
    let Ok(client) = Client::builder()
        .timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return DaemonProbeResult {
            daemon_online: false,
            health_status: "offline".to_string(),
            mcp_verified: false,
            mcp_detail: "Could not initialize HTTP client".to_string(),
        };
    };

    let mut health_req = client.get(format!("{base_url}/health"));
    if !token.trim().is_empty() {
        health_req = health_req.bearer_auth(token);
    }

    let health_res = match health_req.send().await {
        Ok(res) if res.status().is_success() => res,
        Ok(res) => {
            return DaemonProbeResult {
                daemon_online: true,
                health_status: format!("http_{}", res.status().as_u16()),
                mcp_verified: false,
                mcp_detail: format!("Daemon responded with HTTP {}", res.status().as_u16()),
            };
        }
        Err(_) => {
            return DaemonProbeResult {
                daemon_online: false,
                health_status: "offline".to_string(),
                mcp_verified: false,
                mcp_detail: "Xavier daemon is offline. Start it with: xavier http".to_string(),
            };
        }
    };

    let health_status = health_res
        .json::<Value>()
        .await
        .ok()
        .and_then(|v| v["status"].as_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| "ok".to_string());

    let Some(mcp_endpoint) = mcp_url else {
        return DaemonProbeResult {
            daemon_online: true,
            health_status,
            mcp_verified: false,
            mcp_detail: "MCP HTTP endpoint is disabled (XAVIER_MCP_PORT=0)".to_string(),
        };
    };

    let init_payload = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {
                "name": "xavier-mcp-installer",
                "version": env!("CARGO_PKG_VERSION")
            }
        }
    });

    let mut mcp_req = client.post(mcp_endpoint).json(&init_payload);
    if !token.trim().is_empty() {
        mcp_req = mcp_req.bearer_auth(token);
    }

    match mcp_req.send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<Value>().await {
            Ok(body) if body.get("result").is_some() => DaemonProbeResult {
                daemon_online: true,
                health_status,
                mcp_verified: true,
                mcp_detail: format!("MCP handshake succeeded at {mcp_endpoint}"),
            },
            Ok(body) => DaemonProbeResult {
                daemon_online: true,
                health_status,
                mcp_verified: false,
                mcp_detail: format!("MCP endpoint returned error payload: {body}"),
            },
            Err(e) => DaemonProbeResult {
                daemon_online: true,
                health_status,
                mcp_verified: false,
                mcp_detail: format!("MCP endpoint returned invalid JSON: {e}"),
            },
        },
        Ok(resp) => DaemonProbeResult {
            daemon_online: true,
            health_status,
            mcp_verified: false,
            mcp_detail: format!(
                "MCP handshake failed with HTTP {} at {mcp_endpoint}",
                resp.status().as_u16()
            ),
        },
        Err(e) => DaemonProbeResult {
            daemon_online: true,
            health_status,
            mcp_verified: false,
            mcp_detail: format!("MCP endpoint unreachable at {mcp_endpoint}: {e}"),
        },
    }
}

/// Options for `xavier mcp install`.
#[derive(Debug, Clone)]
pub struct McpInstallOptions {
    pub clients: Vec<String>,
    pub transport: McpTransport,
    pub dry_run: bool,
    pub verify: bool,
    pub with_skill: bool,
    pub as_json: bool,
}

/// Per-client outcome of an install operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientInstallOutcome {
    pub client: String,
    pub display_name: String,
    pub transport: String,
    pub config_path: Option<String>,
    pub backup_path: Option<String>,
    pub skill_path: Option<String>,
    pub status: String,
    pub diff: Option<String>,
}

/// Resolve canonical skill markdown content from disk or embedded fallback.
pub fn resolve_skill_content(skill_name: &str) -> Result<String> {
    if skill_name.contains('/') || skill_name.contains('\\') || skill_name.contains("..") {
        bail!("Invalid skill name '{skill_name}'");
    }

    if let Ok(cwd) = std::env::current_dir() {
        let local = cwd.join("skills").join(skill_name).join("SKILL.md");
        if local.is_file() {
            return std::fs::read_to_string(&local)
                .with_context(|| format!("Failed to read skill file '{}'", local.display()));
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().take(5) {
            let candidate = ancestor.join("skills").join(skill_name).join("SKILL.md");
            if candidate.is_file() {
                return std::fs::read_to_string(&candidate).with_context(|| {
                    format!("Failed to read skill file '{}'", candidate.display())
                });
            }
        }
    }

    if skill_name == "xavier-cognitive-memory" {
        return Ok(EMBEDDED_COGNITIVE_MEMORY_SKILL.to_string());
    }

    bail!("Skill '{skill_name}' not found under skills/{skill_name}/SKILL.md")
}

/// Resolve skill destination paths for named clients (`hermes`, `gemini`, editors, or `all`).
pub fn resolve_skill_targets(
    clients: &[String],
    skill_name: &str,
    os: TargetOs,
    paths: &HostPaths,
) -> Result<Vec<(String, PathBuf)>> {
    let mut out = Vec::new();
    let mut seen_paths = HashSet::new();

    for raw in clients {
        for part in raw.split(',') {
            let trimmed = part.trim().to_ascii_lowercase();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed == "all" {
                for editor in McpClientId::ALL_EDITORS {
                    if let Some(p) =
                        ClientProfile::for_client(editor).skill_path(skill_name, os, paths)
                    {
                        if seen_paths.insert(p.clone()) {
                            out.push((editor.slug().to_string(), p));
                        }
                    }
                }
                for (label, p) in [
                    (
                        "hermes".to_string(),
                        paths
                            .home
                            .join(".hermes")
                            .join("skills")
                            .join(skill_name)
                            .join("SKILL.md"),
                    ),
                    (
                        "gemini".to_string(),
                        paths
                            .home
                            .join(".gemini")
                            .join("config")
                            .join("skills")
                            .join(skill_name)
                            .join("SKILL.md"),
                    ),
                ] {
                    if seen_paths.insert(p.clone()) {
                        out.push((label, p));
                    }
                }
            } else if trimmed == "hermes" {
                let p = paths
                    .home
                    .join(".hermes")
                    .join("skills")
                    .join(skill_name)
                    .join("SKILL.md");
                if seen_paths.insert(p.clone()) {
                    out.push(("hermes".to_string(), p));
                }
            } else if trimmed == "gemini" || trimmed == "antigravity" {
                let p = paths
                    .home
                    .join(".gemini")
                    .join("config")
                    .join("skills")
                    .join(skill_name)
                    .join("SKILL.md");
                if seen_paths.insert(p.clone()) {
                    out.push(("gemini".to_string(), p));
                }
            } else {
                let id = McpClientId::parse(&trimmed)?;
                if let Some(p) = ClientProfile::for_client(id).skill_path(skill_name, os, paths) {
                    if seen_paths.insert(p.clone()) {
                        out.push((id.slug().to_string(), p));
                    }
                }
            }
        }
    }

    if out.is_empty() {
        bail!(
            "No skill target directories resolved for clients: {:?}",
            clients
        );
    }

    Ok(out)
}

/// Atomically install a canonical skill file to `dest`.
pub fn write_skill_atomically(dest: &Path, content: &str) -> Result<()> {
    let parent = dest
        .parent()
        .ok_or_else(|| anyhow!("Skill path '{}' has no parent directory", dest.display()))?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("Failed to create skill directory '{}'", parent.display()))?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(content.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(dest).map_err(|e| {
        anyhow!(
            "Failed to install skill to '{}': {}",
            dest.display(),
            e.error
        )
    })?;
    Ok(())
}

/// Run `xavier skills install`.
pub fn run_skills_install(skill_name: &str, clients: &[String], dry_run: bool) -> Result<()> {
    let paths = HostPaths::from_env()?;
    let os = TargetOs::current();
    let content = resolve_skill_content(skill_name)?;
    let targets = resolve_skill_targets(clients, skill_name, os, &paths)?;

    for (client_label, dest) in &targets {
        if dry_run {
            println!(
                "[dry-run] Would install skill '{skill_name}' for {client_label} -> {}",
                dest.display()
            );
        } else {
            write_skill_atomically(dest, &content)?;
            println!(
                "Installed skill '{skill_name}' for {client_label} -> {}",
                dest.display()
            );
        }
    }

    Ok(())
}

/// Execute `xavier mcp install`.
pub async fn run_mcp_install(opts: McpInstallOptions) -> Result<()> {
    let selected = McpClientId::resolve_selection(&opts.clients)?;
    let paths = HostPaths::from_env()?;
    let os = TargetOs::current();
    let (base_url, mcp_url) = resolve_active_mcp_url();
    let token = xavier::security::auth::resolve_xavier_token();

    let skill_content = if opts.with_skill {
        Some(resolve_skill_content("xavier-cognitive-memory")?)
    } else {
        None
    };

    let mut outcomes = Vec::new();

    for client_id in selected {
        let profile = ClientProfile::for_client(client_id);
        let Some(target_path) = profile.config_path(os, &paths) else {
            let snippet = profile.render_snippet(opts.transport, mcp_url.as_deref());
            if !opts.as_json {
                println!(
                    "Generic MCP configuration (copy into your client's MCP settings):\n\n{snippet}\n"
                );
            }
            outcomes.push(ClientInstallOutcome {
                client: client_id.slug().to_string(),
                display_name: client_id.display_name().to_string(),
                transport: opts.transport.as_str().to_string(),
                config_path: None,
                backup_path: None,
                skill_path: None,
                status: "snippet_only".to_string(),
                diff: Some(snippet),
            });
            continue;
        };

        let existing = if target_path.exists() {
            Some(std::fs::read_to_string(&target_path).with_context(|| {
                format!("Failed to read existing config '{}'", target_path.display())
            })?)
        } else {
            None
        };

        let merged = match profile.format {
            ConfigFormat::Json => {
                let entry = profile.json_entry(opts.transport, mcp_url.as_deref());
                merge_json_config(existing.as_deref(), profile.top_level_key, entry)?
            }
            ConfigFormat::Toml => {
                let body = profile.toml_section_body(opts.transport, mcp_url.as_deref());
                merge_toml_config(existing.as_deref(), &body)?
            }
        };

        let diff = render_simple_diff(&target_path, existing.as_deref(), &merged);

        if opts.dry_run {
            let skill_dest = if opts.with_skill {
                profile
                    .skill_path("xavier-cognitive-memory", os, &paths)
                    .map(|p| p.display().to_string())
            } else {
                None
            };
            if !opts.as_json {
                println!(
                    "[dry-run] {} ({})\nTarget: {}\n{}",
                    client_id.display_name(),
                    opts.transport.as_str(),
                    target_path.display(),
                    diff
                );
                if let Some(ref sp) = skill_dest {
                    println!("[dry-run] Skill target: {sp}\n");
                }
            }
            outcomes.push(ClientInstallOutcome {
                client: client_id.slug().to_string(),
                display_name: client_id.display_name().to_string(),
                transport: opts.transport.as_str().to_string(),
                config_path: Some(target_path.display().to_string()),
                backup_path: None,
                skill_path: skill_dest,
                status: "dry_run".to_string(),
                diff: Some(diff),
            });
            continue;
        }

        let backup = write_config_atomically(&target_path, &merged, profile.format)?;

        let installed_skill = if let Some(ref content) = skill_content {
            if let Some(skill_dest) = profile.skill_path("xavier-cognitive-memory", os, &paths) {
                write_skill_atomically(&skill_dest, content)?;
                Some(skill_dest.display().to_string())
            } else {
                None
            }
        } else {
            None
        };

        if !opts.as_json {
            println!(
                "Configured {} ({}) -> {}",
                client_id.display_name(),
                opts.transport.as_str(),
                target_path.display()
            );
            if let Some(ref bak) = backup {
                println!("  Backup: {}", bak.display());
            }
            if let Some(ref sp) = installed_skill {
                println!("  Skill installed: {sp}");
            }
        }

        outcomes.push(ClientInstallOutcome {
            client: client_id.slug().to_string(),
            display_name: client_id.display_name().to_string(),
            transport: opts.transport.as_str().to_string(),
            config_path: Some(target_path.display().to_string()),
            backup_path: backup.map(|p| p.display().to_string()),
            skill_path: installed_skill,
            status: "installed".to_string(),
            diff: None,
        });
    }

    let probe = probe_daemon_and_mcp(&base_url, mcp_url.as_deref(), &token).await;

    if opts.as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": 1,
                "base_url": base_url,
                "mcp_url": mcp_url,
                "dry_run": opts.dry_run,
                "token_status": resolve_token_status(),
                "probe": probe,
                "results": outcomes,
            }))?
        );
    } else if !probe.daemon_online {
        println!(
            "\nNotice: Xavier daemon is currently offline ({base_url}). Configuration was generated without requiring a running server.\nStart the daemon with: xavier http"
        );
    } else if probe.mcp_verified {
        println!("\nVerified: {}", probe.mcp_detail);
    } else {
        println!(
            "\nDaemon online ({}), MCP check: {}",
            probe.health_status, probe.mcp_detail
        );
    }

    if opts.verify && !probe.mcp_verified {
        bail!("MCP verification failed: {}", probe.mcp_detail);
    }

    Ok(())
}

/// Client setup item returned by `GET /api/mcp/setup`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpSetupClientEntry {
    pub id: String,
    pub name: String,
    pub format: String,
    pub config_path: String,
    pub default_transport: String,
    pub http_snippet: String,
    pub stdio_snippet: String,
    pub cli_command: String,
}

/// Read-only response payload for `GET /api/mcp/setup`.
/// Never contains any raw `XAVIER_TOKEN` secret.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpSetupPayload {
    pub mcp_url: Option<String>,
    pub mcp_enabled: bool,
    pub token_status: TokenStatusInfo,
    pub clients: Vec<McpSetupClientEntry>,
}

/// Build the read-only Panel UI MCP setup payload for all 8 supported editors.
pub fn build_mcp_setup_payload() -> McpSetupPayload {
    let (_base, mcp_url) = resolve_active_mcp_url();
    let token_status = resolve_token_status();
    let effective_url = mcp_url.as_deref().unwrap_or("http://127.0.0.1:8100/mcp");

    let clients = McpClientId::ALL_EDITORS
        .iter()
        .map(|&id| {
            let profile = ClientProfile::for_client(id);
            McpSetupClientEntry {
                id: id.slug().to_string(),
                name: id.display_name().to_string(),
                format: profile.format.as_str().to_string(),
                config_path: profile.display_path.unwrap_or("~/.mcp.json").to_string(),
                default_transport: profile.default_transport.as_str().to_string(),
                http_snippet: profile.render_snippet(McpTransport::Http, Some(effective_url)),
                stdio_snippet: profile.render_snippet(McpTransport::Stdio, Some(effective_url)),
                cli_command: profile.cli_install_command(),
            }
        })
        .collect();

    McpSetupPayload {
        mcp_enabled: mcp_url.is_some(),
        mcp_url,
        token_status,
        clients,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn json_merge_preserves_unrelated_keys_and_sibling_servers() {
        let existing = r#"{
  "theme": "dark",
  "mcpServers": {
    "github": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-github"]
    }
  }
}"#;
        let profile = ClientProfile::for_client(McpClientId::Cursor);
        let entry = profile.json_entry(McpTransport::Http, Some("http://127.0.0.1:8100/mcp"));
        let merged = merge_json_config(Some(existing), profile.top_level_key, entry).unwrap();
        let parsed: Value = serde_json::from_str(&merged).unwrap();

        assert_eq!(parsed["theme"], "dark");
        assert_eq!(parsed["mcpServers"]["github"]["command"], "npx");
        assert_eq!(
            parsed["mcpServers"]["xavier"]["url"],
            "http://127.0.0.1:8100/mcp"
        );
        assert_eq!(
            parsed["mcpServers"]["xavier"]["headers"]["Authorization"],
            "Bearer ${XAVIER_TOKEN}"
        );
    }

    #[test]
    fn toml_merge_preserves_comments_and_unrelated_tables() {
        let existing = r#"# User Codex config
model = "o4-mini"

[mcp_servers.other]
url = "http://127.0.0.1:9000/mcp"
"#;
        let profile = ClientProfile::for_client(McpClientId::Codex);
        let body = profile.toml_section_body(McpTransport::Http, Some("http://127.0.0.1:8100/mcp"));
        let merged = merge_toml_config(Some(existing), &body).unwrap();

        assert!(merged.contains("# User Codex config"));
        assert!(merged.contains("model = \"o4-mini\""));
        assert!(merged.contains("[mcp_servers.other]"));
        assert!(merged.contains("[mcp_servers.xavier]"));
        assert!(merged.contains("bearer_token_env_var = \"XAVIER_TOKEN\""));

        let parsed: toml::Value = toml::from_str(&merged).unwrap();
        assert_eq!(
            parsed["mcp_servers"]["xavier"]["url"].as_str(),
            Some("http://127.0.0.1:8100/mcp")
        );
        assert_eq!(
            parsed["mcp_servers"]["other"]["url"].as_str(),
            Some("http://127.0.0.1:9000/mcp")
        );

        // Re-merging updates the existing xavier section without duplicating it
        let updated_body =
            profile.toml_section_body(McpTransport::Stdio, Some("http://127.0.0.1:8100/mcp"));
        let merged_again = merge_toml_config(Some(&merged), &updated_body).unwrap();
        assert_eq!(merged_again.matches("[mcp_servers.xavier]").count(), 1);
        assert!(merged_again.contains("command = \"xavier\""));
    }

    #[test]
    fn malformed_json_and_toml_are_rejected_without_touching_disk() {
        assert!(merge_json_config(Some("{invalid json"), "mcpServers", json!({})).is_err());
        assert!(merge_toml_config(Some("[broken\nkey = "), "url = \"http://x\"").is_err());
    }

    #[test]
    fn atomic_write_creates_backup_and_rolls_back_on_validation_failure() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("mcp.json");
        let original = "{\n  \"existing\": true\n}\n";
        std::fs::write(&target, original).unwrap();

        // Attempt to write invalid JSON: must fail and leave original intact
        let err = write_config_atomically(&target, "{not valid json", ConfigFormat::Json);
        assert!(err.is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), original);

        // Valid write succeeds and creates a timestamped backup
        let updated = "{\n  \"existing\": true,\n  \"mcpServers\": {}\n}\n";
        let backup = write_config_atomically(&target, updated, ConfigFormat::Json)
            .unwrap()
            .expect("backup should be created for existing file");
        assert!(backup.exists());
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), updated);
    }

    #[test]
    fn os_specific_config_paths_resolve_across_macos_linux_and_windows() {
        let unix_paths = HostPaths {
            home: PathBuf::from("/Users/dev"),
            app_data: None,
        };
        let win_paths = HostPaths {
            home: PathBuf::from("C:/Users/dev"),
            app_data: Some(PathBuf::from("C:/Users/dev/AppData/Roaming")),
        };

        let claude_desktop = ClientProfile::for_client(McpClientId::ClaudeDesktop);
        assert_eq!(
            claude_desktop.config_path(TargetOs::MacOs, &unix_paths),
            Some(PathBuf::from(
                "/Users/dev/Library/Application Support/Claude/claude_desktop_config.json"
            ))
        );
        assert_eq!(
            claude_desktop.config_path(TargetOs::Linux, &unix_paths),
            Some(PathBuf::from(
                "/Users/dev/.config/Claude/claude_desktop_config.json"
            ))
        );
        assert_eq!(
            claude_desktop.config_path(TargetOs::Windows, &win_paths),
            Some(PathBuf::from(
                "C:/Users/dev/AppData/Roaming/Claude/claude_desktop_config.json"
            ))
        );

        let vscode = ClientProfile::for_client(McpClientId::Vscode);
        assert_eq!(
            vscode.config_path(TargetOs::MacOs, &unix_paths),
            Some(PathBuf::from(
                "/Users/dev/Library/Application Support/Code/User/mcp.json"
            ))
        );
        assert_eq!(
            vscode.config_path(TargetOs::Linux, &unix_paths),
            Some(PathBuf::from("/Users/dev/.config/Code/User/mcp.json"))
        );
        assert_eq!(
            vscode.config_path(TargetOs::Windows, &win_paths),
            Some(PathBuf::from(
                "C:/Users/dev/AppData/Roaming/Code/User/mcp.json"
            ))
        );

        let cline = ClientProfile::for_client(McpClientId::Cline);
        assert!(cline
            .config_path(TargetOs::Windows, &win_paths)
            .unwrap()
            .to_string_lossy()
            .contains("saoudrizwan.claude-dev"));

        assert_eq!(
            ClientProfile::for_client(McpClientId::Generic)
                .config_path(TargetOs::Linux, &unix_paths),
            None
        );
    }

    #[test]
    fn mcp_setup_payload_contains_all_eight_editors_and_no_raw_secret() {
        let payload = build_mcp_setup_payload();
        assert_eq!(payload.clients.len(), 8);
        let serialized = serde_json::to_string(&payload).unwrap();
        let raw_token = xavier::security::auth::resolve_xavier_token();
        if !raw_token.trim().is_empty() {
            assert!(!serialized.contains(&raw_token));
        }
        assert!(serialized.contains("xavier mcp install --client cursor --with-skill"));
    }

    #[test]
    fn canonical_skill_install_writes_valid_skill_md() {
        let dir = tempdir().unwrap();
        let dest = dir
            .path()
            .join(".cursor")
            .join("skills")
            .join("xavier-cognitive-memory")
            .join("SKILL.md");
        let content = resolve_skill_content("xavier-cognitive-memory").unwrap();
        assert!(content.contains("xavier-cognitive-memory"));
        write_skill_atomically(&dest, &content).unwrap();
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), content);
    }
}
