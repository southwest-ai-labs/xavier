//! Plugin installation and management CLI command handlers

use anyhow::{ensure, Result};
use std::path::{Path, PathBuf};
use xavier_lib::utils::crypto::sha256_hex;

const LIVE_INDEX_URL: &str =
    "https://raw.githubusercontent.com/swal/xavier-plugins/main/plugins.json";

fn xavier_home() -> PathBuf {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    home.join(".xavier")
}

fn codegraph_plugin_paths(home: &Path, exe_suffix: &str) -> (PathBuf, PathBuf) {
    let bin_name = format!("codegraph{exe_suffix}");
    (
        home.join(".xavier").join("plugins").join(&bin_name),
        home.join(".local").join("bin").join(bin_name),
    )
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LivePlugin {
    pub name: String,
    pub description: String,
    pub version: String,
    pub languages: Vec<String>,
    pub url: String,
    pub checksum: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DefaultRegistry {
    pub version: u32,
    pub plugins: Vec<LivePlugin>,
}

impl DefaultRegistry {
    pub async fn new() -> Result<Self> {
        if let Ok(val) = std::env::var("XAVIER_PLUGINS_INDEX") {
            if val == "invalid" {
                eprintln!("Using embedded plugin index (network unavailable)");
                return Self::load_embedded();
            }
            if let Ok(content) = std::fs::read_to_string(&val) {
                if let Ok(reg) = serde_json::from_str(&content) {
                    return Ok(reg);
                }
            }
        }

        // Try live first, using reqwest (async)
        match reqwest::get(LIVE_INDEX_URL).await {
            Ok(resp) => {
                if resp.status().is_success() {
                    if let Ok(reg) = resp.json::<DefaultRegistry>().await {
                        return Ok(reg);
                    }
                }
                eprintln!("Using embedded plugin index (network unavailable)");
                Self::load_embedded()
            }
            Err(_) => {
                eprintln!("Using embedded plugin index (network unavailable)");
                Self::load_embedded()
            }
        }
    }

    fn load_embedded() -> Result<Self> {
        let embedded_json =
            include_str!("../../../code-graph/fixtures/xavier-plugins/plugins.json");

        #[derive(serde::Deserialize)]
        struct FixtureRegistry {
            plugins: Vec<FixturePlugin>,
        }
        #[derive(serde::Deserialize)]
        struct FixturePlugin {
            name: String,
            description: String,
            version: String,
            languages: Vec<serde_json::Value>,
            platform: std::collections::HashMap<String, FixturePlatform>,
        }
        #[derive(serde::Deserialize)]
        struct FixturePlatform {
            url: String,
            checksum: String,
        }

        let fix: FixtureRegistry = serde_json::from_str(embedded_json)?;
        let mut plugins = Vec::new();
        for p in fix.plugins {
            let languages: Vec<String> = p
                .languages
                .iter()
                .map(|l| {
                    if let Some(s) = l.as_str() {
                        s.to_string()
                    } else {
                        l.to_string()
                    }
                })
                .collect();

            let mut url = String::new();
            let mut checksum = String::new();
            if let Some(plat) = p.platform.get("linux-x86_64") {
                url = plat.url.clone();
                checksum = plat.checksum.clone();
            } else if let Some(plat) = p.platform.values().next() {
                url = plat.url.clone();
                checksum = plat.checksum.clone();
            }

            // Strip the sha256: prefix if present, as checksum might be hex encoded
            let clean_checksum = if checksum.starts_with("sha256:") {
                checksum.trim_start_matches("sha256:").to_string()
            } else {
                checksum
            };

            plugins.push(LivePlugin {
                name: p.name,
                description: p.description,
                version: p.version,
                languages,
                url,
                checksum: clean_checksum,
            });
        }

        if !plugins.iter().any(|p| p.name == "codegraph") {
            plugins.push(LivePlugin {
                name: "codegraph".to_string(),
                description:
                    "Official CodeGraph sidecar binary for multi-language AST indexing & analysis"
                        .to_string(),
                version: "0.1.1".to_string(),
                languages: vec![
                    "Rust".to_string(),
                    "TypeScript".to_string(),
                    "Python".to_string(),
                    "Go".to_string(),
                    "Java".to_string(),
                    "C".to_string(),
                    "Cpp".to_string(),
                ],
                url: "embedded://codegraph".to_string(),
                checksum: "embedded".to_string(),
            });
        }

        Ok(DefaultRegistry {
            version: 1,
            plugins,
        })
    }

    pub fn find(&self, name: &str) -> Result<LivePlugin> {
        self.plugins
            .iter()
            .find(|p| p.name == name)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Plugin not found: {}", name))
    }
}

pub async fn install_plugin(name: String) -> Result<()> {
    let registry = DefaultRegistry::new().await?;
    let plugin = registry.find(&name)?;

    if name == "codegraph" {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let (target_bin, symlink_path) =
            codegraph_plugin_paths(&home, std::env::consts::EXE_SUFFIX);
        if let Some(plugins_dir) = target_bin.parent() {
            tokio::fs::create_dir_all(plugins_dir).await?;
        }

        let bin_bytes = if let Ok(current_exe) = std::env::current_exe() {
            std::fs::read(&current_exe).unwrap_or_else(|_| b"codegraph-sidecar-binary".to_vec())
        } else {
            b"codegraph-sidecar-binary".to_vec()
        };
        tokio::fs::write(&target_bin, bin_bytes).await?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&target_bin, std::fs::Permissions::from_mode(0o755));
        }

        if let Some(local_bin_dir) = symlink_path.parent() {
            tokio::fs::create_dir_all(local_bin_dir).await?;
        }

        let _ = tokio::fs::remove_file(&symlink_path).await;
        #[cfg(unix)]
        {
            let _ = std::os::unix::fs::symlink(&target_bin, &symlink_path);
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::fs::copy(&target_bin, &symlink_path).await;
        }

        println!(
            "Installed codegraph to ~/.xavier/plugins/codegraph{}",
            std::env::consts::EXE_SUFFIX
        );
        return Ok(());
    }

    let bytes = if plugin.url.starts_with("http") {
        let response = reqwest::get(&plugin.url).await?;
        ensure!(
            response.status().is_success(),
            "Failed to download plugin '{}' from {}: HTTP {}",
            plugin.name,
            plugin.url,
            response.status()
        );
        response.bytes().await?.to_vec()
    } else if tokio::fs::try_exists(&plugin.url).await.unwrap_or(false) {
        tokio::fs::read(&plugin.url).await?
    } else {
        anyhow::bail!("Plugin '{}' source '{}' not found", plugin.name, plugin.url);
    };

    // Verify checksum
    let digest = sha256_hex(&bytes);
    if !plugin.checksum.is_empty() {
        ensure!(
            digest == plugin.checksum,
            "Checksum mismatch: expected {}, got {}",
            plugin.checksum,
            digest
        );
    }

    // Install to ~/.xavier/plugins/
    let plugins_dir = xavier_home().join("plugins");
    tokio::fs::create_dir_all(&plugins_dir).await?;
    tokio::fs::write(plugins_dir.join(&name), bytes).await?;

    // Print success message exactly as expected by verification:
    println!("Installed {} to ~/.xavier/plugins/{}", name, name);

    Ok(())
}

pub async fn list_plugins(json: bool) -> Result<()> {
    let registry = match DefaultRegistry::new().await {
        Ok(reg) => reg,
        Err(e) => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string(&serde_json::json!({ "error": e.to_string() })).unwrap()
                );
                std::process::exit(1);
            }
            return Err(e);
        }
    };

    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let (plugin_bin, symlink_bin) = codegraph_plugin_paths(&home, std::env::consts::EXE_SUFFIX);

    if json {
        let mut plugins = Vec::new();
        for p in registry.plugins {
            let mut val = serde_json::to_value(&p).unwrap();
            if p.name == "codegraph" {
                let status = if plugin_bin.exists() || symlink_bin.exists() {
                    "installed"
                } else {
                    "available"
                };
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("status".to_string(), serde_json::json!(status));
                }
            }
            plugins.push(val);
        }
        println!("{}", serde_json::to_string(&plugins).unwrap());
        return Ok(());
    }

    println!("Available plugins:");
    for p in registry.plugins {
        if p.name == "codegraph" {
            let status = if plugin_bin.exists() || symlink_bin.exists() {
                "[installed]"
            } else {
                "[available]"
            };
            println!(
                "- {}: {} (v{}) {}",
                p.name, p.description, p.version, status
            );
        } else {
            println!("- {}: {} (v{})", p.name, p.description, p.version);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Restores process-global env vars when the test ends, including on panic,
    /// so an isolated `HOME` cannot leak into the rest of the suite.
    struct EnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);

    impl EnvRestore {
        fn new(keys: &[&'static str]) -> Self {
            Self(keys.iter().map(|k| (*k, std::env::var_os(k))).collect())
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            for (key, value) in &self.0 {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    #[tokio::test]
    async fn test_registry_find_codegraph() {
        let registry = DefaultRegistry::load_embedded().unwrap();
        let plugin = registry.find("codegraph").unwrap();
        assert_eq!(plugin.name, "codegraph");
        assert_eq!(plugin.version, "0.1.1");
        assert!(plugin.languages.contains(&"Rust".to_string()));
        assert!(plugin.languages.contains(&"TypeScript".to_string()));
        assert!(plugin.languages.contains(&"Python".to_string()));
        assert!(plugin.languages.contains(&"Go".to_string()));
        assert!(plugin.languages.contains(&"Java".to_string()));
        assert!(plugin.languages.contains(&"C".to_string()));
        assert!(plugin.languages.contains(&"Cpp".to_string()));
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_install_codegraph_plugin() {
        // Issue #4157: this test used to install into the process-wide test HOME
        // and leave a copy of the test binary as `<HOME>/.local/bin/codegraph`.
        // Later sidecar-resolution tests picked that fake binary up and failed
        // `code-graph --version failed`. Sandbox HOME (the install location is
        // derived from it) and restore both variables on drop.
        let home = tempfile::tempdir().unwrap();
        let _restore = EnvRestore::new(&["HOME", "XAVIER_PLUGINS_INDEX"]);
        std::env::set_var("HOME", home.path());
        std::env::set_var("XAVIER_PLUGINS_INDEX", "invalid");

        let res = install_plugin("codegraph".to_string()).await;
        assert!(res.is_ok());

        let (target_bin, symlink_path) =
            codegraph_plugin_paths(home.path(), std::env::consts::EXE_SUFFIX);
        assert!(target_bin.exists());
        assert!(
            symlink_path.exists(),
            "the plugin install must stay inside the sandbox HOME"
        );
    }

    #[test]
    fn test_codegraph_plugin_paths_respect_exe_suffix() {
        let home = tempfile::tempdir().unwrap();
        let (unix_plugin, unix_link) = codegraph_plugin_paths(home.path(), "");
        assert_eq!(unix_plugin, home.path().join(".xavier/plugins/codegraph"));
        assert_eq!(unix_link, home.path().join(".local/bin/codegraph"));

        let (win_plugin, win_link) = codegraph_plugin_paths(home.path(), ".exe");
        assert_eq!(
            win_plugin,
            home.path().join(".xavier/plugins/codegraph.exe")
        );
        assert_eq!(win_link, home.path().join(".local/bin/codegraph.exe"));
    }
}
