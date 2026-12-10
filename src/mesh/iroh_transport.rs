//! Iroh Transport — QUIC-based P2P transport for Xavier Mesh (Phase 2)
//!
//! Mirrors the [`super::MeshTransport`] surface (handshake / fetch_manifest /
//! fetch_chunks / push_chunks / share_session) but uses Iroh's QUIC endpoints
//! instead of HTTP. Iroh provides automatic NAT traversal (relay-assisted hole
//! punching), so two Xavier nodes can sync without exposing public ports — the
//! mesh roadmap's "Phase 2" goal.
//!
//! ## Connection model
//!
//! Each node binds an [`Endpoint`] (lazily, on first use) and shares its address
//! as an [`EndpointId`]-encoded string (stored in `PeerInfo.iroh_addr` for Iroh
//! peers). Operations open a fresh bidirectional QUIC stream per request, framed
//! as:
//!   `[u32 BE length][JSON request]` → `[u32 BE length][JSON response]`.
//!
//! The request `op` field selects the handler; bodies reuse the existing
//! `MeshHandshake` / `MeshManifest` / etc. protocol types so HTTP and Iroh
//! transports are wire-compatible at the application layer.
//!
//! ## API parity with MeshTransport
//!
//! The public methods take the *same* arguments as [`super::MeshTransport`]:
//! `handshake` takes a `peer_url`/`peer_addr` string while the manifest/chunk/
//! session helpers take a `&PeerInfo` (the Iroh address is read out of
//! `PeerInfo.iroh_addr`). This is what lets `SyncTransport` delegate to either
//! transport variant uniformly. The Iroh `Connection` — which `iroh` models as a
//! cheap, `Clone` handle — is established internally via [`Self::connect`] and
//! is never passed in by the caller.
//!
//! This module is compiled only under the `mesh` cargo feature. The transport is
//! fully wired but the server-side stream handlers (accept loop) live in the mesh
//! service layer; this file focuses on the client dial + framing primitives that
//! the sync layer calls into.

use crate::memory::store::MemoryStore;
use crate::mesh::node::NodeIdentity;
use crate::mesh::peer::PeerInfo;
use crate::mesh::private_mesh::{
    decrypt_session_payload, encrypt_session_payload, signing_key_to_x25519_secret,
    EncryptedSessionPayload, PrivateSyncPayload, MESH_SYNC_DEFAULT_WORKSPACE,
};
use crate::mesh::protocol::{
    ChunkRef, MeshHandshake, MeshHandshakeResponse, MeshManifest, MeshSessionShare, MeshSyncRequest,
};
use crate::session::sharing::SessionBundle;
use anyhow::{anyhow, Context, Result};
use iroh::endpoint::presets::{Minimal, N0};
use iroh::endpoint::Connection;
use iroh::Endpoint;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::OnceCell;

/// ALPN identifier for the XMesh-Sync protocol over Iroh.
pub const XMESH_ALPN: &[u8] = b"/xavier/mesh-sync/1";

/// Records materialized per page while serving `FetchChunks` (#4149).
pub(crate) const FETCH_CHUNKS_PAGE_SIZE: usize = 500;
/// Maximum wanted hashes honored in one `FetchChunks` request (#4149).
pub(crate) const MAX_FETCH_CHUNKS_WANTED: usize = 10_000;

/// Default timeout for handshake operations (connect + round-trip).
pub const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// A framed request envelope sent over a QUIC stream.
///
/// `node_id` carries the local XMesh NodeID for signing/verification context;
/// the Iroh-level peer identity is established separately by the QUIC handshake.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum MeshRequest {
    Handshake {
        body: MeshHandshake,
    },
    FetchManifest {
        node_id: String,
        timestamp: String,
        nonce: String,
        signature: String,
    },
    FetchChunks {
        request: MeshSyncRequest,
    },
    PushChunks {
        request: MeshSyncRequest,
    },
    ShareSession {
        share: MeshSessionShare,
    },
    PrivateSync {
        wallet_id: String,
        encrypted: EncryptedSessionPayload,
    },
    /// Sealed memory sync: payload encrypted to the receiver, signed by the sender.
    MemorySync {
        sender_public_key_hex: String,
        timestamp: i64,
        nonce: String,
        signature_hex: String,
        encrypted: EncryptedSessionPayload,
    },
}

/// Result of a sealed memory sync, returned by the receiving node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemorySyncAck {
    pub accepted: bool,
    pub applied: usize,
    pub reason: Option<String>,
}

/// Maximum clock skew tolerated for a signed `MemorySync` request.
const MEMORY_SYNC_MAX_SKEW_SECS: i64 = 300;
/// Maximum wire frame size (16 MiB) accepted before allocating receive buffers.
const MAX_WIRE_FRAME_SIZE: usize = 16 * 1024 * 1024;

/// Decides which sender node ids the accept loop serves, and which workspaces
/// a sealed memory sync from them may write into.
pub trait SenderPolicy: Send + Sync {
    fn allows(&self, node_id: &str) -> bool;
    /// Receiver-owned destination check; the payload's workspace is only a request.
    fn allows_workspace(&self, _node_id: &str, workspace: &str) -> bool {
        workspace == MESH_SYNC_DEFAULT_WORKSPACE
    }
    /// Clearance ceiling for records received from `node_id`.
    fn clearance_for(&self, _node_id: &str) -> crate::security::clearance::ClearanceLevel {
        crate::security::clearance::ClearanceLevel::Internal
    }
}

impl SenderPolicy for HashSet<String> {
    fn allows(&self, node_id: &str) -> bool {
        self.contains(node_id)
    }
}

/// Which peers the accept loop serves. `None` means no allowlist is enforced
/// (handshakes only); sealed memory sync always requires an allowed sender.
type PeerPolicy = Option<Arc<dyn SenderPolicy>>;

fn memory_sync_message(
    timestamp: i64,
    nonce: &str,
    encrypted: &EncryptedSessionPayload,
) -> Vec<u8> {
    format!(
        "memory-sync:{timestamp}:{nonce}:{}:{}:{}",
        encrypted.nonce_hex,
        encrypted.ephemeral_public_key_hex.as_deref().unwrap_or(""),
        encrypted.ciphertext_hex
    )
    .into_bytes()
}

/// Iroh-backed P2P transport. Holds the local node identity used to sign
/// handshake nonces (mirroring `MeshTransport`) and a lazily-bound Iroh
/// [`Endpoint`].
///
/// The endpoint is **not** bound at construction time — `new()` is cheap and
/// infallible. The first method call triggers [`Self::endpoint`] which binds the
/// QUIC endpoint via [`Endpoint::builder(N0)`]. This keeps `SyncTransport::
/// for_peer` synchronous (no `async`/`.await` needed to *construct* an
/// `IrohTransport`) while still giving each operation a live endpoint to dial
/// through. Binding can fail; such failures surface as `Err` from the method that
/// triggers the bind.
pub struct IrohTransport {
    local_identity: Arc<NodeIdentity>,
    endpoint: OnceCell<Endpoint>,
    store: Arc<dyn MemoryStore>,
    /// Localhost-only endpoint: no relays, no address lookup (tests, LAN).
    direct_only: bool,
    allowed_peers: PeerPolicy,
}

impl IrohTransport {
    /// Create a new Iroh transport for the given node identity.
    ///
    /// Cheap and infallible — the Iroh [`Endpoint`] is bound lazily on first use
    /// (see [`Self::endpoint`]). This mirrors the synchronous
    /// [`super::MeshTransport::new`] signature so `SyncTransport::for_peer` can
    /// construct either variant without `await`.
    pub fn new(identity: Arc<NodeIdentity>, store: Arc<dyn MemoryStore>) -> Self {
        Self {
            local_identity: identity,
            endpoint: OnceCell::new(),
            store,
            direct_only: false,
            allowed_peers: None,
        }
    }

    /// Transport bound to localhost with relays and discovery disabled. Peers
    /// must be dialed by explicit address; only `allowed_peers` are served.
    pub fn new_direct(
        identity: Arc<NodeIdentity>,
        store: Arc<dyn MemoryStore>,
        allowed_peers: impl IntoIterator<Item = crate::mesh::node::NodeId>,
    ) -> Self {
        let allowed: HashSet<String> = allowed_peers.into_iter().map(|n| n.0).collect();
        Self::new(identity, store)
            .localhost_only()
            .with_sender_policy(Arc::new(allowed))
    }

    /// Binds to localhost with relays and discovery disabled.
    pub fn localhost_only(mut self) -> Self {
        self.direct_only = true;
        self
    }

    /// Serves only senders that `policy` allows.
    pub fn with_sender_policy(mut self, policy: Arc<dyn SenderPolicy>) -> Self {
        self.allowed_peers = Some(policy);
        self
    }

    /// Whether a sender policy is installed (sealed memory sync needs one).
    pub fn has_sender_policy(&self) -> bool {
        self.allowed_peers.is_some()
    }

    /// Full dialable address (id + bound direct sockets) of the local endpoint.
    pub async fn direct_addr(&self) -> Result<iroh::EndpointAddr> {
        Ok(self.endpoint().await?.addr())
    }

    /// The local Iroh endpoint's node id (debug form). Binds the endpoint on
    /// first call. The full dial address is obtained via the Iroh ticket
    /// mechanism; callers persist that in `PeerInfo.iroh_addr`.
    pub async fn my_addr_string(&self) -> Result<String> {
        let endpoint = self.endpoint().await?;
        Ok(endpoint.id().to_string())
    }

    /// Lazily bind and return the Iroh [`Endpoint`].
    ///
    /// Uses the N0 public relay map so peers can be reached across NATs without
    /// manual port forwarding. The bind happens exactly once per transport
    /// instance (guarded by [`OnceCell`]); subsequent calls return the cached
    /// endpoint.
    async fn endpoint(&self) -> Result<&Endpoint> {
        self.endpoint
            .get_or_try_init(|| async {
                if self.direct_only {
                    return Endpoint::builder(Minimal)
                        .relay_mode(iroh::RelayMode::Disabled)
                        .clear_address_lookup()
                        .clear_ip_transports()
                        .bind_addr("127.0.0.1:0")
                        .map_err(|e| anyhow!("invalid bind addr: {e:?}"))?
                        .alpns(vec![XMESH_ALPN.to_vec()])
                        .bind()
                        .await
                        .context("Failed to bind direct Iroh endpoint");
                }
                Endpoint::builder(N0)
                    .alpns(vec![XMESH_ALPN.to_vec()])
                    .bind()
                    .await
                    .context("Failed to bind Iroh endpoint")
            })
            .await
    }

    /// Resolve the Iroh address string for a peer.
    ///
    /// The address is stored in `PeerInfo.iroh_addr` as the hex/base32 encoding
    /// of the remote endpoint's [`iroh::EndpointId`] (an Ed25519
    /// `PublicKey`). Falls back with an error if the peer has no Iroh address —
    /// callers should only route to `IrohTransport` when `iroh_addr.is_some()`.
    fn addr_from_peer(peer: &PeerInfo) -> Result<String> {
        let addr = peer
            .iroh_addr
            .clone()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| anyhow!("peer {} has no iroh_addr", peer.node_id))?;
        if addr.chars().any(|c| c.is_control() || c.is_whitespace()) {
            tracing::debug!(
                "Rejected invalid peer iroh_addr containing control/whitespace chars: {addr}"
            );
            anyhow::bail!("invalid iroh peer addr: {addr}");
        }
        Ok(addr)
    }

    /// Dial a remote endpoint and return a (cheap, `Clone`) QUIC [`Connection`].
    ///
    /// `peer_addr` is the `EndpointId` string (as stored in
    /// `PeerInfo.iroh_addr`). It is parsed into a [`iroh::PublicKey`] and
    /// wrapped in an `EndpointAddr`; the endpoint's address-lookup service
    /// resolves the relay/direct addresses needed to reach it.
    pub async fn connect(&self, peer_addr: &str) -> Result<Connection> {
        let trimmed = peer_addr.trim();
        if trimmed.is_empty() || peer_addr.chars().any(|c| c.is_control()) {
            tracing::debug!("Rejected invalid iroh peer addr before IO: {peer_addr}");
            anyhow::bail!("invalid iroh peer addr: {peer_addr}");
        }
        let public_key = trimmed
            .parse::<iroh::PublicKey>()
            .with_context(|| format!("invalid iroh peer addr: {peer_addr}"))?;
        self.connect_addr(iroh::EndpointAddr::new(public_key)).await
    }

    /// Dial a remote endpoint by full address (id + direct sockets).
    pub async fn connect_addr(&self, addr: iroh::EndpointAddr) -> Result<Connection> {
        let endpoint = self.endpoint().await?;
        let id = addr.id;
        endpoint
            .connect(addr, XMESH_ALPN)
            .await
            .with_context(|| format!("failed to connect to iroh peer {id}"))
    }

    /// Open a framed request/response stream to a connection and exchange one
    /// message. The caller obtains the `Connection` via [`Self::connect`].
    async fn round_trip(&self, conn: &Connection, req: &MeshRequest) -> Result<serde_json::Value> {
        use tokio::io::AsyncReadExt;

        let (mut send, mut recv) = conn.open_bi().await.context("open_bi failed")?;

        let payload = serde_json::to_vec(req).context("serialize request")?;
        send.write_all(&(payload.len() as u32).to_be_bytes())
            .await?;
        send.write_all(&payload).await?;
        send.finish().context("finish send stream")?;

        let mut len_buf = [0u8; 4];
        recv.read_exact(&mut len_buf).await?;
        let len = u32::from_be_bytes(len_buf) as usize;
        if len > MAX_WIRE_FRAME_SIZE {
            anyhow::bail!("wire frame too large: {len} > {MAX_WIRE_FRAME_SIZE}");
        }
        let mut buf = vec![0u8; len];
        recv.read_exact(&mut buf).await?;

        let value: serde_json::Value = serde_json::from_slice(&buf).context("parse response")?;
        Ok(value)
    }

    /// Build a signed sync request (shared by fetch/push).
    pub fn signed_sync_request(&self, wanted_hashes: Vec<String>) -> MeshSyncRequest {
        let nonce = uuid::Uuid::new_v4().to_string();
        let timestamp = jiff::Timestamp::now().as_second();
        let message = format!("{}:{}", timestamp, nonce);
        let signature = crate::crypto::hex_encode(self.local_identity.sign(message.as_bytes()));
        MeshSyncRequest {
            requesting_node_id: self.local_identity.node_id.clone(),
            wanted_hashes,
            timestamp,
            nonce,
            signature_hex: signature,
        }
    }

    /// Perform a handshake with a remote peer over Iroh.
    ///
    /// `peer_addr` is the remote endpoint's `EndpointId` string; the connection
    /// is established internally. Mirrors `MeshTransport::handshake_with_secret`
    /// (the `SyncTransport::handshake` entry point delegates here with
    /// `pairing_secret = None`).
    pub async fn handshake(
        &self,
        peer_addr: &str,
        _token: &str,
        pairing_secret: Option<String>,
    ) -> Result<MeshHandshakeResponse> {
        let handshake_fut = async {
            let conn = self.connect(peer_addr).await?;
            self.handshake_on(&conn, pairing_secret).await
        };

        match tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake_fut).await {
            Ok(res) => res,
            Err(_) => {
                tracing::warn!("Handshake timed out for peer {peer_addr}");
                Err(anyhow!("handshake timed out for peer {peer_addr}"))
            }
        }
    }

    /// Handshake with a peer dialed by explicit address (bounded by
    /// [`HANDSHAKE_TIMEOUT`]).
    pub async fn handshake_addr(
        &self,
        addr: iroh::EndpointAddr,
        pairing_secret: Option<String>,
    ) -> Result<MeshHandshakeResponse> {
        let fut = async {
            let conn = self.connect_addr(addr).await?;
            self.handshake_on(&conn, pairing_secret).await
        };
        tokio::time::timeout(HANDSHAKE_TIMEOUT, fut)
            .await
            .map_err(|_| anyhow!("handshake timed out"))?
    }

    async fn handshake_on(
        &self,
        conn: &Connection,
        pairing_secret: Option<String>,
    ) -> Result<MeshHandshakeResponse> {
        {
            let nonce = uuid::Uuid::new_v4().to_string();
            let signature = self.local_identity.sign(nonce.as_bytes());
            let body = MeshHandshake {
                node_id: self.local_identity.node_id.clone(),
                public_key_hex: crate::crypto::hex_encode(&self.local_identity.public_key),
                xavier_version: env!("CARGO_PKG_VERSION").to_string(),
                capabilities: vec!["sync-v1".to_string()],
                timestamp: jiff::Timestamp::now().as_second(),
                nonce,
                signature_hex: crate::crypto::hex_encode(signature),
                pairing_secret,
            };
            let resp = self
                .round_trip(conn, &MeshRequest::Handshake { body })
                .await?;
            serde_json::from_value(resp).context("parse handshake response")
        }
    }

    /// Seal `payload` to `recipient_public_key` (Ed25519), sign it with the
    /// local identity and deliver it to the peer at `addr`.
    pub async fn send_memory_sync(
        &self,
        addr: iroh::EndpointAddr,
        recipient_public_key: &[u8],
        payload: &PrivateSyncPayload,
    ) -> Result<MemorySyncAck> {
        let recipient: [u8; 32] = recipient_public_key
            .try_into()
            .map_err(|_| anyhow!("recipient public key must be 32 bytes"))?;
        let encrypted = encrypt_session_payload(payload, &recipient)?;
        let nonce = uuid::Uuid::new_v4().to_string();
        let timestamp = jiff::Timestamp::now().as_second();
        let signature = self
            .local_identity
            .sign(&memory_sync_message(timestamp, &nonce, &encrypted));
        let req = MeshRequest::MemorySync {
            sender_public_key_hex: crate::crypto::hex_encode(&self.local_identity.public_key),
            timestamp,
            nonce,
            signature_hex: crate::crypto::hex_encode(signature),
            encrypted,
        };
        let fut = async {
            let conn = self.connect_addr(addr).await?;
            self.round_trip(&conn, &req).await
        };
        let resp = tokio::time::timeout(HANDSHAKE_TIMEOUT, fut)
            .await
            .map_err(|_| anyhow!("memory sync timed out"))??;
        serde_json::from_value(resp).context("parse memory sync ack")
    }

    /// Fetch the sync manifest from a peer dialed by explicit address (id +
    /// direct sockets).
    pub async fn fetch_manifest_addr(
        &self,
        addr: iroh::EndpointAddr,
        _token: &str,
    ) -> Result<MeshManifest> {
        let conn = self.connect_addr(addr).await?;
        self.fetch_manifest_on(&conn).await
    }

    /// Signed `FetchManifest` round trip over an established connection.
    async fn fetch_manifest_on(&self, conn: &Connection) -> Result<MeshManifest> {
        let timestamp = jiff::Timestamp::now().as_second().to_string();
        let nonce = uuid::Uuid::new_v4().to_string();
        let message = format!("{}:{}", timestamp, nonce);
        let signature = crate::crypto::hex_encode(self.local_identity.sign(message.as_bytes()));
        let resp = self
            .round_trip(
                conn,
                &MeshRequest::FetchManifest {
                    node_id: self.local_identity.node_id.to_string(),
                    timestamp,
                    nonce,
                    signature,
                },
            )
            .await?;
        serde_json::from_value(resp).context("parse manifest")
    }

    /// Fetch the sync manifest from a peer over Iroh. Reads the address out of
    /// `peer.iroh_addr`.
    pub async fn fetch_manifest(&self, peer: &PeerInfo, _token: &str) -> Result<MeshManifest> {
        let addr = Self::addr_from_peer(peer)?;
        let conn = self.connect(&addr).await?;
        self.fetch_manifest_on(&conn).await
    }

    /// Fetch specific chunks from a peer over Iroh.
    pub async fn fetch_chunks(
        &self,
        peer: &PeerInfo,
        _token: &str,
        hashes: &[String],
    ) -> Result<HashMap<String, Vec<u8>>> {
        let addr = Self::addr_from_peer(peer)?;
        let conn = self.connect(&addr).await?;
        let request = self.signed_sync_request(hashes.to_vec());
        let resp = self
            .round_trip(&conn, &MeshRequest::FetchChunks { request })
            .await?;
        let chunks: HashMap<String, Vec<u8>> =
            serde_json::from_value(resp).context("parse chunks")?;
        Ok(chunks)
    }

    /// Push chunks to a remote peer over Iroh. The wanted_hashes field carries
    /// the chunk identifiers being offered; the chunk payloads travel in a
    /// separate layer.
    pub async fn push_chunks(
        &self,
        peer: &PeerInfo,
        _token: &str,
        chunks: &[(String, Vec<u8>)],
    ) -> Result<Vec<String>> {
        let addr = Self::addr_from_peer(peer)?;
        let conn = self.connect(&addr).await?;
        let hashes: Vec<String> = chunks.iter().map(|(h, _)| h.clone()).collect();
        let request = self.signed_sync_request(hashes);
        let resp = self
            .round_trip(&conn, &MeshRequest::PushChunks { request })
            .await?;
        let ack: Vec<String> = serde_json::from_value(resp).context("parse push ack")?;
        Ok(ack)
    }

    /// Share a session bundle with a remote peer over Iroh.
    pub async fn share_session(
        &self,
        peer: &PeerInfo,
        _token: &str,
        bundle: SessionBundle,
    ) -> Result<()> {
        let addr = Self::addr_from_peer(peer)?;
        let conn = self.connect(&addr).await?;
        let share = MeshSessionShare {
            sender_node_id: self.local_identity.node_id.clone(),
            bundle,
            context_bundle: None,
            token_stats: None,
        };
        let _resp = self
            .round_trip(&conn, &MeshRequest::ShareSession { share })
            .await?;
        Ok(())
    }

    /// Perform a private sync payload transfer over Iroh QUIC with session encryption.
    pub async fn private_sync(
        &self,
        peer: &PeerInfo,
        wallet_id: &str,
        encrypted: EncryptedSessionPayload,
    ) -> Result<EncryptedSessionPayload> {
        let addr = Self::addr_from_peer(peer)?;
        let conn = self.connect(&addr).await?;
        let resp = self
            .round_trip(
                &conn,
                &MeshRequest::PrivateSync {
                    wallet_id: wallet_id.to_string(),
                    encrypted,
                },
            )
            .await?;
        serde_json::from_value(resp).context("parse private sync response")
    }

    /// Spawn the server-side accept loop in a background Tokio task.
    pub async fn spawn_accept_loop(&self) -> tokio::task::JoinHandle<()> {
        let endpoint = match self.endpoint().await {
            Ok(ep) => ep.clone(),
            Err(e) => {
                tracing::error!("Failed to initialize endpoint for accept loop: {e:#}");
                return tokio::spawn(async {});
            }
        };
        let local_identity = self.local_identity.clone();
        let store = self.store.clone();
        let policy = self.allowed_peers.clone();
        tokio::spawn(async move {
            if let Err(err) = Self::run_accept_loop(endpoint, local_identity, store, policy).await {
                tracing::warn!("Iroh accept loop ended: {err:#}");
            }
        })
    }

    /// Run the server-side accept loop on the Iroh endpoint.
    pub async fn accept_loop(&self) -> Result<()> {
        let endpoint = self.endpoint().await?.clone();
        Self::run_accept_loop(
            endpoint,
            self.local_identity.clone(),
            self.store.clone(),
            self.allowed_peers.clone(),
        )
        .await
    }

    /// Internal worker loop for processing incoming QUIC connections and bi-streams.
    async fn run_accept_loop(
        endpoint: Endpoint,
        local_identity: Arc<NodeIdentity>,
        store: Arc<dyn MemoryStore>,
        policy: PeerPolicy,
    ) -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        while let Some(incoming) = endpoint.accept().await {
            let Ok(connecting) = incoming.accept() else {
                continue;
            };
            let Ok(conn) = connecting.await else {
                continue;
            };

            if conn.alpn() != XMESH_ALPN {
                tracing::debug!("Rejected connection with mismatched ALPN");
                continue;
            }

            let local_identity = local_identity.clone();
            let store = store.clone();
            let policy = policy.clone();
            tokio::spawn(async move {
                while let Ok((mut send, mut recv)) = conn.accept_bi().await {
                    let mut len_buf = [0u8; 4];
                    if recv.read_exact(&mut len_buf).await.is_err() {
                        break;
                    }
                    let len = u32::from_be_bytes(len_buf) as usize;
                    if len > MAX_WIRE_FRAME_SIZE {
                        tracing::warn!("Rejected oversized wire frame: {len} bytes");
                        break;
                    }
                    let mut buf = vec![0u8; len];
                    if recv.read_exact(&mut buf).await.is_err() {
                        break;
                    }

                    let req: MeshRequest = match serde_json::from_slice(&buf) {
                        Ok(r) => r,
                        Err(e) => {
                            tracing::warn!("Failed to deserialize MeshRequest: {e:#}");
                            break;
                        }
                    };

                    let response_value =
                        handle_request_with_policy(&local_identity, &*store, &req, &policy).await;

                    let resp_bytes = match response_value.and_then(|v| Ok(serde_json::to_vec(&v)?))
                    {
                        Ok(bytes) => bytes,
                        Err(e) => {
                            tracing::warn!("Failed to serialize response: {e:#}");
                            break;
                        }
                    };

                    if send
                        .write_all(&(resp_bytes.len() as u32).to_be_bytes())
                        .await
                        .is_err()
                    {
                        break;
                    }
                    if send.write_all(&resp_bytes).await.is_err() {
                        break;
                    }
                    let _ = send.finish();
                }
            });
        }
        Ok(())
    }
}

/// Process an incoming `MeshRequest` and return the JSON response value.
///
/// This is the server-side dispatch function used by the Iroh accept loop.
/// It reads real data from the local [`MemoryStore`] via the sync manifest and
/// chunk lookup helpers, instead of returning empty stubs.
///
/// Extracted as a standalone `async fn` (outside the `impl` block) so it can
/// be unit-tested without an Iroh endpoint.
#[cfg(test)]
pub(crate) async fn handle_request(
    local_identity: &NodeIdentity,
    store: &dyn MemoryStore,
    req: &MeshRequest,
) -> Result<serde_json::Value> {
    handle_request_with_policy_inner(local_identity, store, req, &None, true).await
}

/// Reject a handshake whose identity is forged or not allowlisted.
fn check_handshake(body: &MeshHandshake, policy: &dyn SenderPolicy) -> Result<(), String> {
    let pk = crate::crypto::hex_decode(&body.public_key_hex).map_err(|_| "bad public key")?;
    let sig = crate::crypto::hex_decode(&body.signature_hex).map_err(|_| "bad signature")?;
    if !NodeIdentity::verify(&pk, body.nonce.as_bytes(), &sig) {
        return Err("invalid handshake signature".into());
    }
    if crate::mesh::node::NodeId::from_public_key_bytes(&pk) != body.node_id {
        return Err("node_id does not match public key".into());
    }
    if !policy.allows(body.node_id.as_str()) {
        return Err("unknown peer".into());
    }
    Ok(())
}

/// Verify, decrypt and apply a sealed memory sync. Fails closed: without an
/// allowlist, or for an unlisted or forged sender, nothing is applied.
async fn apply_memory_sync(
    local_identity: &NodeIdentity,
    store: &dyn MemoryStore,
    policy: &PeerPolicy,
    req: &MeshRequest,
) -> Result<MemorySyncAck, String> {
    let MeshRequest::MemorySync {
        sender_public_key_hex,
        timestamp,
        nonce,
        signature_hex,
        encrypted,
    } = req
    else {
        return Err("not a memory sync".into());
    };
    let pk = crate::crypto::hex_decode(sender_public_key_hex).map_err(|_| "bad sender key")?;
    let sig = crate::crypto::hex_decode(signature_hex).map_err(|_| "bad signature")?;
    let message = memory_sync_message(*timestamp, nonce, encrypted);
    if !NodeIdentity::verify(&pk, &message, &sig) {
        return Err("invalid sender signature".into());
    }
    let sender = crate::mesh::node::NodeId::from_public_key_bytes(&pk);
    let allowed = match policy {
        Some(allowed) if allowed.allows(sender.as_str()) => allowed,
        _ => return Err("unknown peer".into()),
    };
    let now = jiff::Timestamp::now().as_second();
    if (now - timestamp).abs() > MEMORY_SYNC_MAX_SKEW_SECS {
        return Err("stale request".into());
    }
    let replay_dir = std::env::var("XAVIER_CONFIG_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|_| dirs::config_dir().map(|d| d.join("xavier")).ok_or(()))
        .unwrap_or_else(|_| std::env::temp_dir().join("xavier"));
    let _ = std::fs::create_dir_all(&replay_dir);
    let replay_db_path = replay_dir.join("iroh_replay.db");
    let replay_store = crate::mesh::replay_store::SqliteReplayStore::open(&replay_db_path)
        .map_err(|e| format!("replay store error: {e}"))?;
    match crate::mesh::replay_store::ReplayStore::claim(
        &replay_store,
        sender.as_str(),
        nonce,
        *timestamp,
        now,
    )
    .map_err(|e| format!("replay claim error: {e}"))?
    {
        crate::mesh::replay_store::Claim::Fresh => {}
        crate::mesh::replay_store::Claim::Replayed => return Err("replayed nonce".into()),
        crate::mesh::replay_store::Claim::Stale => return Err("stale request".into()),
        crate::mesh::replay_store::Claim::Full => return Err("replay store full".into()),
    }
    let seed: [u8; 32] = local_identity
        .private_key_bytes()
        .try_into()
        .map_err(|_| "bad local key")?;
    let secret = signing_key_to_x25519_secret(&ed25519_dalek::SigningKey::from_bytes(&seed));
    let payload = decrypt_session_payload(encrypted, &secret).map_err(|e| e.to_string())?;

    let mut diffs = Vec::with_capacity(payload.memories.len());
    let mut rejected = 0usize;
    for m in &payload.memories {
        let path = m.path.trim();
        if path.is_empty()
            || path.starts_with('/')
            || path.starts_with('\\')
            || path.split(['/', '\\']).any(|c| c == "..")
        {
            return Err(format!("unsafe memory path: {path}"));
        }
        // The payload's workspace is only a request: the receiver decides.
        // Absent or null means the default; any other value must be a
        // non-empty string the receiver allows, compared exactly.
        let workspace = match m.metadata.get("workspace_id") {
            None | Some(serde_json::Value::Null) => MESH_SYNC_DEFAULT_WORKSPACE.to_string(),
            Some(serde_json::Value::String(ws))
                if !ws.is_empty() && allowed.allows_workspace(sender.as_str(), ws) =>
            {
                ws.clone()
            }
            Some(_) => {
                rejected += 1;
                continue;
            }
        };
        let at =
            jiff::Timestamp::from_second(m.created_at).unwrap_or_else(|_| jiff::Timestamp::now());
        let record = crate::memory::store::MemoryRecord {
            id: uuid::Uuid::new_v4().to_string(),
            workspace_id: workspace.clone(),
            path: path.to_string(),
            content: m.content.clone(),
            metadata: m.metadata.clone(),
            embedding: Vec::new(),
            created_at: at,
            updated_at: at,
            revision: 1,
            primary: true,
            parent_id: None,
            cluster_id: None,
            level: Default::default(),
            relation: None,
            clearance: Default::default(),
            revisions: Vec::new(),
            encrypted_dek: None,
            content_iv: None,
            metadata_iv: None,
            score: 0.0,
            deleted_at: None,
            embedding_status: "pending".into(),
            embedding_attempts: 0,
        };
        let data =
            crate::memory::sync::merge::serialise_chunk(&record).map_err(|e| e.to_string())?;
        diffs.push(crate::memory::sync::ChunkDiff {
            chunk_hash: crate::memory::sync::merge::chunk_hash(&record),
            namespace: workspace,
            action: crate::memory::sync::DiffAction::Add,
            data: Some(data),
            timestamp: std::time::SystemTime::now(),
            record_path: Some(record.path.clone()),
        });
    }
    // Apply vector deltas: attach to matching memory records or persist as searchable vector records.
    for v in &payload.vectors {
        let path = v.path.trim();
        if path.is_empty()
            || path.starts_with('/')
            || path.starts_with('\\')
            || path.split(['/', '\\']).any(|c| c == "..")
        {
            return Err(format!("unsafe vector path: {path}"));
        }
        let workspace = match v.metadata.get("workspace_id") {
            None | Some(serde_json::Value::Null) => MESH_SYNC_DEFAULT_WORKSPACE.to_string(),
            Some(serde_json::Value::String(ws))
                if !ws.is_empty() && allowed.allows_workspace(sender.as_str(), ws) =>
            {
                ws.clone()
            }
            Some(_) => {
                rejected += 1;
                continue;
            }
        };
        let mut attached = false;
        for diff in &mut diffs {
            if diff.namespace == workspace && diff.record_path.as_deref() == Some(path) {
                if let Some(ref data) = diff.data {
                    if let Ok(mut rec) = crate::memory::sync::merge::deserialise_chunk(data) {
                        rec.embedding = v.embedding.clone();
                        rec.embedding_status = "ready".into();
                        diff.data = Some(
                            crate::memory::sync::merge::serialise_chunk(&rec)
                                .map_err(|e| e.to_string())?,
                        );
                        diff.chunk_hash = crate::memory::sync::merge::chunk_hash(&rec);
                        attached = true;
                        break;
                    }
                }
            }
        }
        if !attached {
            let mut rec = match store.get(&workspace, path).await {
                Ok(Some(existing)) => existing,
                _ => {
                    let now_ts = jiff::Timestamp::now();
                    let content = v
                        .metadata
                        .get("content")
                        .and_then(|c| c.as_str())
                        .unwrap_or("")
                        .to_string();
                    crate::memory::store::MemoryRecord {
                        id: uuid::Uuid::new_v4().to_string(),
                        workspace_id: workspace.clone(),
                        path: path.to_string(),
                        content,
                        metadata: v.metadata.clone(),
                        embedding: Vec::new(),
                        created_at: now_ts,
                        updated_at: now_ts,
                        revision: 1,
                        primary: true,
                        parent_id: None,
                        cluster_id: None,
                        level: Default::default(),
                        relation: None,
                        clearance: Default::default(),
                        revisions: Vec::new(),
                        encrypted_dek: None,
                        content_iv: None,
                        metadata_iv: None,
                        score: 0.0,
                        deleted_at: None,
                        embedding_status: "ready".into(),
                        embedding_attempts: 0,
                    }
                }
            };
            rec.embedding = v.embedding.clone();
            rec.embedding_status = "ready".into();
            rec.updated_at = jiff::Timestamp::now();
            let data =
                crate::memory::sync::merge::serialise_chunk(&rec).map_err(|e| e.to_string())?;
            diffs.push(crate::memory::sync::ChunkDiff {
                chunk_hash: crate::memory::sync::merge::chunk_hash(&rec),
                namespace: workspace,
                action: crate::memory::sync::DiffAction::Add,
                data: Some(data),
                timestamp: std::time::SystemTime::now(),
                record_path: Some(rec.path.clone()),
            });
        }
    }

    // Refuse the whole batch before anything is written. Counts only: the
    // reason never echoes the requested workspace, path or content.
    if rejected > 0 {
        return Err(format!(
            "workspace not allowed ({rejected} of {} records)",
            payload.memories.len() + payload.vectors.len()
        ));
    }
    let sender_clearance = allowed.clearance_for(sender.as_str());
    crate::memory::sync::merge::validate_changes_received(&diffs, sender_clearance)
        .map_err(|e| e.to_string())?;
    let mut conflicts = 0u64;
    crate::memory::sync::merge::apply_changes_received(store, &diffs, &mut conflicts)
        .await
        .map_err(|e| e.to_string())?;
    Ok(MemorySyncAck {
        accepted: true,
        applied: diffs.len(),
        reason: None,
    })
}

/// [`handle_request`] with a peer policy enforced for handshakes and memory sync.
async fn handle_request_with_policy(
    local_identity: &NodeIdentity,
    store: &dyn MemoryStore,
    req: &MeshRequest,
    policy: &PeerPolicy,
) -> Result<serde_json::Value> {
    handle_request_with_policy_inner(local_identity, store, req, policy, false).await
}

async fn handle_request_with_policy_inner(
    local_identity: &NodeIdentity,
    store: &dyn MemoryStore,
    req: &MeshRequest,
    policy: &PeerPolicy,
    allow_unauthenticated_test: bool,
) -> Result<serde_json::Value> {
    // Fail closed: these arms carry no verified sender identity.
    if !allow_unauthenticated_test
        && matches!(
            req,
            MeshRequest::FetchManifest { .. }
                | MeshRequest::FetchChunks { .. }
                | MeshRequest::PushChunks { .. }
                | MeshRequest::ShareSession { .. }
                | MeshRequest::PrivateSync { .. }
        )
    {
        tracing::warn!("unauthenticated mesh request refused");
        return Ok(serde_json::json!({"accepted": false, "reason": "unauthorized"}));
    }
    match req {
        MeshRequest::MemorySync { .. } => {
            let ack = match apply_memory_sync(local_identity, store, policy, req).await {
                Ok(ack) => ack,
                Err(reason) => {
                    tracing::warn!("memory sync rejected: {reason}");
                    MemorySyncAck {
                        accepted: false,
                        applied: 0,
                        reason: Some(reason),
                    }
                }
            };
            Ok(serde_json::to_value(ack)?)
        }

        MeshRequest::Handshake { body } if policy.is_some() => {
            let verdict = check_handshake(body, policy.as_deref().expect("checked"));
            let resp = MeshHandshakeResponse {
                accepted: verdict.is_ok(),
                node_id: local_identity.node_id.clone(),
                public_key_hex: crate::crypto::hex_encode(&local_identity.public_key),
                reason: verdict.err(),
            };
            Ok(serde_json::to_value(resp)?)
        }

        MeshRequest::Handshake { body } => {
            if !allow_unauthenticated_test {
                let pk = crate::crypto::hex_decode(&body.public_key_hex).unwrap_or_default();
                let sig = crate::crypto::hex_decode(&body.signature_hex).unwrap_or_default();
                if !NodeIdentity::verify(&pk, body.nonce.as_bytes(), &sig)
                    || crate::mesh::node::NodeId::from_public_key_bytes(&pk) != body.node_id
                {
                    let resp = MeshHandshakeResponse {
                        accepted: false,
                        node_id: local_identity.node_id.clone(),
                        public_key_hex: crate::crypto::hex_encode(&local_identity.public_key),
                        reason: Some("invalid handshake signature".into()),
                    };
                    return Ok(serde_json::to_value(resp)?);
                }
            }
            let resp = MeshHandshakeResponse {
                accepted: true,
                node_id: local_identity.node_id.clone(),
                public_key_hex: crate::crypto::hex_encode(&local_identity.public_key),
                reason: None,
            };
            Ok(serde_json::to_value(resp)?)
        }

        MeshRequest::FetchManifest { .. } => {
            // Build the real manifest from the local store.
            let sync_manifest = crate::memory::sync::manifest::build_manifest(store).await?;

            // Convert sync ManifestEntries → protocol ChunkRefs.
            let chunks: Vec<ChunkRef> = sync_manifest
                .into_iter()
                .map(|entry| ChunkRef {
                    hash: entry.chunk_hash,
                    document_count: entry.size_bytes as usize,
                    created_at: entry.updated_at.as_second(),
                })
                .collect();

            let resp = MeshManifest {
                node_id: local_identity.node_id.clone(),
                chunks,
                generated_at: jiff::Timestamp::now().as_second(),
            };
            Ok(serde_json::to_value(resp)?)
        }

        MeshRequest::FetchChunks { request } => {
            // Bounded lookup (#4149): page through each workspace with
            // `list_paginated` instead of materializing it whole, and cap
            // how many wanted hashes one request may ask for.
            let wanted: HashSet<&str> = request
                .wanted_hashes
                .iter()
                .take(MAX_FETCH_CHUNKS_WANTED)
                .map(String::as_str)
                .collect();
            let workspaces = store.list_workspaces().await?;
            let mut result: HashMap<String, Vec<u8>> = HashMap::new();

            'workspaces: for ws in &workspaces {
                let mut offset = 0usize;
                loop {
                    let records = store
                        .list_paginated(ws, offset, FETCH_CHUNKS_PAGE_SIZE)
                        .await?;
                    if records.is_empty() {
                        break;
                    }
                    offset += records.len();
                    for rec in &records {
                        let hash = crate::memory::sync::merge::chunk_hash(rec);
                        if wanted.contains(hash.as_str()) {
                            let data = crate::memory::sync::merge::serialise_chunk(rec)?;
                            result.insert(hash, data);
                        }
                    }
                    // Early exit once we've found all requested hashes.
                    if result.len() >= wanted.len() {
                        break 'workspaces;
                    }
                }
            }
            Ok(serde_json::to_value(result)?)
        }

        MeshRequest::PushChunks { request } => {
            // PushChunks carries only the hashes being offered (no payload in
            // the current protocol). Acknowledge all offered hashes.
            Ok(serde_json::to_value(&request.wanted_hashes)?)
        }

        MeshRequest::ShareSession { .. } => {
            Ok(serde_json::to_value(serde_json::json!({"status": "ok"}))?)
        }

        MeshRequest::PrivateSync {
            wallet_id: _,
            encrypted,
        } => Ok(serde_json::to_value(encrypted)?),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xmesh_alpn_is_valid() {
        // ALPN identifiers must be non-empty and reasonably short.
        assert!(!XMESH_ALPN.is_empty());
        assert!(XMESH_ALPN.len() <= 255);
    }

    #[test]
    fn test_private_sync_request_serializes_with_op_tag() {
        let req = MeshRequest::PrivateSync {
            wallet_id: "w1".into(),
            encrypted: EncryptedSessionPayload {
                ciphertext_hex: "aabb".into(),
                nonce_hex: "1122".into(),
                ephemeral_public_key_hex: None,
            },
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(json.contains("\"op\":\"private_sync\""));
        assert!(json.contains("\"wallet_id\":\"w1\""));
    }

    #[test]
    fn mesh_request_serializes_with_op_tag() {
        // The request envelope must carry the `op` tag so the server can dispatch.
        let req = MeshRequest::FetchChunks {
            request: MeshSyncRequest {
                requesting_node_id: crate::mesh::node::NodeId("test".into()),
                wanted_hashes: vec![],
                timestamp: 0,
                nonce: "n".into(),
                signature_hex: "s".into(),
            },
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(
            json.contains("\"op\":\"fetch_chunks\""),
            "serialized: {json}"
        );
    }

    #[test]
    fn addr_from_peer_errors_when_missing() {
        // A peer without an iroh_addr must be rejected so callers route elsewhere.
        let peer = PeerInfo {
            node_id: crate::mesh::node::NodeId("xv1-no-iroh".into()),
            alias: None,
            endpoint_url: "http://localhost:8006".into(),
            public_key_hex: "aabb".into(),
            added_at: 0,
            last_seen_at: None,
            sync_enabled: true,
            is_cloud: false,
            iroh_addr: None,
            shared_workspace_ids: Vec::new(),
            shared_workspace_tokens: std::collections::HashMap::new(),
            capabilities: Vec::new(),
        };
        assert!(IrohTransport::addr_from_peer(&peer).is_err());

        // An empty string is treated as missing too.
        let mut peer_empty = peer.clone();
        peer_empty.iroh_addr = Some("   ".into());
        assert!(IrohTransport::addr_from_peer(&peer_empty).is_err());
    }

    #[test]
    fn addr_from_peer_returns_stored_value() {
        let peer = PeerInfo {
            node_id: crate::mesh::node::NodeId("xv1-iroh".into()),
            alias: None,
            endpoint_url: String::new(),
            public_key_hex: "aabb".into(),
            added_at: 0,
            last_seen_at: None,
            sync_enabled: true,
            is_cloud: false,
            iroh_addr: Some("deadbeefdeadbeef".into()),
            shared_workspace_ids: Vec::new(),
            shared_workspace_tokens: std::collections::HashMap::new(),
            capabilities: Vec::new(),
        };
        assert_eq!(
            IrohTransport::addr_from_peer(&peer).unwrap(),
            "deadbeefdeadbeef"
        );
    }

    #[tokio::test]
    async fn connect_rejects_empty_whitespace_and_control_chars_without_io() {
        let transport =
            IrohTransport::new(Arc::new(test_identity()), test_store_with_records(vec![]));

        let invalid_inputs = [
            "",
            "   ",
            "key\nwith\nnewlines",
            "key\twith\ttabs",
            "key\r\nctrl",
        ];
        for input in invalid_inputs {
            let res = transport.connect(input).await;
            assert!(res.is_err(), "Expected error for input {:?}", input);
            let err = res.unwrap_err().to_string();
            assert!(
                err.contains("invalid iroh peer addr"),
                "Error string for {:?} was: {}",
                input,
                err
            );
        }

        // Endpoint must NOT have been initialized/bound (zero IO occurred).
        assert!(
            transport.endpoint.get().is_none(),
            "Endpoint must remain uninitialized on input guard rejection"
        );
    }

    #[test]
    fn addr_from_peer_rejects_control_chars() {
        let peer = PeerInfo {
            node_id: crate::mesh::node::NodeId("peer-ctrl".into()),
            alias: None,
            endpoint_url: String::new(),
            public_key_hex: "aabb".into(),
            added_at: 0,
            last_seen_at: None,
            sync_enabled: true,
            is_cloud: false,
            iroh_addr: Some("invalid\naddr\tcontrol".into()),
            shared_workspace_ids: Vec::new(),
            shared_workspace_tokens: std::collections::HashMap::new(),
            capabilities: Vec::new(),
        };
        let res = IrohTransport::addr_from_peer(&peer);
        assert!(res.is_err());
        assert!(res
            .unwrap_err()
            .to_string()
            .contains("invalid iroh peer addr"));
    }

    #[test]
    fn addr_from_peer_and_valid_key_format() {
        let secret = iroh::SecretKey::generate();
        let public_key = secret.public();
        let pk_str = public_key.to_string();

        let peer = PeerInfo {
            node_id: crate::mesh::node::NodeId("peer-valid".into()),
            alias: None,
            endpoint_url: String::new(),
            public_key_hex: "aabb".into(),
            added_at: 0,
            last_seen_at: None,
            sync_enabled: true,
            is_cloud: false,
            iroh_addr: Some(pk_str.clone()),
            shared_workspace_ids: Vec::new(),
            shared_workspace_tokens: std::collections::HashMap::new(),
            capabilities: Vec::new(),
        };

        let resolved = IrohTransport::addr_from_peer(&peer).unwrap();
        assert_eq!(resolved, pk_str);
        assert!(resolved.parse::<iroh::PublicKey>().is_ok());
    }

    #[tokio::test]
    async fn handshake_times_out_on_unroutable_addr() {
        tokio::time::pause();
        let transport =
            IrohTransport::new(Arc::new(test_identity()), test_store_with_records(vec![]));

        let secret = iroh::SecretKey::generate();
        let unroutable_pk = secret.public().to_string();

        let res = transport.handshake(&unroutable_pk, "token", None).await;
        assert!(res.is_err());
        let err_msg = res.unwrap_err().to_string();
        assert!(
            err_msg.contains("handshake timed out for peer")
                || err_msg.contains("failed to connect to iroh peer"),
            "Unexpected error for unroutable peer: {}",
            err_msg
        );
    }

    #[tokio::test]
    async fn handshake_addr_times_out_on_silent_udp_peer() {
        let silent_socket = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind silent udp");
        let silent_addr = silent_socket.local_addr().expect("silent local addr");

        tokio::time::pause();
        let transport = IrohTransport::new_direct(
            Arc::new(test_identity()),
            test_store_with_records(vec![]),
            [],
        );

        let secret = iroh::SecretKey::generate();
        let target = iroh::EndpointAddr::new(secret.public()).with_ip_addr(silent_addr);

        let res = transport.handshake_addr(target, None).await;
        assert!(res.is_err());
        let err_msg = res.unwrap_err().to_string();
        assert!(
            err_msg.contains("handshake timed out"),
            "Expected timeout error on silent UDP peer, got: {}",
            err_msg
        );
    }

    // -----------------------------------------------------------------------
    // Tests for handle_request — the accept loop dispatch function.
    // -----------------------------------------------------------------------

    use crate::memory::sync::manifest::tests::TestStore;

    fn test_identity() -> NodeIdentity {
        NodeIdentity::generate()
    }

    fn test_store_with_records(records: Vec<crate::memory::store::MemoryRecord>) -> Arc<TestStore> {
        Arc::new(TestStore {
            records: std::sync::Mutex::new(records),
        })
    }

    fn make_test_record(
        id: &str,
        workspace: &str,
        content: &str,
        revision: u64,
    ) -> crate::memory::store::MemoryRecord {
        crate::memory::store::MemoryRecord {
            id: id.into(),
            workspace_id: workspace.into(),
            path: format!("test/{id}"),
            content: content.into(),
            metadata: serde_json::Value::Null,
            embedding: Vec::new(),
            created_at: jiff::Timestamp::now(),
            updated_at: jiff::Timestamp::now(),
            revision,
            primary: true,
            parent_id: None,
            cluster_id: None,
            level: Default::default(),
            relation: None,
            clearance: Default::default(),
            revisions: Vec::new(),
            encrypted_dek: None,
            content_iv: None,
            metadata_iv: None,
            score: 0.0,
            deleted_at: None,
            embedding_status: "ok".into(),
            embedding_attempts: 0,
        }
    }

    #[tokio::test]
    async fn handle_handshake_returns_identity() {
        let identity = test_identity();
        let store = test_store_with_records(vec![]);
        let req = MeshRequest::Handshake {
            body: crate::mesh::protocol::MeshHandshake {
                node_id: crate::mesh::node::NodeId("remote".into()),
                public_key_hex: "dead".into(),
                xavier_version: "0.1.0".into(),
                capabilities: vec![],
                timestamp: 0,
                nonce: "n".into(),
                signature_hex: "s".into(),
                pairing_secret: None,
            },
        };
        let val = handle_request(&identity, &*store, &req).await.unwrap();
        assert_eq!(val["accepted"], true);
        assert_eq!(val["node_id"], identity.node_id.as_str());
    }

    #[tokio::test]
    async fn handle_fetch_manifest_empty_store() {
        let identity = test_identity();
        let store = test_store_with_records(vec![]);
        let req = MeshRequest::FetchManifest {
            node_id: "remote".into(),
            timestamp: "0".into(),
            nonce: "n".into(),
            signature: "s".into(),
        };
        let val = handle_request(&identity, &*store, &req).await.unwrap();
        let chunks = val["chunks"].as_array().unwrap();
        assert!(
            chunks.is_empty(),
            "empty store should produce empty manifest"
        );
        assert_eq!(val["node_id"], identity.node_id.as_str());
    }

    #[tokio::test]
    async fn handle_fetch_manifest_with_records() {
        let identity = test_identity();
        let store = test_store_with_records(vec![make_test_record("r1", "ws1", "hello", 1)]);
        let req = MeshRequest::FetchManifest {
            node_id: "remote".into(),
            timestamp: "0".into(),
            nonce: "n".into(),
            signature: "s".into(),
        };
        let val = handle_request(&identity, &*store, &req).await.unwrap();
        let chunks = val["chunks"].as_array().unwrap();
        assert_eq!(chunks.len(), 1, "one record should produce one chunk ref");
        assert!(!chunks[0]["hash"].as_str().unwrap().is_empty());
    }

    #[tokio::test]
    async fn handle_fetch_chunks_returns_real_data() {
        let identity = test_identity();
        let rec = make_test_record("r2", "ws2", "chunk data", 1);
        let store = test_store_with_records(vec![rec]);

        // Compute the expected hash for the record.
        let records = {
            let lock = store.records.lock().unwrap();
            lock.clone()
        };
        let expected_hash = crate::memory::sync::merge::chunk_hash(&records[0]);

        let req = MeshRequest::FetchChunks {
            request: MeshSyncRequest {
                requesting_node_id: crate::mesh::node::NodeId("remote".into()),
                wanted_hashes: vec![expected_hash.clone()],
                timestamp: 0,
                nonce: "n".into(),
                signature_hex: "s".into(),
            },
        };
        let val = handle_request(&identity, &*store, &req).await.unwrap();
        let map = val.as_object().unwrap();
        assert!(
            map.contains_key(&expected_hash),
            "response must contain the requested hash"
        );
        // The value is serialized MemoryRecord bytes.
        let data = map[&expected_hash].as_array().unwrap();
        assert!(!data.is_empty(), "chunk data must not be empty");
    }

    #[tokio::test]
    async fn handle_fetch_chunks_missing_hash() {
        let identity = test_identity();
        let store = test_store_with_records(vec![]);
        let req = MeshRequest::FetchChunks {
            request: MeshSyncRequest {
                requesting_node_id: crate::mesh::node::NodeId("remote".into()),
                wanted_hashes: vec!["nonexistent_hash".into()],
                timestamp: 0,
                nonce: "n".into(),
                signature_hex: "s".into(),
            },
        };
        let val = handle_request(&identity, &*store, &req).await.unwrap();
        let map = val.as_object().unwrap();
        assert!(
            map.is_empty(),
            "missing hash should produce empty result map"
        );
    }

    #[tokio::test]
    async fn handle_push_chunks_acks_hashes() {
        let identity = test_identity();
        let store = test_store_with_records(vec![]);
        let hashes = vec!["h1".into(), "h2".into()];
        let req = MeshRequest::PushChunks {
            request: MeshSyncRequest {
                requesting_node_id: crate::mesh::node::NodeId("remote".into()),
                wanted_hashes: hashes.clone(),
                timestamp: 0,
                nonce: "n".into(),
                signature_hex: "s".into(),
            },
        };
        let val = handle_request(&identity, &*store, &req).await.unwrap();
        let acked: Vec<String> = serde_json::from_value(val).unwrap();
        assert_eq!(acked, hashes);
    }

    #[tokio::test]
    async fn handle_private_sync_echoes_payload() {
        let identity = test_identity();
        let store = test_store_with_records(vec![]);
        let enc = crate::mesh::private_mesh::EncryptedSessionPayload {
            ciphertext_hex: "aabb".into(),
            nonce_hex: "1122".into(),
            ephemeral_public_key_hex: None,
        };
        let req = MeshRequest::PrivateSync {
            wallet_id: "w1".into(),
            encrypted: enc.clone(),
        };
        let val = handle_request(&identity, &*store, &req).await.unwrap();
        let result: crate::mesh::private_mesh::EncryptedSessionPayload =
            serde_json::from_value(val).unwrap();
        assert_eq!(result.ciphertext_hex, enc.ciphertext_hex);
        assert_eq!(result.nonce_hex, enc.nonce_hex);
    }

    fn deny_all_policy() -> PeerPolicy {
        Some(Arc::new(HashSet::<String>::new()))
    }

    fn fetch_chunks_req(hash: String) -> MeshRequest {
        MeshRequest::FetchChunks {
            request: MeshSyncRequest {
                requesting_node_id: crate::mesh::node::NodeId("remote".into()),
                wanted_hashes: vec![hash],
                timestamp: 0,
                nonce: "n".into(),
                signature_hex: "s".into(),
            },
        }
    }

    #[tokio::test]
    async fn policy_refuses_fetch_manifest() {
        let identity = test_identity();
        let store = test_store_with_records(vec![make_test_record("p1", "ws1", "secret", 1)]);
        let req = MeshRequest::FetchManifest {
            node_id: "remote".into(),
            timestamp: "0".into(),
            nonce: "n".into(),
            signature: "s".into(),
        };
        let val = handle_request_with_policy(&identity, &*store, &req, &deny_all_policy())
            .await
            .unwrap();
        assert_eq!(val["reason"], "unauthorized");
        assert!(val.get("chunks").is_none());
    }

    #[tokio::test]
    async fn policy_refuses_fetch_chunks() {
        let identity = test_identity();
        let rec = make_test_record("p2", "ws1", "secret", 1);
        let hash = crate::memory::sync::merge::chunk_hash(&rec);
        let store = test_store_with_records(vec![rec]);
        let val = handle_request_with_policy(
            &identity,
            &*store,
            &fetch_chunks_req(hash.clone()),
            &deny_all_policy(),
        )
        .await
        .unwrap();
        assert!(val.get(&hash).is_none());
        assert_eq!(val["reason"], "unauthorized");
    }

    #[tokio::test]
    async fn policy_refuses_fetch_chunks_after_rejected_handshake() {
        let identity = test_identity();
        let rec = make_test_record("p3", "ws1", "secret", 1);
        let hash = crate::memory::sync::merge::chunk_hash(&rec);
        let store = test_store_with_records(vec![rec]);
        let policy = deny_all_policy();
        let hs = MeshRequest::Handshake {
            body: crate::mesh::protocol::MeshHandshake {
                node_id: crate::mesh::node::NodeId("remote".into()),
                public_key_hex: "dead".into(),
                xavier_version: "0.1.0".into(),
                capabilities: vec![],
                timestamp: 0,
                nonce: "n".into(),
                signature_hex: "s".into(),
                pairing_secret: None,
            },
        };
        let r = handle_request_with_policy(&identity, &*store, &hs, &policy)
            .await
            .unwrap();
        assert_eq!(r["accepted"], false);
        let val = handle_request_with_policy(
            &identity,
            &*store,
            &fetch_chunks_req(hash.clone()),
            &policy,
        )
        .await
        .unwrap();
        assert!(val.get(&hash).is_none());
    }

    #[tokio::test]
    async fn policy_refuses_unauthenticated_echo_arms() {
        let identity = test_identity();
        let store = test_store_with_records(vec![]);
        let push = MeshRequest::PushChunks {
            request: MeshSyncRequest {
                requesting_node_id: crate::mesh::node::NodeId("remote".into()),
                wanted_hashes: vec!["h".into()],
                timestamp: 0,
                nonce: "n".into(),
                signature_hex: "s".into(),
            },
        };
        let val = handle_request_with_policy(&identity, &*store, &push, &deny_all_policy())
            .await
            .unwrap();
        assert_eq!(val["reason"], "unauthorized");
    }

    #[tokio::test]
    async fn no_policy_refuses_unauthenticated_manifest() {
        let identity = test_identity();
        let store = test_store_with_records(vec![make_test_record("p4", "ws1", "x", 1)]);
        let req = MeshRequest::FetchManifest {
            node_id: "remote".into(),
            timestamp: "0".into(),
            nonce: "n".into(),
            signature: "s".into(),
        };
        let val = handle_request_with_policy(&identity, &*store, &req, &None)
            .await
            .unwrap();
        assert_eq!(val["accepted"], false);
        assert_eq!(val["reason"], "unauthorized");
        assert!(val.get("chunks").is_none());
    }

    // -----------------------------------------------------------------------
    // Sealed memory sync: the receiver decides the destination workspace.
    // -----------------------------------------------------------------------

    use crate::memory::store::InMemoryMemoryStore;
    use crate::mesh::private_mesh::PrivateMemoryDelta;

    /// Builds a sealed `MemorySync` request the way `send_memory_sync` does.
    fn signed_memory_sync(
        sender: &NodeIdentity,
        receiver: &NodeIdentity,
        memories: Vec<PrivateMemoryDelta>,
    ) -> MeshRequest {
        let payload = PrivateSyncPayload {
            memories,
            vectors: Vec::new(),
            snapshots: Vec::new(),
        };
        let recipient: [u8; 32] = receiver.public_key.as_slice().try_into().unwrap();
        let encrypted = encrypt_session_payload(&payload, &recipient).unwrap();
        let nonce = uuid::Uuid::new_v4().to_string();
        let timestamp = jiff::Timestamp::now().as_second();
        let signature = sender.sign(&memory_sync_message(timestamp, &nonce, &encrypted));
        MeshRequest::MemorySync {
            sender_public_key_hex: crate::crypto::hex_encode(&sender.public_key),
            timestamp,
            nonce,
            signature_hex: crate::crypto::hex_encode(signature),
            encrypted,
        }
    }

    fn delta(path: &str, content: &str, metadata: serde_json::Value) -> PrivateMemoryDelta {
        PrivateMemoryDelta {
            path: path.into(),
            content: content.into(),
            metadata,
            created_at: jiff::Timestamp::now().as_second(),
        }
    }

    /// Admits `sender` through the default `HashSet` policy.
    fn sender_policy(sender: &NodeIdentity) -> PeerPolicy {
        let node_id = crate::mesh::node::NodeId::from_public_key_bytes(&sender.public_key);
        Some(Arc::new(HashSet::from([node_id.as_str().to_string()])))
    }

    async fn memory_sync_ack(
        receiver: &NodeIdentity,
        store: &dyn MemoryStore,
        req: &MeshRequest,
        policy: &PeerPolicy,
    ) -> MemorySyncAck {
        let val = handle_request_with_policy(receiver, store, req, policy)
            .await
            .unwrap();
        serde_json::from_value(val).unwrap()
    }

    #[tokio::test]
    async fn memory_sync_rejects_sender_chosen_foreign_workspace() {
        let receiver = test_identity();
        let sender = test_identity();
        let store = InMemoryMemoryStore::default();
        let mut victim = make_test_record("victim-id", "victim", "original", 1);
        victim.path = "notes/a".into();
        victim.updated_at = jiff::Timestamp::from_second(1_577_836_800).unwrap();
        store.put(victim.clone()).await.unwrap();

        let req = signed_memory_sync(
            &sender,
            &receiver,
            vec![delta(
                "notes/a",
                "incoming content",
                serde_json::json!({"workspace_id": "victim"}),
            )],
        );
        let ack = memory_sync_ack(&receiver, &store, &req, &sender_policy(&sender)).await;

        assert!(!ack.accepted);
        assert_eq!(ack.applied, 0);
        let reason = ack.reason.expect("rejection carries a reason");
        assert!(
            !reason.contains("victim") && !reason.contains("notes/a"),
            "reason must not echo workspace or path: {reason}"
        );
        let kept = store
            .get("victim", "notes/a")
            .await
            .unwrap()
            .expect("victim record kept");
        assert_eq!(kept.id, victim.id);
        assert_eq!(kept.content, "original");
        assert_eq!(kept.updated_at, victim.updated_at);
        assert!(store.get("mesh-sync", "notes/a").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn memory_sync_rejects_whole_batch_with_one_foreign_record() {
        let receiver = test_identity();
        let sender = test_identity();
        let store = InMemoryMemoryStore::default();
        let req = signed_memory_sync(
            &sender,
            &receiver,
            vec![
                delta("ok/a", "fine", serde_json::json!({})),
                delta(
                    "notes/b",
                    "foreign",
                    serde_json::json!({"workspace_id": "victim"}),
                ),
            ],
        );
        let ack = memory_sync_ack(&receiver, &store, &req, &sender_policy(&sender)).await;

        assert!(!ack.accepted);
        assert_eq!(ack.applied, 0);
        let reason = ack.reason.expect("rejection carries a reason");
        assert!(reason.contains("1 of 2"), "reason: {reason}");
        assert!(store.get("mesh-sync", "ok/a").await.unwrap().is_none());
        assert!(store.get("victim", "notes/b").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn memory_sync_without_workspace_lands_in_default() {
        let receiver = test_identity();
        let sender = test_identity();
        let store = InMemoryMemoryStore::default();
        let req = signed_memory_sync(
            &sender,
            &receiver,
            vec![
                delta("notes/c", "no workspace key", serde_json::json!({})),
                delta(
                    "notes/d",
                    "null workspace",
                    serde_json::json!({"workspace_id": null}),
                ),
            ],
        );
        let ack = memory_sync_ack(&receiver, &store, &req, &sender_policy(&sender)).await;

        assert!(ack.accepted, "rejected: {:?}", ack.reason);
        assert_eq!(ack.applied, 2);
        let c = store
            .get("mesh-sync", "notes/c")
            .await
            .unwrap()
            .expect("absent workspace lands in default");
        assert_eq!(c.content, "no workspace key");
        let d = store
            .get("mesh-sync", "notes/d")
            .await
            .unwrap()
            .expect("null workspace lands in default");
        assert_eq!(d.content, "null workspace");
    }

    /// Receiver policy that also admits one configured extra workspace.
    struct NotesPolicy {
        sender: String,
    }

    impl SenderPolicy for NotesPolicy {
        fn allows(&self, node_id: &str) -> bool {
            node_id == self.sender
        }

        fn allows_workspace(&self, _node_id: &str, workspace: &str) -> bool {
            matches!(workspace, "mesh-sync" | "notes")
        }
    }

    #[tokio::test]
    async fn memory_sync_receiver_allowed_workspace_applies() {
        let receiver = test_identity();
        let sender = test_identity();
        let store = InMemoryMemoryStore::default();
        let policy: PeerPolicy = Some(Arc::new(NotesPolicy {
            sender: crate::mesh::node::NodeId::from_public_key_bytes(&sender.public_key)
                .as_str()
                .to_string(),
        }));
        let req = signed_memory_sync(
            &sender,
            &receiver,
            vec![delta(
                "notes/d",
                "shared",
                serde_json::json!({"workspace_id": "notes"}),
            )],
        );
        let ack = memory_sync_ack(&receiver, &store, &req, &policy).await;

        assert!(ack.accepted, "rejected: {:?}", ack.reason);
        assert_eq!(ack.applied, 1);
        let applied = store
            .get("notes", "notes/d")
            .await
            .unwrap()
            .expect("applied to the allowed workspace");
        assert_eq!(applied.content, "shared");
    }

    #[tokio::test]
    async fn memory_sync_rejects_empty_or_non_string_workspace() {
        let receiver = test_identity();
        let sender = test_identity();
        let policy = sender_policy(&sender);
        for bad in [serde_json::json!(""), serde_json::json!(42)] {
            let store = InMemoryMemoryStore::default();
            let req = signed_memory_sync(
                &sender,
                &receiver,
                vec![delta(
                    "notes/e",
                    "x",
                    serde_json::json!({"workspace_id": bad.clone()}),
                )],
            );
            let ack = memory_sync_ack(&receiver, &store, &req, &policy).await;

            assert!(!ack.accepted, "workspace_id {bad} must be rejected");
            assert_eq!(ack.applied, 0);
            assert!(store.list("mesh-sync").await.unwrap().is_empty());
            assert!(store.list("").await.unwrap().is_empty());
        }
    }

    fn mesh_record(id: &str, workspace_id: &str) -> crate::memory::store::MemoryRecord {
        crate::memory::store::MemoryRecord {
            id: id.to_string(),
            workspace_id: workspace_id.to_string(),
            path: format!("mesh4149/{id}"),
            content: format!("content {id}"),
            embedding: vec![0.1; 8],
            embedding_status: "completed".to_string(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn mesh_fetch_chunks_finds_hash_across_pages() {
        let identity = test_identity();
        let store = InMemoryMemoryStore::default();
        let ws = "mesh-pages";
        for i in 0..1200 {
            store
                .put(mesh_record(&format!("rec-{i:04}"), ws))
                .await
                .unwrap();
        }
        let last = store.get(ws, "rec-1199").await.unwrap().unwrap();
        let wanted = crate::memory::sync::merge::chunk_hash(&last);

        let req = MeshRequest::FetchChunks {
            request: MeshSyncRequest {
                requesting_node_id: crate::mesh::node::NodeId("remote".into()),
                wanted_hashes: vec![wanted.clone(), "absent-hash".to_string()],
                timestamp: 0,
                nonce: "n".into(),
                signature_hex: "s".into(),
            },
        };
        let val = handle_request(&identity, &store, &req).await.unwrap();
        let map = val.as_object().unwrap();
        assert!(
            map.contains_key(&wanted),
            "record on a later page must be found"
        );
        assert_eq!(map.len(), 1);
    }
}
