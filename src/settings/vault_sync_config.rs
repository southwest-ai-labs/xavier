use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultSyncConfig {
    pub enabled: bool,
    pub url: Option<String>,
}

/// Validates sync target URL to protect against SSRF and cleartext transport (CWE-918).
pub fn validate_sync_url(raw: &str) -> Result<String, String> {
    let parsed = url::Url::parse(raw).map_err(|e| format!("Invalid sync URL: {e}"))?;
    if parsed.scheme() != "https" {
        return Err(
            "Sync target URL must use secure transport (https://) in production".to_string(),
        );
    }
    crate::security::url_validator::validate_outbound_url(raw)?;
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
