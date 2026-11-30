//! HTTP utility functions
//!
//! Provides the implementation and data structures for this module's
//! responsibilities within the Xavier cognitive memory system.
use std::sync::LazyLock;
use std::time::Duration;

pub static DEFAULT_HTTP_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(300))
        .user_agent(concat!("xavier-internal/", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_else(|e| {
            tracing::warn!("Failed to build specialized HTTP client, falling back to basic: {e}");
            reqwest::Client::new()
        })
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_http_client_exists() {
        // Just verify it doesn't panic on access
        let _ = &*DEFAULT_HTTP_CLIENT;
    }
}
