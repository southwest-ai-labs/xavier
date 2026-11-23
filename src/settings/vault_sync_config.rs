use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultSyncConfig {
    pub enabled: bool,
    pub url: Option<String>,
}

/// Validates sync target URL to protect against SSRF and cleartext transport (CWE-918).
pub fn validate_sync_url(raw: &str) -> Result<String, String> {
    let parsed = url::Url::parse(raw).map_err(|e| format!("Invalid sync URL: {e}"))?;
    let scheme = parsed.scheme();
    let host = parsed
        .host_str()
        .ok_or_else(|| "Missing host in sync URL".to_string())?;

    // Block cloud metadata and link-local ranges (SSRF mitigation)
    if host == "169.254.169.254"
        || host.starts_with("169.254.")
        || host.eq_ignore_ascii_case("metadata.google.internal")
        || host.starts_with("fe80:")
    {
        return Err(format!(
            "Forbidden sync target: link-local or metadata endpoint '{host}' blocked"
        ));
    }

    let is_loopback = host == "localhost" || host == "127.0.0.1" || host == "::1";

    if scheme != "https" && !is_loopback {
        return Err(
            "Sync target URL must use secure transport (https://) in production".to_string(),
        );
    }

    Ok(raw.to_string())
}

impl Default for VaultSyncConfig {
    fn default() -> Self {
        let enabled = std::env::var("XAVIER_VAULT_SYNC_ENABLED")
            .map(|v| v.eq_ignore_ascii_case("true") || v == "1")
            .unwrap_or(false);

        let url =
            std::env::var("XAVIER_VAULT_SYNC_URL").ok().and_then(|raw| {
                match validate_sync_url(&raw) {
                    Ok(valid) => Some(valid),
                    Err(err) => {
                        tracing::warn!(
                            "XAVIER_VAULT_SYNC_URL ignored due to security validation error: {err}"
                        );
                        None
                    }
                }
            });

        Self { enabled, url }
    }
}
