//! HTTP Transport — Communication layer for Xavier Mesh
//!
//! Handles low-level HTTP requests between Xavier nodes (Phase 1).

pub mod endpoint;
pub use endpoint::validate_peer_endpoint;

use crate::mesh::node::NodeIdentity;
use crate::mesh::peer::PeerInfo;
use crate::mesh::protocol::{
    MeshHandshake, MeshHandshakeResponse, MeshManifest, MeshSessionShare, MeshSyncRequest,
};
use crate::session::sharing::SessionBundle;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::sync::Arc;
use url::Url;

/// Vets the peer base URL and builds a pinned `reqwest::Client` (with redirects
/// refused and DNS pinned via `reqwest::ClientBuilder::resolve`) before any
/// request carrying `X-Xavier-Token` is sent.
///
/// Honors `XAVIER_ALLOWED_SYNC_PEERS` for explicitly allowlisted private or
/// loopback peers, and `XAVIER_MESH_ALLOW_LOOPBACK=1` for loopback peers in
/// local tests.
async fn peer_client(peer_url: &str) -> Result<(Url, reqwest::Client)> {
    let timeout = std::time::Duration::from_secs(30);
    let url = Url::parse(peer_url).map_err(|e| {
        anyhow::anyhow!("Refusing peer endpoint {peer_url:?}: not a valid URL: {e}")
    })?;
    match url.scheme() {
        "http" | "https" => {}
        other => anyhow::bail!(
            "Refusing peer endpoint {peer_url:?}: scheme {other:?} is not http or https"
        ),
    }
    if !url.username().is_empty() || url.password().is_some() {
        anyhow::bail!("Refusing peer endpoint {peer_url:?}: userinfo is not allowed");
    }
    if url.query().is_some() {
        anyhow::bail!("Refusing peer endpoint {peer_url:?}: query strings are not allowed");
    }
    if url.fragment().is_some() {
        anyhow::bail!("Refusing peer endpoint {peer_url:?}: fragments are not allowed");
    }
    let host_str = match url.host_str() {
        Some(h) if !h.is_empty() => h,
        _ => anyhow::bail!("Refusing peer endpoint {peer_url:?}: URL has no host"),
    };

    let allow_by_sync_env =
        crate::adapters::inbound::http::handlers::sync::is_peer_allowed_by_env(peer_url, host_str);
    let allow_loopback_opt_in = std::env::var(endpoint::ALLOW_LOOPBACK_ENV)
        .map(|v| v.trim() == "1")
        .unwrap_or(false)
        && match url.host() {
            Some(url::Host::Ipv4(ip)) => crate::security::egress::is_loopback_ip(ip.into()),
            Some(url::Host::Ipv6(ip)) => crate::security::egress::is_loopback_ip(ip.into()),
            Some(url::Host::Domain(domain)) => crate::security::egress::is_loopback_domain(domain),
            None => false,
        };

    let client = if allow_by_sync_env || allow_loopback_opt_in {
        crate::security::egress::pinned_client_allow_private(&url, Some(timeout)).await
    } else {
        crate::security::egress::pinned_client_with_timeout(&url, Some(timeout)).await
    }
    .map_err(|e| anyhow::anyhow!("Refusing peer endpoint {peer_url:?}: {e}"))?;

    Ok((url, client))
}

pub struct MeshTransport {
    local_identity: Arc<NodeIdentity>,
}

impl MeshTransport {
    /// Create a new transport layer with the local node identity.
    ///
    /// Every outbound request builds a fresh DNS-pinned client with redirects
    /// refused via [`peer_client`].
    pub fn new(identity: Arc<NodeIdentity>) -> Self {
        Self {
            local_identity: identity,
        }
    }

    /// Perform a handshake with a remote peer.
    pub async fn handshake(&self, peer_url: &str, token: &str) -> Result<MeshHandshakeResponse> {
        self.handshake_with_secret(peer_url, token, None).await
    }

    /// Perform a handshake with a remote peer, including an optional pairing secret.
    pub async fn handshake_with_secret(
        &self,
        peer_url: &str,
        token: &str,
        pairing_secret: Option<String>,
    ) -> Result<MeshHandshakeResponse> {
        let (base, client) = peer_client(peer_url).await?;
        let nonce = uuid::Uuid::new_v4().to_string();
        let signature = self.local_identity.sign(nonce.as_bytes());

        let handshake = MeshHandshake {
            node_id: self.local_identity.node_id.clone(),
            public_key_hex: crate::crypto::hex_encode(&self.local_identity.public_key),
            xavier_version: env!("CARGO_PKG_VERSION").to_string(),
            capabilities: vec!["sync-v1".to_string()],
            timestamp: jiff::Timestamp::now().as_second(),
            nonce,
            signature_hex: crate::crypto::hex_encode(signature),
            pairing_secret,
        };

        let url = format!("{}/v1/mesh/handshake", base.as_str().trim_end_matches('/'));
        let resp = client
            .post(&url)
            .header("X-Xavier-Token", token)
            .json(&handshake)
            .send()
            .await
            .context("Failed to send handshake request")?;

        if !resp.status().is_success() {
            anyhow::bail!("Handshake failed with status: {}", resp.status());
        }

        let result: MeshHandshakeResponse = resp
            .json()
            .await
            .context("Failed to parse handshake response")?;
        Ok(result)
    }

    /// Fetch the sync manifest from a peer.
    pub async fn fetch_manifest(&self, peer: &PeerInfo, token: &str) -> Result<MeshManifest> {
        let (base, client) = peer_client(&peer.endpoint_url).await?;
        let timestamp = jiff::Timestamp::now().as_second().to_string();
        let nonce = uuid::Uuid::new_v4().to_string();
        let message = format!("{}:{}", timestamp, nonce);
        let signature = crate::crypto::hex_encode(self.local_identity.sign(message.as_bytes()));

        let url = format!(
            "{}/v1/mesh/manifest?node_id={}&timestamp={}&nonce={}&signature={}",
            base.as_str().trim_end_matches('/'),
            self.local_identity.node_id,
            timestamp,
            nonce,
            signature
        );
        let resp = client
            .get(&url)
            .header("X-Xavier-Token", token)
            .send()
            .await
            .context("Failed to fetch manifest")?;

        if !resp.status().is_success() {
            anyhow::bail!("Failed to fetch manifest: {}", resp.status());
        }

        let manifest: MeshManifest = resp.json().await.context("Failed to parse manifest JSON")?;
        Ok(manifest)
    }

    /// Fetch specific chunks from a peer by their hashes.
    pub async fn fetch_chunks(
        &self,
        peer: &PeerInfo,
        token: &str,
        hashes: &[String],
    ) -> Result<HashMap<String, Vec<u8>>> {
        let (base, client) = peer_client(&peer.endpoint_url).await?;
        let url = format!(
            "{}/v1/mesh/chunks/request",
            base.as_str().trim_end_matches('/')
        );

        let timestamp = jiff::Timestamp::now().as_second();
        let nonce = uuid::Uuid::new_v4().to_string();
        let message = format!("{}:{}", timestamp, nonce);
        let signature_hex = crate::crypto::hex_encode(self.local_identity.sign(message.as_bytes()));

        let request = MeshSyncRequest {
            requesting_node_id: self.local_identity.node_id.clone(),
            wanted_hashes: hashes.to_vec(),
            timestamp,
            nonce,
            signature_hex,
        };

        let resp = client
            .post(&url)
            .header("X-Xavier-Token", token)
            .json(&request)
            .send()
            .await
            .context("Failed to request chunks")?;

        if !resp.status().is_success() {
            anyhow::bail!("Chunk request failed: {}", resp.status());
        }

        let chunks: HashMap<String, Vec<u8>> = resp
            .json()
            .await
            .context("Failed to parse chunk data response")?;
        Ok(chunks)
    }

    /// Push chunks to a remote peer.
    pub async fn push_chunks(
        &self,
        peer: &PeerInfo,
        token: &str,
        chunks: &[(String, Vec<u8>)],
    ) -> Result<Vec<String>> {
        let (base, client) = peer_client(&peer.endpoint_url).await?;
        let url = format!(
            "{}/v1/mesh/chunks/push",
            base.as_str().trim_end_matches('/')
        );
        let chunk_map: HashMap<String, Vec<u8>> = chunks.iter().cloned().collect();
        let ts = jiff::Timestamp::now().as_second().to_string();
        let nonce = uuid::Uuid::new_v4().to_string();
        let message = format!("{}:{}", ts, nonce);
        let signature = crate::crypto::hex_encode(self.local_identity.sign(message.as_bytes()));

        let resp = client
            .post(&url)
            .header("X-Xavier-Token", token)
            .header("X-Xavier-Node-Id", self.local_identity.node_id.as_str())
            .header("X-Xavier-Timestamp", &ts)
            .header("X-Xavier-Nonce", &nonce)
            .header("X-Xavier-Signature", &signature)
            .json(&chunk_map)
            .send()
            .await
            .context("Failed to push chunks")?;

        if !resp.status().is_success() {
            anyhow::bail!("Chunk push failed: {}", resp.status());
        }

        let result: Vec<String> = resp.json().await.context("Failed to parse push result")?;
        Ok(result)
    }

    /// Share a session bundle with a remote peer.
    pub async fn share_session(
        &self,
        peer: &PeerInfo,
        token: &str,
        bundle: SessionBundle,
    ) -> Result<()> {
        let (base, client) = peer_client(&peer.endpoint_url).await?;
        let url = format!("{}/v1/sessions/import", base.as_str().trim_end_matches('/'));
        let request = MeshSessionShare {
            sender_node_id: self.local_identity.node_id.clone(),
            bundle,
            context_bundle: None,
            token_stats: None,
        };

        let resp = client
            .post(&url)
            .header("X-Xavier-Token", token)
            .json(&request.bundle)
            .send()
            .await
            .context("Failed to share session")?;

        if !resp.status().is_success() {
            anyhow::bail!("Session share failed: {}", resp.status());
        }

        Ok(())
    }

    /// Gossip/exchange offers with a remote peer over the mesh transport.
    ///
    /// Sends `local_offers` (metadata only) to `peer_url` and returns the peer's
    /// offers in [`crate::mesh::protocol::MeshOfferGossipResponse`]. No content leaves the node.
    #[cfg(feature = "market-v2")]
    pub async fn exchange_offers(
        &self,
        peer_url: &str,
        token: &str,
        local_offers: Vec<xavier_market::Offer>,
    ) -> Result<crate::mesh::protocol::MeshOfferGossipResponse> {
        let (base, client) = peer_client(peer_url).await?;
        self.exchange_offers_at(&base, &client, token, local_offers)
            .await
    }

    /// Gossip offers to an already vetted peer base URL.
    #[cfg(feature = "market-v2")]
    async fn exchange_offers_at(
        &self,
        base: &Url,
        client: &reqwest::Client,
        token: &str,
        local_offers: Vec<xavier_market::Offer>,
    ) -> Result<crate::mesh::protocol::MeshOfferGossipResponse> {
        let url = format!(
            "{}/v2/marketplace/gossip/offers",
            base.as_str().trim_end_matches('/')
        );
        let request = crate::mesh::protocol::MeshOfferGossipRequest {
            node_id: self.local_identity.node_id.clone(),
            offers: local_offers,
            timestamp: jiff::Timestamp::now().as_millisecond(),
        };

        let mut req = client.post(&url).json(&request);
        if !token.is_empty() {
            req = req.header("X-Xavier-Token", token);
        }

        let resp = req
            .send()
            .await
            .context("Failed to send offer gossip request over mesh transport")?;

        if !resp.status().is_success() {
            anyhow::bail!(
                "Offer gossip request failed with status: {} (peer: {})",
                resp.status(),
                url
            );
        }

        let result: crate::mesh::protocol::MeshOfferGossipResponse = resp
            .json()
            .await
            .context("Failed to parse offer gossip response from peer")?;
        Ok(result)
    }

    /// Gossip/exchange offers with a [`PeerInfo`] over the mesh transport.
    #[cfg(feature = "market-v2")]
    pub async fn exchange_offers_with_peer(
        &self,
        peer: &PeerInfo,
        token: &str,
        local_offers: Vec<xavier_market::Offer>,
    ) -> Result<crate::mesh::protocol::MeshOfferGossipResponse> {
        let (base, client) = peer_client(&peer.endpoint_url).await?;
        self.exchange_offers_at(&base, &client, token, local_offers)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Server that answers every request with `302 Location: target`.
    async fn spawn_redirector(target: String) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let response = format!(
                    "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        (url, handle)
    }

    /// Server that counts the requests that actually reach it.
    async fn spawn_request_counter() -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                counter.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let _ = socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            }
        });
        (url, hits)
    }

    fn local_peer(endpoint_url: String) -> PeerInfo {
        PeerInfo {
            endpoint_url,
            ..Default::default()
        }
    }

    /// A peer answers `302` and points at a second host. The client must
    /// surface the 3xx instead of following it: following would hand
    /// `X-Xavier-Token` to a host that never passed the endpoint check.
    #[tokio::test]
    #[serial]
    async fn redirect_is_not_followed_so_the_token_stays_with_the_vetted_peer() {
        // Loopback is the only host a test can bind; the transport refuses it
        // unless the test/dev opt-in is set.
        let _env = endpoint::LoopbackEnvGuard::set(Some("1"));
        let (target, hits) = spawn_request_counter().await;
        let (redirector, server) = spawn_redirector(format!("{target}/v1/mesh/handshake")).await;

        let transport = MeshTransport::new(Arc::new(NodeIdentity::generate()));
        let err = transport
            .handshake_with_secret(&redirector, "test-token", None)
            .await
            .expect_err("a 302 must not be followed");
        tokio::time::timeout(std::time::Duration::from_secs(5), server)
            .await
            .expect("the redirecting peer should answer")
            .unwrap();

        assert!(
            err.to_string().contains("302"),
            "expected the redirecting status to surface, got: {err}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "the redirect target received the token-bearing handshake"
        );
    }

    /// The refused peer must not even get a TCP connection, so the token can
    /// never leave the node.
    #[tokio::test]
    #[serial]
    async fn loopback_peer_is_refused_before_any_token_bearing_request() {
        let _env = endpoint::LoopbackEnvGuard::set(None);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let peer = local_peer(url.clone());
        let transport = MeshTransport::new(Arc::new(NodeIdentity::generate()));

        let handshake_err = transport
            .handshake_with_secret(&url, "test-token", None)
            .await
            .expect_err("loopback handshake must be refused");
        assert!(
            handshake_err.to_string().contains("loopback"),
            "{handshake_err}"
        );

        let manifest_err = transport
            .fetch_manifest(&peer, "test-token")
            .await
            .expect_err("loopback manifest fetch must be refused");
        assert!(
            manifest_err.to_string().contains("loopback"),
            "{manifest_err}"
        );

        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(200), listener.accept())
                .await
                .is_err(),
            "the refused peer must not receive a connection"
        );
    }

    /// Regression: a method that forgets the check would send the token. The
    /// metadata address is refused regardless of the loopback opt-in, so this
    /// test needs no env var.
    #[tokio::test]
    async fn every_peer_method_refuses_a_forbidden_endpoint() {
        let peer = local_peer("http://169.254.169.254".to_string());
        let transport = MeshTransport::new(Arc::new(NodeIdentity::generate()));
        let token = "test-token";
        let bundle = SessionBundle {
            session_id: "s".to_string(),
            documents: Vec::new(),
            exported_at: 0,
        };

        assert!(transport
            .handshake_with_secret(&peer.endpoint_url, token, None)
            .await
            .is_err());
        assert!(transport.fetch_manifest(&peer, token).await.is_err());
        assert!(transport
            .fetch_chunks(&peer, token, &["hash".to_string()])
            .await
            .is_err());
        assert!(transport
            .push_chunks(&peer, token, &[("hash".to_string(), vec![1, 2, 3])])
            .await
            .is_err());
        assert!(transport.share_session(&peer, token, bundle).await.is_err());
    }

    #[cfg(feature = "market-v2")]
    #[tokio::test]
    async fn offer_gossip_refuses_a_forbidden_endpoint() {
        let peer = local_peer("http://169.254.169.254".to_string());
        let transport = MeshTransport::new(Arc::new(NodeIdentity::generate()));
        assert!(transport
            .exchange_offers(&peer.endpoint_url, "test-token", Vec::new())
            .await
            .is_err());
        assert!(transport
            .exchange_offers_with_peer(&peer, "test-token", Vec::new())
            .await
            .is_err());
    }
}
