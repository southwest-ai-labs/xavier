use crate::cli::server::json_response;
use crate::cli::state::CliState;
use axum::{
    body::Bytes,
    extract::{Json, Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use tracing::info;
use uuid::Uuid;
use xavier::enterprise::rbac::Role;
use xavier::memory::schema::{ClearanceLevel, FederatedSearchRequest};
use xavier::mesh::data_consent::WorkspaceQueryGrant;
use xavier::mesh::{
    acl::{MeshAcl, NodeAclEntry},
    MeshMaturityReport, NodeId, NodeIdentity, PeerInfo, PeerRegistry,
};

#[derive(Debug, Serialize, Deserialize)]
pub struct PeerResponse {
    pub node_id: String,
    pub alias: Option<String>,
    pub endpoint_url: String,
    pub role: Role,
    pub clearance: ClearanceLevel,
    pub last_seen_at: Option<i64>,
    pub sync_enabled: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PeerListResponse {
    pub peers: Vec<PeerResponse>,
    pub local_node_id: String,
}

#[derive(Debug, Deserialize)]
pub struct PairRequest {
    pub code: String,
}

#[derive(Debug, Deserialize)]
pub struct AddPeerRequest {
    pub node_id: String,
    pub endpoint_url: String,
    pub alias: Option<String>,
    pub public_key_hex: Option<String>,
    pub is_cloud: Option<bool>,
    pub sync_enabled: Option<bool>,
    pub iroh_addr: Option<String>,
    pub capabilities: Option<Vec<String>>,
}

/// Add peer handler.
pub async fn add_peer_handler(Json(payload): Json<AddPeerRequest>) -> impl IntoResponse {
    // License check
    let settings = xavier::settings::XavierSettings::current();
    if let Err(e) = xavier::security::license::require_mesh_license(&settings) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }

    let node_id = match NodeId::parse(&payload.node_id) {
        Ok(id) => id,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    if let Err(msg) =
        xavier::adapters::inbound::http::handlers::sync::validate_peer_url(&payload.endpoint_url)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response();
    }

    let mut registry = match PeerRegistry::load() {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let peer = PeerInfo {
        node_id: node_id.clone(),
        alias: payload.alias,
        endpoint_url: payload.endpoint_url,
        public_key_hex: payload.public_key_hex.unwrap_or_default(),
        added_at: jiff::Timestamp::now().as_second(),
        last_seen_at: Some(jiff::Timestamp::now().as_second()),
        sync_enabled: payload.sync_enabled.unwrap_or(true),
        is_cloud: payload.is_cloud.unwrap_or(false),
        iroh_addr: payload.iroh_addr,
        shared_workspace_ids: Vec::new(),
        shared_workspace_tokens: std::collections::HashMap::new(),
        capabilities: payload.capabilities.unwrap_or_default(),
    };

    if let Err(e) = registry.add_peer(peer) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response();
    }

    // Ensure default ACL entry exists
    let mut acl = match MeshAcl::load() {
        Ok(a) => a,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    if acl.get_entry(&node_id).is_none() {
        let _ = acl.set_entry(
            node_id.clone(),
            NodeAclEntry {
                role: Role::Viewer,
                clearance: ClearanceLevel::Unclassified,
                namespaces: None,
                public_key_hex: String::new(),
                namespace_acl: None,
            },
        );
    }

    info!("Added peer {}", node_id);
    (
        StatusCode::OK,
        Json(serde_json::json!({ "status": "ok", "node_id": node_id.0 })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
pub struct UpdateAclRequest {
    pub role: Role,
    pub clearance: ClearanceLevel,
}

#[derive(Debug, Serialize)]
pub struct PairingCodeResponse {
    pub code: String,
    pub secret: String,
}

/// List peers handler.
pub async fn list_peers_handler() -> impl IntoResponse {
    // License check
    let settings = xavier::settings::XavierSettings::current();
    if let Err(e) = xavier::security::license::require_mesh_license(&settings) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }

    let registry = match PeerRegistry::load() {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };
    let acl = match MeshAcl::load() {
        Ok(a) => a,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };
    let identity = match NodeIdentity::load_or_create() {
        Ok(id) => id,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let peers = registry
        .list_peers()
        .into_iter()
        .map(|p| {
            let entry = acl.get_entry(&p.node_id);
            PeerResponse {
                node_id: p.node_id.0.clone(),
                alias: p.alias.clone(),
                endpoint_url: p.endpoint_url.clone(),
                role: entry
                    .as_ref()
                    .map(|e| e.role.clone())
                    .unwrap_or(Role::Viewer),
                clearance: entry
                    .as_ref()
                    .map(|e| e.clearance)
                    .unwrap_or(ClearanceLevel::Unclassified),
                last_seen_at: p.last_seen_at,
                sync_enabled: p.sync_enabled,
            }
        })
        .collect();

    Json(PeerListResponse {
        peers,
        local_node_id: identity.node_id.0,
    })
    .into_response()
}

/// Whether the request presents this node's root token (the credential
/// `auth_middleware` maps to Admin claims).
///
/// Only consulted when no Claims extension is present, i.e. when this handler
/// is mounted without `auth_middleware` (bare test routers); the production
/// router always inserts Claims before the handler runs. Fail-closed: a
/// missing header, a mismatch, or an unconfigured node token never passes.
fn presented_root_token(headers: &HeaderMap) -> bool {
    use subtle::ConstantTimeEq;
    let provided = headers
        .get("X-Xavier-Token")
        .and_then(|value| value.to_str().ok())
        .or_else(|| {
            headers
                .get("Authorization")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("Bearer "))
        });
    let Some(provided) = provided else {
        return false;
    };
    let expected = crate::cli::config::resolve_http_token().unwrap_or_default();
    if expected.trim().is_empty() {
        return false;
    }
    if provided.len() != expected.len() {
        let _ = expected.as_bytes().ct_eq(expected.as_bytes());
        return false;
    }
    provided.as_bytes().ct_eq(expected.as_bytes()).into()
}

/// Generate pairing code handler.
///
/// Gated exactly like `pair` (`require_permission(can_edit_config)` in the
/// production router): only an Admin caller may mint a pairing secret.
/// Fail-closed (#4260) — a caller whose Claims do not hold `can_edit_config`,
/// or who presents no credential at all, is rejected with 403 before any
/// license, identity, or registry work happens.
pub async fn generate_pairing_code_handler(
    claims: Option<axum::Extension<xavier::security::auth::Claims>>,
    headers: HeaderMap,
    Json(payload): Json<serde_json::Value>,
) -> impl IntoResponse {
    use xavier::security::auth::Permission;
    let (allowed, message) = match &claims {
        Some(axum::Extension(claims)) => (
            claims.role.can_edit_config(),
            "Forbidden: Insufficient permissions",
        ),
        None => (
            presented_root_token(&headers),
            "Forbidden: Missing authentication claims",
        ),
    };
    if !allowed {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "status": "error", "message": message })),
        )
            .into_response();
    }

    // License check
    let settings = xavier::settings::XavierSettings::current();
    if let Err(e) = xavier::security::license::require_mesh_license(&settings) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }

    let endpoint = payload
        .get("endpoint")
        .and_then(|v| v.as_str())
        .unwrap_or("http://localhost:8006");
    let identity = match NodeIdentity::load_or_create() {
        Ok(id) => id,
        Err(e) => {
            // The path/IO detail stays in the log; the response is generic.
            tracing::error!(error = %e, "failed to load the node identity for minting");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "Failed to load the node identity" })),
            )
                .into_response();
        }
    };

    let (code, secret) = xavier::mesh::pairing::generate_pairing_code(
        identity.node_id.clone(),
        endpoint.to_string(),
        xavier::crypto::hex_encode(&identity.public_key),
    );

    let now = jiff::Timestamp::now().as_second().max(0) as u64;
    // Canonical data-dir registry: the same file the join route reads (#4237).
    if let Err(error) =
        xavier::mesh::pairing_registry::PairingSecretRegistry::mint(&secret, now + 3600)
    {
        // A code whose secret never landed can never be redeemed, so answer the
        // failure instead of handing out a dead code (#4237 review).
        tracing::error!(error = %error, "failed to persist the minted pairing secret");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "Failed to persist the pairing secret" })),
        )
            .into_response();
    }

    Json(PairingCodeResponse { code, secret }).into_response()
}

#[derive(Debug, Serialize)]
pub struct DecodedPairingCodeResponse {
    pub node_id: String,
    pub endpoint: String,
}

/// Decode pairing code handler.
pub async fn decode_pairing_code_handler(Json(payload): Json<PairRequest>) -> impl IntoResponse {
    // License check
    let settings = xavier::settings::XavierSettings::current();
    if let Err(e) = xavier::security::license::require_mesh_license(&settings) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }

    match xavier::mesh::pairing::decode_pairing_code(&payload.code) {
        Ok(data) => Json(DecodedPairingCodeResponse {
            node_id: data.node_id.0,
            endpoint: data.endpoint,
        })
        .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

/// Pair peer handler.
pub async fn pair_peer_handler(Json(payload): Json<PairRequest>) -> impl IntoResponse {
    // License check
    let settings = xavier::settings::XavierSettings::current();
    if let Err(e) = xavier::security::license::require_mesh_license(&settings) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }

    let data = match xavier::mesh::pairing::decode_pairing_code(&payload.code) {
        Ok(d) => d,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let mut registry = match PeerRegistry::load() {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let peer = PeerInfo {
        node_id: data.node_id.clone(),
        alias: None,
        endpoint_url: data.endpoint.clone(),
        public_key_hex: data.public_key_hex.clone(),
        added_at: jiff::Timestamp::now().as_second(),
        last_seen_at: None,
        sync_enabled: true,
        is_cloud: false,
        iroh_addr: None,
        shared_workspace_ids: Vec::new(),
        shared_workspace_tokens: std::collections::HashMap::new(),
        capabilities: Vec::new(),
    };

    if let Err(e) = registry.add_peer(peer) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response();
    }

    // Default ACL for new paired peer
    let mut acl = match MeshAcl::load() {
        Ok(a) => a,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    if let Err(e) = acl.set_entry(
        data.node_id.clone(),
        NodeAclEntry {
            role: Role::Viewer,
            clearance: ClearanceLevel::Unclassified,
            namespaces: None,
            public_key_hex: data.public_key_hex.clone(),
            namespace_acl: None,
        },
    ) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response();
    }

    info!("Paired with node {}", data.node_id);
    (
        StatusCode::OK,
        Json(serde_json::json!({ "status": "ok", "node_id": data.node_id.0 })),
    )
        .into_response()
}

/// Update peer acl handler.
pub async fn update_peer_acl_handler(
    Path(node_id): Path<String>,
    Json(payload): Json<UpdateAclRequest>,
) -> impl IntoResponse {
    // License check
    let settings = xavier::settings::XavierSettings::current();
    if let Err(e) = xavier::security::license::require_mesh_license(&settings) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }

    let node_id = NodeId(node_id);
    let mut acl = match MeshAcl::load() {
        Ok(a) => a,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let existing = acl.get_entry(&node_id).cloned();

    if let Err(e) = acl.set_entry(
        node_id.clone(),
        NodeAclEntry {
            role: payload.role,
            clearance: payload.clearance,
            namespaces: existing.as_ref().and_then(|entry| entry.namespaces.clone()),
            public_key_hex: existing
                .as_ref()
                .map(|entry| entry.public_key_hex.clone())
                .unwrap_or_default(),
            namespace_acl: existing
                .as_ref()
                .and_then(|entry| entry.namespace_acl.clone()),
        },
    ) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response();
    }

    (StatusCode::OK, Json(serde_json::json!({ "status": "ok" }))).into_response()
}

#[derive(Debug, Deserialize)]
pub struct RevokeConsentRequest {
    pub token_id: String,
}

/// Revoke consent handler.
pub async fn revoke_consent_handler(
    Json(payload): Json<RevokeConsentRequest>,
) -> impl IntoResponse {
    let settings = xavier::settings::XavierSettings::current();
    if let Err(e) = xavier::security::license::require_mesh_license(&settings) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }

    match xavier::mesh::DataConsentManager::revoke_consent(&payload.token_id) {
        Ok(_) => (
            StatusCode::OK,
            Json(serde_json::json!({ "status": "ok", "message": "Consent revoked successfully" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Failed to revoke consent: {}", e) })),
        )
            .into_response(),
    }
}

/// List consents handler.
pub async fn list_consents_handler() -> impl IntoResponse {
    let settings = xavier::settings::XavierSettings::current();
    if let Err(e) = xavier::security::license::require_mesh_license(&settings) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }

    match xavier::mesh::DataConsentManager::list_active_consents() {
        Ok(consents) => (
            StatusCode::OK,
            Json(serde_json::json!({ "active_consents": consents })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Failed to list active consents: {}", e) })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct CreateBridgeRequest {
    pub source_db: String,
    pub source_namespace: String,
    pub target_db: String,
    pub bridge_kind: xavier::mesh::BridgeKind,
    pub acl: Vec<String>,
}

/// Create bridge handler.
pub async fn create_bridge_handler(Json(payload): Json<CreateBridgeRequest>) -> impl IntoResponse {
    let settings = xavier::settings::XavierSettings::current();
    if let Err(e) = xavier::security::license::require_mesh_license(&settings) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }

    let mut registry = match xavier::mesh::BridgeRegistry::load() {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let id = uuid::Uuid::new_v4().to_string();
    let bridge = xavier::mesh::ContextBridge {
        id,
        source_db: payload.source_db,
        source_namespace: payload.source_namespace,
        target_db: payload.target_db,
        bridge_kind: payload.bridge_kind,
        acl: payload.acl,
    };

    if let Err(e) = registry.add_bridge(bridge.clone()) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response();
    }

    (StatusCode::CREATED, Json(bridge)).into_response()
}

/// List bridges handler.
pub async fn list_bridges_handler() -> impl IntoResponse {
    let settings = xavier::settings::XavierSettings::current();
    if let Err(e) = xavier::security::license::require_mesh_license(&settings) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }

    let registry = match xavier::mesh::BridgeRegistry::load() {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    Json(registry.list_bridges()).into_response()
}

/// Delete bridge handler.
pub async fn delete_bridge_handler(Path(id): Path<String>) -> impl IntoResponse {
    let settings = xavier::settings::XavierSettings::current();
    if let Err(e) = xavier::security::license::require_mesh_license(&settings) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }

    let mut registry = match xavier::mesh::BridgeRegistry::load() {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    if let Err(e) = registry.remove_bridge(&id) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response();
    }

    Json(serde_json::json!({ "status": "ok" })).into_response()
}

#[derive(Debug, Deserialize)]
pub struct ShareWorkspaceRequest {
    pub workspace_id: String,
    pub grantee_node_id: String,
    #[serde(default)]
    pub allowed_federation: Vec<String>,
    pub namespaces: Option<Vec<String>>,
    #[serde(default)]
    pub clearance: Option<ClearanceLevel>,
}

#[derive(Debug, Serialize)]
pub struct ShareWorkspaceResponse {
    pub token: String,
}

#[derive(Debug, Deserialize)]
pub struct JoinWorkspaceRequest {
    pub token: String,
}

#[derive(Debug, Serialize)]
pub struct JoinWorkspaceResponse {
    pub status: String,
    pub node_id: String,
    pub workspace_id: String,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct QueryWorkspaceRequest {
    pub token: String,
    pub request_id: Option<Uuid>,
    pub query: String,
    pub limit: Option<usize>,
    #[serde(default)]
    pub federated: Option<FederatedSearchRequest>,
}

const QUERY_TIMESTAMP_HEADER: &str = "x-xavier-mesh-timestamp";
const QUERY_SIGNATURE_HEADER: &str = "x-xavier-mesh-signature";
pub(crate) const MAX_QUERY_HOPS: u8 = 2;
const QUERY_WINDOW_SECONDS: u64 = 300;
static WORKSPACE_QUERY_CLIENT: LazyLock<Option<reqwest::Client>> = LazyLock::new(|| {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|error| tracing::warn!(%error, "Unable to initialize mesh query client"))
        .ok()
});
static SEEN_WORKSPACE_QUERIES: LazyLock<Mutex<VecDeque<(Uuid, Instant)>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));

fn claim_workspace_query(id: Uuid) -> bool {
    let mut seen = SEEN_WORKSPACE_QUERIES.lock().expect("query cache lock");
    let now = Instant::now();
    seen.retain(|(_, first_seen)| {
        now.duration_since(*first_seen) < Duration::from_secs(QUERY_WINDOW_SECONDS)
    });
    if let Some(index) = seen.iter().position(|(seen_id, _)| *seen_id == id) {
        let entry = seen.remove(index).expect("matched query id");
        seen.push_back(entry);
        return false;
    }
    if seen.len() >= 1024 {
        seen.pop_front();
    }
    seen.push_back((id, now));
    true
}

fn workspace_query_proof(token_id: &str, body: &[u8], timestamp: i64) -> Vec<u8> {
    let mut message = b"xavier:mesh-workspace-query:v1\0".to_vec();
    message.extend_from_slice(token_id.as_bytes());
    message.extend_from_slice(&Sha256::digest(body));
    message.extend_from_slice(&timestamp.to_be_bytes());
    message
}

fn grant_allows(
    grant: &WorkspaceQueryGrant,
    path: &str,
    clearance: ClearanceLevel,
    metadata: &serde_json::Value,
) -> bool {
    let path = path.trim_end_matches('/');
    let namespace_allowed = grant.namespaces.as_ref().is_none_or(|namespaces| {
        namespaces.iter().any(|namespace| {
            let namespace = namespace.trim_end_matches('/');
            path == namespace
                || path
                    .strip_prefix(namespace)
                    .is_some_and(|suffix| suffix.starts_with('/'))
        })
    });
    let clearance = clearance.max(xavier::security::clearance::level_from_metadata(metadata));
    namespace_allowed && xavier::security::clearance::can_access(grant.clearance, clearance)
}

fn registered_query_key(node: &NodeId) -> Option<Vec<u8>> {
    let key_matches = |key: &str| {
        let key = xavier::crypto::hex_decode(key).ok()?;
        (key.len() == 32 && NodeId::from_public_key_bytes(&key) == *node).then_some(key)
    };
    PeerRegistry::load()
        .ok()
        .and_then(|registry| key_matches(&registry.get_peer(node)?.public_key_hex))
        .or_else(|| key_matches(&MeshAcl::load().ok()?.get_entry(node)?.public_key_hex))
}

pub(crate) fn signed_workspace_query(
    peer: &PeerInfo,
    identity: &NodeIdentity,
    request: &QueryWorkspaceRequest,
) -> Option<reqwest::RequestBuilder> {
    xavier::adapters::inbound::http::handlers::sync::validate_peer_url(&peer.endpoint_url).ok()?;
    let token: serde_json::Value =
        serde_json::from_slice(&xavier::crypto::base64_decode(&request.token)?).ok()?;
    let claims = token.get("payload")?.as_str()?;
    let signature = xavier::crypto::hex_decode(token.get("signature")?.as_str()?).ok()?;
    let claims_json: serde_json::Value = serde_json::from_str(claims).ok()?;
    let key = xavier::crypto::hex_decode(claims_json.get("public_key_hex")?.as_str()?).ok()?;
    if peer.node_id == identity.node_id
        || NodeId::from_public_key_bytes(&key) != peer.node_id
        || claims_json.get("grantee_node_id")?.as_str()? != identity.node_id.as_str()
        || !NodeIdentity::verify(&key, claims.as_bytes(), &signature)
    {
        return None;
    }
    let token_id = claims_json.get("token_id")?.as_str()?;
    let body = serde_json::to_vec(request).ok()?;
    let timestamp = jiff::Timestamp::now().as_second();
    let signature = identity.sign(&workspace_query_proof(token_id, &body, timestamp));
    let url = format!("{}/v1/mesh/workspaces/query", peer.endpoint_url);
    Some(
        WORKSPACE_QUERY_CLIENT
            .as_ref()?
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(QUERY_TIMESTAMP_HEADER, timestamp.to_string())
            .header(
                QUERY_SIGNATURE_HEADER,
                xavier::crypto::hex_encode(signature),
            )
            .body(body),
    )
}

/// Share workspace handler.
pub async fn share_workspace_handler(
    State(_state): State<CliState>,
    Json(payload): Json<ShareWorkspaceRequest>,
) -> impl IntoResponse {
    // License check
    let settings = xavier::settings::XavierSettings::current();
    if let Err(e) = xavier::security::license::require_mesh_license(&settings) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }

    let identity = match NodeIdentity::load_or_create() {
        Ok(id) => id,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let grantee = NodeId::parse(&payload.grantee_node_id)
        .ok()
        .filter(|node| registered_query_key(node).is_some());
    let allowed_federation: Result<Vec<_>, _> = payload
        .allowed_federation
        .iter()
        .map(|node| NodeId::parse(node))
        .collect();
    let (Some(grantee_node_id), Ok(allowed_federation)) = (grantee, allowed_federation) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "Invalid workspace grant peers" }),
        );
    };
    let grant = WorkspaceQueryGrant {
        grantee_node_id,
        namespaces: payload.namespaces,
        clearance: payload.clearance.unwrap_or(ClearanceLevel::Unclassified),
        allowed_federation,
    };

    let port = std::env::var("XAVIER_PORT").unwrap_or_else(|_| "8006".to_string());
    let endpoint = format!("http://localhost:{}", port);

    let token_id = uuid::Uuid::new_v4().to_string();
    let expires_at = jiff::Timestamp::now().as_second() + 31536000; // 1 year

    let payload_data = serde_json::json!({
        "token_id": token_id.clone(),
        "node_id": identity.node_id.0,
        "endpoint": endpoint,
        "public_key_hex": xavier::crypto::hex_encode(&identity.public_key),
        "workspace_id": payload.workspace_id,
        "namespaces": grant.namespaces,
        "clearance": grant.clearance,
        "grantee_node_id": grant.grantee_node_id.as_str(),
        "expires_at": expires_at,
    });

    let payload_str = match serde_json::to_string(&payload_data) {
        Ok(j) => j,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let signature = identity.sign(payload_str.as_bytes());
    let token_data = serde_json::json!({
        "payload": payload_str,
        "signature": xavier::crypto::hex_encode(&signature),
    });

    let token_json = match serde_json::to_string(&token_data) {
        Ok(j) => j,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let token = xavier::crypto::base64_encode(token_json);

    // Register active consent
    let consent_entry = xavier::mesh::ActiveConsent {
        token_id,
        workspace_id: payload.workspace_id.clone(),
        expires_at: expires_at as u64,
        token: token.clone(),
        grant: Some(grant),
    };
    if let Err(e) = xavier::mesh::DataConsentManager::register_active_consent(consent_entry) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(
                serde_json::json!({ "error": format!("Failed to register active consent: {}", e) }),
            ),
        )
            .into_response();
    }

    Json(ShareWorkspaceResponse { token }).into_response()
}

/// Join workspace handler.
pub async fn join_workspace_handler(
    State(_state): State<CliState>,
    Json(payload): Json<JoinWorkspaceRequest>,
) -> impl IntoResponse {
    // License check
    let settings = xavier::settings::XavierSettings::current();
    if let Err(e) = xavier::security::license::require_mesh_license(&settings) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }

    let decoded_bytes = match xavier::crypto::base64_decode(&payload.token) {
        Some(b) => b,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "Invalid base64 token" })),
            )
                .into_response();
        }
    };

    let token_data: serde_json::Value = match serde_json::from_slice(&decoded_bytes) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": format!("Invalid JSON token: {}", e) })),
            )
                .into_response();
        }
    };

    let payload_str = match token_data.get("payload").and_then(|v| v.as_str()) {
        Some(s) => s,
        None => {
            return json_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({ "error": "Missing payload in token" }),
            )
        }
    };

    let signature_hex = match token_data.get("signature").and_then(|v| v.as_str()) {
        Some(s) => s,
        None => {
            return json_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({ "error": "Missing signature in token" }),
            )
        }
    };

    let signature_bytes = match xavier::crypto::hex_decode(signature_hex) {
        Ok(b) => b,
        Err(_) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({ "error": "Invalid signature hex format" }),
            )
        }
    };

    let inner_payload: serde_json::Value = match serde_json::from_str(payload_str) {
        Ok(v) => v,
        Err(_) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({ "error": "Invalid inner payload JSON" }),
            )
        }
    };

    let node_id_str = match inner_payload.get("node_id").and_then(|v| v.as_str()) {
        Some(s) => s.to_string(),
        None => {
            return json_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({ "error": "Missing node_id in token payload" }),
            )
        }
    };

    let endpoint = match inner_payload.get("endpoint").and_then(|v| v.as_str()) {
        Some(s) => s.to_string(),
        None => {
            return json_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({ "error": "Missing endpoint in token payload" }),
            )
        }
    };
    if let Err(msg) = xavier::adapters::inbound::http::handlers::sync::validate_peer_url(&endpoint)
    {
        return json_response(StatusCode::BAD_REQUEST, serde_json::json!({ "error": msg }));
    }

    let public_key_hex = match inner_payload.get("public_key_hex").and_then(|v| v.as_str()) {
        Some(s) => s.to_string(),
        None => {
            return json_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({ "error": "Missing public_key_hex in token payload" }),
            )
        }
    };

    let public_key_bytes = match xavier::crypto::hex_decode(&public_key_hex) {
        Ok(b) => b,
        Err(_) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({ "error": "Invalid public key hex format" }),
            )
        }
    };

    let Ok(expected_node_id) = xavier::mesh::node::NodeId::parse(&node_id_str) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "Invalid node_id format" }),
        );
    };
    if xavier::mesh::node::NodeId::from_public_key_bytes(&public_key_bytes) != expected_node_id {
        return json_response(
            StatusCode::UNAUTHORIZED,
            serde_json::json!({ "error": "node_id does not match public key" }),
        );
    }

    if !xavier::mesh::node::NodeIdentity::verify(
        &public_key_bytes,
        payload_str.as_bytes(),
        &signature_bytes,
    ) {
        return json_response(
            StatusCode::UNAUTHORIZED,
            serde_json::json!({ "error": "Invalid token signature (forgery detected)" }),
        );
    }

    // Verify the token was signed by this host's local identity or an explicitly registered trusted peer key.
    // (In join_workspace_handler, we are joining a remote host's workspace, so we only verify self-consistency above.)

    // Determine token_id or use fallback hash of payload_str
    let token_id = inner_payload
        .get("token_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            use sha2::{Digest, Sha256};
            let mut hasher = Sha256::new();
            hasher.update(payload_str.as_bytes());
            format!(
                "hash-{}",
                &xavier::crypto::hex_encode(hasher.finalize())[..16]
            )
        });

    match xavier::mesh::DataConsentManager::is_token_revoked(&token_id) {
        Ok(true) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({ "error": "Token has been revoked" })),
            )
                .into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Revocation check failed: {}", e) })),
            )
                .into_response();
        }
        _ => {}
    }

    let workspace_id = match inner_payload.get("workspace_id").and_then(|v| v.as_str()) {
        Some(s) => s.to_string(),
        None => {
            return json_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({ "error": "Missing workspace_id in token payload" }),
            )
        }
    };

    let expires_at = inner_payload
        .get("expires_at")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let now = jiff::Timestamp::now().as_second() as u64;
    if expires_at < now {
        return json_response(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "Token has expired" }),
        );
    }

    let local_identity = match NodeIdentity::load_or_create() {
        Ok(identity) => identity,
        Err(e) => {
            return json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": e.to_string() }),
            );
        }
    };
    if inner_payload
        .get("grantee_node_id")
        .and_then(|v| v.as_str())
        != Some(local_identity.node_id.as_str())
    {
        return json_response(
            StatusCode::UNAUTHORIZED,
            serde_json::json!({ "error": "Workspace grant is not bound to this node" }),
        );
    }

    let mut registry = match PeerRegistry::load() {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let node_id = expected_node_id.clone();
    let mut peer = match registry.get_peer(&node_id) {
        Some(existing) => existing.clone(),
        None => PeerInfo {
            node_id: node_id.clone(),
            alias: None,
            endpoint_url: endpoint,
            public_key_hex: public_key_hex.clone(),
            added_at: jiff::Timestamp::now().as_second(),
            last_seen_at: None,
            sync_enabled: true,
            is_cloud: false,
            iroh_addr: None,
            shared_workspace_ids: Vec::new(),
            shared_workspace_tokens: std::collections::HashMap::new(),
            capabilities: Vec::new(),
        },
    };

    if !peer.shared_workspace_ids.contains(&workspace_id) {
        peer.shared_workspace_ids.push(workspace_id.clone());
    }
    peer.shared_workspace_tokens
        .insert(workspace_id.clone(), payload.token.clone());

    if let Err(e) = registry.add_peer(peer) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response();
    }

    let mut acl = match MeshAcl::load() {
        Ok(a) => a,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    if acl.get_entry(&node_id).is_none() {
        if let Err(e) = acl.set_entry(
            node_id.clone(),
            NodeAclEntry {
                role: Role::Viewer,
                clearance: ClearanceLevel::Unclassified,
                namespaces: None,
                public_key_hex,
                namespace_acl: None,
            },
        ) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    }

    Json(JoinWorkspaceResponse {
        status: "success".to_string(),
        node_id: node_id_str,
        workspace_id,
    })
    .into_response()
}

/// Query workspace handler.
pub async fn query_workspace_handler(
    State(state): State<CliState>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    let Ok(payload) = serde_json::from_slice::<QueryWorkspaceRequest>(&body) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "Invalid workspace query" }),
        );
    };
    let decoded_bytes = match xavier::crypto::base64_decode(&payload.token) {
        Some(b) => b,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "Invalid base64 token" })),
            )
                .into_response();
        }
    };

    let token_data: serde_json::Value = match serde_json::from_slice(&decoded_bytes) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": format!("Invalid JSON token: {}", e) })),
            )
                .into_response();
        }
    };

    let payload_str = match token_data.get("payload").and_then(|v| v.as_str()) {
        Some(s) => s,
        None => {
            return json_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({ "error": "Missing payload in token" }),
            )
        }
    };

    let signature_hex = match token_data.get("signature").and_then(|v| v.as_str()) {
        Some(s) => s,
        None => {
            return json_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({ "error": "Missing signature in token" }),
            )
        }
    };

    let signature_bytes = match xavier::crypto::hex_decode(signature_hex) {
        Ok(b) => b,
        Err(_) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({ "error": "Invalid signature hex format" }),
            )
        }
    };

    let inner_payload: serde_json::Value = match serde_json::from_str(payload_str) {
        Ok(v) => v,
        Err(_) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({ "error": "Invalid inner payload JSON" }),
            )
        }
    };

    let public_key_hex = match inner_payload.get("public_key_hex").and_then(|v| v.as_str()) {
        Some(s) => s.to_string(),
        None => {
            return json_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({ "error": "Missing public_key_hex in token payload" }),
            )
        }
    };

    let public_key_bytes = match xavier::crypto::hex_decode(&public_key_hex) {
        Ok(b) => b,
        Err(_) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({ "error": "Invalid public key hex format" }),
            )
        }
    };

    let node_id_str = match inner_payload.get("node_id").and_then(|v| v.as_str()) {
        Some(s) => s.to_string(),
        None => {
            return json_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({ "error": "Missing node_id in token payload" }),
            )
        }
    };

    let Ok(expected_node_id) = xavier::mesh::node::NodeId::parse(&node_id_str) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "Invalid node_id format" }),
        );
    };
    if xavier::mesh::node::NodeId::from_public_key_bytes(&public_key_bytes) != expected_node_id {
        return json_response(
            StatusCode::UNAUTHORIZED,
            serde_json::json!({ "error": "node_id does not match public key" }),
        );
    }

    if !xavier::mesh::node::NodeIdentity::verify(
        &public_key_bytes,
        payload_str.as_bytes(),
        &signature_bytes,
    ) {
        return json_response(
            StatusCode::UNAUTHORIZED,
            serde_json::json!({ "error": "Invalid token signature (forgery detected)" }),
        );
    }

    let unauthorized = || {
        json_response(
            StatusCode::UNAUTHORIZED,
            serde_json::json!({ "error": "Invalid workspace query grant or proof" }),
        )
    };
    let local_identity = match NodeIdentity::load_or_create() {
        Ok(identity) => identity,
        Err(e) => {
            return json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": format!("Failed to load local identity: {}", e) }),
            )
        }
    };
    if public_key_bytes != local_identity.public_key {
        return unauthorized();
    }

    let Some(token_id) = inner_payload.get("token_id").and_then(|v| v.as_str()) else {
        return unauthorized();
    };
    let now = jiff::Timestamp::now().as_second();
    if inner_payload
        .get("expires_at")
        .and_then(serde_json::Value::as_i64)
        .is_none_or(|expires_at| expires_at < now)
    {
        return unauthorized();
    }
    let consent = match xavier::mesh::DataConsentManager::list_active_consents() {
        Ok(consents) => consents
            .into_iter()
            .find(|consent| consent.token_id == token_id),
        Err(e) => {
            return json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": format!("Failed to load workspace grants: {}", e) }),
            )
        }
    };
    let Some(consent) = consent else {
        return unauthorized();
    };
    let Some(grant) = consent.grant else {
        return unauthorized();
    };
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let proof_valid = || {
        let grantee = inner_payload.get("grantee_node_id")?.as_str()?;
        let timestamp: i64 = header(QUERY_TIMESTAMP_HEADER)?.parse().ok()?;
        if grantee != grant.grantee_node_id.as_str()
            || timestamp.abs_diff(now) > QUERY_WINDOW_SECONDS
        {
            return Some(false);
        }
        let signature = xavier::crypto::hex_decode(header(QUERY_SIGNATURE_HEADER)?).ok()?;
        let key = registered_query_key(&grant.grantee_node_id)?;
        Some(NodeIdentity::verify(
            &key,
            &workspace_query_proof(token_id, &body, timestamp),
            &signature,
        ))
    };
    let Some(request_id) = payload.request_id else {
        return unauthorized();
    };
    if proof_valid() != Some(true) {
        return unauthorized();
    }
    if !claim_workspace_query(request_id) {
        return json_response(
            StatusCode::CONFLICT,
            serde_json::json!({ "error": "Duplicate workspace query" }),
        );
    }
    let workspace_id = consent.workspace_id;

    // Security check on query input
    let sec_result: xavier::ports::inbound::input_security_port::SecureInputResult = state
        .security
        .process_input(&payload.query)
        .await
        .unwrap_or_else(
            |_| xavier::ports::inbound::input_security_port::SecureInputResult {
                allowed: false,
                sanitized_input: None,
                original_input: payload.query.clone(),
                detection_confidence: 1.0,
                is_injection: true,
                attack_type: "unknown".to_string(),
            },
        );

    if !sec_result.allowed {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "security_policy_violation",
            })),
        )
            .into_response();
    }

    let effective_query = sec_result.effective_input();

    let durable_state = match state.store.load_workspace_state(&workspace_id).await {
        Ok(s) => s,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Failed to load workspace state: {}", e) })),
            )
                .into_response();
        }
    };

    let filtered_memories: Vec<_> = durable_state
        .memories
        .iter()
        .filter(|record| grant_allows(&grant, &record.path, record.clearance, &record.metadata))
        .map(xavier::memory::store::MemoryRecord::to_document)
        .collect();

    let docs = std::sync::Arc::new(tokio::sync::RwLock::new(filtered_memories));

    let memory =
        xavier::memory::qmd_memory::QmdMemory::new_with_workspace(docs, workspace_id.clone());

    let results = match memory
        .search(effective_query, payload.limit.unwrap_or(10))
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Search failed: {}", e) })),
            )
                .into_response();
        }
    };

    let local_node_id = local_identity.node_id.0.clone();

    let mut search_results: Vec<serde_json::Value> = results
        .into_iter()
        .map(|document| {
            serde_json::json!({
                "id": document.id,
                "path": document.path,
                "content": document.content,
                "metadata": document.metadata,
                "clearance": document.clearance,
                "embedding": document.embedding,
                "source": format!("remote:{}::{}", local_node_id, workspace_id),
                "source_node_id": local_node_id.clone(),
                "source_db_id": workspace_id.clone(),
            })
        })
        .collect();

    let federated = payload.federated.clone().unwrap_or_default();
    let max_hops = federated.max_hops.min(MAX_QUERY_HOPS);
    let propagate_to_mesh = federated.propagate_to_mesh;
    let peer_nodes = federated.peer_nodes.clone();

    if payload.federated.is_some() && max_hops > 0 && !grant.allowed_federation.is_empty() {
        let next_federated = xavier::memory::schema::FederatedSearchRequest {
            max_hops: max_hops - 1,
            ..federated.clone()
        };

        let mut remote_futures = Vec::new();
        if let Ok(registry) = xavier::mesh::PeerRegistry::load() {
            let peers = registry.list_peers();
            for peer in peers {
                if peer.node_id == grant.grantee_node_id
                    || !grant.allowed_federation.contains(&peer.node_id)
                {
                    continue;
                }

                if !propagate_to_mesh && !peer_nodes.contains(&peer.node_id.0) {
                    continue;
                }

                for peer_ws_id in &peer.shared_workspace_ids {
                    if let Some(peer_token) = peer.shared_workspace_tokens.get(peer_ws_id) {
                        let outbound = QueryWorkspaceRequest {
                            token: peer_token.clone(),
                            request_id: Some(request_id),
                            query: payload.query.clone(),
                            limit: payload.limit,
                            federated: Some(next_federated.clone()),
                        };
                        let Some(request) =
                            signed_workspace_query(peer, &local_identity, &outbound)
                        else {
                            continue;
                        };

                        let peer_ws_id = peer_ws_id.clone();
                        let peer_node_id = peer.node_id.0.clone();
                        remote_futures.push(async move {
                            let res = request.send().await;

                            match res {
                                Ok(resp) => {
                                    if resp.status().is_success() {
                                        if let Ok(body) = resp.json::<serde_json::Value>().await {
                                            if let Some(results_arr) =
                                                body.get("results").and_then(|v| v.as_array())
                                            {
                                                let mut remote_docs = Vec::new();
                                                for r in results_arr {
                                                    let mut r_clone = r.clone();
                                                    if let Some(obj) = r_clone.as_object_mut() {
                                                        obj.insert(
                                                            "source".to_string(),
                                                            serde_json::json!(format!(
                                                                "remote:{}::{}",
                                                                peer_node_id, peer_ws_id
                                                            )),
                                                        );
                                                        if obj.get("source_node_id").is_none() {
                                                            obj.insert(
                                                                "source_node_id".to_string(),
                                                                serde_json::json!(
                                                                    peer_node_id.clone()
                                                                ),
                                                            );
                                                        }
                                                        if obj.get("source_db_id").is_none() {
                                                            obj.insert(
                                                                "source_db_id".to_string(),
                                                                serde_json::json!(
                                                                    peer_ws_id.clone()
                                                                ),
                                                            );
                                                        }
                                                    }
                                                    remote_docs.push(r_clone);
                                                }
                                                return Some(remote_docs);
                                            }
                                        }
                                    }
                                }
                                Err(e) => {
                                    tracing::warn!(
                                        "Failed to query remote workspace {} on peer {}: {}",
                                        peer_ws_id,
                                        peer_node_id,
                                        e
                                    );
                                }
                            }
                            None
                        });
                    }
                }
            }
        }

        let remote_results = futures_util::future::join_all(remote_futures).await;
        search_results.extend(
            remote_results
                .into_iter()
                .flatten()
                .flatten()
                .filter(|record| {
                    let Some(path) = record.get("path").and_then(serde_json::Value::as_str) else {
                        return false;
                    };
                    let Some(clearance) = record
                        .get("clearance")
                        .and_then(|value| ClearanceLevel::deserialize(value).ok())
                    else {
                        return false;
                    };
                    grant_allows(&grant, path, clearance, &record["metadata"])
                }),
        );
    }

    Json(serde_json::json!({
        "status": "ok",
        "query": payload.query,
        "count": search_results.len(),
        "results": search_results,
        "workspace_id": workspace_id,
    }))
    .into_response()
}

/// V1 mesh status handler.
pub async fn v1_mesh_status_handler() -> impl IntoResponse {
    // License check
    let settings = xavier::settings::XavierSettings::current();
    if let Err(e) = xavier::security::license::require_mesh_license(&settings) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }

    // The license gate above passed, so derive from live settings and flags.
    Json(MeshMaturityReport::from_checks(
        &xavier::mesh::maturity::MeshMaturityChecks {
            http_routes_enabled: settings.license.mesh_accepted,
            acl_loaded: xavier::mesh::maturity::acl_store_loaded(),
            // No runtime engine to probe: unmeasured, not claimed.
            tokenomics_engine_present: None,
            // Governance is unchecked; feature presence is not a capability check.
            onchain_gov_present: None,
        },
    ))
    .into_response()
}

/// Remove peer handler.
pub async fn remove_peer_handler(Path(node_id): Path<String>) -> impl IntoResponse {
    // License check
    let settings = xavier::settings::XavierSettings::current();
    if let Err(e) = xavier::security::license::require_mesh_license(&settings) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }

    let node_id = NodeId(node_id);
    let mut registry = match PeerRegistry::load() {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    if let Err(e) = registry.remove_peer(&node_id) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response();
    }

    let mut acl = match MeshAcl::load() {
        Ok(a) => a,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    if let Err(e) = acl.remove_entry(&node_id) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response();
    }

    (StatusCode::OK, Json(serde_json::json!({ "status": "ok" }))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #4237: a mint whose secret cannot be persisted answers 500 with a generic
    /// body — never a 200 carrying a code that can never be redeemed, and never
    /// the registry path on the wire.
    #[cfg(unix)]
    #[tokio::test]
    async fn generate_pairing_code_answers_500_when_the_registry_cannot_be_written() {
        use std::os::unix::fs::PermissionsExt;

        let _env = crate::settings::tests::TempEnv::new();
        let tmp = tempfile::tempdir().unwrap();
        let mut settings = xavier::settings::XavierSettings::default();
        settings.license.mesh_accepted = true;
        let config_path = tmp.path().join("xavier.config.json");
        std::fs::write(
            &config_path,
            serde_json::to_string_pretty(&settings).unwrap(),
        )
        .unwrap();
        std::env::set_var("XAVIER_CONFIG_PATH", &config_path);

        // An empty workspace dir resolves the registry under XAVIER_DATA_DIR; a
        // data root under a mode-000 parent cannot be created.
        let locked = tmp.path().join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::env::set_var("XAVIER_DATA_DIR", locked.join("data"));
        std::env::set_var("XAVIER_WORKSPACE_DIR", "");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root ignores the mode; only assert where the permission bits bind.
        let enforced = std::fs::create_dir_all(locked.join("data/mesh")).is_err();

        let admin = xavier::security::auth::Claims::new(
            "root".to_string(),
            "root@example.invalid".to_string(),
            xavier::security::auth::UserRole::Admin,
            jiff::Span::new().hours(1),
        );
        let response = generate_pairing_code_handler(
            Some(axum::Extension(admin)),
            HeaderMap::new(),
            Json(serde_json::json!({})),
        )
        .await
        .into_response();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();

        if enforced {
            assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let text = String::from_utf8_lossy(&body);
            assert!(
                text.contains("Failed to persist the pairing secret"),
                "the refusal must name the step: {text}"
            );
            assert!(
                !text.contains("pairing-secrets.json"),
                "the response must not leak the registry path: {text}"
            );
        }
    }

    /// #4260: minting a pairing code requires `can_edit_config`, the same
    /// Admin-only gate `pair` carries. A caller with User or Readonly claims
    /// is rejected fail-closed, before the license check, and so is a caller
    /// with no claims and no root token.
    #[tokio::test]
    async fn generate_pairing_code_rejects_caller_without_can_edit_config() {
        for role in [
            xavier::security::auth::UserRole::User,
            xavier::security::auth::UserRole::Readonly,
        ] {
            let claims = xavier::security::auth::Claims::new(
                "caller".to_string(),
                "caller@example.invalid".to_string(),
                role,
                jiff::Span::new().hours(1),
            );
            let response = generate_pairing_code_handler(
                Some(axum::Extension(claims)),
                HeaderMap::new(),
                Json(serde_json::json!({})),
            )
            .await
            .into_response();
            assert_eq!(
                response.status(),
                StatusCode::FORBIDDEN,
                "{role:?} must not mint a pairing code"
            );
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let text = String::from_utf8_lossy(&body);
            assert!(
                text.contains("Forbidden: Insufficient permissions"),
                "the refusal must name the permission gate: {text}"
            );
        }

        let response =
            generate_pairing_code_handler(None, HeaderMap::new(), Json(serde_json::json!({})))
                .await
                .into_response();
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "no claims and no root token must fail closed"
        );
    }
}
