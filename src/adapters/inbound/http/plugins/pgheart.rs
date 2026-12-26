//! PgHeart PostgreSQL Monitoring Plugin
//!
//! Integrates Xavier with PgHeart for PostgreSQL monitoring and heartbeat.
//! This plugin provides bidirectional synchronization between local Xavier memory
//! and PgHeart monitoring system.

use super::Plugin;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

/// Configuration for PgHeart plugin
#[derive(Debug, Clone)]
pub struct PgHeartConfig {
    /// PgHeart API base URL
    pub url: String,
    /// API token for authentication
    pub token: String,
    /// Instance ID to monitor
    pub instance_id: String,
    /// Sync interval in milliseconds
    pub sync_interval_ms: u64,
    /// Enable automatic heartbeat
    pub auto_heartbeat: bool,
}

impl PgHeartConfig {
    /// Load configuration from environment variables
    ///
    /// Required env vars:
    /// - PGHEART_URL: Base URL for PgHeart API
    /// - PGHEART_TOKEN: API authentication token
    /// - PGHEART_INSTANCE_ID: Instance ID to monitor
    ///
    /// Optional env vars:
    /// - PGHEART_SYNC_INTERVAL_MS: Sync interval (default: 60000 = 1 minute)
    /// - PGHEART_AUTO_HEARTBEAT: Enable auto-heartbeat (default: true)
    pub fn from_env() -> Option<Self> {
        let settings = crate::settings::XavierSettings::current();
        let url = std::env::var("PGHEART_URL")
            .ok()
            .or_else(|| settings.pgheart.url.clone())?;
        let token = std::env::var("PGHEART_TOKEN")
            .ok()
            .or_else(|| settings.pgheart.token.clone())?;
        let instance_id = std::env::var("PGHEART_INSTANCE_ID")
            .ok()
            .or_else(|| settings.pgheart.instance_id.clone())?;

        let sync_interval_ms = std::env::var("PGHEART_SYNC_INTERVAL_MS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(settings.pgheart.sync_interval_ms);

        let auto_heartbeat = std::env::var("PGHEART_AUTO_HEARTBEAT")
            .ok()
            .map(|s| s.to_lowercase() == "true" || s == "1")
            .unwrap_or(settings.pgheart.auto_heartbeat);

        Some(Self {
            url,
            token,
            instance_id,
            sync_interval_ms,
            auto_heartbeat,
        })
    }

    /// Check if PgHeart is configured (required env vars are set)
    pub fn is_configured() -> bool {
        let settings = crate::settings::XavierSettings::current();
        (std::env::var("PGHEART_URL").is_ok() || settings.pgheart.url.is_some())
            && (std::env::var("PGHEART_TOKEN").is_ok() || settings.pgheart.token.is_some())
            && (std::env::var("PGHEART_INSTANCE_ID").is_ok()
                || settings.pgheart.instance_id.is_some())
    }
}

/// Heartbeat entry for PgHeart
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeartbeatEntry {
    pub instance_id: String,
    pub status: String,
    pub timestamp_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

/// Response from PgHeart API
#[derive(Debug, Clone, Deserialize)]
pub struct PgHeartResponse {
    pub success: bool,
    #[serde(default)]
    pub message: Option<String>,
}

/// Dev-only escape hatch: `XAVIER_PGHEART_ALLOW_LOCAL=1` accepts a loopback
/// PgHeart endpoint (over HTTP) for local development. Private ranges and
/// metadata services stay blocked either way.
fn allow_local_endpoint() -> bool {
    match std::env::var("XAVIER_PGHEART_ALLOW_LOCAL") {
        Ok(value) => matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true"),
        Err(_) => false,
    }
}

fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
}

/// Validates the PgHeart base URL before any request carrying
/// `Authorization: Bearer <token>` is sent. Fails closed: a rejected URL never
/// reaches the network.
///
/// Public endpoints must be HTTPS and pass the SSRF guard
/// ([`crate::security::url_validator::validate_outbound_url`]). When
/// `allow_local` is set, loopback endpoints may use plain HTTP; everything else
/// still has to pass [`crate::security::url_validator::validate_internal_url`].
fn validate_pgheart_url(url: &str, allow_local: bool) -> Result<reqwest::Url, String> {
    let parsed = if allow_local {
        crate::security::url_validator::validate_internal_url(url)?
    } else {
        crate::security::url_validator::validate_outbound_url(url)?
    };

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("pgheart url must not embed credentials".to_string());
    }

    let loopback = parsed.host_str().map(is_loopback_host).unwrap_or(false);
    if parsed.scheme() != "https" && !(allow_local && loopback) {
        return Err(format!(
            "pgheart url must use https (plain http is only allowed for loopback when \
             XAVIER_PGHEART_ALLOW_LOCAL=1), got scheme: {}",
            parsed.scheme()
        ));
    }

    Ok(parsed)
}

/// PgHeart PostgreSQL Monitoring Plugin
pub struct PgHeartPlugin {
    config: PgHeartConfig,
    client: reqwest::Client,
    last_heartbeat: Arc<RwLock<Option<u64>>>,
    /// Outcome of validating `config.url` when the client was built. `Err`
    /// leaves the plugin inert: no request is made, so the token cannot leave
    /// the node towards a rejected host.
    endpoint: Result<reqwest::Url, String>,
}

impl PgHeartPlugin {
    /// Create a new PgHeartPlugin from configuration
    pub fn new(config: PgHeartConfig) -> Self {
        let endpoint = validate_pgheart_url(&config.url, allow_local_endpoint());
        if let Err(err) = &endpoint {
            tracing::warn!("PgHeart endpoint rejected; plugin will send nothing: {err}");
        }

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(crate::security::egress::redirect_policy())
            .build()
            .expect("Failed to build HTTP client");

        Self {
            config,
            client,
            last_heartbeat: Arc::new(RwLock::new(None)),
            endpoint,
        }
    }

    /// Validated base URL, or the reason it was rejected. Callers propagate the
    /// error instead of sending, which is what keeps the Bearer token local.
    fn base_url(&self) -> Result<String, String> {
        self.endpoint
            .as_ref()
            .map(|url| url.as_str().trim_end_matches('/').to_string())
            .map_err(|err| err.clone())
    }

    /// Create a new PgHeartPlugin from environment variables
    pub fn from_env() -> Option<Self> {
        PgHeartConfig::from_env().map(Self::new)
    }

    /// Record a heartbeat to PgHeart
    pub async fn heartbeat(&self, status: &str) -> Result<super::SyncResult, String> {
        let base_url = self.base_url()?;

        let entry = HeartbeatEntry {
            instance_id: self.config.instance_id.clone(),
            status: status.to_string(),
            timestamp_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            metadata: None,
        };

        let url = format!("{}/api/v1/heartbeat", base_url);

        let response = self
            .client
            .post(&url)
            .header("Authorization", format!("Bearer {}", self.config.token))
            .header("Content-Type", "application/json")
            .json(&entry)
            .send()
            .await
            .map_err(|e| format!("HTTP request failed: {}", e))?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(format!("PgHeart API error {}: {}", status, body));
        }

        let _sync_response: PgHeartResponse = response
            .json()
            .await
            .map_err(|e| format!("Failed to parse response: {}", e))?;

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        *self.last_heartbeat.write().await = Some(now);

        Ok(super::SyncResult::success(1))
    }

    /// Get the last heartbeat timestamp
    pub async fn last_heartbeat(&self) -> Option<u64> {
        *self.last_heartbeat.read().await
    }
}

#[async_trait]
impl super::Plugin for PgHeartPlugin {
    fn name(&self) -> &str {
        "pgheart"
    }

    async fn health_check(&self) -> Result<(), String> {
        let base_url = self.base_url()?;
        let url = format!("{}/health", base_url);

        let response = self
            .client
            .get(&url)
            .header("Authorization", format!("Bearer {}", self.config.token))
            .send()
            .await
            .map_err(|e| format!("Health check request failed: {}", e))?;

        if response.status().is_success() {
            Ok(())
        } else {
            Err(format!("Health check failed: HTTP {}", response.status()))
        }
    }

    async fn sync(&self, _direction: super::SyncDirection) -> Result<super::SyncResult, String> {
        self.heartbeat("synced").await
    }

    fn is_configured(&self) -> bool {
        true
    }

    fn version(&self) -> &str {
        env!("CARGO_PKG_VERSION")
    }
}

impl std::fmt::Debug for PgHeartPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgHeartPlugin")
            .field("name", &self.name())
            .field("version", &self.version())
            .field("url", &self.config.url)
            .field("instance_id", &self.config.instance_id)
            .field("endpoint_valid", &self.endpoint.is_ok())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static ENV_MUTEX: Mutex<()> = Mutex::new(());

    #[test]
    fn pgheart_config_requires_all_vars() {
        let _guard = ENV_MUTEX.lock().unwrap();
        std::env::remove_var("PGHEART_URL");
        std::env::remove_var("PGHEART_TOKEN");
        std::env::remove_var("PGHEART_INSTANCE_ID");

        assert!(PgHeartConfig::from_env().is_none());
        assert!(!PgHeartConfig::is_configured());
    }

    #[test]
    fn pgheart_config_parses_env_vars() {
        let _guard = ENV_MUTEX.lock().unwrap();
        std::env::set_var("PGHEART_URL", "https://pgheart.example.com");
        std::env::set_var("PGHEART_TOKEN", "test-token");
        std::env::set_var("PGHEART_INSTANCE_ID", "instance-123");
        std::env::set_var("PGHEART_SYNC_INTERVAL_MS", "30000");
        std::env::set_var("PGHEART_AUTO_HEARTBEAT", "false");

        let config = PgHeartConfig::from_env().expect("Should parse config");

        assert_eq!(config.url, "https://pgheart.example.com");
        assert_eq!(config.token, "test-token");
        assert_eq!(config.instance_id, "instance-123");
        assert_eq!(config.sync_interval_ms, 30000);
        assert!(!config.auto_heartbeat);

        assert!(PgHeartConfig::is_configured());

        std::env::remove_var("PGHEART_URL");
        std::env::remove_var("PGHEART_TOKEN");
        std::env::remove_var("PGHEART_INSTANCE_ID");
        std::env::remove_var("PGHEART_SYNC_INTERVAL_MS");
        std::env::remove_var("PGHEART_AUTO_HEARTBEAT");
    }

    #[test]
    fn pgheart_config_defaults() {
        let _guard = ENV_MUTEX.lock().unwrap();
        std::env::set_var("PGHEART_URL", "https://pgheart.example.com");
        std::env::set_var("PGHEART_TOKEN", "test-token");
        std::env::set_var("PGHEART_INSTANCE_ID", "instance-123");

        let config = PgHeartConfig::from_env().expect("Should parse config");

        assert_eq!(config.sync_interval_ms, 60000);
        assert!(config.auto_heartbeat);

        std::env::remove_var("PGHEART_URL");
        std::env::remove_var("PGHEART_TOKEN");
        std::env::remove_var("PGHEART_INSTANCE_ID");
    }

    fn config_for(url: &str, token: &str) -> PgHeartConfig {
        PgHeartConfig {
            url: url.to_string(),
            token: token.to_string(),
            instance_id: "test-instance".to_string(),
            sync_interval_ms: 60_000,
            auto_heartbeat: true,
        }
    }

    #[test]
    fn pgheart_url_accepts_public_https() {
        assert!(validate_pgheart_url("https://pgheart.example.com", false).is_ok());
        assert!(validate_pgheart_url("https://93.184.216.34:8443/base", false).is_ok());
    }

    #[test]
    fn pgheart_url_rejects_http_local_and_private_targets() {
        for rejected in [
            "http://pgheart.example.com",
            "https://127.0.0.1",
            "https://localhost:8080",
            "https://[::1]:8080",
            "https://10.1.2.3",
            "https://192.168.1.10",
            "https://169.254.169.254",
            "https://user:pass@pgheart.example.com",
            "not-a-url",
        ] {
            assert!(
                validate_pgheart_url(rejected, false).is_err(),
                "{rejected} must be rejected"
            );
        }
    }

    #[test]
    fn dev_flag_opens_loopback_only() {
        assert!(validate_pgheart_url("http://127.0.0.1:8080", true).is_ok());
        assert!(validate_pgheart_url("http://localhost:8080", true).is_ok());
        assert!(validate_pgheart_url("https://pgheart.example.com", true).is_ok());
        // The flag must not open plain HTTP to a public host, private ranges,
        // or metadata services.
        assert!(validate_pgheart_url("http://pgheart.example.com", true).is_err());
        assert!(validate_pgheart_url("http://10.1.2.3:8080", true).is_err());
        assert!(validate_pgheart_url("http://169.254.169.254", true).is_err());
    }

    /// A rejected endpoint must not send anything at all: the Bearer token is
    /// never allowed to leave the node for a host that failed validation.
    #[tokio::test]
    async fn rejected_endpoint_sends_no_request() {
        let _guard = ENV_MUTEX.lock().unwrap();
        std::env::remove_var("XAVIER_PGHEART_ALLOW_LOCAL");

        let mut server = mockito::Server::new_async().await;
        let never = server
            .mock("POST", "/api/v1/heartbeat")
            .with_status(200)
            .with_body(r#"{"success":true}"#)
            .expect(0)
            .create_async()
            .await;

        let plugin = PgHeartPlugin::new(config_for(&server.url(), "super-secret-token"));

        let err = plugin.heartbeat("ok").await.expect_err("must fail closed");
        assert!(
            !err.contains("super-secret-token"),
            "the error must never echo the token: {err}"
        );
        assert!(plugin.health_check().await.is_err());

        never.assert_async().await;
    }

    /// A 3xx must be surfaced, not followed: following one would replay the
    /// `Authorization: Bearer` header to the redirect target.
    #[tokio::test]
    async fn redirects_are_not_followed() {
        let _guard = ENV_MUTEX.lock().unwrap();
        std::env::set_var("XAVIER_PGHEART_ALLOW_LOCAL", "1");

        let mut target = mockito::Server::new_async().await;
        let target_hit = target
            .mock("POST", "/api/v1/heartbeat")
            .with_status(200)
            .with_body(r#"{"success":true}"#)
            .expect(0)
            .create_async()
            .await;

        let mut relay = mockito::Server::new_async().await;
        let redirect = relay
            .mock("POST", "/api/v1/heartbeat")
            .with_status(302)
            .with_header("Location", &format!("{}/api/v1/heartbeat", target.url()))
            .create_async()
            .await;

        let plugin = PgHeartPlugin::new(config_for(&relay.url(), "redirect-token"));
        let err = plugin
            .heartbeat("ok")
            .await
            .expect_err("a 3xx is not a heartbeat success");
        assert!(
            err.contains("302"),
            "expected the raw 3xx status, got: {err}"
        );

        redirect.assert_async().await;
        target_hit.assert_async().await;

        std::env::remove_var("XAVIER_PGHEART_ALLOW_LOCAL");
    }
}
