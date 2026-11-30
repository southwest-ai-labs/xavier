//! HTTP utility functions
//!
//! Provides the implementation and data structures for this module's
//! responsibilities within the Xavier cognitive memory system.
use std::sync::LazyLock;
use std::time::Duration;

/// Maximum redirects followed by the shared client.
pub const MAX_REDIRECTS: usize = 5;

fn bounded_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(300))
        .redirect(reqwest::redirect::Policy::limited(MAX_REDIRECTS))
}

pub static DEFAULT_HTTP_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    bounded_builder()
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .user_agent(concat!("xavier-internal/", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_else(|e| {
            tracing::warn!("Failed to build specialized HTTP client, falling back to basic: {e}");
            // The fallback keeps the timeouts and redirect limit.
            bounded_builder()
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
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

    #[tokio::test]
    async fn default_client_stops_after_max_redirects() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let server_hits = hits.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                server_hits.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 302 Found\r\nLocation: /\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
            }
        });

        let err = DEFAULT_HTTP_CLIENT
            .get(format!("http://{addr}/"))
            .send()
            .await
            .unwrap_err();
        assert!(err.is_redirect());
        assert_eq!(hits.load(Ordering::SeqCst), MAX_REDIRECTS + 1);
    }
}
