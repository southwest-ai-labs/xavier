//! Shared MCP client profile registry, atomic config installer, and `/api/mcp/setup` payload.

use crate::cli::commands::enums::{McpCommand, McpTransportArg};
use crate::cli::config::{resolve_base_url, resolve_mcp_port};
use anyhow::{anyhow, bail, Context, Result};
use reqwest::Url;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

const EMBEDDED_SKILL: &str = include_str!("../../skills/xavier-cognitive-memory/SKILL.md");
const DEFAULT_MCP_URL: &str = "http://127.0.0.1:8100/mcp";
const SKILL_REL: &str = "skills/xavier-cognitive-memory/SKILL.md";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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

/// (id, slug, name, is_toml, top_key, default_stdio, display_path, skill_dir)
#[allow(clippy::type_complexity)]
#[rustfmt::skip]
const PROFILES: [(McpClientId, &str, &str, bool, &str, bool, Option<&str>, Option<&str>); 9] = [
    (McpClientId::Claude, "claude", "Claude Code", false, "mcpServers", false, Some("~/.claude.json"), Some(".claude")),
    (McpClientId::ClaudeDesktop, "claude-desktop", "Claude Desktop", false, "mcpServers", true, Some("~/Library/Application Support/Claude/claude_desktop_config.json"), Some(".claude")),
    (McpClientId::Cursor, "cursor", "Cursor", false, "mcpServers", false, Some("~/.cursor/mcp.json"), Some(".cursor")),
    (McpClientId::Windsurf, "windsurf", "Windsurf", false, "mcpServers", false, Some("~/.codeium/windsurf/mcp_config.json"), Some(".codeium/windsurf")),
    (McpClientId::Cline, "cline", "Cline", false, "mcpServers", false, Some("~/.config/Code/User/globalStorage/saoudrizwan.claude-dev/settings/cline_mcp_settings.json"), Some(".cline")),
    (McpClientId::Codex, "codex", "Codex", true, "mcp_servers", false, Some("~/.codex/config.toml"), Some(".codex")),
    (McpClientId::Opencode, "opencode", "OpenCode", false, "mcp", false, Some("~/.config/opencode/opencode.json"), Some(".config/opencode")),
    (McpClientId::Vscode, "vscode", "VS Code", false, "servers", false, Some("~/.config/Code/User/mcp.json"), Some(".copilot")),
    (McpClientId::Generic, "generic", "Generic", false, "mcpServers", false, None, None),
];

impl McpClientId {
    pub fn parse(raw: &str) -> Result<Self> {
        let s = raw.trim().to_ascii_lowercase();
        if let Some(r) = PROFILES.iter().find(|r| r.1 == s) {
            return Ok(r.0);
        }
        match s.as_str() {
            "claude-code" | "claudecode" => Ok(Self::Claude),
            "claude_desktop" | "claudedesktop" => Ok(Self::ClaudeDesktop),
            "open-code" => Ok(Self::Opencode),
            "vs-code" | "code" => Ok(Self::Vscode),
            _ => bail!("Unknown MCP client '{raw}'"),
        }
    }

    pub fn resolve_selection(inputs: &[String]) -> Result<Vec<Self>> {
        let (mut out, mut seen) = (Vec::new(), HashSet::new());
        for p in inputs.iter().flat_map(|r| r.split(',')).map(str::trim) {
            if p.eq_ignore_ascii_case("all") {
                out.extend(
                    PROFILES[..8]
                        .iter()
                        .map(|r| r.0)
                        .filter(|e| seen.insert(*e)),
                );
            } else if !p.is_empty() {
                let id = Self::parse(p)?;
                if seen.insert(id) {
                    out.push(id);
                }
            }
        }
        if out.is_empty() {
            bail!("At least one --client value is required");
        }
        Ok(out)
    }

    pub fn config_path(self, os: &str, h: &Path, ad: Option<&Path>) -> Option<PathBuf> {
        let root = os_root(os, h, ad);
        Some(match self {
            Self::Claude => h.join(".claude.json"),
            Self::ClaudeDesktop => root.join("Claude/claude_desktop_config.json"),
            Self::Cursor => h.join(".cursor/mcp.json"),
            Self::Windsurf => h.join(".codeium/windsurf/mcp_config.json"),
            Self::Cline => root.join(
                "Code/User/globalStorage/saoudrizwan.claude-dev/settings/cline_mcp_settings.json",
            ),
            Self::Codex => h.join(".codex/config.toml"),
            Self::Opencode if os == "windows" => root.join("opencode/opencode.json"),
            Self::Opencode => h.join(".config/opencode/opencode.json"),
            Self::Vscode => root.join("Code/User/mcp.json"),
            Self::Generic => return None,
        })
    }

    pub fn skill_path(self, os: &str, h: &Path, ad: Option<&Path>) -> Option<PathBuf> {
        let base = if self == Self::Opencode && os == "windows" {
            os_root(os, h, ad).join("opencode")
        } else {
            h.join(PROFILES[self as usize].7?)
        };
        Some(base.join(SKILL_REL))
    }

    pub fn json_entry(self, stdio: bool, mcp_url: Option<&str>) -> Value {
        let url = mcp_url.unwrap_or(DEFAULT_MCP_URL);
        let tok = match self {
            Self::Opencode => "{env:XAVIER_TOKEN}",
            Self::Vscode => "${env:XAVIER_TOKEN}",
            _ => "${XAVIER_TOKEN}",
        };
        let auth = format!("Bearer {tok}");
        let env = json!({"XAVIER_TOKEN": tok, "XAVIER_WORKSPACE_DIR": "."});
        match (self, stdio) {
            (Self::Opencode, false) => {
                json!({"type":"remote","url":url,"enabled":true,"oauth":false,"headers":{"Authorization":auth}})
            }
            (Self::Opencode, true) => {
                json!({"type":"local","command":["xavier","mcp"],"enabled":true,"environment":env})
            }
            (Self::Vscode, true) => {
                json!({"type":"stdio","command":"xavier","args":["mcp"],"env":env})
            }
            (_, false) => json!({"type":"http","url":url,"headers":{"Authorization":auth}}),
            (_, true) => json!({"command":"xavier","args":["mcp"],"env":env}),
        }
    }

    pub fn toml_body(self, stdio: bool, mcp_url: Option<&str>) -> String {
        if stdio {
            "command = \"xavier\"\nargs = [\"mcp\"]\n".into()
        } else {
            format!(
                "url = {}\nbearer_token_env_var = \"XAVIER_TOKEN\"\n",
                json!(mcp_url.unwrap_or(DEFAULT_MCP_URL))
            )
        }
    }

    pub fn render_snippet(self, stdio: bool, mcp_url: Option<&str>) -> String {
        if !stdio && mcp_url.is_none() {
            return String::new();
        }
        let r = PROFILES[self as usize];
        if r.3 {
            format!("[mcp_servers.xavier]\n{}", self.toml_body(stdio, mcp_url))
        } else {
            let w = json!({ r.4: { "xavier": self.json_entry(stdio, mcp_url) } });
            serde_json::to_string_pretty(&w).unwrap_or_else(|_| w.to_string())
        }
    }
}

fn os_root(os: &str, h: &Path, ad: Option<&Path>) -> PathBuf {
    match os {
        "macos" => h.join("Library/Application Support"),
        "windows" => ad.map_or_else(|| h.join("AppData/Roaming"), Path::to_path_buf),
        _ => h.join(".config"),
    }
}

fn validate(content: &str, is_toml: bool) -> Result<()> {
    if is_toml {
        let _: toml::Value = toml::from_str(content).context("Invalid TOML")?;
    } else if !serde_json::from_str::<Value>(content)
        .context("Invalid JSON")?
        .is_object()
    {
        bail!("JSON root must be an object");
    }
    Ok(())
}

pub fn merge_json_config(existing: Option<&str>, key: &str, entry: Value) -> Result<String> {
    let mut root = match existing.filter(|s| !s.trim().is_empty()) {
        Some(raw) => {
            validate(raw, false)?;
            serde_json::from_str::<Value>(raw)?
        }
        None => json!({}),
    };
    root.as_object_mut()
        .ok_or_else(|| anyhow!("JSON root not object"))?
        .entry(key.to_string())
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| anyhow!("'{key}' not object"))?
        .insert("xavier".into(), entry);
    let out = format!("{}\n", serde_json::to_string_pretty(&root)?);
    validate(&out, false)?;
    Ok(out)
}

pub fn merge_toml_config(existing: Option<&str>, body: &str) -> Result<String> {
    let (hdr, raw) = ("[mcp_servers.xavier]", existing.unwrap_or(""));
    if !raw.trim().is_empty() {
        validate(raw, true)?;
    }
    let sec = format!("{hdr}\n{}", body.trim_end());
    let lines: Vec<&str> = raw.lines().collect();
    let merged = if raw.trim().is_empty() {
        format!("{sec}\n")
    } else if let Some(s) = lines.iter().position(|l| l.trim() == hdr) {
        let e = lines[s + 1..]
            .iter()
            .position(|l| l.trim().starts_with('[') && l.trim().ends_with(']'))
            .map_or(lines.len(), |o| s + 1 + o);
        let mut out: Vec<&str> = lines[..s].iter().copied().chain(sec.lines()).collect();
        if e < lines.len() {
            out.push("");
            out.extend(&lines[e..]);
        }
        format!("{}\n", out.join("\n"))
    } else {
        format!("{}\n\n{sec}\n", raw.trim_end_matches('\n'))
    };
    validate(&merged, true)?;
    Ok(merged)
}

fn persist_atomically(dest: &Path, content: &str) -> Result<()> {
    let parent = dest.parent().ok_or_else(|| anyhow!("No parent dir"))?;
    std::fs::create_dir_all(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(content.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(dest)
        .map_err(|e| anyhow!("Persist failed: {}", e.error))?;
    Ok(())
}

pub fn write_config_atomically(
    target: &Path,
    content: &str,
    is_toml: bool,
) -> Result<Option<PathBuf>> {
    validate(content, is_toml)?;
    let bak = if target.exists() {
        let n = target.file_name().unwrap_or_default().to_string_lossy();
        let p = target.with_file_name(format!(
            "{n}.bak.{}",
            jiff::Timestamp::now().as_nanosecond()
        ));
        std::fs::copy(target, &p)?;
        Some(p)
    } else {
        None
    };
    let res = persist_atomically(target, content)
        .and_then(|()| validate(&std::fs::read_to_string(target)?, is_toml));
    if let Err(err) = res {
        if let Some(ref p) = bak {
            let _ = std::fs::copy(p, target);
        }
        return Err(err);
    }
    Ok(bak)
}

pub fn resolve_active_mcp_url() -> Option<String> {
    let port = resolve_mcp_port(None);
    if port == 0 {
        return None;
    }
    let base = resolve_base_url();
    let mcp = Url::parse(&base).ok().and_then(|mut u| {
        u.set_port(Some(port)).ok()?;
        u.set_path("/mcp");
        Some(u.to_string())
    });
    Some(mcp.unwrap_or_else(|| format!("http://127.0.0.1:{port}/mcp")))
}

pub fn resolve_token_status() -> Value {
    if std::env::var("XAVIER_TOKEN").is_ok_and(|v| !v.trim().is_empty()) {
        json!({"configured": true, "source": "env", "reference": "XAVIER_TOKEN"})
    } else if !xavier::security::auth::resolve_xavier_token()
        .trim()
        .is_empty()
    {
        json!({"configured": true, "source": "vault", "reference": "vault:xavier/XAVIER_TOKEN"})
    } else {
        json!({"configured": false, "source": "unset", "reference": null})
    }
}

fn load_skill() -> String {
    std::env::current_dir()
        .ok()
        .map(|d| d.join(SKILL_REL))
        .filter(|p| p.is_file())
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_else(|| EMBEDDED_SKILL.into())
}

pub async fn run_mcp_install(cmd: &McpCommand) -> Result<()> {
    let McpCommand::Install {
        client,
        transport,
        dry_run,
        with_skill,
        json: as_json,
    } = cmd;
    let stdio = matches!(transport, McpTransportArg::Stdio);
    let env_p = |k| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let home = env_p("HOME")
        .or_else(dirs::home_dir)
        .ok_or_else(|| anyhow!("No home dir"))?;
    let ad = env_p("APPDATA").or_else(dirs::config_dir);
    let (os, mcp_url, skill) = (
        std::env::consts::OS,
        resolve_active_mcp_url(),
        with_skill.then(load_skill),
    );
    let mut results = Vec::new();
    for id in McpClientId::resolve_selection(client)? {
        let (_, slug, name, is_toml, key, _, _, _) = PROFILES[id as usize];
        let Some(target) = id.config_path(os, &home, ad.as_deref()) else {
            let s = id.render_snippet(stdio, mcp_url.as_deref());
            if !as_json {
                println!("Generic MCP config:\n\n{s}\n");
            }
            results.push(json!({"client": slug, "status": "snippet_only", "snippet": s}));
            continue;
        };
        let prev = target
            .exists()
            .then(|| std::fs::read_to_string(&target))
            .transpose()?;
        let merged = if is_toml {
            merge_toml_config(prev.as_deref(), &id.toml_body(stdio, mcp_url.as_deref()))?
        } else {
            merge_json_config(
                prev.as_deref(),
                key,
                id.json_entry(stdio, mcp_url.as_deref()),
            )?
        };
        let sk = with_skill
            .then(|| id.skill_path(os, &home, ad.as_deref()))
            .flatten();
        let bak = if *dry_run {
            if !as_json {
                println!("[dry-run] {name} -> {}\n{merged}", target.display());
            }
            None
        } else {
            let b = write_config_atomically(&target, &merged, is_toml)?;
            if let (Some(c), Some(d)) = (&skill, &sk) {
                persist_atomically(d, c)?;
            }
            if !as_json {
                println!("Configured {name} -> {}", target.display());
            }
            b
        };
        let st = if *dry_run { "dry_run" } else { "installed" };
        results.push(json!({"client": slug, "status": st, "config_path": target, "backup_path": bak, "skill_path": sk}));
    }
    if *as_json {
        let out = json!({"schema_version":1,"base_url":resolve_base_url(),"mcp_url":mcp_url,"dry_run":dry_run,"token_status":resolve_token_status(),"results":results});
        println!("{}", serde_json::to_string_pretty(&out)?);
    }
    Ok(())
}

pub fn build_mcp_setup_payload() -> Value {
    let mcp_url = resolve_active_mcp_url();
    let url = mcp_url.as_deref().unwrap_or(DEFAULT_MCP_URL);
    let clients: Vec<Value> = PROFILES[..8]
        .iter()
        .map(|r| {
            json!({
                "id": r.1, "name": r.2, "format": if r.3 { "toml" } else { "json" },
                "config_path": r.6.unwrap_or("~/.mcp.json"),
                "default_transport": if r.5 { "stdio" } else { "http" },
                "http_snippet": r.0.render_snippet(false, Some(url)),
                "stdio_snippet": r.0.render_snippet(true, Some(url)),
                "cli_command": format!("xavier mcp install --client {} --with-skill", r.1),
            })
        })
        .collect();
    json!({"mcp_url": mcp_url, "mcp_enabled": mcp_url.is_some(), "token_status": resolve_token_status(), "clients": clients})
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn merges_validation_and_atomic_backup_work() {
        let e = McpClientId::Cursor.json_entry(false, Some(DEFAULT_MCP_URL));
        let raw = r#"{"theme":"dark","mcpServers":{"gh":{"command":"npx"}}}"#;
        let out = merge_json_config(Some(raw), "mcpServers", e).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["mcpServers"]["gh"]["command"], "npx");
        assert_eq!(
            v["mcpServers"]["xavier"]["headers"]["Authorization"],
            "Bearer ${XAVIER_TOKEN}"
        );
        let tin = "# User\nmodel = \"o4-mini\"\n\n[mcp_servers.other]\nurl = \"http://127.0.0.1:9000/mcp\"\n";
        let tb = |s| McpClientId::Codex.toml_body(s, Some(DEFAULT_MCP_URL));
        let m1 = merge_toml_config(Some(tin), &tb(false)).unwrap();
        assert!(m1.contains("# User") && m1.contains("[mcp_servers.other]"));
        let m2 = merge_toml_config(Some(&m1), &tb(true)).unwrap();
        assert_eq!(m2.matches("[mcp_servers.xavier]").count(), 1);
        assert!(m2.contains("command = \"xavier\""));
        assert!(merge_json_config(Some("{bad"), "mcpServers", json!({})).is_err());
        assert!(merge_toml_config(Some("[bad\nk = "), "url = \"http://x\"").is_err());
        let dir = tempdir().unwrap();
        let p = dir.path().join("mcp.json");
        let rd = |f: &Path| std::fs::read_to_string(f).unwrap();
        std::fs::write(&p, "{\"a\":1}\n").unwrap();
        assert!(write_config_atomically(&p, "{bad", false).is_err());
        let bak = write_config_atomically(&p, "{\"a\":2}\n", false).unwrap();
        assert_eq!(rd(&bak.unwrap()), "{\"a\":1}\n");
        assert_eq!(rd(&p), "{\"a\":2}\n");
    }

    #[test]
    fn os_paths_payload_and_skill_install_work() {
        let (uh, wh) = (Path::new("/Users/dev"), Path::new("C:/Users/dev"));
        let wa = Path::new("C:/Users/dev/AppData/Roaming");
        let cp = |os, h, a| McpClientId::ClaudeDesktop.config_path(os, h, a).unwrap();
        let tail = "Claude/claude_desktop_config.json";
        assert_eq!(
            cp("macos", uh, None),
            uh.join("Library/Application Support").join(tail)
        );
        assert_eq!(cp("linux", uh, None), uh.join(".config").join(tail));
        assert_eq!(cp("windows", wh, Some(wa)), wa.join(tail));
        assert!(McpClientId::Generic
            .config_path("linux", uh, None)
            .is_none());
        let payload = build_mcp_setup_payload();
        assert_eq!(payload["clients"].as_array().unwrap().len(), 8);
        let raw = xavier::security::auth::resolve_xavier_token();
        assert!(raw.trim().is_empty() || !payload.to_string().contains(&raw));
        let dir = tempdir().unwrap();
        let (dest, content) = (dir.path().join("SKILL.md"), load_skill());
        persist_atomically(&dest, &content).unwrap();
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), content);
    }
}
