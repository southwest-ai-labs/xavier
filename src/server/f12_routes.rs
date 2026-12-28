//! REST routes for F12 preservation features.
//!
//! Exposes the F12 modules (public directory, public RAG, groups, redaction,
//! curation, private mesh, service network) over HTTP under `/v1/f12/*`.
//! These modules are pure libraries; this file adds the HTTP surface.

use crate::adapters::inbound::http::middleware::clearance::resolve_requester_clearance;
use crate::security::auth::Claims;
use crate::security::redaction::{parse_segmented, SegmentedDoc};
use axum::{
    extract::{Extension, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use crate::codebase::snapshot::{discover_swal_repo_roots, SnapshotManager};
use crate::curation::CurationQueue;
use crate::mesh::join::JoinDecision;
use crate::mesh::node::{NodeId, NodeIdentity};
use crate::mesh::pairing::verify_join_decision;
use crate::mesh::pairing_registry::{registry_path_in, PairingSecretRegistry};
use crate::mesh::private_mesh::{
    validate_node_public_key, PrivateMemoryDelta, PrivateMeshRegistry, PrivateSyncError,
    PrivateSyncPayload, WalletNode, MESH_SYNC_DEFAULT_WORKSPACE,
};
use crate::mesh::public_directory::PublicDirectory;
use crate::mesh::public_rag::{search_public, PublicRagResult};
use crate::mesh::service_network::{
    apply_metric_whitelist, node_proof_subject, telemetry_publish_scope, verify_telemetry_publish,
    ServiceKind, ServiceRegistry, TelemetryLimits, TelemetrySample, TELEMETRY_METRIC_WHITELIST,
};
use crate::mesh::visibility::Visibility;
use crate::mesh::wallet_ownership::{
    issue_wallet_challenge, verify_wallet_action, verify_wallet_registration,
    WalletRegistrationProof,
};
use crate::security::auth::Permission;
use crate::security::groups::GroupRegistry;
use crate::sync::transport::SyncTransport;

/// Shared F12 state: data dir paths + in-memory registries (lazy loaded).
#[derive(Clone)]
pub struct F12State {
    pub data_dir: PathBuf,
    pub registry: Arc<Mutex<F12Registries>>,
    /// Transport that delivers private mesh sync payloads to target nodes.
    pub private_sync: Option<Arc<SyncTransport>>,
    /// This node, when the server runs with a node identity.
    pub local_node: Option<LocalNode>,
    /// Persistent offline queue for failed private sync deliveries.
    pub offline_queue: Arc<crate::mesh::p2p::fallback::OfflineQueue>,
    /// Wakes the background offline-queue drain worker when a message is enqueued.
    offline_queue_notify: Arc<tokio::sync::Notify>,
    receiver: tokio::sync::watch::Receiver<ReceiverStatus>,
}

/// Identity of the local node as advertised to same-wallet peers.
#[derive(Debug, Clone, Serialize)]
pub struct LocalNode {
    pub node_id: NodeId,
    pub public_key_hex: String,
}

/// State of the local private sync receiver (Iroh accept loop).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReceiverStatus {
    Disabled,
    Starting,
    /// Accepting sync at `addr`, a JSON-encoded Iroh endpoint address.
    Listening {
        addr: String,
    },
    Failed(String),
}

#[derive(Default)]
pub struct F12Registries {
    pub groups: Option<GroupRegistry>,
    pub directory: Option<PublicDirectory>,
    pub private_mesh: Option<PrivateMeshRegistry>,
    pub curation: Option<CurationQueue>,
    pub service_network: Option<ServiceRegistry>,
    /// Failed loads by registry name, with the file stamp observed at failure
    /// time, so a corrupt file is not re-read on every request.
    load_failures: HashMap<&'static str, LoadFailure>,
}

const GROUPS_REGISTRY: &str = "groups registry";
const PUBLIC_DIRECTORY: &str = "public directory";
const PRIVATE_MESH_REGISTRY: &str = "private mesh registry";
const PAIRING_SECRETS: &str = "pairing secret registry";

/// A registry-backed route could not read its state. A handler answers it as
/// 503 with a JSON body; it never panics. The only fallback in this module is
/// the documented legacy pairing-secret file (`mesh::pairing_registry`), so a
/// missing or corrupt registry never silently answers from another path.
#[derive(Debug, Clone)]
pub struct RegistryUnavailable {
    registry: &'static str,
    path: PathBuf,
    cause: String,
}

impl RegistryUnavailable {
    fn new(registry: &'static str, path: &FsPath, cause: impl std::fmt::Display) -> Self {
        let cause = cause.to_string();
        // Path and cause stay in the log; the response body is generic.
        tracing::error!(
            registry,
            path = %path.display(),
            error = %cause,
            "registry state unavailable"
        );
        Self {
            registry,
            path: path.to_path_buf(),
            cause,
        }
    }

    /// The registry never reached its loaded slot. The `*_locked` helpers answer
    /// `Err` before leaving a slot empty, so this branch is unreachable.
    fn uninitialized(registry: &'static str, path: PathBuf) -> Self {
        Self::new(registry, &path, "state slot not initialized")
    }
}

impl std::fmt::Display for RegistryUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} unavailable ({}): {}",
            self.registry,
            self.path.display(),
            self.cause
        )
    }
}

impl IntoResponse for RegistryUnavailable {
    fn into_response(self) -> axum::response::Response {
        let payload = crate::error::ErrorResponse {
            status: "error".to_string(),
            code: "SERVICE_UNAVAILABLE".to_string(),
            message: format!("{} unavailable", self.registry),
            error: Some(format!("{} unavailable", self.registry)),
            details: None,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64,
        };
        (StatusCode::SERVICE_UNAVAILABLE, Json(payload)).into_response()
    }
}

/// A cached load failure and the file metadata seen when it happened.
struct LoadFailure {
    error: RegistryUnavailable,
    stamp: Option<FileStamp>,
    failed_at: std::time::Instant,
}

/// How long a cached failure is trusted even when the file stamp did not move.
/// Some failures never touch the file (a missing file that cannot be created
/// because the disk is full, or a permission error fixed with `chmod`, which
/// only changes ctime), so a pure stamp comparison would keep answering 503
/// until the process restarts.
#[cfg(not(test))]
const LOAD_FAILURE_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(30);
/// Same policy, short enough to assert in a test.
#[cfg(test)]
const LOAD_FAILURE_RETRY_AFTER: std::time::Duration = std::time::Duration::from_millis(50);

/// Cheap file identity: length plus modification time.
#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
}

impl FileStamp {
    fn of(path: &FsPath) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
}

/// Loads the state at `path` with one read unless the same file already failed.
/// A cached failure is re-validated with a single `stat` and retried only when
/// the file changed (length or mtime), which is how an operator repairs a
/// corrupt file without a restart.
fn load_state<T>(
    failures: &mut HashMap<&'static str, LoadFailure>,
    registry: &'static str,
    path: &FsPath,
    load: impl FnOnce(&FsPath) -> anyhow::Result<T>,
) -> Result<T, RegistryUnavailable> {
    let stamp = FileStamp::of(path);
    if let Some(failure) = failures.get(registry) {
        let retry_due = failure.failed_at.elapsed() >= LOAD_FAILURE_RETRY_AFTER;
        if failure.stamp == stamp && !retry_due {
            return Err(failure.error.clone());
        }
    }
    match load(path) {
        Ok(state) => {
            if failures.remove(registry).is_some() {
                tracing::info!(registry, path = %path.display(), "registry state recovered");
            }
            Ok(state)
        }
        Err(e) => {
            // `{e:#}` keeps the anyhow chain: the outer message alone drops the
            // parse position that makes a corrupt file diagnosable.
            let error = RegistryUnavailable::new(registry, path, format!("{e:#}"));
            failures.insert(
                registry,
                LoadFailure {
                    error: error.clone(),
                    stamp,
                    failed_at: std::time::Instant::now(),
                },
            );
            Err(error)
        }
    }
}

impl F12State {
    pub fn new(data_dir: PathBuf) -> Self {
        let queue_dir = data_dir.join("mesh");
        let _ = std::fs::create_dir_all(&queue_dir);
        let offline_queue = Arc::new(
            crate::mesh::p2p::fallback::OfflineQueue::new(
                &queue_dir.join("offline_queue.db"),
                crate::mesh::p2p::fallback::OfflineQueueConfig::default(),
            )
            .unwrap_or_else(|_| {
                crate::mesh::p2p::fallback::OfflineQueue::new_memory(
                    crate::mesh::p2p::fallback::OfflineQueueConfig::default(),
                )
                .expect("in-memory offline queue")
            }),
        );
        Self {
            data_dir,
            registry: Arc::new(Mutex::new(F12Registries::default())),
            private_sync: None,
            local_node: None,
            offline_queue,
            offline_queue_notify: Arc::new(tokio::sync::Notify::new()),
            receiver: tokio::sync::watch::channel(ReceiverStatus::Disabled).1,
        }
    }

    /// State as `xavier serve` builds it.
    ///
    /// With the `mesh` feature and an identity, one Iroh endpoint backed by
    /// `store` sends private sync and also runs the receiver, which accepts sync
    /// only from nodes registered under the same wallet as this node. Without
    /// them, sync answers 503.
    ///
    /// The production router passes
    /// `f12_data_dir_for(&state.workspace_dir)` as `data_dir` — the helper the
    /// CLI `mesh pairing-code` command and the HTTP mint endpoint write through —
    /// so the daemon always reads the pairing registry a mint wrote (#4237).
    pub fn for_server(
        data_dir: PathBuf,
        identity: Option<Arc<NodeIdentity>>,
        store: Arc<dyn crate::memory::store::MemoryStore>,
    ) -> Self {
        let state = Self::new(data_dir);
        match identity {
            Some(identity) => start_private_sync(state, identity, store),
            None => state,
        }
    }

    /// Waits until the receiver has started (or failed) and returns its status.
    pub async fn private_sync_receiver(&self) -> ReceiverStatus {
        let mut rx = self.receiver.clone();
        let status = rx
            .wait_for(|s| *s != ReceiverStatus::Starting)
            .await
            .map(|s| s.clone());
        status.unwrap_or_else(|_| rx.borrow().clone())
    }

    fn receiver_addr(&self) -> Option<String> {
        match &*self.receiver.borrow() {
            ReceiverStatus::Listening { addr } => Some(addr.clone()),
            _ => None,
        }
    }

    /// Sets the transport used to deliver private mesh sync to target nodes.
    pub fn with_private_sync_transport(mut self, transport: Arc<SyncTransport>) -> Self {
        self.private_sync = Some(transport);
        self
    }

    fn groups_mut(
        &self,
    ) -> Result<parking_lot::MutexGuard<'_, F12Registries>, RegistryUnavailable> {
        groups_locked(&self.registry, &self.data_dir)
    }

    fn directory_mut(
        &self,
    ) -> Result<parking_lot::MutexGuard<'_, F12Registries>, RegistryUnavailable> {
        directory_locked(&self.registry, &self.data_dir)
    }

    fn private_mesh_mut(
        &self,
    ) -> Result<parking_lot::MutexGuard<'_, F12Registries>, RegistryUnavailable> {
        private_mesh_locked(&self.registry, &self.data_dir)
    }

    fn curation_mut(&self) -> parking_lot::MutexGuard<'_, F12Registries> {
        curation_locked(&self.registry, &self.data_dir)
    }

    fn service_network_mut(&self) -> parking_lot::MutexGuard<'_, F12Registries> {
        service_network_locked(&self.registry, &self.data_dir)
    }

    /// Runs `f` with the groups registry, loading it on first use. A load
    /// failure is answered as 503, never as a panic.
    fn with_groups<R>(
        &self,
        f: impl FnOnce(&mut GroupRegistry) -> R,
    ) -> Result<R, RegistryUnavailable> {
        let mut reg = self.groups_mut()?;
        match reg.groups.as_mut() {
            Some(groups) => Ok(f(groups)),
            None => Err(RegistryUnavailable::uninitialized(
                GROUPS_REGISTRY,
                self.data_dir.join("security/groups.json"),
            )),
        }
    }

    /// Runs `f` with the public directory, loading it on first use.
    fn with_directory<R>(
        &self,
        f: impl FnOnce(&mut PublicDirectory) -> R,
    ) -> Result<R, RegistryUnavailable> {
        let mut reg = self.directory_mut()?;
        match reg.directory.as_mut() {
            Some(directory) => Ok(f(directory)),
            None => Err(RegistryUnavailable::uninitialized(
                PUBLIC_DIRECTORY,
                self.data_dir.join("mesh/public-directory.json"),
            )),
        }
    }

    /// Runs `f` with the private mesh registry, loading it on first use.
    fn with_private_mesh<R>(
        &self,
        f: impl FnOnce(&mut PrivateMeshRegistry) -> R,
    ) -> Result<R, RegistryUnavailable> {
        let mut reg = self.private_mesh_mut()?;
        match reg.private_mesh.as_mut() {
            Some(mesh) => Ok(f(mesh)),
            None => Err(RegistryUnavailable::uninitialized(
                PRIVATE_MESH_REGISTRY,
                self.data_dir.join("mesh/private-mesh.json"),
            )),
        }
    }

    /// Runs `f` with the curation queue, created on first use (infallible).
    fn with_curation<R>(
        &self,
        f: impl FnOnce(&mut CurationQueue) -> R,
    ) -> Result<R, RegistryUnavailable> {
        let mut reg = self.curation_mut();
        match reg.curation.as_mut() {
            Some(queue) => Ok(f(queue)),
            None => Err(RegistryUnavailable::uninitialized(
                "curation queue",
                self.data_dir.join("curation/queue.json"),
            )),
        }
    }

    /// Runs `f` with the service network registry (infallible: a telemetry store
    /// that cannot open degrades to in-memory samples).
    fn with_service_network<R>(
        &self,
        f: impl FnOnce(&mut ServiceRegistry) -> R,
    ) -> Result<R, RegistryUnavailable> {
        let mut reg = self.service_network_mut();
        match reg.service_network.as_mut() {
            Some(network) => Ok(f(network)),
            None => Err(RegistryUnavailable::uninitialized(
                "service network registry",
                self.data_dir.join("mesh/service-telemetry.db"),
            )),
        }
    }

    /// Reads the canonical `<data_dir>/mesh/pairing-secrets.json` for the current
    /// request: secrets are minted and consumed at runtime, so the registry is
    /// not cached in memory. The path comes from the same helper minting uses
    /// (#4237), so a minted secret is always redeemable here; while the canonical
    /// file is absent the loader also consults the legacy config-dir file once
    /// per load (see `pairing_registry::load_with_legacy`). A failing load is
    /// cached by file stamp, so a broken file is not re-read on every request.
    fn pairing_secrets(&self) -> Result<PairingSecretRegistry, RegistryUnavailable> {
        let path = registry_path_in(&self.data_dir);
        let mut reg = self.registry.lock();
        load_state(&mut reg.load_failures, PAIRING_SECRETS, &path, |p| {
            PairingSecretRegistry::load_at_registry_path(p.to_path_buf())
        })
    }
}

fn groups_locked<'a>(
    registry: &'a Mutex<F12Registries>,
    data_dir: &FsPath,
) -> Result<parking_lot::MutexGuard<'a, F12Registries>, RegistryUnavailable> {
    let path = data_dir.join("security/groups.json");
    let mut reg = registry.lock();
    if reg.groups.is_none() {
        let groups = load_state(&mut reg.load_failures, GROUPS_REGISTRY, &path, |p| {
            GroupRegistry::load_from(p)
        })?;
        reg.groups = Some(groups);
    }
    Ok(reg)
}

fn directory_locked<'a>(
    registry: &'a Mutex<F12Registries>,
    data_dir: &FsPath,
) -> Result<parking_lot::MutexGuard<'a, F12Registries>, RegistryUnavailable> {
    let path = data_dir.join("mesh/public-directory.json");
    let mut reg = registry.lock();
    if reg.directory.is_none() {
        let directory = load_state(&mut reg.load_failures, PUBLIC_DIRECTORY, &path, |p| {
            PublicDirectory::load_from(p.to_path_buf())
        })?;
        reg.directory = Some(directory);
    }
    Ok(reg)
}

fn curation_locked<'a>(
    registry: &'a Mutex<F12Registries>,
    data_dir: &FsPath,
) -> parking_lot::MutexGuard<'a, F12Registries> {
    let mut reg = registry.lock();
    if reg.curation.is_none() {
        reg.curation = Some(CurationQueue::new_with_path(
            data_dir.join("curation/queue.json"),
        ));
    }
    reg
}

fn service_network_locked<'a>(
    registry: &'a Mutex<F12Registries>,
    data_dir: &FsPath,
) -> parking_lot::MutexGuard<'a, F12Registries> {
    let mut reg = registry.lock();
    if reg.service_network.is_none() {
        let path = data_dir.join("mesh/service-telemetry.db");
        reg.service_network = Some(
            ServiceRegistry::open_with_telemetry_store(&path, TelemetryLimits::default())
                .unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "service telemetry store unavailable");
                    ServiceRegistry::with_telemetry_limits(TelemetryLimits::default())
                }),
        );
    }
    reg
}

fn private_mesh_locked<'a>(
    registry: &'a Mutex<F12Registries>,
    data_dir: &FsPath,
) -> Result<parking_lot::MutexGuard<'a, F12Registries>, RegistryUnavailable> {
    let path = data_dir.join("mesh/private-mesh.json");
    let mut reg = registry.lock();
    if reg.private_mesh.is_none() {
        let mesh = load_state(&mut reg.load_failures, PRIVATE_MESH_REGISTRY, &path, |p| {
            PrivateMeshRegistry::load_or_create(p.to_path_buf())
        })?;
        reg.private_mesh = Some(mesh);
    }
    Ok(reg)
}

/// Accepts a sender only when both it and the local node are registered under
/// the same wallet in the private mesh registry. Read on every request, so
/// registrations take effect without a restart.
pub struct SameWalletSenderPolicy {
    registry: Arc<Mutex<F12Registries>>,
    data_dir: PathBuf,
    local_node: NodeId,
    allowed_workspaces: BTreeSet<String>,
}

impl SameWalletSenderPolicy {
    pub fn allows_sender(&self, sender: &str) -> bool {
        // A registry that cannot be read denies every sender: the alternative is
        // accepting private sync for an unknown wallet.
        let reg = match private_mesh_locked(&self.registry, &self.data_dir) {
            Ok(reg) => reg,
            Err(e) => {
                tracing::warn!(error = %e, "private mesh registry unavailable: denying sender");
                return false;
            }
        };
        let Some(mesh) = reg.private_mesh.as_ref() else {
            return false;
        };
        let wallet_of = |id: &str| {
            mesh.all_nodes()
                .iter()
                .find(|n| n.node_id.as_str() == id)
                .map(|n| n.wallet_id.clone())
        };
        if let (Some(local), Some(remote)) =
            (wallet_of(self.local_node.as_str()), wallet_of(sender))
        {
            if crate::mesh::private_mesh::is_same_wallet(&local, &remote) {
                return true;
            }
        }
        // Cross-owner federation: allow if an active CrossGrant authorizes `sender`.
        mesh.all_networks().iter().any(|net| {
            net.acl
                .has_permission(sender, "*", &crate::enterprise::rbac::Permission::Write)
                || net.acl.grants.iter().any(|g| {
                    g.target_node == sender
                        && g.is_active()
                        && matches!(
                            g.permission,
                            crate::enterprise::rbac::Permission::Write
                                | crate::enterprise::rbac::Permission::Manage
                        )
                })
        })
    }

    /// Whether sealed sync may write into `workspace` on this receiver.
    pub fn allows_workspace_for(&self, workspace: &str) -> bool {
        self.allowed_workspaces.contains(workspace)
    }
}

#[cfg(feature = "mesh")]
impl crate::mesh::iroh_transport::SenderPolicy for SameWalletSenderPolicy {
    fn allows(&self, node_id: &str) -> bool {
        self.allows_sender(node_id)
    }

    fn allows_workspace(&self, _node_id: &str, workspace: &str) -> bool {
        self.allows_workspace_for(workspace)
    }

    fn clearance_for(&self, node_id: &str) -> crate::security::clearance::ClearanceLevel {
        if let Ok(acl) = crate::mesh::acl::MeshAcl::load() {
            if let Some(entry) = acl.get_entry(&NodeId(node_id.to_string())) {
                return entry.clearance;
            }
        }
        let reg = match private_mesh_locked(&self.registry, &self.data_dir) {
            Ok(reg) => reg,
            Err(e) => {
                tracing::warn!(error = %e, "private mesh registry unavailable: unclassified");
                return crate::security::clearance::ClearanceLevel::Unclassified;
            }
        };
        if let Some(mesh) = reg.private_mesh.as_ref() {
            let wallet_of = |id: &str| {
                mesh.all_nodes()
                    .iter()
                    .find(|n| n.node_id.as_str() == id)
                    .map(|n| n.wallet_id.clone())
            };
            if let (Some(local), Some(remote)) =
                (wallet_of(self.local_node.as_str()), wallet_of(node_id))
            {
                if crate::mesh::private_mesh::is_same_wallet(&local, &remote) {
                    return crate::security::clearance::ClearanceLevel::Internal;
                }
            }
        }
        crate::security::clearance::ClearanceLevel::Unclassified
    }
}

/// Workspaces sealed sync may write into: the default plus the comma-separated
/// `XAVIER_MESH_SYNC_WORKSPACES` extras. Blank entries are dropped.
pub fn parse_mesh_sync_workspaces(raw: Option<&str>) -> BTreeSet<String> {
    let mut workspaces = BTreeSet::from([MESH_SYNC_DEFAULT_WORKSPACE.to_string()]);
    if let Some(raw) = raw {
        workspaces.extend(
            raw.split(',')
                .map(str::trim)
                .filter(|w| !w.is_empty())
                .map(str::to_string),
        );
    }
    workspaces
}

/// Whether the mesh endpoint binds to localhost only (no relays or discovery).
#[cfg(feature = "mesh")]
fn mesh_localhost_only() -> bool {
    std::env::var("XAVIER_MESH_LOCALHOST_ONLY")
        .map(|v| matches!(v.trim(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

#[cfg(feature = "mesh")]
fn start_private_sync(
    mut state: F12State,
    identity: Arc<NodeIdentity>,
    store: Arc<dyn crate::memory::store::MemoryStore>,
) -> F12State {
    use crate::mesh::iroh_transport::IrohTransport;

    let local_node = identity.node_id.clone();
    state.local_node = Some(LocalNode {
        node_id: local_node.clone(),
        public_key_hex: crate::crypto::hex_encode(&identity.public_key),
    });
    let policy = Arc::new(SameWalletSenderPolicy {
        registry: state.registry.clone(),
        data_dir: state.data_dir.clone(),
        local_node: local_node.clone(),
        allowed_workspaces: parse_mesh_sync_workspaces(
            std::env::var("XAVIER_MESH_SYNC_WORKSPACES").ok().as_deref(),
        ),
    });
    let mut iroh = IrohTransport::new(identity, store).with_sender_policy(policy);
    if mesh_localhost_only() {
        iroh = iroh.localhost_only();
    }
    let transport = Arc::new(SyncTransport::P2pIroh(iroh));
    state.private_sync = Some(transport.clone());

    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        tracing::warn!("no async runtime: private sync receiver not started");
        state.receiver =
            tokio::sync::watch::channel(ReceiverStatus::Failed("no async runtime".into())).1;
        return state;
    };
    let (tx, rx) = tokio::sync::watch::channel(ReceiverStatus::Starting);
    state.receiver = rx;
    let registry = state.registry.clone();
    let data_dir = state.data_dir.clone();
    let registry_drain = registry.clone();
    let data_dir_drain = data_dir.clone();
    let offline_queue = state.offline_queue.clone();
    let offline_queue_notify = state.offline_queue_notify.clone();
    let drain_transport = transport.clone();
    runtime.spawn(async move {
        run_offline_queue_drain(
            offline_queue,
            offline_queue_notify,
            registry_drain,
            data_dir_drain,
            drain_transport,
            #[cfg(test)]
            None,
        )
        .await;
    });
    runtime.spawn(async move {
        let SyncTransport::P2pIroh(iroh) = &*transport else {
            return;
        };
        let status = match iroh.direct_addr().await {
            Ok(addr) => {
                // Detached: the accept loop lives as long as the endpoint.
                drop(iroh.spawn_accept_loop().await);
                let addr = serde_json::to_string(&addr).unwrap_or_default();
                advertise_receiver_addr(registry.clone(), &data_dir, &local_node, &addr).await;
                tracing::info!(node = %local_node.as_str(), "private sync receiver listening");
                ReceiverStatus::Listening { addr }
            }
            Err(e) => {
                tracing::warn!(error = %e, "private sync receiver failed to start");
                ReceiverStatus::Failed(e.to_string())
            }
        };
        let _ = tx.send(status);
    });
    state
}

#[cfg(not(feature = "mesh"))]
fn start_private_sync(
    state: F12State,
    _identity: Arc<NodeIdentity>,
    _store: Arc<dyn crate::memory::store::MemoryStore>,
) -> F12State {
    state
}

#[cfg_attr(not(feature = "mesh"), allow(dead_code))]
const OFFLINE_QUEUE_BATCH_SIZE: usize = 16;

#[cfg_attr(not(feature = "mesh"), allow(dead_code))]
const OFFLINE_QUEUE_CLEANUP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

#[cfg_attr(not(feature = "mesh"), allow(dead_code))]
const OFFLINE_QUEUE_MIN_RETRY_WAIT: std::time::Duration = std::time::Duration::from_millis(200);

/// Looks up the latest non-empty `iroh_addr` for `peer_node_id` on the blocking pool.
#[cfg_attr(not(feature = "mesh"), allow(dead_code))]
fn resolve_peer_iroh_addr_blocking(
    registry: &Mutex<F12Registries>,
    data_dir: &FsPath,
    peer_node_id: &NodeId,
) -> Option<String> {
    match private_mesh_locked(registry, data_dir) {
        Ok(reg) => reg
            .private_mesh
            .as_ref()
            .and_then(|mesh| mesh.all_nodes().iter().find(|n| n.node_id == *peer_node_id))
            .map(|latest| latest.iroh_addr.clone())
            .filter(|addr| !addr.trim().is_empty()),
        Err(e) => {
            tracing::warn!(error = %e, "offline queue: private mesh registry unavailable");
            None
        }
    }
}

/// Event-driven offline queue drain worker.
///
/// Parks on `notify.notified()` with zero SQLite queries when the queue is empty,
/// sleeps until `next_due_at` when messages are in exponential backoff, and runs
/// all SQLite and registry operations on Tokio's blocking pool.
#[cfg_attr(not(feature = "mesh"), allow(dead_code))]
async fn run_offline_queue_drain(
    offline_queue: Arc<crate::mesh::p2p::fallback::OfflineQueue>,
    notify: Arc<tokio::sync::Notify>,
    registry: Arc<Mutex<F12Registries>>,
    data_dir: PathBuf,
    transport: Arc<SyncTransport>,
    #[cfg(test)] on_poll: Option<Arc<std::sync::atomic::AtomicUsize>>,
) {
    let mut last_cleanup: Option<tokio::time::Instant> = None;

    loop {
        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        let should_cleanup =
            last_cleanup.is_none_or(|t| t.elapsed() >= OFFLINE_QUEUE_CLEANUP_INTERVAL);
        if should_cleanup {
            last_cleanup = Some(tokio::time::Instant::now());
        }

        let queue_for_step = offline_queue.clone();
        #[cfg(test)]
        let on_poll_step = on_poll.clone();
        let step = tokio::task::spawn_blocking(move || {
            if should_cleanup {
                let _ = queue_for_step.cleanup_expired();
                let _ = queue_for_step.cleanup_exhausted();
            }
            #[cfg(test)]
            if let Some(counter) = &on_poll_step {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            let pending = queue_for_step.dequeue_retryable(OFFLINE_QUEUE_BATCH_SIZE)?;
            let next_due = if pending.is_empty() {
                queue_for_step.next_due_at()?
            } else {
                None
            };
            Ok::<_, crate::mesh::p2p::fallback::FallbackError>((pending, next_due))
        })
        .await;

        let (pending, mut next_due) = match step {
            Ok(Ok(res)) => res,
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "offline queue drain query failed");
                tokio::select! {
                    _ = &mut notified => {}
                    _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
                }
                continue;
            }
            Err(e) => {
                tracing::warn!(error = %e, "offline queue drain blocking task failed");
                tokio::select! {
                    _ = &mut notified => {}
                    _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
                }
                continue;
            }
        };

        let batch_len = pending.len();
        for msg in pending {
            #[derive(Deserialize)]
            struct QueuedSync {
                peer: crate::mesh::peer::PeerInfo,
                recipient_public_key: Vec<u8>,
                payload: PrivateSyncPayload,
            }
            let Ok(mut item) = serde_json::from_slice::<QueuedSync>(&msg.payload) else {
                let queue_for_mark = offline_queue.clone();
                let msg_id = msg.id.clone();
                let _ = tokio::task::spawn_blocking(move || queue_for_mark.mark_delivered(&msg_id))
                    .await;
                continue;
            };
            // Refresh peer's iroh_addr from registry in case the peer restarted on a new port.
            let registry_for_lookup = registry.clone();
            let data_dir_for_lookup = data_dir.clone();
            let peer_node_id = item.peer.node_id.clone();
            if let Ok(Some(latest_addr)) = tokio::task::spawn_blocking(move || {
                resolve_peer_iroh_addr_blocking(
                    &registry_for_lookup,
                    &data_dir_for_lookup,
                    &peer_node_id,
                )
            })
            .await
            {
                item.peer.iroh_addr = Some(latest_addr);
            }
            let queue_for_mark = offline_queue.clone();
            let msg_id = msg.id.clone();
            match transport
                .send_private_sync(&item.peer, &item.recipient_public_key, &item.payload)
                .await
            {
                Ok(ack) if ack.accepted => {
                    let _ =
                        tokio::task::spawn_blocking(move || queue_for_mark.mark_delivered(&msg_id))
                            .await;
                }
                _ => {
                    let _ = tokio::task::spawn_blocking(move || {
                        queue_for_mark.mark_retry_failed(&msg_id)
                    })
                    .await;
                }
            }
        }

        if batch_len == OFFLINE_QUEUE_BATCH_SIZE {
            continue;
        }

        if batch_len > 0 {
            let queue_for_due = offline_queue.clone();
            next_due = tokio::task::spawn_blocking(move || queue_for_due.next_due_at())
                .await
                .ok()
                .and_then(|res| res.ok())
                .flatten();
        }

        match next_due {
            None => {
                notified.await;
            }
            Some(due_epoch_secs) => {
                let now_secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let wait = if due_epoch_secs > now_secs {
                    std::time::Duration::from_secs(due_epoch_secs - now_secs)
                } else {
                    OFFLINE_QUEUE_MIN_RETRY_WAIT
                };
                let deadline = tokio::time::Instant::now() + wait;
                tokio::select! {
                    _ = &mut notified => {}
                    _ = tokio::time::sleep_until(deadline) => {}
                }
            }
        }
    }
}

/// Records the receiver address on the local node's registry entry, if any, so
/// the node list a peer reads points at the live endpoint. The registry lock
/// and its synchronous `save()` run on the blocking pool (#4145 Tier 2), never
/// on the async receiver task.
#[cfg_attr(not(feature = "mesh"), allow(dead_code))]
async fn advertise_receiver_addr(
    registry: Arc<Mutex<F12Registries>>,
    data_dir: &FsPath,
    local_node: &NodeId,
    addr: &str,
) {
    let data_dir = data_dir.to_path_buf();
    let local_node = local_node.clone();
    let addr = addr.to_string();
    if let Err(join_error) = tokio::task::spawn_blocking(move || {
        advertise_receiver_addr_blocking(&registry, &data_dir, &local_node, &addr)
    })
    .await
    {
        tracing::warn!(error = %join_error, "could not persist private sync receiver address");
    }
}

#[cfg_attr(not(feature = "mesh"), allow(dead_code))]
fn advertise_receiver_addr_blocking(
    registry: &Mutex<F12Registries>,
    data_dir: &FsPath,
    local_node: &NodeId,
    addr: &str,
) {
    let mut reg = match private_mesh_locked(registry, data_dir) {
        Ok(reg) => reg,
        Err(e) => {
            tracing::warn!(error = %e, "could not advertise the private sync receiver address");
            return;
        }
    };
    let Some(mesh) = reg.private_mesh.as_mut() else {
        return;
    };
    if mesh.set_node_addr(local_node, addr) {
        if let Err(e) = mesh.save() {
            tracing::warn!(error = %e, "could not persist private sync receiver address");
        }
    }
}

// ---------- request/response types ----------

#[derive(Debug, Deserialize)]
pub struct RAGRequest {
    pub query: String,
    pub repo: Option<String>,
    pub limit: Option<u8>,
}

#[derive(Debug, Serialize)]
pub struct RAGResponse {
    pub results: Vec<PublicRagResult>,
}

#[derive(Debug, Deserialize)]
pub struct CreateGroupRequest {
    pub id: String,
    pub name: String,
    /// Nivel que el grupo otorga a sus miembros con permiso de lectura (F3.1).
    /// Sin nivel ⇒ `default_clearance()` (no eleva a nadie).
    #[serde(default)]
    pub clearance: Option<crate::security::clearance::ClearanceLevel>,
}

#[derive(Debug, Deserialize)]
pub struct JoinGroupRequest {
    pub group_id: String,
    pub member_id: String,
}

#[derive(Debug, Deserialize)]
pub struct RegisterNodeRequest {
    pub node_id: String,
    pub name: String,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct RegisterWalletNodeRequest {
    pub node_id: String,
    pub wallet_id: String,
    pub name: String,
    pub iroh_addr: Option<String>,
    /// Hex Ed25519 public key of the node; its NodeID must equal `node_id`.
    /// Private sync payloads are sealed to this key.
    #[serde(default)]
    pub public_key_hex: Option<String>,
    /// Signed challenge response proving ownership of `wallet_id`.
    pub proof: WalletRegistrationProof,
}

#[derive(Debug, Deserialize)]
pub struct RedactRequest {
    pub text: String,
}

#[derive(Debug, Deserialize)]
pub struct SubmitCurationRequest {
    pub content_ref: String,
    pub proposed_clearance: String,
    pub source: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ApproveCurationRequest {
    pub id: String,
    pub curator: String,
    pub classification: Option<String>,
    pub clearance: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ApproveReviewRequest {
    pub curator: String,
    pub classification: Option<String>,
    pub clearance: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RejectReviewRequest {
    pub curator: String,
    pub reason: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateSnapshotRequest {
    pub repo: String,
    pub repo_root: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PublishTelemetryRequest {
    pub node_id: String,
    pub kind: Option<ServiceKind>,
    pub payload: String,
    pub ts: Option<i64>,
    /// Node proof: a challenge for the node key, signed for action
    /// "telemetry-publish" and scope `telemetry_publish_scope(..)` of this request.
    pub proof: Option<WalletRegistrationProof>,
}

#[derive(Debug, Deserialize)]
pub struct PrivateSyncApiRequest {
    pub wallet_id: String,
    pub target_node: String,
    pub source_node: Option<String>,
    pub memories: Option<Vec<PrivateMemoryDelta>>,
    #[serde(default)]
    pub vectors: Option<Vec<crate::mesh::private_mesh::PrivateVectorDelta>>,
    pub snapshots: Option<Vec<String>>,
    /// Signed challenge response proving ownership of `wallet_id` for this target.
    pub proof: Option<WalletRegistrationProof>,
}

#[derive(Debug, Serialize)]
pub struct PrivateSyncApiResponse {
    pub status: String,
    pub synced_memories: usize,
    pub synced_snapshots: usize,
    pub target_node: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateNetworkRequest {
    pub id: String,
    pub name: String,
    pub owner_node: String,
}

#[derive(Debug, Deserialize)]
pub struct AddMemberRequest {
    pub node_id: String,
}

#[derive(Debug, Deserialize)]
pub struct JoinNetworkRequest {
    pub node_id: String,
    pub pairing_secret: String,
    pub visibility: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateGrantRequest {
    pub resource_id: String,
    pub target_node: String,
    pub permission: String,
    pub expires_at: Option<String>,
}

// ---------- handlers ----------

/// Unwraps a registry access, answering 503 with a JSON body when the state
/// could not be loaded. Only valid in handlers that return `Response`.
macro_rules! registry {
    ($access:expr) => {
        match $access {
            Ok(value) => value,
            Err(e) => return e.into_response(),
        }
    };
}

/// Runs a registry mutation (including its synchronous `save()`) on Tokio's
/// blocking pool instead of an async worker (#4145 Tier 2). The cloned state
/// owns the registry lock inside the blocking closure, so no synchronous lock
/// is ever held across an `.await` here. A `RegistryUnavailable` keeps its 503
/// response; a `JoinError` is logged and answered 500 rather than panicking.
async fn persist_offloaded<T>(
    state: F12State,
    operation: &'static str,
    work: impl FnOnce(&F12State) -> Result<T, RegistryUnavailable> + Send + 'static,
) -> Result<T, Box<Response>>
where
    T: Send + 'static,
{
    match tokio::task::spawn_blocking(move || work(&state)).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(unavailable)) => Err(Box::new(unavailable.into_response())),
        Err(join_error) => {
            tracing::error!(operation, error = %join_error, "registry persistence task failed");
            Err(Box::new(
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "registry persistence failed",
                )
                    .into_response(),
            ))
        }
    }
}

pub async fn rag_search(
    State(_state): State<F12State>,
    Json(req): Json<RAGRequest>,
) -> impl IntoResponse {
    if req.query.trim().is_empty() {
        return Json(RAGResponse {
            results: Vec::new(),
        })
        .into_response();
    }
    let limit = req.limit.unwrap_or(5).min(50);
    let results = search_public(&req.query, req.repo.as_deref(), limit);
    Json(RAGResponse { results }).into_response()
}

pub async fn list_groups(State(state): State<F12State>) -> impl IntoResponse {
    // GroupRegistry has no public getter for all groups; expose via the
    // persisted JSON file for the listing.
    let path = state.data_dir.join("security/groups.json");
    match std::fs::read_to_string(&path) {
        Ok(content) => {
            let v: serde_json::Value =
                serde_json::from_str(&content).unwrap_or(serde_json::json!({ "groups": [] }));
            Json(v).into_response()
        }
        Err(_) => Json(serde_json::json!({ "groups": [] })).into_response(),
    }
}

pub async fn create_group(
    State(state): State<F12State>,
    Json(req): Json<CreateGroupRequest>,
) -> Response {
    let (status, body) = match persist_offloaded(state.clone(), "create group", move |state| {
        state.with_groups(move |groups| {
            let group = crate::security::groups::InfoGroup {
                id: req.id,
                name: req.name,
                members: Vec::new(),
                acl: crate::security::groups::GroupAcl {
                    read: true,
                    write: false,
                    audit: false,
                },
                // F3.1: sin nivel explícito el grupo no eleva a nadie por encima del default.
                clearance: req
                    .clearance
                    .unwrap_or_else(crate::security::clearance::default_clearance),
            };
            match groups.create(group) {
                Ok(_) => {
                    let _ = groups.save();
                    (StatusCode::CREATED, "group created".to_string())
                }
                Err(e) => (StatusCode::CONFLICT, e.to_string()),
            }
        })
    })
    .await
    {
        Ok(value) => value,
        Err(response) => return *response,
    };
    (status, body).into_response()
}

pub async fn list_directory(State(state): State<F12State>) -> Response {
    registry!(state.with_directory(|dir| Json(dir.list_nodes()).into_response()))
}

pub async fn register_node(
    State(state): State<F12State>,
    Json(req): Json<RegisterNodeRequest>,
) -> Response {
    let (status, body) = match persist_offloaded(state.clone(), "register node", move |state| {
        state.with_directory(move |dir| {
            let entry = crate::mesh::public_directory::PublicNodeEntry {
                node_id: crate::mesh::node::NodeId(req.node_id),
                name: req.name,
                capabilities: req.capabilities,
                iroh_addr: None,
                last_heartbeat: jiff::Timestamp::now().as_millisecond() as u64,
                tree: crate::mesh::public_directory::InfoTree {
                    repos: std::collections::HashMap::new(),
                    memorias: crate::mesh::public_directory::MemoriaInfo {
                        count: 0,
                        kinds: Vec::new(),
                    },
                    skills: crate::mesh::public_directory::SkillInfo { count: 0 },
                },
            };
            match dir.register_node(entry) {
                Ok(_) => {
                    let _ = dir.save();
                    (StatusCode::CREATED, "node registered".to_string())
                }
                Err(e) => (StatusCode::CONFLICT, e.to_string()),
            }
        })
    })
    .await
    {
        Ok(value) => value,
        Err(response) => return *response,
    };
    (status, body).into_response()
}

/// Issues a one-shot challenge that the wallet key must sign before a node can be
/// registered under `wallet_id`.
pub async fn wallet_registration_challenge(
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let Some(wallet) = params.get("wallet_id").filter(|id| !id.trim().is_empty()) else {
        return (StatusCode::BAD_REQUEST, "wallet_id is required").into_response();
    };
    match issue_wallet_challenge(wallet) {
        Ok(challenge) => Json(challenge).into_response(),
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "challenge unavailable").into_response(),
    }
}

pub async fn register_wallet_node(
    State(state): State<F12State>,
    Json(req): Json<RegisterWalletNodeRequest>,
) -> Response {
    if let Err(e) = verify_wallet_registration(&req.proof, &req.wallet_id, &req.node_id) {
        tracing::debug!(error = %e, "wallet registration proof rejected");
        return (StatusCode::UNAUTHORIZED, "wallet ownership proof rejected").into_response();
    }

    // The local node advertises its own live receiver unless told otherwise.
    let is_local = state
        .local_node
        .as_ref()
        .is_some_and(|n| n.node_id.as_str() == req.node_id);
    let iroh_addr = req
        .iroh_addr
        .filter(|a| !a.trim().is_empty())
        .or_else(|| is_local.then(|| state.receiver_addr()).flatten())
        .unwrap_or_default();
    let node = WalletNode {
        node_id: crate::mesh::node::NodeId(req.node_id),
        wallet_id: req.wallet_id.clone(),
        name: req.name,
        iroh_addr,
        last_seen: jiff::Timestamp::now(),
    };
    let public_key = match req.public_key_hex.as_deref() {
        None => None,
        Some(hex) => match crate::crypto::hex_decode(hex)
            .and_then(|pk| validate_node_public_key(&node.node_id, &pk))
        {
            Ok(pk) => Some(pk),
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    format!("invalid node public key: {e}"),
                )
                    .into_response()
            }
        },
    };

    let wallet_id = req.wallet_id.clone();
    let (status, body) =
        match persist_offloaded(state.clone(), "register wallet node", move |state| {
            state.with_private_mesh(move |mesh| {
                let registered = match public_key {
                    Some(pk) => mesh.register_wallet_node_with_key(node, &wallet_id, &pk),
                    None => mesh.register_wallet_node(node, &wallet_id),
                };
                match registered {
                    Ok(_) => {
                        let _ = mesh.save();
                        (StatusCode::CREATED, "wallet node registered".to_string())
                    }
                    Err(e) => (StatusCode::CONFLICT, e.to_string()),
                }
            })
        })
        .await
        {
            Ok(value) => value,
            Err(response) => return *response,
        };
    (status, body).into_response()
}

/// Reads the wallet-owner proof from the `x-wallet-*` request headers.
fn wallet_action_proof_from_headers(headers: &HeaderMap) -> Option<WalletRegistrationProof> {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    };
    Some(WalletRegistrationProof {
        challenge_id: header("x-wallet-challenge-id")?,
        public_key_hex: header("x-wallet-public-key")?,
        signature_hex: header("x-wallet-signature")?,
    })
}

/// Lists nodes for the required, non-blank `wallet_id` query parameter.
///
/// The caller must also prove ownership of the wallet with a challenge signed
/// under `x-wallet-challenge-id`, `x-wallet-public-key` and `x-wallet-signature`.
/// A valid API token alone is not enough to read another wallet's nodes.
pub async fn list_wallet_nodes(
    State(state): State<F12State>,
    headers: HeaderMap,
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    let Some(wallet) = params.get("wallet_id").filter(|id| !id.trim().is_empty()) else {
        return (StatusCode::BAD_REQUEST, "wallet_id is required").into_response();
    };
    let Some(proof) = wallet_action_proof_from_headers(&headers) else {
        return (StatusCode::UNAUTHORIZED, "wallet ownership proof required").into_response();
    };
    if verify_wallet_action(&proof, wallet, "list", "").is_err() {
        return (StatusCode::UNAUTHORIZED, "wallet ownership proof rejected").into_response();
    }
    registry!(state.with_private_mesh(|mesh| Json(mesh.get_nodes_by_wallet(wallet)).into_response()))
}

/// Receiver advertisement of this node: id, key and dialable Iroh address.
pub async fn private_sync_receiver_info(State(state): State<F12State>) -> impl IntoResponse {
    match (&state.local_node, state.receiver_addr()) {
        (Some(node), Some(addr)) => Json(serde_json::json!({
            "node_id": node.node_id,
            "public_key_hex": node.public_key_hex,
            "iroh_addr": addr,
        }))
        .into_response(),
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            "private sync receiver not running",
        )
            .into_response(),
    }
}

/// Syncs with a same-wallet target node. The body must carry `proof`, a challenge
/// signed for action "sync" and scope `target_node` (see `wallet_ownership`).
///
/// The payload is sealed to the target node's registered public key and sent to
/// its registered address over the configured [`SyncTransport`]; the target node
/// decrypts it with its own secret key and applies it to its store.
pub async fn private_mesh_sync(
    State(state): State<F12State>,
    Json(req): Json<PrivateSyncApiRequest>,
) -> Response {
    // Checked before the registry lookup so the response reveals nothing about
    // which nodes exist to a caller who cannot prove the wallet.
    let Some(proof) = req.proof.as_ref() else {
        return (StatusCode::UNAUTHORIZED, "wallet ownership proof required").into_response();
    };
    if verify_wallet_action(proof, &req.wallet_id, "sync", &req.target_node).is_err() {
        return (StatusCode::UNAUTHORIZED, "wallet ownership proof rejected").into_response();
    }

    let wallet_id = req.wallet_id.clone();
    let target_node = req.target_node.clone();
    let target =
        match persist_offloaded(state.clone(), "resolve private sync target", move |state| {
            state.with_private_mesh(
                move |mesh| match mesh.sync_target(&wallet_id, &target_node) {
                    Ok(t) => Ok(t),
                    Err(PrivateSyncError::CrossWallet {
                        source_wallet,
                        target_wallet,
                    }) => {
                        let has_cross_grant = mesh.all_networks().iter().any(|net| {
                            net.acl.grants.iter().any(|g| {
                                g.target_node == target_node
                                    && g.is_active()
                                    && matches!(
                                        g.permission,
                                        crate::enterprise::rbac::Permission::Write
                                            | crate::enterprise::rbac::Permission::Manage
                                    )
                            })
                        });
                        if has_cross_grant {
                            if let Some(node) = mesh
                                .all_nodes()
                                .iter()
                                .find(|n| n.node_id.as_str() == target_node)
                                .cloned()
                            {
                                if let Some(pk) = mesh.node_public_key(&target_node) {
                                    Ok(crate::mesh::private_mesh::PrivateSyncTarget {
                                        node,
                                        public_key: pk,
                                    })
                                } else {
                                    Err(PrivateSyncError::MissingPublicKey(target_node.clone()))
                                }
                            } else {
                                Err(PrivateSyncError::NodeNotFound(target_node.clone()))
                            }
                        } else {
                            Err(PrivateSyncError::CrossWallet {
                                source_wallet,
                                target_wallet,
                            })
                        }
                    }
                    Err(e) => Err(e),
                },
            )
        })
        .await
        {
            Ok(value) => value,
            Err(response) => return *response,
        };
    let target = match target {
        Ok(target) => target,
        Err(e) => {
            let status = match e {
                PrivateSyncError::NodeNotFound(_) => StatusCode::NOT_FOUND,
                PrivateSyncError::CrossWallet { .. } => StatusCode::FORBIDDEN,
                PrivateSyncError::MissingPublicKey(_) => StatusCode::UNPROCESSABLE_ENTITY,
            };
            return (status, e.to_string()).into_response();
        }
    };
    let Some(transport) = state.private_sync.clone() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "private sync transport not configured",
        )
            .into_response();
    };

    let mut sanitizer = crate::mesh::data_sanitizer::DataSanitizer::new();
    sanitizer.add_default_rules();
    let sanitized_memories: Vec<_> = req
        .memories
        .unwrap_or_default()
        .into_iter()
        .map(|mut m| {
            if let Ok(val) = sanitizer.sanitize(&m.metadata) {
                m.metadata = val;
            }
            m
        })
        .collect();
    let sanitized_vectors: Vec<_> = req
        .vectors
        .unwrap_or_default()
        .into_iter()
        .map(|mut v| {
            if let Ok(val) = sanitizer.sanitize(&v.metadata) {
                v.metadata = val;
            }
            v
        })
        .collect();

    let payload = PrivateSyncPayload {
        memories: sanitized_memories,
        vectors: sanitized_vectors,
        snapshots: req.snapshots.unwrap_or_default(),
    };
    let peer = crate::mesh::peer::PeerInfo {
        node_id: target.node.node_id.clone(),
        alias: Some(target.node.name.clone()),
        public_key_hex: crate::crypto::hex_encode(target.public_key),
        iroh_addr: Some(target.node.iroh_addr.clone()).filter(|a| !a.trim().is_empty()),
        ..Default::default()
    };

    match transport
        .send_private_sync(&peer, &target.public_key, &payload)
        .await
    {
        Ok(delivery) if delivery.accepted => (
            StatusCode::OK,
            Json(PrivateSyncApiResponse {
                status: "success".to_string(),
                synced_memories: delivery.applied,
                // The receiver applies memory/vector deltas only; snapshots are not synced.
                synced_snapshots: 0,
                target_node: req.target_node,
            }),
        )
            .into_response(),
        Ok(delivery) => (
            StatusCode::BAD_GATEWAY,
            format!(
                "target node rejected sync: {}",
                delivery.reason.unwrap_or_default()
            ),
        )
            .into_response(),
        Err(e) => {
            #[derive(Serialize)]
            struct QueuedSync<'a> {
                peer: &'a crate::mesh::peer::PeerInfo,
                recipient_public_key: &'a [u8],
                payload: &'a PrivateSyncPayload,
            }
            if let Ok(serialized) = serde_json::to_vec(&QueuedSync {
                peer: &peer,
                recipient_public_key: &target.public_key,
                payload: &payload,
            }) {
                let offline_queue = state.offline_queue.clone();
                let peer_id = peer.node_id.0.clone();
                let enqueued = tokio::task::spawn_blocking(move || {
                    offline_queue.enqueue(&peer_id, serialized, None)
                })
                .await
                .is_ok_and(|res| res.is_ok());
                if enqueued {
                    state.offline_queue_notify.notify_one();
                    return (
                        StatusCode::ACCEPTED,
                        Json(PrivateSyncApiResponse {
                            status: "queued".to_string(),
                            synced_memories: 0,
                            synced_snapshots: 0,
                            target_node: req.target_node,
                        }),
                    )
                        .into_response();
                }
            }
            (
                StatusCode::BAD_GATEWAY,
                format!("private sync delivery failed: {e}"),
            )
                .into_response()
        }
    }
}

pub async fn redact_document(
    State(_state): State<F12State>,
    Json(req): Json<RedactRequest>,
) -> impl IntoResponse {
    // Redact PII/sensitive content with the RedactionEngine (regex rules).
    let engine = crate::security::redaction::RedactionEngine::new(vec![
        crate::security::redaction::RedactionRule {
            name: "email".into(),
            pattern: r"[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}".into(),
            mask: "[EMAIL]".into(),
        },
        crate::security::redaction::RedactionRule {
            name: "api-key".into(),
            pattern: r"(?i)(api[_-]?key|secret|token)\s*[:=]\s*\S+".into(),
            mask: "$1=[REDACTED]".into(),
        },
    ]);
    let redacted = engine.redact(&req.text);
    Json(serde_json::json!({ "redacted": redacted })).into_response()
}

pub async fn submit_curation(
    State(state): State<F12State>,
    Json(req): Json<SubmitCurationRequest>,
) -> Response {
    match persist_offloaded(state.clone(), "submit curation", move |state| {
        state.with_curation(move |queue| {
            let item =
                queue.submit_for_curation(req.content_ref, req.proposed_clearance, req.source);
            let _ = queue.save();
            item
        })
    })
    .await
    {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(response) => *response,
    }
}

pub async fn approve_curation(
    State(state): State<F12State>,
    Json(req): Json<ApproveCurationRequest>,
) -> Response {
    match persist_offloaded(state.clone(), "approve curation", move |state| {
        state.with_curation(move |queue| {
            match queue.approve(
                &req.id,
                req.curator.clone(),
                req.classification,
                req.clearance,
            ) {
                Ok(item) => {
                    let _ = queue.save();
                    Ok(item)
                }
                Err(e) => Err(e),
            }
        })
    })
    .await
    {
        Ok(Ok(item)) => Json(item).into_response(),
        Ok(Err(e)) => (StatusCode::NOT_FOUND, e).into_response(),
        Err(response) => *response,
    }
}

pub async fn list_curation(State(state): State<F12State>) -> Response {
    registry!(state.with_curation(|queue| Json(queue.items.clone()).into_response()))
}

pub async fn list_pending_curation_review(State(state): State<F12State>) -> Response {
    registry!(state.with_curation(|queue| Json(queue.pending_items()).into_response()))
}

pub async fn approve_curation_review(
    State(state): State<F12State>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<ApproveReviewRequest>,
) -> Response {
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        || id.contains("..")
    {
        return (StatusCode::BAD_REQUEST, "Invalid item ID").into_response();
    }
    match persist_offloaded(state.clone(), "approve curation review", move |state| {
        state.with_curation(move |queue| {
            match queue.approve(&id, req.curator, req.classification, req.clearance) {
                Ok(item) => {
                    let _ = queue.save();
                    Ok(item)
                }
                Err(e) => Err(e),
            }
        })
    })
    .await
    {
        Ok(Ok(item)) => (StatusCode::OK, Json(item)).into_response(),
        Ok(Err(e)) => (StatusCode::NOT_FOUND, e).into_response(),
        Err(response) => *response,
    }
}

pub async fn reject_curation_review(
    State(state): State<F12State>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<RejectReviewRequest>,
) -> Response {
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        || id.contains("..")
    {
        return (StatusCode::BAD_REQUEST, "Invalid item ID").into_response();
    }
    match persist_offloaded(state.clone(), "reject curation review", move |state| {
        state.with_curation(
            move |queue| match queue.reject(&id, req.curator, req.reason) {
                Ok(item) => {
                    let _ = queue.save();
                    Ok(item)
                }
                Err(e) => Err(e),
            },
        )
    })
    .await
    {
        Ok(Ok(item)) => (StatusCode::OK, Json(item)).into_response(),
        Ok(Err(e)) => (StatusCode::NOT_FOUND, e).into_response(),
        Err(response) => *response,
    }
}

pub async fn telemetry_metrics() -> impl IntoResponse {
    // Safe telemetry metric names (whitelist for the service network).
    let safe: Vec<String> = TELEMETRY_METRIC_WHITELIST
        .iter()
        .map(|s| s.to_string())
        .collect();
    Json(safe).into_response()
}

/// Issues a one-shot challenge for the node key `public_key_hex`, to be signed
/// for a telemetry publish (same mechanism as the wallet node registry).
pub async fn service_network_challenge(
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let Some(public_key) = params
        .get("public_key_hex")
        .and_then(|hex| crate::crypto::hex_decode(hex).ok())
        .filter(|pk| pk.len() == 32)
    else {
        return (StatusCode::BAD_REQUEST, "public_key_hex is required").into_response();
    };
    match issue_wallet_challenge(&node_proof_subject(&public_key)) {
        Ok(challenge) => Json(challenge).into_response(),
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "challenge unavailable").into_response(),
    }
}

/// Publishes a telemetry sample signed by the publishing node. Only whitelisted
/// `key=value` metrics are kept; the rest of the payload is dropped.
pub async fn publish_service_telemetry(
    State(state): State<F12State>,
    Json(req): Json<PublishTelemetryRequest>,
) -> Response {
    let node_id = NodeId(req.node_id);
    let kind = req
        .kind
        .unwrap_or_else(|| ServiceKind::Custom("ops".to_string()));
    let ts = req.ts.unwrap_or(0);
    let Some(proof) = req.proof.as_ref() else {
        return (StatusCode::UNAUTHORIZED, "node proof required").into_response();
    };
    let scope = telemetry_publish_scope(&node_id, &kind, &req.payload, ts);
    if let Err(e) = verify_telemetry_publish(proof, &node_id, &scope) {
        tracing::debug!(error = %e, "telemetry node proof rejected");
        return (StatusCode::UNAUTHORIZED, "node proof rejected").into_response();
    }
    let Some(payload) = apply_metric_whitelist(&req.payload) else {
        return (
            StatusCode::BAD_REQUEST,
            "payload carries no whitelisted metric keys",
        )
            .into_response();
    };

    let sample = TelemetrySample {
        node_id,
        kind,
        payload,
        ts,
        classification: "INTERNAL".to_string(),
    };
    // A sample that missed the durable store is still accepted, flagged `persisted: false`.
    registry!(state.with_service_network(|service_network| {
        Json(service_network.publish_telemetry_reporting(sample)).into_response()
    }))
}

pub async fn consume_service_telemetry(
    State(state): State<F12State>,
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    let since = params
        .get("since")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    registry!(state.with_service_network(|service_network| {
        Json(service_network.consume_telemetry(since)).into_response()
    }))
}

pub async fn list_snapshots(State(state): State<F12State>) -> impl IntoResponse {
    let manager = SnapshotManager::new(&state.data_dir);
    match manager.list_snapshots() {
        Ok(snapshots) => Json(snapshots).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

pub async fn create_snapshot(
    State(state): State<F12State>,
    Json(req): Json<CreateSnapshotRequest>,
) -> impl IntoResponse {
    if !req
        .repo
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        || req.repo.contains("..")
    {
        return (StatusCode::BAD_REQUEST, "Invalid repo name").into_response();
    }
    let manager = SnapshotManager::new(&state.data_dir);
    let repo_root = match &req.repo_root {
        Some(root) => PathBuf::from(root),
        None => {
            let discovered = discover_swal_repo_roots(None);
            if let Some(found) = discovered.get(&req.repo) {
                found.clone()
            } else {
                let base = state
                    .data_dir
                    .parent()
                    .and_then(|p| p.parent())
                    .map(|p| p.join("proyectosSWAL").join(&req.repo));
                match base {
                    Some(p) if p.exists() => p,
                    _ => {
                        return (
                            StatusCode::BAD_REQUEST,
                            "repo_root required (SWAL root not derivable from data_dir)",
                        )
                            .into_response();
                    }
                }
            }
        }
    };
    if !repo_root.exists() {
        return (
            StatusCode::NOT_FOUND,
            format!("repo root not found: {}", repo_root.display()),
        )
            .into_response();
    }
    match manager.create_snapshot(&repo_root, &req.repo) {
        Ok(snapshot) => (StatusCode::CREATED, Json(snapshot)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

pub async fn get_snapshot(
    State(state): State<F12State>,
    axum::extract::Path(repo): axum::extract::Path<String>,
) -> impl IntoResponse {
    if !repo
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        || repo.contains("..")
    {
        return (StatusCode::BAD_REQUEST, "Invalid repo name").into_response();
    }
    let manager = SnapshotManager::new(&state.data_dir);
    match manager.get_snapshot(&repo) {
        Ok(Some(snapshot)) => Json(snapshot).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "snapshot not found").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

pub async fn get_document_handler(
    State(state): State<F12State>,
    Path(id): Path<String>,
    headers: HeaderMap,
    claims: Option<Extension<Claims>>,
) -> impl IntoResponse {
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        || id.contains("..")
    {
        return (StatusCode::BAD_REQUEST, "Invalid document ID").into_response();
    }

    // Clearance del solicitante: SIEMPRE desde la identidad autenticada (`Claims`).
    // El header `X-Clearance` solo se honra si el operador activa
    // `XAVIER_CLEARANCE_TRUST_HEADER=1` (interno/loopback/tests).
    let requester_clearance = resolve_requester_clearance(&headers, claims.as_ref().map(|e| &e.0));

    let doc_path = state.data_dir.join("documents").join(format!("{}.md", id));
    let raw_content = if doc_path.exists() {
        match std::fs::read_to_string(&doc_path) {
            Ok(c) => c,
            Err(_) => {
                return (StatusCode::INTERNAL_SERVER_ERROR, "Error reading document")
                    .into_response()
            }
        }
    } else if id == "doc1" {
        // Built-in fallback sample document for testing/verification
        r#"# Classified Operation Protocol

## [CLEARANCE:1] Executive Summary
Operation Delta is active. Primary contact is ops@swal.io.

## Operational Directives [CLEARANCE:3]
Target coordinates in Sector 7 are confidential. Contact supervisor at +1-555-0199 for authorization.

## [CLEARANCE:5] Master Vault Keys
The root decryption key is 0xDEADBEEF42.
"#.to_string()
    } else {
        return (StatusCode::NOT_FOUND, "Document not found").into_response();
    };

    let segmented_doc = parse_segmented(&raw_content);
    let rendered = segmented_doc.render_for_clearance(requester_clearance);

    (
        StatusCode::OK,
        [("content-type", "text/plain; charset=utf-8")],
        rendered,
    )
        .into_response()
}

// ---------- network handlers (first-class mesh networks) ----------

fn parse_permission(s: &str) -> Option<crate::enterprise::rbac::Permission> {
    match s.to_lowercase().as_str() {
        "read" => Some(crate::enterprise::rbac::Permission::Read),
        "write" => Some(crate::enterprise::rbac::Permission::Write),
        "delete" => Some(crate::enterprise::rbac::Permission::Delete),
        "share" => Some(crate::enterprise::rbac::Permission::Share),
        "manage" => Some(crate::enterprise::rbac::Permission::Manage),
        _ => None,
    }
}

pub async fn create_network(
    State(state): State<F12State>,
    Json(req): Json<CreateNetworkRequest>,
) -> Response {
    if req.id.trim().is_empty() || req.name.trim().is_empty() || req.owner_node.trim().is_empty() {
        return (StatusCode::BAD_REQUEST, "id, name and owner_node required").into_response();
    }
    registry!(state.with_private_mesh(|mesh| {
        match mesh.create_network(req.id.clone(), req.name, req.owner_node) {
            Ok(net) => (StatusCode::CREATED, Json(net)).into_response(),
            Err(e) => (StatusCode::CONFLICT, e.to_string()).into_response(),
        }
    }))
}

pub async fn list_networks(
    State(state): State<F12State>,
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    let target_vis = if let Some(v_str) = params.get("visibility") {
        match v_str.to_lowercase().as_str() {
            "public" => Some(Visibility::Public),
            "private" => Some(Visibility::Private),
            _ => return (StatusCode::BAD_REQUEST, "invalid visibility filter").into_response(),
        }
    } else {
        None
    };

    registry!(state.with_private_mesh(|mesh| {
        let networks = if let Some(caller) = params.get("node_id").or_else(|| params.get("caller"))
        {
            mesh.networks_for_node(caller)
        } else {
            mesh.all_networks()
        };

        if let Some(filter_vis) = target_vis {
            // Filter is listing-only metadata filter, does NOT grant permissions or check ACL.
            // MeshNetworks in PrivateMeshRegistry are private mesh networks by default (Visibility::Private).
            let filtered: Vec<_> = networks
                .into_iter()
                .filter(|_net| filter_vis == Visibility::Private)
                .collect();
            Json(filtered).into_response()
        } else {
            Json(networks).into_response()
        }
    }))
}

pub async fn join_network(
    State(state): State<F12State>,
    Path(id): Path<String>,
    Json(req): Json<JoinNetworkRequest>,
) -> Response {
    // ID validation guard for network_id and node_id (alphanumeric + ._-, reject ..)
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        || id.contains("..")
        || !req
            .node_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        || req.node_id.contains("..")
    {
        return (StatusCode::BAD_REQUEST, "Invalid ID format").into_response();
    }

    if req.node_id.trim().is_empty() || req.pairing_secret.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            "node_id and pairing_secret required",
        )
            .into_response();
    }

    if let Some(ref v_str) = req.visibility {
        if !v_str.eq_ignore_ascii_case("public") && !v_str.eq_ignore_ascii_case("private") {
            return (StatusCode::BAD_REQUEST, "invalid visibility value").into_response();
        }
    }

    // Read on this request: a load failure is cached by file stamp inside
    // `pairing_secrets`, and a successful read is never cached because secrets
    // are minted and consumed at runtime.
    let mut pairing_reg = registry!(state.pairing_secrets());

    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let decision = JoinDecision {
        network_id: id.clone(),
        node_id: req.node_id.clone(),
        approved: true,
        reason: None,
        expires_at: now_secs + 3600,
    };

    if let Err(e) = verify_join_decision(&decision, &req.pairing_secret, &mut pairing_reg) {
        return (StatusCode::FORBIDDEN, format!("Forbidden: {}", e)).into_response();
    }

    registry!(state.with_private_mesh(|mesh| {
        match mesh.add_member(&id, req.node_id) {
            Ok(_) => match mesh.get_network(&id) {
                Some(net) => (StatusCode::OK, Json(net)).into_response(),
                None => (StatusCode::NOT_FOUND, "network not found").into_response(),
            },
            Err(e) => {
                let msg = e.to_string();
                if msg.contains("not found") {
                    (StatusCode::NOT_FOUND, msg).into_response()
                } else {
                    (StatusCode::CONFLICT, msg).into_response()
                }
            }
        }
    }))
}

pub async fn add_network_member(
    State(state): State<F12State>,
    Path(id): Path<String>,
    Json(req): Json<AddMemberRequest>,
) -> Response {
    if req.node_id.trim().is_empty() {
        return (StatusCode::BAD_REQUEST, "node_id required").into_response();
    }
    registry!(state.with_private_mesh(|mesh| {
        match mesh.add_member(&id, req.node_id) {
            Ok(_) => match mesh.get_network(&id) {
                Some(net) => (StatusCode::OK, Json(net)).into_response(),
                None => (StatusCode::NOT_FOUND, "network not found").into_response(),
            },
            Err(e) => {
                let msg = e.to_string();
                if msg.contains("not found") {
                    (StatusCode::NOT_FOUND, msg).into_response()
                } else {
                    (StatusCode::CONFLICT, msg).into_response()
                }
            }
        }
    }))
}

pub async fn create_grant(
    State(state): State<F12State>,
    Path(id): Path<String>,
    Json(req): Json<CreateGrantRequest>,
) -> Response {
    if req.resource_id.trim().is_empty() || req.target_node.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            "resource_id and target_node required",
        )
            .into_response();
    }
    let perm = match parse_permission(&req.permission) {
        Some(p) => p,
        None => return (StatusCode::BAD_REQUEST, "invalid permission").into_response(),
    };
    let expires_at = match &req.expires_at {
        Some(s) => match s.parse::<jiff::Timestamp>() {
            Ok(dt) => Some(dt),
            Err(_) => {
                return (StatusCode::BAD_REQUEST, "invalid expires_at (RFC3339)").into_response()
            }
        },
        None => None,
    };
    registry!(state.with_private_mesh(|mesh| {
        match mesh.grant_cross(&id, req.resource_id, req.target_node, perm, expires_at) {
            Ok(grant) => (StatusCode::CREATED, Json(grant)).into_response(),
            Err(e) => {
                let msg = e.to_string();
                if msg.contains("not found") {
                    (StatusCode::NOT_FOUND, msg).into_response()
                } else {
                    (StatusCode::BAD_REQUEST, msg).into_response()
                }
            }
        }
    }))
}

pub async fn revoke_grant(
    State(state): State<F12State>,
    Path((id, grant_id)): Path<(String, String)>,
) -> Response {
    registry!(state.with_private_mesh(|mesh| {
        match mesh.revoke_grant(&id, &grant_id) {
            Ok(_) => (StatusCode::OK, "revoked").into_response(),
            Err(e) => {
                let msg = e.to_string();
                if msg.contains("not found") {
                    (StatusCode::NOT_FOUND, msg).into_response()
                } else {
                    (StatusCode::CONFLICT, msg).into_response()
                }
            }
        }
    }))
}

// ---------- router ----------

pub fn router(state: F12State) -> Router {
    let edit_gate = axum::middleware::from_fn(
        crate::adapters::inbound::http::middleware::rbac::require_permission(|r| {
            r.can_edit_config()
        }),
    );
    Router::new()
        .route("/v1/f12/rag", post(rag_search))
        .route("/v1/f12/groups", get(list_groups))
        .route("/v1/f12/groups", post(create_group))
        .route("/v1/f12/directory", get(list_directory))
        .route("/v1/f12/directory/nodes", post(register_node))
        .route("/v1/f12/private-mesh/nodes", post(register_wallet_node))
        .route("/v1/f12/private-mesh/nodes", get(list_wallet_nodes))
        .route(
            "/v1/f12/private-mesh/challenge",
            get(wallet_registration_challenge),
        )
        .route("/v1/f12/private-mesh/sync", post(private_mesh_sync))
        .route(
            "/v1/f12/private-mesh/receiver",
            get(private_sync_receiver_info),
        )
        .route("/v1/f12/redact", post(redact_document))
        .route("/v1/f12/curation", post(submit_curation))
        .route("/v1/f12/curation/approve", post(approve_curation))
        .route("/v1/f12/curation", get(list_curation))
        .route("/v1/f12/curation/review", get(list_pending_curation_review))
        .route(
            "/v1/f12/curation/review/{id}/approve",
            post(approve_curation_review),
        )
        .route(
            "/v1/f12/curation/review/{id}/reject",
            post(reject_curation_review),
        )
        .route("/v1/f12/telemetry/metrics", get(telemetry_metrics))
        .route(
            "/v1/f12/service-network/challenge",
            get(service_network_challenge),
        )
        .route(
            "/v1/f12/service-network/telemetry",
            post(publish_service_telemetry),
        )
        .route(
            "/v1/f12/service-network/telemetry",
            get(consume_service_telemetry),
        )
        .route("/v1/f12/snapshots", get(list_snapshots))
        .route("/v1/f12/snapshots", post(create_snapshot))
        .route("/v1/f12/snapshots/{repo}", get(get_snapshot))
        .route("/v1/documents/{id}", get(get_document_handler))
        .route("/v1/f12/documents/{id}", get(get_document_handler))
        .route(
            "/v1/f12/networks",
            post(create_network).layer(edit_gate.clone()),
        )
        .route("/v1/f12/networks", get(list_networks))
        .route("/v1/f12/networks/{id}/join", post(join_network))
        .route(
            "/v1/f12/networks/{id}/members",
            post(add_network_member).layer(edit_gate.clone()),
        )
        .route(
            "/v1/f12/networks/{id}/grants",
            post(create_grant).layer(edit_gate.clone()),
        )
        .route(
            "/v1/f12/networks/{id}/grants/{grant_id}",
            delete(revoke_grant).layer(edit_gate),
        )
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::node::NodeIdentity;
    use crate::mesh::private_mesh::derive_wallet_id;
    use crate::mesh::wallet_ownership::{
        sign_wallet_action, sign_wallet_registration, WalletChallenge,
    };
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn test_state() -> F12State {
        let dir = std::env::temp_dir().join(format!(
            "f12-test-{}-{}",
            std::process::id(),
            ulid::Ulid::new()
        ));
        std::fs::create_dir_all(dir.join("mesh")).ok();
        std::fs::create_dir_all(dir.join("security")).ok();
        std::fs::create_dir_all(dir.join("curation")).ok();
        F12State::new(dir)
    }

    #[tokio::test]
    async fn test_rag_empty_query_returns_empty() {
        let app = router(test_state());
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/f12/rag")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"query": ""}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(v["results"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_rag_query_with_results() {
        let app = router(test_state());
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/f12/rag")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"query": "IrohTransport", "limit": 5}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_create_group_ok() {
        let app = router(test_state());
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/f12/groups")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"id": "g1", "name": "test group"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
    }

    #[tokio::test]
    async fn test_list_directory_ok() {
        let app = router(test_state());
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/v1/f12/directory")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_redact_hides_secret_section() {
        let app = router(test_state());
        let doc = r#"{"text": "contact bela@swal.io with token=abc123"}"#;
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/f12/redact")
                    .header("content-type", "application/json")
                    .body(Body::from(doc))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let redacted = v["redacted"].as_str().unwrap_or("");
        assert!(redacted.contains("[EMAIL]") || redacted.contains("[REDACTED]"));
    }

    #[tokio::test]
    async fn test_curation_flow() {
        let app = router(test_state());
        // submit 1
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/f12/curation")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"content_ref": "mem-1", "proposed_clearance": "INTERNAL", "source": "session"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let id1 = v["id"].as_str().unwrap().to_string();

        // submit 2
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/f12/curation")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"content_ref": "mem-2", "proposed_clearance": "RESTRICTED", "source": "import"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let id2 = v["id"].as_str().unwrap().to_string();

        // list pending review
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/f12/curation/review")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let pending: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(pending.as_array().unwrap().len(), 2);

        // approve review for item 1
        let req_app =
            r#"{"curator": "bela", "classification": "internal_doc", "clearance": "INTERNAL"}"#;
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/f12/curation/review/{}/approve", id1))
                    .header("content-type", "application/json")
                    .body(Body::from(req_app))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let item1_approved: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(item1_approved["classification"], "internal_doc");
        assert_eq!(item1_approved["curated_by"], "bela");

        // reject review for item 2
        let req_rej = r#"{"curator": "bela", "reason": "untrusted_source"}"#;
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/f12/curation/review/{}/reject", id2))
                    .header("content-type", "application/json")
                    .body(Body::from(req_rej))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // list pending review again - should be empty
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/f12/curation/review")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let pending_after: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(pending_after.as_array().unwrap().len(), 0);
    }

    /// #4145 Tier 2: the offloaded (`spawn_blocking`) saves must be durable by
    /// the time each HTTP response returns; asserted against the files written
    /// into a tempdir. The async runtime is only ever awaited on, never blocked
    /// by the synchronous registry writes.
    #[tokio::test]
    async fn offloaded_saves_persist_to_tempdir() {
        let dir = tempfile::tempdir().unwrap();
        let state = F12State::new(dir.path().to_path_buf());
        let app = router(state.clone());

        // Groups: create + explicit save, offloaded.
        let resp = post_json(
            &app,
            "/v1/f12/groups",
            r#"{"id":"g-offload","name":"offload group"}"#,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
        let groups_raw = std::fs::read_to_string(dir.path().join("security/groups.json"))
            .expect("groups save must persist before the response returns");
        let groups: serde_json::Value = serde_json::from_str(&groups_raw).unwrap();
        assert!(groups.get("g-offload").is_some(), "{groups_raw}");

        // Public directory: register + explicit save, offloaded.
        let resp = post_json(
            &app,
            "/v1/f12/directory/nodes",
            r#"{"node_id":"n-offload","name":"offload node","capabilities":[]}"#,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
        let directory_raw = std::fs::read_to_string(dir.path().join("mesh/public-directory.json"))
            .expect("directory save must persist before the response returns");
        assert!(directory_raw.contains("n-offload"), "{directory_raw}");

        // Private mesh: wallet node registration + explicit save, offloaded.
        let key = NodeIdentity::generate();
        let wallet = derive_wallet_id(&key.public_key);
        let challenge = fetch_wallet_challenge(&app, &wallet).await;
        let proof = sign_wallet_registration(&key, &challenge, "n-offload-wallet");
        assert_eq!(
            post_wallet_node(&app, &wallet, "n-offload-wallet", &proof).await,
            StatusCode::CREATED
        );
        let mesh_raw = std::fs::read_to_string(dir.path().join("mesh/private-mesh.json"))
            .expect("private mesh save must persist before the response returns");
        assert!(mesh_raw.contains("n-offload-wallet"), "{mesh_raw}");

        // Curation submit + approve saves, offloaded.
        let resp = post_json(
            &app,
            "/v1/f12/curation",
            r#"{"content_ref":"mem-offload","proposed_clearance":"INTERNAL","source":"session"}"#,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let item: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let id = item["id"].as_str().unwrap().to_string();
        let queue_raw = std::fs::read_to_string(dir.path().join("curation/queue.json"))
            .expect("curation save must persist before the response returns");
        assert!(queue_raw.contains("mem-offload"), "{queue_raw}");

        let resp = post_json(
            &app,
            &format!("/v1/f12/curation/review/{id}/approve"),
            r#"{"curator":"bela","classification":"internal_doc","clearance":"INTERNAL"}"#,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let queue_raw = std::fs::read_to_string(dir.path().join("curation/queue.json")).unwrap();
        assert!(queue_raw.contains("internal_doc"), "{queue_raw}");

        // Curation reject save, offloaded.
        let resp = post_json(
            &app,
            "/v1/f12/curation",
            r#"{"content_ref":"mem-offload-2","proposed_clearance":"RESTRICTED","source":"import"}"#,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let item: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let id2 = item["id"].as_str().unwrap().to_string();
        let resp = post_json(
            &app,
            &format!("/v1/f12/curation/review/{id2}/reject"),
            r#"{"curator":"bela","reason":"untrusted_source"}"#,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let queue_raw = std::fs::read_to_string(dir.path().join("curation/queue.json")).unwrap();
        assert!(queue_raw.contains("untrusted_source"), "{queue_raw}");
    }

    async fn fetch_wallet_challenge(app: &Router, wallet_id: &str) -> WalletChallenge {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/v1/f12/private-mesh/challenge?wallet_id={wallet_id}"
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&body).unwrap()
    }

    async fn post_wallet_node(
        app: &Router,
        wallet_id: &str,
        node_id: &str,
        proof: &WalletRegistrationProof,
    ) -> StatusCode {
        let body = serde_json::json!({
            "node_id": node_id,
            "wallet_id": wallet_id,
            "name": "phone",
            "iroh_addr": "addr1",
            "proof": proof,
        });
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/f12/private-mesh/nodes")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
    }

    /// Lists `wallet_id`'s nodes with the owner proof headers, when given.
    async fn list_wallet_nodes_with_proof(
        app: &Router,
        wallet_id: &str,
        proof: Option<&WalletRegistrationProof>,
    ) -> (StatusCode, Vec<WalletNode>) {
        let mut builder =
            Request::builder().uri(format!("/v1/f12/private-mesh/nodes?wallet_id={wallet_id}"));
        if let Some(proof) = proof {
            builder = builder
                .header("x-wallet-challenge-id", &proof.challenge_id)
                .header("x-wallet-public-key", &proof.public_key_hex)
                .header("x-wallet-signature", &proof.signature_hex);
        }
        let resp = app
            .clone()
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let nodes = if status == StatusCode::OK {
            serde_json::from_slice(&body).unwrap()
        } else {
            Vec::new()
        };
        (status, nodes)
    }

    /// Lists `wallet_id`'s nodes, signing a fresh challenge with `key`.
    async fn list_wallet_nodes_as(
        app: &Router,
        wallet_id: &str,
        key: &NodeIdentity,
    ) -> (StatusCode, Vec<WalletNode>) {
        let challenge = fetch_wallet_challenge(app, wallet_id).await;
        let proof = sign_wallet_action(key, &challenge, "list", "");
        list_wallet_nodes_with_proof(app, wallet_id, Some(&proof)).await
    }

    #[tokio::test]
    async fn test_wallet_node_registration() {
        let app = router(test_state());
        let key = NodeIdentity::generate();
        let wallet = derive_wallet_id(&key.public_key);
        let challenge = fetch_wallet_challenge(&app, &wallet).await;
        let proof = sign_wallet_registration(&key, &challenge, "n1");

        assert_eq!(
            post_wallet_node(&app, &wallet, "n1", &proof).await,
            StatusCode::CREATED
        );
    }

    #[tokio::test]
    async fn test_wallet_node_registration_requires_proof() {
        let app = router(test_state());
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/f12/private-mesh/nodes")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"node_id": "n1", "wallet_id": "w-alice", "name": "phone", "iroh_addr": "addr1"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn test_wallet_node_registration_rejects_unowned_wallet() {
        let app = router(test_state());
        let owner = NodeIdentity::generate();
        let attacker = NodeIdentity::generate();
        let wallet = derive_wallet_id(&owner.public_key);
        let challenge = fetch_wallet_challenge(&app, &wallet).await;
        // attacker signs the owner's challenge with their own key
        let proof = sign_wallet_registration(&attacker, &challenge, "n1");

        assert_eq!(
            post_wallet_node(&app, &wallet, "n1", &proof).await,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn test_wallet_node_registration_rejects_replay() {
        let app = router(test_state());
        let key = NodeIdentity::generate();
        let wallet = derive_wallet_id(&key.public_key);
        let challenge = fetch_wallet_challenge(&app, &wallet).await;
        let proof = sign_wallet_registration(&key, &challenge, "n1");

        assert_eq!(
            post_wallet_node(&app, &wallet, "n1", &proof).await,
            StatusCode::CREATED
        );
        assert_eq!(
            post_wallet_node(&app, &wallet, "n1", &proof).await,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn test_wallet_node_registration_rejects_takeover_of_owned_node() {
        let app = router(test_state());
        let owner = NodeIdentity::generate();
        let intruder = NodeIdentity::generate();
        let owner_wallet = derive_wallet_id(&owner.public_key);
        let intruder_wallet = derive_wallet_id(&intruder.public_key);

        let challenge = fetch_wallet_challenge(&app, &owner_wallet).await;
        let proof = sign_wallet_registration(&owner, &challenge, "n1");
        assert_eq!(
            post_wallet_node(&app, &owner_wallet, "n1", &proof).await,
            StatusCode::CREATED
        );

        // The intruder holds a valid proof for their own wallet and claims the same node.
        let challenge = fetch_wallet_challenge(&app, &intruder_wallet).await;
        let proof = sign_wallet_registration(&intruder, &challenge, "n1");
        assert_eq!(
            post_wallet_node(&app, &intruder_wallet, "n1", &proof).await,
            StatusCode::CONFLICT
        );

        // The owner's listing still shows the node.
        let (status, nodes) = list_wallet_nodes_as(&app, &owner_wallet, &owner).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].node_id.as_str(), "n1");
        assert_eq!(nodes[0].wallet_id, owner_wallet);
    }

    #[tokio::test]
    async fn test_wallet_challenge_requires_wallet_id() {
        let app = router(test_state());
        for uri in [
            "/v1/f12/private-mesh/challenge",
            "/v1/f12/private-mesh/challenge?wallet_id=%20",
        ] {
            let resp = app
                .clone()
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{uri}");
        }
    }

    /// Router with two wallets (`a1`, `a2` and `b1`) whose keys are returned, so
    /// the tests can sign listing proofs for them.
    fn wallet_node_listing_app() -> (Router, NodeIdentity, NodeIdentity) {
        let key_a = NodeIdentity::generate();
        let key_b = NodeIdentity::generate();
        let wallet_a = derive_wallet_id(&key_a.public_key);
        let wallet_b = derive_wallet_id(&key_b.public_key);
        let state = test_state();
        state
            .with_private_mesh(|mesh| {
                for (node_id, wallet_id) in [
                    ("a1", wallet_a.as_str()),
                    ("a2", wallet_a.as_str()),
                    ("b1", wallet_b.as_str()),
                ] {
                    mesh.register_wallet_node(
                        WalletNode {
                            node_id: NodeId(node_id.to_string()),
                            wallet_id: wallet_id.to_string(),
                            name: node_id.to_string(),
                            iroh_addr: format!("addr-{node_id}"),
                            last_seen: jiff::Timestamp::now(),
                        },
                        wallet_id,
                    )
                    .unwrap();
                }
            })
            .expect("private mesh registry");
        (router(state), key_a, key_b)
    }

    #[tokio::test]
    async fn test_wallet_node_listing_requires_wallet_id() {
        let (app, _, _) = wallet_node_listing_app();
        for uri in [
            "/v1/f12/private-mesh/nodes",
            "/v1/f12/private-mesh/nodes?wallet_id=",
            "/v1/f12/private-mesh/nodes?wallet_id=%20",
        ] {
            let resp = app
                .clone()
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{uri}");
        }
    }

    #[tokio::test]
    async fn test_wallet_node_listing_is_wallet_scoped() {
        let (app, key_a, key_b) = wallet_node_listing_app();
        let wallet_a = derive_wallet_id(&key_a.public_key);
        let wallet_b = derive_wallet_id(&key_b.public_key);
        let unknown = NodeIdentity::generate();
        let unknown_wallet = derive_wallet_id(&unknown.public_key);
        for (wallet, key, expected_ids) in [
            (wallet_a.clone(), &key_a, vec!["a1", "a2"]),
            (wallet_b.clone(), &key_b, vec!["b1"]),
            (unknown_wallet, &unknown, vec![]),
        ] {
            let (status, nodes) = list_wallet_nodes_as(&app, &wallet, key).await;
            assert_eq!(status, StatusCode::OK);
            assert!(nodes.iter().all(|node| node.wallet_id == wallet));
            let mut node_ids: Vec<_> = nodes.iter().map(|node| node.node_id.as_str()).collect();
            node_ids.sort_unstable();
            assert_eq!(node_ids, expected_ids, "{wallet}");
        }
    }

    #[tokio::test]
    async fn test_wallet_node_listing_requires_owner_proof() {
        let (app, key_a, key_b) = wallet_node_listing_app();
        let wallet_a = derive_wallet_id(&key_a.public_key);

        // No proof at all.
        let (status, _) = list_wallet_nodes_with_proof(&app, &wallet_a, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // Another wallet's key cannot read wallet A.
        let challenge = fetch_wallet_challenge(&app, &wallet_a).await;
        let wrong_key = sign_wallet_action(&key_b, &challenge, "list", "");
        let (status, _) = list_wallet_nodes_with_proof(&app, &wallet_a, Some(&wrong_key)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // A proof signed for another action (sync) is not accepted for listing.
        let challenge = fetch_wallet_challenge(&app, &wallet_a).await;
        let other_action = sign_wallet_action(&key_a, &challenge, "sync", "a1");
        let (status, _) = list_wallet_nodes_with_proof(&app, &wallet_a, Some(&other_action)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // A valid proof works once; replaying it is rejected.
        let challenge = fetch_wallet_challenge(&app, &wallet_a).await;
        let proof = sign_wallet_action(&key_a, &challenge, "list", "");
        let (status, nodes) = list_wallet_nodes_with_proof(&app, &wallet_a, Some(&proof)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(nodes.len(), 2);
        let (status, _) = list_wallet_nodes_with_proof(&app, &wallet_a, Some(&proof)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn test_telemetry_metrics_whitelist() {
        let app = router(test_state());
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/v1/f12/telemetry/metrics")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(v.as_array().unwrap().len() >= 3);
    }

    /// Builds a publish body for `node`, signed over `payload` by `signer` when given.
    async fn telemetry_publish_body(
        app: &Router,
        node: &NodeIdentity,
        payload: &str,
        signer: Option<&NodeIdentity>,
    ) -> serde_json::Value {
        let mut body = serde_json::json!({
            "node_id": node.node_id.as_str(),
            "payload": payload,
            "ts": 1_000,
        });
        if let Some(signer) = signer {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(format!(
                            "/v1/f12/service-network/challenge?public_key_hex={}",
                            crate::crypto::hex_encode(&signer.public_key)
                        ))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            let challenge: WalletChallenge = serde_json::from_slice(&bytes).unwrap();
            let scope = telemetry_publish_scope(
                &node.node_id,
                &ServiceKind::Custom("ops".to_string()),
                payload,
                1_000,
            );
            let proof =
                crate::mesh::service_network::sign_telemetry_publish(signer, &challenge, &scope);
            body["proof"] = serde_json::to_value(proof).unwrap();
        }
        body
    }

    async fn post_telemetry(app: &Router, body: &serde_json::Value) -> axum::response::Response {
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/f12/service-network/telemetry")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn consumed_telemetry(app: &Router) -> Vec<serde_json::Value> {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/f12/service-network/telemetry?since=0")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&body).unwrap()
    }

    #[tokio::test]
    async fn test_service_network_telemetry_publish_and_consume_endpoints() {
        let state = test_state();
        let app = router(state.clone());
        let node = NodeIdentity::generate();

        // PII in whitelisted metric values is scrubbed and the sample forced INTERNAL.
        let payload = "memory_count=user@example.com mesh_peers=+1-555-123-4567";
        let body = telemetry_publish_body(&app, &node, payload, Some(&node)).await;
        let resp = post_telemetry(&app, &body).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["classification"].as_str().unwrap(), "INTERNAL");
        assert_eq!(v["persisted"], true);
        let payload = v["payload"].as_str().unwrap();
        assert!(!payload.contains("user@example.com"));
        assert!(!payload.contains("+1-555-123-4567"));
        assert!(payload.contains("[EMAIL]"));
        assert!(payload.contains("[PHONE]"));

        let samples = consumed_telemetry(&app).await;
        assert_eq!(samples.len(), 1);
        assert_eq!(
            samples[0]["node_id"].as_str().unwrap(),
            node.node_id.as_str()
        );
    }

    #[tokio::test]
    async fn publish_reports_sample_not_persisted_when_store_unavailable() {
        let state = test_state();
        // A directory where the database file belongs makes SQLite fail to open.
        std::fs::create_dir_all(state.data_dir.join("mesh/service-telemetry.db")).unwrap();
        let app = router(state);
        let node = NodeIdentity::generate();

        let body = telemetry_publish_body(&app, &node, "memory_count=1", Some(&node)).await;
        let resp = post_telemetry(&app, &body).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["persisted"], false);
        assert_eq!(consumed_telemetry(&app).await.len(), 1);
    }

    #[tokio::test]
    async fn publish_rejects_missing_or_bad_node_proof() {
        let app = router(test_state());
        let node = NodeIdentity::generate();
        let other = NodeIdentity::generate();
        let payload = "cpu_pct=12";

        let unsigned = telemetry_publish_body(&app, &node, payload, None).await;
        assert_eq!(
            post_telemetry(&app, &unsigned).await.status(),
            StatusCode::UNAUTHORIZED
        );

        // Signed by a key that is not the publishing node's.
        let wrong_key = telemetry_publish_body(&app, &node, payload, Some(&other)).await;
        assert_eq!(
            post_telemetry(&app, &wrong_key).await.status(),
            StatusCode::UNAUTHORIZED
        );

        // Valid signature, but the payload was changed after signing.
        let mut tampered = telemetry_publish_body(&app, &node, payload, Some(&node)).await;
        tampered["payload"] = serde_json::json!("cpu_pct=99");
        assert_eq!(
            post_telemetry(&app, &tampered).await.status(),
            StatusCode::UNAUTHORIZED
        );

        // A proof is one-shot: replaying an accepted body is refused.
        let valid = telemetry_publish_body(&app, &node, payload, Some(&node)).await;
        assert_eq!(post_telemetry(&app, &valid).await.status(), StatusCode::OK);
        assert_eq!(
            post_telemetry(&app, &valid).await.status(),
            StatusCode::UNAUTHORIZED
        );

        assert_eq!(consumed_telemetry(&app).await.len(), 1);
    }

    #[tokio::test]
    async fn publish_applies_key_whitelist() {
        let state = test_state();
        let app = router(state.clone());
        let node = NodeIdentity::generate();

        let payload = "cpu_pct=12.5 hostname=box ram_mb=512 api_key=abc free text";
        let body = telemetry_publish_body(&app, &node, payload, Some(&node)).await;
        let resp = post_telemetry(&app, &body).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["payload"], "cpu_pct=12.5 ram_mb=512");

        let none_listed = telemetry_publish_body(&app, &node, "hostname=box", Some(&node)).await;
        assert_eq!(
            post_telemetry(&app, &none_listed).await.status(),
            StatusCode::BAD_REQUEST
        );

        // The accepted sample is persisted under the node's data dir.
        let reopened = ServiceRegistry::open_with_telemetry_store(
            state.data_dir.join("mesh/service-telemetry.db"),
            TelemetryLimits::default(),
        )
        .unwrap();
        let persisted = reopened.consume_telemetry(0);
        assert_eq!(persisted.len(), 1);
        assert_eq!(persisted[0].payload, "cpu_pct=12.5 ram_mb=512");
    }

    #[tokio::test]
    async fn test_list_snapshots_empty_ok() {
        let app = router(test_state());
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/v1/f12/snapshots")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(v.as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_get_snapshot_missing_404() {
        let app = router(test_state());
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/v1/f12/snapshots/nope")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    /// Request con identidad autenticada (Claims inyectadas, como hace auth_middleware).
    fn req_with_role(uri: &str, role: crate::security::auth::UserRole) -> Request<Body> {
        let mut req = Request::builder().uri(uri).body(Body::empty()).unwrap();
        req.extensions_mut().insert(Claims::new(
            "test-user".to_string(),
            "test@swal.dev".to_string(),
            role,
            jiff::Span::new().hours(1),
        ));
        req
    }

    #[tokio::test]
    async fn test_get_document_clearance_redaction_by_identity() {
        let app = router(test_state());

        // Readonly → Internal(1): secciones clasificadas redactadas.
        let resp_ro = app
            .clone()
            .oneshot(req_with_role(
                "/v1/documents/doc1",
                crate::security::auth::UserRole::Readonly,
            ))
            .await
            .unwrap();
        assert_eq!(resp_ro.status(), StatusCode::OK);
        let body_ro = resp_ro.into_body().collect().await.unwrap().to_bytes();
        let text_ro = String::from_utf8(body_ro.to_vec()).unwrap();
        assert!(text_ro.contains("[EMAIL]"));
        assert!(text_ro.contains("[REDACTED: Operational Directives]"));
        assert!(text_ro.contains("[REDACTED: Master Vault Keys]"));
        assert!(!text_ro.contains("0xDEADBEEF42"));

        // Admin → TopSecret(5): contenido completo.
        let resp_admin = app
            .oneshot(req_with_role(
                "/v1/documents/doc1",
                crate::security::auth::UserRole::Admin,
            ))
            .await
            .unwrap();
        assert_eq!(resp_admin.status(), StatusCode::OK);
        let body_admin = resp_admin.into_body().collect().await.unwrap().to_bytes();
        let text_admin = String::from_utf8(body_admin.to_vec()).unwrap();
        assert!(text_admin.contains("Executive Summary"));
        assert!(text_admin.contains("Operational Directives"));
        assert!(text_admin.contains("Master Vault Keys"));
        assert!(text_admin.contains("0xDEADBEEF42"));
        assert!(!text_admin.contains("[REDACTED: Master Vault Keys]"));
    }

    /// El header `X-Clearance` NO otorga acceso por sí solo: sin identidad el
    /// solicitante queda en Unclassified (a menos que el operador active el opt-in).
    #[tokio::test]
    async fn test_clearance_header_alone_does_not_grant_access() {
        if crate::adapters::inbound::http::middleware::clearance::trusts_clearance_header() {
            eprintln!("skip: XAVIER_CLEARANCE_TRUST_HEADER activo en este entorno");
            return;
        }
        let app = router(test_state());
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/v1/documents/doc1")
                    .header("X-Clearance", "5")
                    .header("clearance", "TOPSECRET")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(
            !text.contains("0xDEADBEEF42"),
            "el header no debe otorgar TopSecret"
        );
        assert!(text.contains("[REDACTED: Master Vault Keys]"));
    }

    /// Registers `node` under the wallet of `owner`, sending `public_key_hex`.
    async fn post_keyed_wallet_node(
        app: &Router,
        owner: &NodeIdentity,
        node_id: &str,
        public_key_hex: &str,
    ) -> StatusCode {
        let wallet = derive_wallet_id(&owner.public_key);
        let challenge = fetch_wallet_challenge(app, &wallet).await;
        let proof = sign_wallet_registration(owner, &challenge, node_id);
        let body = serde_json::json!({
            "node_id": node_id,
            "wallet_id": wallet,
            "name": "phone",
            "iroh_addr": "addr1",
            "public_key_hex": public_key_hex,
            "proof": proof,
        });
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/f12/private-mesh/nodes")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
    }

    /// Sync is delivered to the target node, never applied locally: without a
    /// configured transport the route refuses and writes nothing to disk.
    #[tokio::test]
    async fn test_private_mesh_sync_endpoint_success() {
        let state = test_state();
        let app = router(state.clone());
        let key = NodeIdentity::generate();
        let wallet = derive_wallet_id(&key.public_key);
        let target = NodeIdentity::generate();
        let target_id = target.node_id.as_str().to_string();
        assert_eq!(
            post_keyed_wallet_node(
                &app,
                &key,
                &target_id,
                &crate::crypto::hex_encode(&target.public_key)
            )
            .await,
            StatusCode::CREATED
        );

        let sync_challenge = fetch_wallet_challenge(&app, &wallet).await;
        let sync_proof = sign_wallet_action(&key, &sync_challenge, "sync", &target_id);
        let body = serde_json::json!({
            "wallet_id": wallet,
            "target_node": target_id,
            "proof": sync_proof,
            "memories": [{
                "path": "test/secret/doc.md",
                "content": "Super secret memory delta",
                "metadata": {"test": true},
                "created_at": 1700000000
            }]
        });

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/f12/private-mesh/sync")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            !state.data_dir.join("sync/memories").exists(),
            "sync must not write memory deltas on the sending node"
        );
    }

    #[tokio::test]
    async fn test_private_mesh_sync_requires_target_public_key() {
        let app = router(test_state());
        let key = NodeIdentity::generate();
        let wallet = derive_wallet_id(&key.public_key);
        let challenge = fetch_wallet_challenge(&app, &wallet).await;
        let proof = sign_wallet_registration(&key, &challenge, "xv1-b");
        assert_eq!(
            post_wallet_node(&app, &wallet, "xv1-b", &proof).await,
            StatusCode::CREATED
        );
        let resp = sync_request(&app, &wallet, &key, "xv1-b").await;
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn test_register_wallet_node_rejects_key_not_matching_node_id() {
        let app = router(test_state());
        let owner = NodeIdentity::generate();
        let node = NodeIdentity::generate();
        let other = NodeIdentity::generate();
        assert_eq!(
            post_keyed_wallet_node(
                &app,
                &owner,
                node.node_id.as_str(),
                &crate::crypto::hex_encode(&other.public_key)
            )
            .await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            post_keyed_wallet_node(&app, &owner, node.node_id.as_str(), "zz").await,
            StatusCode::BAD_REQUEST
        );
    }

    /// Posts a sync for `wallet_id` to `target`, signed by `key` for that target.
    async fn sync_request(
        app: &Router,
        wallet_id: &str,
        key: &NodeIdentity,
        target: &str,
    ) -> axum::response::Response {
        let challenge = fetch_wallet_challenge(app, wallet_id).await;
        let proof = sign_wallet_action(key, &challenge, "sync", target);
        let body = serde_json::json!({
            "wallet_id": wallet_id,
            "target_node": target,
            "proof": proof,
        });
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/f12/private-mesh/sync")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    /// The server builds its state with a node identity and gets a private sync
    /// transport; only a missing identity leaves sync unavailable.
    #[cfg(feature = "mesh")]
    #[tokio::test]
    async fn server_state_installs_private_sync_transport() {
        let dir = test_state().data_dir;
        let identity = Arc::new(NodeIdentity::generate());
        let store: Arc<dyn crate::memory::store::MemoryStore> =
            Arc::new(crate::memory::store::InMemoryMemoryStore::default());
        let state = F12State::for_server(dir.clone(), Some(identity), store.clone());
        assert!(matches!(
            state.private_sync.as_deref(),
            Some(SyncTransport::P2pIroh(_))
        ));
        assert!(F12State::for_server(dir, None, store)
            .private_sync
            .is_none());

        let offline_queue = state.offline_queue.clone();
        let app = router(state);
        let owner = NodeIdentity::generate();
        let wallet = derive_wallet_id(&owner.public_key);
        let target = NodeIdentity::generate();
        let target_id = target.node_id.as_str().to_string();
        assert_eq!(
            post_keyed_wallet_node(
                &app,
                &owner,
                &target_id,
                &crate::crypto::hex_encode(&target.public_key)
            )
            .await,
            StatusCode::CREATED
        );
        // The transport is used: an undialable address fails immediate delivery and queues
        // into the persistent offline queue (202 Accepted), not 503.
        let resp = sync_request(&app, &wallet, &owner, &target_id).await;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 64)
            .await
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["status"], "queued");
        assert_eq!(offline_queue.count().unwrap(), 1);
    }

    /// The production state runs a receiver on the same endpoint as the outbound
    /// transport, backed by the given store, advertising its address and
    /// accepting sealed sync only from nodes registered under the local wallet.
    #[cfg(feature = "mesh")]
    #[tokio::test]
    async fn server_state_starts_same_wallet_receiver() {
        use crate::mesh::iroh_transport::IrohTransport;

        let previous = std::env::var("XAVIER_MESH_LOCALHOST_ONLY").ok();
        std::env::set_var("XAVIER_MESH_LOCALHOST_ONLY", "1");
        let dir = test_state().data_dir;
        let identity = Arc::new(NodeIdentity::generate());
        let store: Arc<dyn crate::memory::store::MemoryStore> =
            Arc::new(crate::memory::store::InMemoryMemoryStore::default());
        let state = F12State::for_server(dir, Some(identity.clone()), store.clone());
        match previous {
            Some(v) => std::env::set_var("XAVIER_MESH_LOCALHOST_ONLY", v),
            None => std::env::remove_var("XAVIER_MESH_LOCALHOST_ONLY"),
        }

        let Some(SyncTransport::P2pIroh(outbound)) = state.private_sync.as_deref() else {
            panic!("outbound Iroh transport not installed");
        };
        assert!(outbound.has_sender_policy(), "sender policy not installed");
        let ReceiverStatus::Listening { addr } = state.private_sync_receiver().await else {
            panic!("receiver not listening");
        };
        assert_eq!(
            serde_json::to_string(&outbound.direct_addr().await.unwrap()).unwrap(),
            addr,
            "outbound and receiver share one endpoint"
        );

        let app = router(state.clone());
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/f12/private-mesh/receiver")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let info: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(info["iroh_addr"], addr.as_str());
        assert_eq!(info["node_id"], identity.node_id.as_str());

        let sender = Arc::new(NodeIdentity::generate());
        let sender_transport = IrohTransport::new_direct(
            sender.clone(),
            Arc::new(crate::memory::store::InMemoryMemoryStore::default()),
            std::iter::empty(),
        );
        let target: iroh::EndpointAddr = serde_json::from_str(&addr).unwrap();
        let payload = PrivateSyncPayload {
            memories: vec![PrivateMemoryDelta {
                path: "notes/receiver".into(),
                content: "applied by the production receiver".into(),
                metadata: serde_json::json!({}),
                created_at: jiff::Timestamp::now().as_second(),
            }],
            vectors: Vec::new(),
            snapshots: Vec::new(),
        };
        let send =
            || sender_transport.send_memory_sync(target.clone(), &identity.public_key, &payload);

        // Unregistered sender: rejected.
        let ack = send().await.unwrap();
        assert!(!ack.accepted, "unregistered sender must be rejected");

        // Sender registered under another wallet than the local node: rejected.
        let node = |id: &NodeId, wallet: &str| WalletNode {
            node_id: id.clone(),
            wallet_id: wallet.to_string(),
            name: "n".into(),
            iroh_addr: String::new(),
            last_seen: jiff::Timestamp::now(),
        };
        state
            .with_private_mesh(|mesh| {
                mesh.register_wallet_node(node(&identity.node_id, "wallet-a"), "wallet-a")
                    .unwrap();
                mesh.register_wallet_node(node(&sender.node_id, "wallet-b"), "wallet-b")
                    .unwrap();
            })
            .expect("private mesh registry");
        let ack = send().await.unwrap();
        assert!(!ack.accepted, "cross-wallet sender must be rejected");

        // A sender registered under the local node's wallet: accepted and
        // applied to the store passed to `for_server`.
        let peer = Arc::new(NodeIdentity::generate());
        state
            .with_private_mesh(|mesh| {
                mesh.register_wallet_node(node(&peer.node_id, "wallet-a"), "wallet-a")
                    .unwrap();
            })
            .expect("private mesh registry");
        let peer_transport = IrohTransport::new_direct(
            peer,
            Arc::new(crate::memory::store::InMemoryMemoryStore::default()),
            std::iter::empty(),
        );
        let ack = peer_transport
            .send_memory_sync(target.clone(), &identity.public_key, &payload)
            .await
            .unwrap();
        assert!(ack.accepted, "same-wallet sync rejected: {:?}", ack.reason);
        assert_eq!(ack.applied, 1);
        let applied = store
            .get("mesh-sync", "notes/receiver")
            .await
            .unwrap()
            .expect("applied to the store passed to for_server");
        assert_eq!(applied.content, "applied by the production receiver");
    }

    #[test]
    fn parse_mesh_sync_workspaces_always_includes_default() {
        let none = parse_mesh_sync_workspaces(None);
        assert_eq!(none, BTreeSet::from(["mesh-sync".to_string()]));

        let extras = parse_mesh_sync_workspaces(Some(" notes, ,work "));
        assert_eq!(
            extras,
            BTreeSet::from([
                "mesh-sync".to_string(),
                "notes".to_string(),
                "work".to_string(),
            ])
        );
    }

    #[test]
    fn same_wallet_policy_allows_only_configured_workspaces() {
        let state = test_state();
        let policy = SameWalletSenderPolicy {
            registry: state.registry.clone(),
            data_dir: state.data_dir.clone(),
            local_node: NodeId("local".into()),
            allowed_workspaces: BTreeSet::from(["mesh-sync".to_string(), "notes".to_string()]),
        };

        assert!(policy.allows_workspace_for("mesh-sync"));
        assert!(policy.allows_workspace_for("notes"));
        assert!(!policy.allows_workspace_for("victim"));
    }

    #[tokio::test]
    async fn test_private_mesh_sync_endpoint_requires_owner_proof() {
        let app = router(test_state());
        let owner = NodeIdentity::generate();
        let wallet = derive_wallet_id(&owner.public_key);
        let challenge = fetch_wallet_challenge(&app, &wallet).await;
        let proof = sign_wallet_registration(&owner, &challenge, "xv1-b");
        assert_eq!(
            post_wallet_node(&app, &wallet, "xv1-b", &proof).await,
            StatusCode::CREATED
        );

        // No proof in the body.
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/f12/private-mesh/sync")
                    .header("content-type", "application/json")
                    .body(Body::from(format!(
                        r#"{{"wallet_id": "{wallet}", "target_node": "xv1-b"}}"#
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // A proof from a different key for the same wallet.
        let intruder = NodeIdentity::generate();
        let resp = sync_request(&app, &wallet, &intruder, "xv1-b").await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn test_private_mesh_sync_endpoint_unregistered_node_not_found() {
        let app = router(test_state());
        let key = NodeIdentity::generate();
        let wallet = derive_wallet_id(&key.public_key);
        let resp = sync_request(&app, &wallet, &key, "xv1-unknown").await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_private_mesh_sync_endpoint_cross_wallet_forbidden() {
        let app = router(test_state());
        let owner = NodeIdentity::generate();
        let owner_wallet = derive_wallet_id(&owner.public_key);
        let challenge = fetch_wallet_challenge(&app, &owner_wallet).await;
        let proof = sign_wallet_registration(&owner, &challenge, "xv1-b");
        assert_eq!(
            post_wallet_node(&app, &owner_wallet, "xv1-b", &proof).await,
            StatusCode::CREATED
        );

        // The caller proves its own wallet, but the target belongs to the owner.
        let other = NodeIdentity::generate();
        let other_wallet = derive_wallet_id(&other.public_key);
        let resp = sync_request(&app, &other_wallet, &other, "xv1-b").await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    /// #4237, shipped wiring: minting through the CLI/HTTP entry point resolves
    /// the same directory `xavier serve` hands to `F12State`, so the join route
    /// redeems the secret.
    ///
    /// The state is built from `f12_data_dir_for(&workspace)` — the call the
    /// production router makes with the CLI state's root — while the secret is
    /// minted through `f12_data_dir()` (settings). The equality assertion is the
    /// agreement this test is about, not a restatement of a constructor body
    /// (#4237 review M3).
    #[tokio::test]
    async fn cli_minted_secret_joins_through_the_served_wiring() {
        let _env = crate::settings::tests::TempEnv::new();
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("workspace");
        std::env::set_var("XAVIER_WORKSPACE_DIR", &workspace);

        let mut settings = crate::settings::XavierSettings::default();
        settings.license.mesh_accepted = true;
        let config_path = tmp.path().join("xavier.config.json");
        std::fs::write(
            &config_path,
            serde_json::to_string_pretty(&settings).unwrap(),
        )
        .unwrap();
        std::env::set_var("XAVIER_CONFIG_PATH", &config_path);

        let store: Arc<dyn crate::memory::store::MemoryStore> =
            Arc::new(crate::memory::store::InMemoryMemoryStore::default());
        let served = F12State::for_server(
            crate::mesh::pairing_registry::f12_data_dir_for(&workspace),
            None,
            store,
        );
        let app = router(served.clone());

        assert_eq!(
            served.data_dir,
            crate::mesh::pairing_registry::f12_data_dir(),
            "the served F12 state must read the data dir the minting helper writes"
        );
        assert_eq!(
            crate::mesh::pairing_registry::registry_path_in(&served.data_dir),
            crate::mesh::pairing_registry::canonical_registry_path(),
            "the served registry file and the minting registry file must be one path"
        );

        let resp = post_json_as_admin(
            &app,
            "/v1/f12/networks",
            r#"{"id":"net-cli-1","name":"CLI Mint Net","owner_node":"node-owner"}"#,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);

        let secret = format!("secret-minted-via-cli-{}", ulid::Ulid::new());
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        // The entry point `xavier mesh pairing-code` and the HTTP mint endpoint use.
        PairingSecretRegistry::mint(&secret, now_secs + 3600)
            .expect("mint through the CLI entry point");

        let resp = post_json(
            &app,
            "/v1/f12/networks/net-cli-1/join",
            &format!(r#"{{"node_id":"node-cli-1","pairing_secret":"{secret}"}}"#),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    /// #4237: a secret minted through the shared helper (the one the CLI
    /// `mesh pairing-code` command and the HTTP mint endpoint call) is accepted
    /// by the join route. Before the fix minting wrote the config dir while this
    /// route read the data dir, so the join always answered 403.
    #[tokio::test]
    async fn join_accepts_a_secret_minted_through_the_shared_helper() {
        let state = test_state();
        let app = router(state.clone());

        let resp = post_json_as_admin(
            &app,
            "/v1/f12/networks",
            r#"{"id":"net-mint-1","name":"Mint Test Net","owner_node":"node-owner"}"#,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);

        let secret = "secret-minted-by-cli-helper-4237";
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        PairingSecretRegistry::mint_at_data_dir(&state.data_dir, secret, now_secs + 3600)
            .expect("mint pairing secret into the canonical data-dir registry");
        let canonical = crate::mesh::pairing_registry::registry_path_in(&state.data_dir);
        assert!(
            canonical.exists(),
            "minting must write the file the join route reads: {}",
            canonical.display()
        );

        let resp = post_json(
            &app,
            "/v1/f12/networks/net-mint-1/join",
            &format!(r#"{{"node_id":"node-mint-1","pairing_secret":"{secret}"}}"#),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let net: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(net["id"], "net-mint-1");

        // Single use: the same secret cannot join a second time.
        let resp = post_json(
            &app,
            "/v1/f12/networks/net-mint-1/join",
            &format!(r#"{{"node_id":"node-mint-2","pairing_secret":"{secret}"}}"#),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn test_join_network_success_and_failures() {
        let state = test_state();
        let app = router(state.clone());

        // 1. Create a network
        let create_req =
            r#"{"id": "net-join-1", "name": "Join Test Net", "owner_node": "node-owner"}"#;
        let resp = post_json_as_admin(&app, "/v1/f12/networks", create_req).await;
        assert_eq!(resp.status(), StatusCode::CREATED);

        // 2. Register pairing secret in PairingSecretRegistry
        let mut pairing_reg =
            PairingSecretRegistry::load_from(state.data_dir.join("mesh/pairing-secrets.json"))
                .unwrap();
        let secret = "secret-valid-123".to_string();
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        pairing_reg
            .register_secret(secret.clone(), now_secs + 3600)
            .unwrap();

        // 3. Test invalid ID format (path traversal or forbidden chars)
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/f12/networks/net..bad/join")
                    .header("content-type", "application/json")
                    .body(Body::from(format!(
                        r#"{{"node_id": "node-join-1", "pairing_secret": "{}"}}"#,
                        secret
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // 4. Test invalid visibility string
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/f12/networks/net-join-1/join")
                    .header("content-type", "application/json")
                    .body(Body::from(format!(
                        r#"{{"node_id": "node-join-1", "pairing_secret": "{}", "visibility": "invalid_vis"}}"#,
                        secret
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // 5. Test forbidden with invalid pairing secret
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/f12/networks/net-join-1/join")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"node_id": "node-join-1", "pairing_secret": "wrong-secret"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // 6. Successful join with valid secret and visibility
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/f12/networks/net-join-1/join")
                    .header("content-type", "application/json")
                    .body(Body::from(format!(
                        r#"{{"node_id": "node-join-1", "pairing_secret": "{}", "visibility": "public"}}"#,
                        secret
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let net: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(net["id"], "net-join-1");
        let members: Vec<String> = serde_json::from_value(net["members"].clone()).unwrap();
        assert!(members.contains(&"node-join-1".to_string()));

        // 7. Duplicate join attempt should fail with CONFLICT (since secret consumed, secret check fails first -> FORBIDDEN)
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/f12/networks/net-join-1/join")
                    .header("content-type", "application/json")
                    .body(Body::from(format!(
                        r#"{{"node_id": "node-join-1", "pairing_secret": "{}"}}"#,
                        secret
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn test_list_networks_with_visibility_query_filter() {
        let app = router(test_state());

        // Create network
        let create_req = r#"{"id": "net-vis-1", "name": "Vis Net", "owner_node": "node-owner"}"#;
        let resp = post_json_as_admin(&app, "/v1/f12/networks", create_req).await;
        assert_eq!(resp.status(), StatusCode::CREATED);

        // Invalid visibility filter -> BAD_REQUEST
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/f12/networks?visibility=unknown")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // Public visibility filter -> OK (returns empty list because private mesh networks are Private)
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/f12/networks?visibility=public")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let pub_nets: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert!(pub_nets.is_empty());

        // Private visibility filter -> OK (returns the created network)
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/v1/f12/networks?visibility=private")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let priv_nets: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert_eq!(priv_nets.len(), 1);
        assert_eq!(priv_nets[0]["id"], "net-vis-1");
    }

    // ---------- registry load failures (issue #4153) ----------

    async fn get_uri(app: &Router, uri: &str) -> axum::response::Response {
        app.clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    async fn post_json(app: &Router, uri: &str, body: &str) -> axum::response::Response {
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn post_json_with_role(
        app: &Router,
        uri: &str,
        body: &str,
        role: Option<crate::security::auth::UserRole>,
    ) -> axum::response::Response {
        let mut req = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        if let Some(role) = role {
            req.extensions_mut().insert(Claims::new(
                format!("test-{role:?}"),
                format!("test-{role:?}@example.com"),
                role,
                jiff::Span::new().hours(1),
            ));
        }
        app.clone().oneshot(req).await.unwrap()
    }

    async fn post_json_as_admin(app: &Router, uri: &str, body: &str) -> axum::response::Response {
        post_json_with_role(app, uri, body, Some(crate::security::auth::UserRole::Admin)).await
    }

    async fn error_json(resp: axum::response::Response) -> serde_json::Value {
        let status = resp.status();
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&body)
            .unwrap_or_else(|e| panic!("{status} body is not the JSON error: {e}"))
    }

    fn set_mtime(path: &FsPath, at: std::time::SystemTime) {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(at))
            .unwrap();
    }

    #[tokio::test]
    async fn corrupt_private_mesh_registry_answers_503_without_panicking() {
        let state = test_state();
        std::fs::write(
            state.data_dir.join("mesh/private-mesh.json"),
            r#"{"nodes":[0,}"#,
        )
        .unwrap();
        let app = router(state);

        for attempt in 1..=2 {
            let resp = get_uri(&app, "/v1/f12/networks").await;
            assert_eq!(
                resp.status(),
                StatusCode::SERVICE_UNAVAILABLE,
                "attempt {attempt}"
            );
            let body = error_json(resp).await;
            assert_eq!(body["status"], "error");
            assert_eq!(body["code"], "SERVICE_UNAVAILABLE");
            assert_eq!(body["message"], "private mesh registry unavailable");
            // The on-disk path and the parse error stay in the log.
            let text = body.to_string();
            assert!(!text.contains("private-mesh.json"), "{text}");
        }
    }

    #[tokio::test]
    async fn corrupt_public_directory_answers_503() {
        let state = test_state();
        std::fs::write(
            state.data_dir.join("mesh/public-directory.json"),
            "{ not json",
        )
        .unwrap();
        let app = router(state);

        let resp = get_uri(&app, "/v1/f12/directory").await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = error_json(resp).await;
        assert_eq!(body["code"], "SERVICE_UNAVAILABLE");
        assert_eq!(body["message"], "public directory unavailable");
    }

    #[tokio::test]
    async fn corrupt_groups_registry_answers_503() {
        let state = test_state();
        std::fs::write(state.data_dir.join("security/groups.json"), "{ not json").unwrap();
        let app = router(state);

        let resp = post_json(&app, "/v1/f12/groups", r#"{"id":"g1","name":"test"}"#).await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = error_json(resp).await;
        assert_eq!(body["code"], "SERVICE_UNAVAILABLE");
        assert_eq!(body["message"], "groups registry unavailable");
    }

    #[tokio::test]
    async fn corrupt_pairing_secrets_answer_503() {
        let state = test_state();
        std::fs::write(
            state.data_dir.join("mesh/pairing-secrets.json"),
            "{ not json",
        )
        .unwrap();
        let app = router(state);

        let resp = post_json(
            &app,
            "/v1/f12/networks/net-x/join",
            r#"{"node_id":"n1","pairing_secret":"s"}"#,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = error_json(resp).await;
        assert_eq!(body["code"], "SERVICE_UNAVAILABLE");
        assert_eq!(body["message"], "pairing secret registry unavailable");
    }

    /// An absent file is not a load failure: an empty registry is served, and
    /// `<data_dir>/mesh/private-mesh.json` is created by `load_or_create`.
    #[tokio::test]
    async fn missing_registry_files_keep_the_empty_fallback() {
        let state = test_state();
        let mesh_path = state.data_dir.join("mesh/private-mesh.json");
        assert!(!mesh_path.exists());
        let app = router(state);

        let resp = get_uri(&app, "/v1/f12/networks").await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let nets: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert!(nets.is_empty());
        assert!(
            mesh_path.exists(),
            "load_or_create persists an empty registry"
        );

        let resp = get_uri(&app, "/v1/f12/directory").await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let nodes: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert!(nodes.is_empty());

        let resp = post_json(&app, "/v1/f12/groups", r#"{"id":"g1","name":"test"}"#).await;
        assert_eq!(resp.status(), StatusCode::CREATED);

        // No pairing secret is registered, so the join is refused (not unavailable).
        let resp = post_json(
            &app,
            "/v1/f12/networks/net-x/join",
            r#"{"node_id":"n1","pairing_secret":"s"}"#,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    /// A file written by an earlier process still loads: same routes, same JSON.
    #[tokio::test]
    async fn valid_private_mesh_file_still_loads() {
        let state = test_state();
        let app = router(state.clone());
        let resp = post_json_as_admin(
            &app,
            "/v1/f12/networks",
            r#"{"id":"net-valid","name":"Valid","owner_node":"n0"}"#,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);

        let path = state.data_dir.join("mesh/private-mesh.json");
        let raw = std::fs::read_to_string(&path).unwrap();
        serde_json::from_str::<serde_json::Value>(&raw).expect("persisted registry is valid JSON");

        // A fresh state over the same data dir reads the file back.
        let app = router(F12State::new(state.data_dir.clone()));
        let resp = get_uri(&app, "/v1/f12/networks").await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let nets: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert_eq!(nets.len(), 1);
        assert_eq!(nets[0]["id"], "net-valid");
    }

    /// A failure is cached by file stamp: the same bytes are not re-read, and
    /// repairing the file (new mtime) recovers without a restart.
    #[tokio::test]
    async fn repaired_corrupt_registry_recovers_without_restart() {
        let state = test_state();
        let path = state.data_dir.join("mesh/private-mesh.json");
        let corrupt = r#"{ "nodes": [ }"#;
        let valid = r#"{ "nodes": [] }"#;
        let width = corrupt.len().max(valid.len());
        let corrupt = format!("{corrupt:<width$}");
        let valid = format!("{valid:<width$}");
        assert_eq!(corrupt.len(), valid.len());

        let stamp =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        std::fs::write(&path, &corrupt).unwrap();
        set_mtime(&path, stamp);
        let app = router(state);

        let resp = get_uri(&app, "/v1/f12/networks").await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);

        // Same length and mtime: the cached failure answers without re-reading.
        std::fs::write(&path, &valid).unwrap();
        set_mtime(&path, stamp);
        let resp = get_uri(&app, "/v1/f12/networks").await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);

        // A new stamp allows one retry, which succeeds.
        set_mtime(&path, stamp + std::time::Duration::from_secs(1));
        let resp = get_uri(&app, "/v1/f12/networks").await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn f12_network_admin_routes_fail_closed_without_admin_claims() {
        use crate::security::auth::UserRole;

        let app = router(test_state());
        let net_body = r#"{"id":"net-rbac-f12","name":"RBAC F12 Net","owner_node":"node-owner"}"#;

        // 1. POST /v1/f12/networks rejects missing claims, Readonly, and User
        for role in [None, Some(UserRole::Readonly), Some(UserRole::User)] {
            let resp = post_json_with_role(&app, "/v1/f12/networks", net_body, role).await;
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "POST /v1/f12/networks must reject {role:?}"
            );
        }
        let resp = post_json_as_admin(&app, "/v1/f12/networks", net_body).await;
        assert_eq!(resp.status(), StatusCode::CREATED);

        // 2. POST /v1/f12/networks/{id}/members rejects missing claims, Readonly, and User
        let member_body = r#"{"node_id":"node-member-1"}"#;
        for role in [None, Some(UserRole::Readonly), Some(UserRole::User)] {
            let resp = post_json_with_role(
                &app,
                "/v1/f12/networks/net-rbac-f12/members",
                member_body,
                role,
            )
            .await;
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "POST /v1/f12/networks/{{id}}/members must reject {role:?}"
            );
        }
        let resp =
            post_json_as_admin(&app, "/v1/f12/networks/net-rbac-f12/members", member_body).await;
        assert_eq!(resp.status(), StatusCode::OK);

        // 3. POST /v1/f12/networks/{id}/grants rejects missing claims, Readonly, and User
        let grant_body =
            r#"{"resource_id":"res-1","target_node":"node-member-1","permission":"manage"}"#;
        for role in [None, Some(UserRole::Readonly), Some(UserRole::User)] {
            let resp = post_json_with_role(
                &app,
                "/v1/f12/networks/net-rbac-f12/grants",
                grant_body,
                role,
            )
            .await;
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "POST /v1/f12/networks/{{id}}/grants must reject {role:?}"
            );
        }
        let resp =
            post_json_as_admin(&app, "/v1/f12/networks/net-rbac-f12/grants", grant_body).await;
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let grant: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let grant_id = grant["id"].as_str().expect("grant id");

        // 4. DELETE /v1/f12/networks/{id}/grants/{grant_id} rejects missing claims, Readonly, and User
        let revoke_uri = format!("/v1/f12/networks/net-rbac-f12/grants/{grant_id}");
        for role in [None, Some(UserRole::Readonly), Some(UserRole::User)] {
            let mut req = Request::builder()
                .method("DELETE")
                .uri(&revoke_uri)
                .body(Body::empty())
                .unwrap();
            if let Some(r) = role {
                req.extensions_mut().insert(Claims::new(
                    format!("test-{r:?}"),
                    format!("test-{r:?}@example.com"),
                    r,
                    jiff::Span::new().hours(1),
                ));
            }
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "DELETE /v1/f12/networks/{{id}}/grants/{{grant_id}} must reject {role:?}"
            );
        }
        let mut admin_revoke = Request::builder()
            .method("DELETE")
            .uri(&revoke_uri)
            .body(Body::empty())
            .unwrap();
        admin_revoke.extensions_mut().insert(Claims::new(
            "test-admin".to_string(),
            "admin@example.com".to_string(),
            UserRole::Admin,
            jiff::Span::new().hours(1),
        ));
        let resp = app.clone().oneshot(admin_revoke).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 5. GET /v1/f12/networks remains accessible for Readonly and User
        for role in [UserRole::Readonly, UserRole::User] {
            let resp = app
                .clone()
                .oneshot(req_with_role("/v1/f12/networks", role))
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
        }
    }

    #[tokio::test]
    async fn test_offline_queue_drain_idle_zero_polls_and_wakes_on_enqueue() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        tokio::time::pause();

        let state = test_state();
        let poll_count = Arc::new(AtomicUsize::new(0));
        let transport = Arc::new(SyncTransport::P2P(
            crate::mesh::transport::MeshTransport::new(Arc::new(NodeIdentity::generate())),
        ));

        let drain_handle = tokio::spawn(run_offline_queue_drain(
            state.offline_queue.clone(),
            state.offline_queue_notify.clone(),
            state.registry.clone(),
            state.data_dir.clone(),
            transport,
            Some(poll_count.clone()),
        ));

        // Let the initial startup check complete and park on `notify.notified()`.
        for _ in 0..100 {
            if poll_count.load(Ordering::SeqCst) >= 1 {
                break;
            }
            tokio::task::yield_now().await;
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        // Give the task a chance to park after its initial blocking query returns.
        for _ in 0..10 {
            tokio::task::yield_now().await;
            std::thread::sleep(std::time::Duration::from_millis(2));
        }

        let polls_before_idle = poll_count.load(Ordering::SeqCst);
        assert_eq!(
            polls_before_idle, 1,
            "expected a single startup check before parking on empty queue"
        );

        // Advance 60 simulated seconds with an empty queue: zero dequeue_retryable polls.
        for _ in 0..60 {
            tokio::time::advance(std::time::Duration::from_secs(1)).await;
            tokio::task::yield_now().await;
        }
        assert_eq!(
            poll_count.load(Ordering::SeqCst),
            polls_before_idle,
            "idle drain loop must execute zero dequeue_retryable polls over 60 simulated seconds"
        );

        // Enqueue a message and notify: the drain worker must wake promptly without waiting on timers.
        state
            .offline_queue
            .enqueue(
                "peer-wake",
                b"corrupt-payload-for-fast-drain".to_vec(),
                None,
            )
            .unwrap();
        state.offline_queue_notify.notify_one();

        for _ in 0..100 {
            if poll_count.load(Ordering::SeqCst) > polls_before_idle
                && state.offline_queue.count().unwrap() == 0
            {
                break;
            }
            tokio::task::yield_now().await;
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        assert!(
            poll_count.load(Ordering::SeqCst) > polls_before_idle,
            "drain worker must wake promptly after enqueue + notify"
        );
        assert_eq!(
            state.offline_queue.count().unwrap(),
            0,
            "drain worker must process the newly enqueued item after waking"
        );

        drain_handle.abort();
    }
}

#[cfg(test)]
mod load_failure_cache_tests {
    use super::{load_state, LOAD_FAILURE_RETRY_AFTER};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_cached_failure_is_retried_after_the_window_even_without_a_stamp_change() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("registry.json");
        std::fs::write(&path, b"not json").expect("write");

        let mut failures = HashMap::new();
        let fail = |_p: &std::path::Path| -> anyhow::Result<u32> {
            CALLS.fetch_add(1, Ordering::SeqCst);
            Err(anyhow::anyhow!("corrupt"))
        };

        assert!(load_state(&mut failures, "test registry", &path, fail).is_err());
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);

        // Same stamp, inside the window: served from the cache, no new read.
        assert!(load_state(&mut failures, "test registry", &path, fail).is_err());
        assert_eq!(
            CALLS.load(Ordering::SeqCst),
            1,
            "cached failure must not re-read"
        );

        // Same stamp, after the window: retried, so a fix that does not touch
        // the file (permissions, disk full) recovers without a restart.
        std::thread::sleep(LOAD_FAILURE_RETRY_AFTER + std::time::Duration::from_millis(20));
        assert!(load_state(&mut failures, "test registry", &path, fail).is_err());
        assert_eq!(
            CALLS.load(Ordering::SeqCst),
            2,
            "failure must be retried after the window"
        );
    }
}
