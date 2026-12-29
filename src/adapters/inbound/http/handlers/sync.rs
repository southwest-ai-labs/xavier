//! HTTP handlers for memory synchronisation endpoints.
//!
//! Exposes peer-to-peer memory sync over the REST API:
//!
//! - `POST /api/v1/memory/sync/push`                — push local changes to a remote peer
//! - `POST /api/v1/memory/sync/pull`                — pull changes from a remote peer
//! - `GET  /api/v1/memory/sync/status`              — current sync status / last session
//! - `POST /api/v1/memory/sync/resolve/{conflict_id}` — explicitly resolve a conflict
//!
//! These routes live on the same router as the rest of `routes.rs`, whose state
//! type is `Arc<dyn AgentLifecyclePort>`. Because that state does not carry a
//! `MemoryStore`, the handlers read the active `PeerMemorySync` from a
//! module-level singleton (mirroring the `TIME_STORE` / `HEALTH_PORT` pattern
//! already used in `routes.rs`). `init_memory_sync` wires the singleton at
//! startup; until then the handlers report `not_initialized` rather than panic.

use std::sync::{Arc, LazyLock, RwLock};
use std::time::{Duration, SystemTime};

use super::{error_json, error_response};
use axum::{extract::Path, http::StatusCode, Json};
use serde::Deserialize;
use serde_json::json;

use crate::memory::sync::{
    merge::deserialise_chunk, ChunkDiff, PeerMemorySync, SyncError, SyncSession,
};

/// Default workspace used when a request omits `workspace_id`.
const DEFAULT_WORKSPACE: &str = "default";

// ---------------------------------------------------------------------------
// Module-level singletons
// ---------------------------------------------------------------------------

/// The active sync service. Set once at startup via [`init_memory_sync`].
static MEMORY_SYNC: LazyLock<RwLock<Option<Arc<PeerMemorySync>>>> =
    LazyLock::new(|| RwLock::new(None));

/// The most recently completed sync session (set after each push/pull).
static LAST_SESSION: LazyLock<RwLock<Option<SyncSession>>> = LazyLock::new(|| RwLock::new(None));

/// Conflict IDs that have been explicitly resolved via the resolve endpoint.
static RESOLVED_CONFLICTS: LazyLock<RwLock<Vec<String>>> =
    LazyLock::new(|| RwLock::new(Vec::new()));

/// Wire the active `PeerMemorySync` into the module singleton.
///
/// Call once at startup. Safe to call again to replace the active service
/// (used by tests).
pub fn init_memory_sync(sync: Arc<PeerMemorySync>) {
    if let Ok(mut guard) = MEMORY_SYNC.write() {
        *guard = Some(sync);
    } else {
        tracing::error!("MEMORY_SYNC lock poisoned while initialising memory sync");
    }
}

/// Reset the module-level sync singletons to their pristine state.
///
/// Test-only helper: the singletons are process-global and never reset in
/// production, so an integration test that probes the *uninitialised* status
/// needs a way to clear state left behind by another test in the same binary.
/// `#[cfg(test)]` cannot be used here: integration tests link against the
/// library compiled **without** `cfg(test)`, so the item must be a real `pub`
/// (hidden from docs) to be reachable from `tests/`.
#[doc(hidden)]
pub fn reset_memory_sync_for_test() {
    if let Ok(mut guard) = MEMORY_SYNC.write() {
        *guard = None;
    }
    if let Ok(mut guard) = LAST_SESSION.write() {
        *guard = None;
    }
    if let Ok(mut guard) = RESOLVED_CONFLICTS.write() {
        guard.clear();
    }
}

/// Snapshot of the active sync service, if one has been initialised.
fn current_sync() -> Option<Arc<PeerMemorySync>> {
    MEMORY_SYNC.read().ok().and_then(|guard| guard.clone())
}

/// Record the outcome of a completed sync session.
fn set_last_session(session: SyncSession) {
    if let Ok(mut guard) = LAST_SESSION.write() {
        *guard = Some(session);
    }
}

// ---------------------------------------------------------------------------
// Request / response payloads
// ---------------------------------------------------------------------------

/// Body for push/pull requests.
#[derive(Debug, Deserialize)]
pub struct SyncPeerRequest {
    /// Base URL of the remote peer, e.g. `http://peer.local:8080`.
    pub peer_url: String,
    /// Workspace to sync. Defaults to [`DEFAULT_WORKSPACE`].
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Only sync records newer than this. Accepts epoch seconds or RFC 3339.
    /// Defaults to "all history" (UNIX_EPOCH) when omitted.
    #[serde(default)]
    pub since: Option<String>,
}

/// Body for conflict-resolution requests.
#[derive(Debug, Deserialize)]
pub struct SyncResolveRequest {
    /// Which side wins: `"local"` (keep ours) or `"remote"` (take theirs).
    pub resolution: String,
    /// The remote chunk to force-apply when `resolution == "remote"`.
    #[serde(default)]
    pub chunk: Option<ChunkDiff>,
}

use axum::response::IntoResponse;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct SyncStatusResponse {
    pub status: &'static str,
    pub initialized: bool,
    pub node_id: String,
    pub sync_interval_secs: u64,
    pub last_session: Option<SyncSession>,
    pub resolved_conflicts: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct SyncSuccessResponse {
    pub status: &'static str,
    pub session: SyncSession,
}

#[derive(Debug, Serialize)]
pub struct SyncErrorResponse {
    pub status: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_url: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SyncResolveResponse {
    pub status: &'static str,
    pub conflict_id: String,
    pub resolution: String,
    pub applied: bool,
}

#[derive(Debug, Serialize)]
pub struct SyncResolveErrorResponse {
    pub status: &'static str,
    pub message: &'static str,
    pub conflict_id: String,
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// `GET /api/v1/memory/sync/status` — report sync status.
pub async fn sync_status_handler() -> impl IntoResponse {
    let sync = current_sync();

    let (node_id, sync_interval_secs) = sync
        .as_ref()
        .map(|s| (s.node_id.clone(), s.sync_interval.as_secs()))
        .unwrap_or_else(|| (String::new(), 0));

    let last_session = LAST_SESSION.read().ok().and_then(|guard| guard.clone());

    let resolved_conflicts = RESOLVED_CONFLICTS
        .read()
        .ok()
        .map(|guard| guard.clone())
        .unwrap_or_default();

    Json(SyncStatusResponse {
        status: "ok",
        initialized: sync.is_some(),
        node_id,
        sync_interval_secs,
        last_session,
        resolved_conflicts,
    })
}

fn sync_uninitialized_response() -> (StatusCode, Json<SyncErrorResponse>) {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(SyncErrorResponse {
            status: "error",
            message: "memory sync not initialized".to_string(),
            peer_url: None,
        }),
    )
}

fn sync_error_response(e: SyncError, peer_url: String) -> (StatusCode, Json<SyncErrorResponse>) {
    let (status_code, message) = match &e {
        SyncError::Http { status, url, body } => {
            tracing::warn!(
                status,
                %url,
                body_len = body.len(),
                "sync peer returned non-success HTTP status"
            );
            (
                StatusCode::from_u16(*status).unwrap_or(StatusCode::BAD_GATEWAY),
                format!("peer returned HTTP {status}"),
            )
        }
        SyncError::InvalidPeerUrl(msg) => (StatusCode::BAD_REQUEST, msg.clone()),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    (
        status_code,
        Json(SyncErrorResponse {
            status: "error",
            message,
            peer_url: Some(peer_url),
        }),
    )
}

/// `POST /api/v1/memory/sync/push` — push local changes to a remote peer.
pub async fn sync_push_handler(
    requester: Option<axum::extract::Extension<crate::security::clearance::ClearanceLevel>>,
    Json(req): Json<SyncPeerRequest>,
) -> impl IntoResponse {
    let caller_clearance = requester
        .map(|axum::extract::Extension(c)| c)
        .unwrap_or(crate::security::clearance::ClearanceLevel::Unclassified);

    if let Err(msg) = validate_peer_url(&req.peer_url).await {
        return (
            StatusCode::BAD_REQUEST,
            Json(SyncErrorResponse {
                status: "error",
                message: msg,
                peer_url: Some(req.peer_url),
            }),
        )
            .into_response();
    }

    let workspace_id = req
        .workspace_id
        .unwrap_or_else(|| DEFAULT_WORKSPACE.to_string());

    if let Err(msg) = validate_workspace_id(&workspace_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(SyncErrorResponse {
                status: "error",
                message: msg.to_string(),
                peer_url: Some(req.peer_url),
            }),
        )
            .into_response();
    }

    let Some(sync) = current_sync() else {
        return sync_uninitialized_response().into_response();
    };

    let since = parse_since(&req.since);

    match sync
        .push_to_with_clearance(&req.peer_url, &workspace_id, since, caller_clearance)
        .await
    {
        Ok(session) => {
            set_last_session(session.clone());
            (
                StatusCode::OK,
                Json(SyncSuccessResponse {
                    status: "ok",
                    session,
                }),
            )
                .into_response()
        }
        Err(e) => sync_error_response(e, req.peer_url).into_response(),
    }
}

/// `POST /api/v1/memory/sync/pull` — pull changes from a remote peer.
pub async fn sync_pull_handler(Json(req): Json<SyncPeerRequest>) -> impl IntoResponse {
    if let Err(msg) = validate_peer_url(&req.peer_url).await {
        return (
            StatusCode::BAD_REQUEST,
            Json(SyncErrorResponse {
                status: "error",
                message: msg,
                peer_url: Some(req.peer_url),
            }),
        )
            .into_response();
    }

    let workspace_id = req
        .workspace_id
        .unwrap_or_else(|| DEFAULT_WORKSPACE.to_string());

    if let Err(msg) = validate_workspace_id(&workspace_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(SyncErrorResponse {
                status: "error",
                message: msg.to_string(),
                peer_url: Some(req.peer_url),
            }),
        )
            .into_response();
    }

    let Some(sync) = current_sync() else {
        return sync_uninitialized_response().into_response();
    };

    let since = parse_since(&req.since);

    match sync.pull_from(&req.peer_url, &workspace_id, since).await {
        Ok(session) => {
            set_last_session(session.clone());
            (
                StatusCode::OK,
                Json(SyncSuccessResponse {
                    status: "ok",
                    session,
                }),
            )
                .into_response()
        }
        Err(e) => sync_error_response(e, req.peer_url).into_response(),
    }
}

/// `POST /api/v1/memory/sync/resolve/{conflict_id}` — resolve a conflict.
///
/// - `resolution: "local"`  → keep the local record (no-op beyond recording).
/// - `resolution: "remote"` → force-apply the provided `chunk` to the store,
///   bypassing LWW so the remote version wins unconditionally.
///
/// The resolution is recorded (idempotently) and surfaced by the status
/// endpoint.
pub async fn sync_resolve_handler(
    requester: Option<axum::extract::Extension<crate::security::clearance::ClearanceLevel>>,
    Path(conflict_id): Path<String>,
    Json(req): Json<SyncResolveRequest>,
) -> impl IntoResponse {
    let caller_clearance = requester
        .map(|axum::extract::Extension(c)| c)
        .unwrap_or(crate::security::clearance::ClearanceLevel::Unclassified);
    let resolution = req.resolution.trim().to_lowercase();
    if resolution != "local" && resolution != "remote" {
        return (
            StatusCode::BAD_REQUEST,
            Json(SyncResolveErrorResponse {
                status: "error",
                message: "resolution must be 'local' or 'remote'",
                conflict_id,
            }),
        )
            .into_response();
    }

    let mut applied = false;
    if resolution == "remote" {
        if let Some(sync) = current_sync() {
            if let Some(chunk) = req.chunk.as_ref() {
                if let Some(data) = chunk.data.as_ref() {
                    let mut synthetic = crate::memory::sync::ChunkDiff {
                        chunk_hash: chunk.chunk_hash.clone(),
                        namespace: chunk.namespace.clone(),
                        action: crate::memory::sync::DiffAction::Update,
                        data: Some(data.clone()),
                        timestamp: std::time::SystemTime::now(),
                        record_path: chunk.record_path.clone(),
                    };
                    if let Err(_e) = crate::memory::sync::merge::validate_changes_received(
                        std::slice::from_ref(&synthetic),
                        caller_clearance,
                    ) {
                        return (
                            StatusCode::UNPROCESSABLE_ENTITY,
                            Json(SyncResolveErrorResponse {
                                status: "error",
                                message: "remote chunk failed validation or clearance check",
                                conflict_id,
                            }),
                        )
                            .into_response();
                    }
                    match deserialise_chunk(data) {
                        Ok(mut record) => {
                            if let Ok(Some(local)) =
                                sync.store().get(&record.workspace_id, &record.path).await
                            {
                                let next = local
                                    .updated_at
                                    .checked_add(jiff::Span::new().nanoseconds(1))
                                    .unwrap_or_else(|_| jiff::Timestamp::now());
                                record.updated_at = record.updated_at.max(next);
                                record.revision = record.revision.max(local.revision + 1);
                            }
                            synthetic.record_path = Some(record.path.clone());
                            synthetic.data =
                                crate::memory::sync::merge::serialise_chunk(&record).ok();
                            match sync
                                .apply_received_diffs_with_clearance(
                                    &[synthetic],
                                    &mut 0,
                                    caller_clearance,
                                )
                                .await
                            {
                                Ok(()) => applied = true,
                                Err(e) => tracing::warn!(
                                    "sync resolve {}: failed to apply remote chunk: {e}",
                                    conflict_id
                                ),
                            }
                        }
                        Err(e) => {
                            tracing::warn!(
                                "sync resolve {}: cannot deserialise remote chunk: {e}",
                                conflict_id
                            );
                        }
                    }
                }
            }
        }
    }

    // Record the resolution idempotently.
    if let Ok(mut guard) = RESOLVED_CONFLICTS.write() {
        if !guard.iter().any(|id| id == &conflict_id) {
            guard.push(conflict_id.clone());
        }
    }

    Json(SyncResolveResponse {
        status: "resolved",
        conflict_id,
        resolution,
        applied,
    })
    .into_response()
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Parse and validate a peer base URL, resolve its DNS once against
/// [`crate::security::egress::is_forbidden_egress_ip`] (unless explicitly
/// permitted via `XAVIER_ALLOWED_SYNC_PEERS`), and return the normalized URL
/// together with a `reqwest::Client` pinned to the vetted IP with redirects
/// disabled.
pub async fn build_pinned_peer_client(
    peer_url: &str,
    timeout: Option<Duration>,
) -> Result<(url::Url, reqwest::Client), String> {
    let parsed = url::Url::parse(peer_url)
        .map_err(|_| "Invalid peer_url: failed to parse URL".to_string())?;
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return Err("Invalid peer_url scheme: must be http or https".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Invalid peer_url: userinfo is not allowed".to_string());
    }
    if parsed.query().is_some() {
        return Err("Invalid peer_url: query strings are not allowed".to_string());
    }
    if parsed.fragment().is_some() {
        return Err("Invalid peer_url: fragments are not allowed".to_string());
    }
    let host_str = match parsed.host_str() {
        Some(h) if !h.is_empty() => h,
        _ => return Err("Invalid peer_url: missing host".to_string()),
    };

    let client = if is_peer_allowed_by_env(peer_url, host_str) {
        crate::security::egress::pinned_client_allow_private(&parsed, timeout).await?
    } else {
        crate::security::egress::pinned_client_with_timeout(&parsed, timeout).await?
    };

    Ok((parsed, client))
}

/// Validate that a peer URL is well-formed http/https, contains no userinfo,
/// query string, or fragment, and resolves only to public IP addresses (SSRF
/// protection) unless explicitly permitted via `XAVIER_ALLOWED_SYNC_PEERS`.
pub async fn validate_peer_url(peer_url: &str) -> Result<(), String> {
    build_pinned_peer_client(peer_url, None).await.map(|_| ())
}

pub(crate) fn is_peer_allowed_by_env(peer_url: &str, host_str: &str) -> bool {
    let Ok(allowed) = std::env::var("XAVIER_ALLOWED_SYNC_PEERS") else {
        return false;
    };
    let bare_host = host_str.trim_matches(|c| c == '[' || c == ']');
    for entry in allowed.split(',') {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let bare_entry = trimmed.trim_matches(|c| c == '[' || c == ']');
        if trimmed.eq_ignore_ascii_case(peer_url)
            || trimmed.eq_ignore_ascii_case(host_str)
            || bare_entry.eq_ignore_ascii_case(bare_host)
        {
            return true;
        }
        if let Ok(entry_url) = url::Url::parse(trimmed) {
            if let Some(entry_host) = entry_url.host_str() {
                if entry_host.eq_ignore_ascii_case(host_str) {
                    return true;
                }
            }
        }
    }
    false
}

/// Validate that a workspace ID does not contain path traversal sequences (`..`, `/`, `\`).
pub fn validate_workspace_id(workspace_id: &str) -> Result<(), &'static str> {
    // One validator for every entry point: the strict charset and length check
    // also rejects path traversal (`/`, `\\` and `..` are outside the charset).
    crate::server::v1_api::validate_workspace_id(workspace_id)
}

/// Parse an optional `since` cursor into a `SystemTime`.
///
/// Accepts:
/// - epoch seconds (`"0"`, `"1700000000"`)
/// - RFC 3339 timestamps (`"2026-01-01T00:00:00Z"`)
///
/// `None` / empty / unparseable values fall back to `UNIX_EPOCH` (i.e. sync
/// all history), which matches the one-shot push/pull "everything" semantics.
fn parse_since(since: &Option<String>) -> SystemTime {
    let Some(raw) = since else {
        return SystemTime::UNIX_EPOCH;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return SystemTime::UNIX_EPOCH;
    }
    if let Ok(secs) = trimmed.parse::<u64>() {
        return SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
    }
    if let Ok(ts) = trimmed.parse::<jiff::Timestamp>() {
        if ts.as_nanosecond() >= 0 {
            return SystemTime::UNIX_EPOCH + Duration::from_nanos(ts.as_nanosecond() as u64);
        }
    }
    SystemTime::UNIX_EPOCH
}

// ---------------------------------------------------------------------------
// Legacy data-plane compatibility handlers
// ---------------------------------------------------------------------------

/// `GET /v1/memory/manifest` — return the full store manifest.
///
/// This is the legacy data-plane endpoint used by `PeerMemorySync` clients
/// to pull the manifest from a remote peer. Delegates to the same
/// underlying store logic as the control-plane.
fn legacy_uninitialized_response() -> (StatusCode, Json<serde_json::Value>) {
    error_response(
        StatusCode::SERVICE_UNAVAILABLE,
        "memory sync not initialized",
    )
}

pub async fn legacy_manifest_handler(
    requester: Option<axum::extract::Extension<crate::security::clearance::ClearanceLevel>>,
) -> impl IntoResponse {
    let caller_clearance = requester
        .map(|axum::extract::Extension(c)| c)
        .unwrap_or(crate::security::clearance::ClearanceLevel::Unclassified);
    let Some(sync) = current_sync() else {
        return legacy_uninitialized_response().into_response();
    };

    match crate::memory::sync::manifest::build_manifest_for_clearance(
        sync.store().as_ref(),
        caller_clearance,
    )
    .await
    {
        Ok(manifest) => (StatusCode::OK, Json(manifest)).into_response(),
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to build manifest: {}", e),
        )
        .into_response(),
    }
}

/// `POST /v1/memory/push` — receive a batch of ChunkDiffs from a peer.
///
/// Accepts the old data-plane format: raw `Vec<ChunkDiff>` as JSON body.
/// Applies changes via the same LWW merge logic.
pub async fn legacy_push_handler(
    requester: Option<axum::extract::Extension<crate::security::clearance::ClearanceLevel>>,
    Json(diffs): Json<Vec<crate::memory::sync::ChunkDiff>>,
) -> impl IntoResponse {
    let caller_clearance = requester
        .map(|axum::extract::Extension(c)| c)
        .unwrap_or(crate::security::clearance::ClearanceLevel::Unclassified);
    let Some(sync) = current_sync() else {
        return legacy_uninitialized_response().into_response();
    };

    if let Err(e) = crate::memory::sync::merge::validate_changes_received(&diffs, caller_clearance)
    {
        return error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("Invalid or unauthorized chunk diffs: {}", e),
        )
        .into_response();
    }

    let mut conflicts = 0u64;
    match sync
        .apply_received_diffs_with_clearance(&diffs, &mut conflicts, caller_clearance)
        .await
    {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({
                "status": "ok",
                "conflicts": conflicts,
                "received": diffs.len()
            })),
        )
            .into_response(),
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to apply changes: {}", e),
        )
        .into_response(),
    }
}

/// `POST /v1/memory/pull` — return diffs for the requested manifest entries.
///
/// Accepts `Vec<ManifestEntry>` (old data-plane format) and returns
/// the corresponding `Vec<ChunkDiff>`.
pub async fn legacy_pull_handler(
    requester: Option<axum::extract::Extension<crate::security::clearance::ClearanceLevel>>,
    Json(want): Json<Vec<crate::memory::sync::ManifestEntry>>,
) -> impl IntoResponse {
    let caller_clearance = requester
        .map(|axum::extract::Extension(c)| c)
        .unwrap_or(crate::security::clearance::ClearanceLevel::Unclassified);
    let Some(sync) = current_sync() else {
        return legacy_uninitialized_response().into_response();
    };

    match crate::memory::sync::push_pull::entries_as_push_diffs(sync.store().as_ref(), &want).await
    {
        Ok(diffs) => {
            let filtered: Vec<_> =
                diffs
                    .into_iter()
                    .filter(|diff| {
                        let Some(ref data) = diff.data else {
                            return true;
                        };
                        match deserialise_chunk(data) {
                            Ok(rec) => {
                                let level = rec.clearance.max(
                                    crate::security::clearance::level_from_metadata(&rec.metadata),
                                );
                                crate::security::clearance::can_access(caller_clearance, level)
                            }
                            Err(_) => false,
                        }
                    })
                    .collect();
            (StatusCode::OK, Json(filtered)).into_response()
        }
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to build push diffs: {}", e),
        )
        .into_response(),
    }
}

/// `GET /v1/memory/pull-since/{workspace_id}/{since}` — incremental pull.
///
/// Returns all chunks modified since the given epoch timestamp.
pub async fn legacy_pull_since_handler(
    requester: Option<axum::extract::Extension<crate::security::clearance::ClearanceLevel>>,
    Path((workspace_id, since_secs)): Path<(String, u64)>,
) -> impl IntoResponse {
    let caller_clearance = requester
        .map(|axum::extract::Extension(c)| c)
        .unwrap_or(crate::security::clearance::ClearanceLevel::Unclassified);
    if let Err(msg) = validate_workspace_id(&workspace_id) {
        return error_response(StatusCode::BAD_REQUEST, msg).into_response();
    }

    let Some(sync) = current_sync() else {
        return legacy_uninitialized_response().into_response();
    };

    let since = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(since_secs);
    match crate::memory::sync::push_pull::collect_changes_since(
        sync.store().as_ref(),
        &workspace_id,
        since,
    )
    .await
    {
        Ok(diffs) => {
            let filtered: Vec<_> =
                diffs
                    .into_iter()
                    .filter(|diff| {
                        let Some(ref data) = diff.data else {
                            return true;
                        };
                        match deserialise_chunk(data) {
                            Ok(rec) => {
                                let level = rec.clearance.max(
                                    crate::security::clearance::level_from_metadata(&rec.metadata),
                                );
                                crate::security::clearance::can_access(caller_clearance, level)
                            }
                            Err(_) => false,
                        }
                    })
                    .collect();
            (StatusCode::OK, Json(filtered)).into_response()
        }
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to collect changes: {}", e),
        )
        .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_since_none_is_epoch() {
        assert_eq!(parse_since(&None), SystemTime::UNIX_EPOCH);
    }

    #[test]
    fn parse_since_empty_is_epoch() {
        assert_eq!(parse_since(&Some(String::new())), SystemTime::UNIX_EPOCH);
        assert_eq!(
            parse_since(&Some("   ".to_string())),
            SystemTime::UNIX_EPOCH
        );
    }

    #[test]
    fn parse_since_epoch_seconds() {
        let st = parse_since(&Some("0".to_string()));
        assert_eq!(st, SystemTime::UNIX_EPOCH);

        let st = parse_since(&Some("100".to_string()));
        assert_eq!(st, SystemTime::UNIX_EPOCH + Duration::from_secs(100));
    }

    #[test]
    fn parse_since_rfc3339() {
        let st = parse_since(&Some("1970-01-01T00:00:30Z".to_string()));
        assert_eq!(st, SystemTime::UNIX_EPOCH + Duration::from_secs(30));
    }

    #[test]
    fn parse_since_garbage_is_epoch() {
        assert_eq!(
            parse_since(&Some("not-a-date".to_string())),
            SystemTime::UNIX_EPOCH
        );
    }

    // -------------------------------------------------------------------
    // HTTP status code propagation tests
    // -------------------------------------------------------------------

    use axum::{body::Body, http::StatusCode};
    use http_body_util::BodyExt;

    struct AllowedPeersGuard(Option<std::ffi::OsString>);

    impl AllowedPeersGuard {
        fn set(val: Option<&str>) -> Self {
            let prev = std::env::var_os("XAVIER_ALLOWED_SYNC_PEERS");
            match val {
                Some(v) => std::env::set_var("XAVIER_ALLOWED_SYNC_PEERS", v),
                None => std::env::remove_var("XAVIER_ALLOWED_SYNC_PEERS"),
            }
            Self(prev)
        }
    }

    impl Drop for AllowedPeersGuard {
        fn drop(&mut self) {
            match self.0.take() {
                Some(prev) => std::env::set_var("XAVIER_ALLOWED_SYNC_PEERS", prev),
                None => std::env::remove_var("XAVIER_ALLOWED_SYNC_PEERS"),
            }
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn push_handler_returns_503_when_not_initialized() {
        use axum::response::IntoResponse;
        reset_memory_sync_for_test();
        // Ensure the singleton is empty (default state).
        // The handler should return 503 Service Unavailable.
        let resp = super::sync_push_handler(
            None,
            Json(
                serde_json::from_value(serde_json::json!({
                    "peer_url": "http://1.1.1.1:8080"
                }))
                .unwrap(),
            ),
        )
        .await;
        let response = resp.into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn pull_handler_returns_503_when_not_initialized() {
        use axum::response::IntoResponse;
        let resp = super::sync_pull_handler(Json(
            serde_json::from_value(serde_json::json!({
                "peer_url": "http://1.1.1.1:8080"
            }))
            .unwrap(),
        ))
        .await;
        let response = resp.into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn resolve_handler_returns_400_for_invalid_resolution() {
        use axum::response::IntoResponse;
        let resp = super::sync_resolve_handler(
            None,
            Path("conflict-123".to_string()),
            Json(SyncResolveRequest {
                resolution: "bogus".to_string(),
                chunk: None,
            }),
        )
        .await;
        let response = resp.into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        // Verify the body contains the error message.
        let body = response
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        let parsed: serde_json::Value = serde_json::from_slice(&body).expect("parse JSON");
        assert_eq!(parsed["status"], "error");
        assert!(parsed["message"]
            .as_str()
            .unwrap()
            .contains("resolution must be"));
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_validate_peer_url_schemes_and_hosts() {
        let _guard = AllowedPeersGuard::set(None);

        // Public literal IPs are allowed
        assert!(validate_peer_url("http://1.1.1.1:8080").await.is_ok());
        assert!(validate_peer_url("https://8.8.8.8").await.is_ok());
        assert!(validate_peer_url("http://[2001:4860:4860::8888]:8080")
            .await
            .is_ok());

        // Loopback targets are rejected by default when XAVIER_ALLOWED_SYNC_PEERS is unset
        assert!(validate_peer_url("http://localhost:8080").await.is_err());
        assert!(validate_peer_url("https://localhost").await.is_err());
        assert!(validate_peer_url("http://sub.localhost:8080")
            .await
            .is_err());
        assert!(validate_peer_url("http://127.0.0.1:8080").await.is_err());
        assert!(validate_peer_url("https://127.0.0.1").await.is_err());
        assert!(validate_peer_url("http://[::1]:8080").await.is_err());
        assert!(validate_peer_url("http://[::ffff:127.0.0.1]:8080")
            .await
            .is_err());

        // Invalid schemes
        assert!(validate_peer_url("ftp://1.1.1.1:8080").await.is_err());
        assert!(validate_peer_url("file:///etc/passwd").await.is_err());
        assert!(validate_peer_url("javascript:alert(1)").await.is_err());

        // Userinfo, query strings, and fragments are rejected
        assert!(validate_peer_url("http://user:pass@1.1.1.1:8080")
            .await
            .is_err());
        assert!(validate_peer_url("http://user@1.1.1.1:8080").await.is_err());
        assert!(validate_peer_url("http://1.1.1.1:8080?foo=bar")
            .await
            .is_err());
        assert!(validate_peer_url("http://1.1.1.1:8080#frag").await.is_err());

        // Private / internal / CGNAT / benchmarking / metadata IP ranges rejected
        assert!(validate_peer_url("http://10.0.0.1:8080").await.is_err());
        assert!(validate_peer_url("http://192.168.1.10:8080").await.is_err());
        assert!(validate_peer_url("http://172.16.0.1").await.is_err());
        assert!(validate_peer_url("http://169.254.169.254/latest/meta-data")
            .await
            .is_err());
        assert!(validate_peer_url("http://100.64.0.1:8080").await.is_err());
        assert!(validate_peer_url("http://198.18.0.1:8080").await.is_err());
        assert!(validate_peer_url("http://0.0.0.0").await.is_err());
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn test_validate_peer_url_allowlist() {
        let _guard = AllowedPeersGuard::set(Some(
            "10.0.0.5,http://192.168.1.50:8080,127.0.0.1,localhost",
        ));
        assert!(validate_peer_url("http://10.0.0.5:9000").await.is_ok());
        assert!(validate_peer_url("http://192.168.1.50:8080").await.is_ok());
        assert!(validate_peer_url("http://127.0.0.1:8080").await.is_ok());
        assert!(validate_peer_url("http://localhost:8080").await.is_ok());
        // Userinfo/query/fragment remain rejected even for allowlisted hosts
        assert!(validate_peer_url("http://user@127.0.0.1:8080")
            .await
            .is_err());
        assert!(validate_peer_url("http://127.0.0.1:8080?x=1")
            .await
            .is_err());
        assert!(validate_peer_url("http://127.0.0.1:8080#frag")
            .await
            .is_err());
        // Still rejects unlisted private / loopback IPs
        assert!(validate_peer_url("http://10.0.0.6:9000").await.is_err());
        assert!(validate_peer_url("http://[::1]:8080").await.is_err());
    }

    #[test]
    fn sync_error_response_does_not_leak_upstream_body() {
        let (status, Json(resp)) = super::sync_error_response(
            SyncError::Http {
                status: 502,
                url: "http://1.1.1.1:8080/v1/memory/push".to_string(),
                body: "SECRET_INTERNAL_STACK_TRACE".to_string(),
            },
            "http://1.1.1.1:8080".to_string(),
        );
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert!(!resp.message.contains("SECRET_INTERNAL_STACK_TRACE"));
        assert!(resp.message.contains("502"));
    }

    #[test]
    fn test_validate_workspace_id_traversal() {
        assert!(validate_workspace_id("default").is_ok());
        assert!(validate_workspace_id("workspace-123").is_ok());

        assert!(validate_workspace_id("../etc").is_err());
        assert!(validate_workspace_id("foo/bar").is_err());
        assert!(validate_workspace_id("foo\\bar").is_err());
        assert!(validate_workspace_id("..").is_err());

        // The strict validator also rejects what traversal checks miss.
        assert!(validate_workspace_id("a b").is_err());
        assert!(validate_workspace_id("ws;drop").is_err());
        assert!(validate_workspace_id("tab\tid").is_err());
        assert!(validate_workspace_id(&"x".repeat(129)).is_err());
        assert!(validate_workspace_id(&"x".repeat(128)).is_ok());
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn push_handler_rejects_ssrf_and_traversal() {
        use axum::response::IntoResponse;
        let _guard = AllowedPeersGuard::set(None);

        // SSRF attempt (metadata)
        let resp = super::sync_push_handler(
            None,
            Json(
                serde_json::from_value(serde_json::json!({
                    "peer_url": "http://169.254.169.254/latest/meta-data"
                }))
                .unwrap(),
            ),
        )
        .await
        .into_response();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // Loopback attempt without allowlist
        let resp = super::sync_push_handler(
            None,
            Json(
                serde_json::from_value(serde_json::json!({
                    "peer_url": "http://127.0.0.1:8080"
                }))
                .unwrap(),
            ),
        )
        .await
        .into_response();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // Path traversal attempt
        let resp = super::sync_push_handler(
            None,
            Json(
                serde_json::from_value(serde_json::json!({
                    "peer_url": "http://1.1.1.1:8080",
                    "workspace_id": "../evil"
                }))
                .unwrap(),
            ),
        )
        .await
        .into_response();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    struct MemorySyncResetGuard;

    impl Drop for MemorySyncResetGuard {
        fn drop(&mut self) {
            super::reset_memory_sync_for_test();
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn legacy_manifest_handler_filters_clearance_with_zero_store_gets() {
        use crate::memory::sync::manifest::tests::{make_clearance_record, CountingStore};
        use crate::memory::sync::Manifest;
        use crate::security::clearance::ClearanceLevel;
        use axum::response::IntoResponse;

        let _guard = MemorySyncResetGuard;
        let store = Arc::new(CountingStore::new(vec![
            make_clearance_record(
                "r1",
                "ws-1",
                "/memories/public",
                ClearanceLevel::Unclassified,
                serde_json::json!({ "clearance": "unclassified" }),
            ),
            make_clearance_record(
                "r2",
                "ws-2",
                "/memories/internal",
                ClearanceLevel::Internal,
                serde_json::Value::Null,
            ),
            make_clearance_record(
                "r3",
                "ws-3",
                "/memories/meta-secret",
                ClearanceLevel::Unclassified,
                serde_json::json!({ "clearance": "secret" }),
            ),
        ]));
        super::init_memory_sync(Arc::new(PeerMemorySync::new(
            store.clone(),
            "test-node".to_string(),
        )));

        // Missing extension falls back to ClearanceLevel::Unclassified.
        store.reset_counts();
        let resp = super::legacy_manifest_handler(None).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let manifest: Manifest = serde_json::from_slice(&body).unwrap();
        let paths: Vec<&str> = manifest
            .iter()
            .filter_map(|e| e.record_path.as_deref())
            .collect();
        assert_eq!(paths, vec!["/memories/public"]);
        assert_eq!(
            store.get_calls(),
            0,
            "legacy_manifest_handler must not call store.get"
        );
        assert_eq!(store.list_workspaces_calls(), 1);
        assert_eq!(store.list_calls(), 3);

        // Explicit Confidential extension includes Unclassified + Internal, excludes metadata Secret.
        store.reset_counts();
        let resp = super::legacy_manifest_handler(Some(axum::extract::Extension(
            ClearanceLevel::Confidential,
        )))
        .await
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let manifest: Manifest = serde_json::from_slice(&body).unwrap();
        let paths: Vec<&str> = manifest
            .iter()
            .filter_map(|e| e.record_path.as_deref())
            .collect();
        assert_eq!(paths, vec!["/memories/public", "/memories/internal"]);
        assert_eq!(
            store.get_calls(),
            0,
            "legacy_manifest_handler must not call store.get"
        );
        assert_eq!(store.list_workspaces_calls(), 1);
        assert_eq!(store.list_calls(), 3);
    }

    async fn spawn_mock_peer_receiver() -> (String, Arc<tokio::sync::Mutex<Vec<Vec<ChunkDiff>>>>) {
        use axum::{routing::post, Router};

        let received: Arc<tokio::sync::Mutex<Vec<Vec<ChunkDiff>>>> =
            Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let state = Arc::clone(&received);

        let app = Router::new().route(
            "/v1/memory/push",
            post(move |Json(diffs): Json<Vec<ChunkDiff>>| {
                let state = Arc::clone(&state);
                async move {
                    let count = diffs.len();
                    state.lock().await.push(diffs);
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({ "status": "ok", "received": count })),
                    )
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock peer");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        (format!("http://{}", addr), received)
    }

    fn make_push_clearance_record(
        id: &str,
        workspace: &str,
        content: &str,
        clearance: crate::security::clearance::ClearanceLevel,
        metadata: serde_json::Value,
    ) -> crate::memory::store::MemoryRecord {
        let now = jiff::Timestamp::now();
        crate::memory::store::MemoryRecord {
            id: id.to_string(),
            workspace_id: workspace.to_string(),
            path: format!("canary/{id}"),
            content: content.to_string(),
            metadata,
            created_at: now,
            updated_at: now,
            revision: 1,
            primary: true,
            clearance,
            ..Default::default()
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn push_handler_enforces_caller_clearance_and_fails_closed() {
        use crate::memory::store::MemoryStore;
        use crate::security::clearance::ClearanceLevel;
        use axum::response::IntoResponse;

        let _peers_guard = AllowedPeersGuard::set(Some("127.0.0.1"));
        let _sync_guard = MemorySyncResetGuard;
        reset_memory_sync_for_test();

        let store = Arc::new(crate::memory::sync::manifest::tests::TestStore {
            records: std::sync::Mutex::new(Vec::new()),
        });
        store
            .put(make_push_clearance_record(
                "unclass",
                "default",
                "UNCLASSIFIED_CANARY",
                ClearanceLevel::Unclassified,
                serde_json::json!({ "clearance": "unclassified" }),
            ))
            .await
            .unwrap();
        store
            .put(make_push_clearance_record(
                "internal",
                "default",
                "INTERNAL_CANARY",
                ClearanceLevel::Internal,
                serde_json::json!({ "clearance": "internal" }),
            ))
            .await
            .unwrap();
        store
            .put(make_push_clearance_record(
                "confidential",
                "default",
                "CONFIDENTIAL_CANARY",
                ClearanceLevel::Confidential,
                serde_json::json!({ "clearance": "confidential" }),
            ))
            .await
            .unwrap();
        store
            .put(make_push_clearance_record(
                "secret",
                "default",
                "SECRET_CANARY",
                ClearanceLevel::Secret,
                serde_json::json!({ "clearance": "secret" }),
            ))
            .await
            .unwrap();
        store
            .put(make_push_clearance_record(
                "top_secret",
                "default",
                "TOP_SECRET_CANARY",
                ClearanceLevel::TopSecret,
                serde_json::json!({ "clearance": "top_secret" }),
            ))
            .await
            .unwrap();

        let sync = Arc::new(PeerMemorySync::new(store, "test-node".to_string()));
        init_memory_sync(sync);

        let (peer_url, received) = spawn_mock_peer_receiver().await;

        // 1. Confidential caller pushes Unclassified/Internal/Confidential, excludes Secret/TopSecret.
        let resp = super::sync_push_handler(
            Some(axum::extract::Extension(ClearanceLevel::Confidential)),
            Json(SyncPeerRequest {
                peer_url: peer_url.clone(),
                workspace_id: Some("default".to_string()),
                since: Some("0".to_string()),
            }),
        )
        .await
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["session"]["chunks_sent"], 3);

        let batches = received.lock().await;
        assert_eq!(batches.len(), 1);
        let sent_contents: Vec<String> = batches[0]
            .iter()
            .map(|d| {
                let rec = deserialise_chunk(d.data.as_ref().unwrap()).unwrap();
                rec.content
            })
            .collect();
        assert!(sent_contents.contains(&"UNCLASSIFIED_CANARY".to_string()));
        assert!(sent_contents.contains(&"INTERNAL_CANARY".to_string()));
        assert!(sent_contents.contains(&"CONFIDENTIAL_CANARY".to_string()));
        assert!(!sent_contents.contains(&"SECRET_CANARY".to_string()));
        assert!(!sent_contents.contains(&"TOP_SECRET_CANARY".to_string()));
        drop(batches);

        // 2. Missing Extension<ClearanceLevel> fails closed to Unclassified.
        let resp = super::sync_push_handler(
            None,
            Json(SyncPeerRequest {
                peer_url: peer_url.clone(),
                workspace_id: Some("default".to_string()),
                since: Some("0".to_string()),
            }),
        )
        .await
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["session"]["chunks_sent"], 1);

        let batches = received.lock().await;
        assert_eq!(batches.len(), 2);
        let unclass_contents: Vec<String> = batches[1]
            .iter()
            .map(|d| {
                let rec = deserialise_chunk(d.data.as_ref().unwrap()).unwrap();
                rec.content
            })
            .collect();
        assert_eq!(unclass_contents, vec!["UNCLASSIFIED_CANARY".to_string()]);
        drop(batches);

        // 3. TopSecret caller pushes all 5 records.
        let resp = super::sync_push_handler(
            Some(axum::extract::Extension(ClearanceLevel::TopSecret)),
            Json(SyncPeerRequest {
                peer_url,
                workspace_id: Some("default".to_string()),
                since: Some("0".to_string()),
            }),
        )
        .await
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["session"]["chunks_sent"], 5);
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn push_handler_skips_outbound_request_when_all_records_exceed_clearance() {
        use crate::memory::store::MemoryStore;
        use crate::security::clearance::ClearanceLevel;
        use axum::response::IntoResponse;

        let _peers_guard = AllowedPeersGuard::set(Some("127.0.0.1"));
        let _sync_guard = MemorySyncResetGuard;
        reset_memory_sync_for_test();

        let store = Arc::new(crate::memory::sync::manifest::tests::TestStore {
            records: std::sync::Mutex::new(Vec::new()),
        });
        store
            .put(make_push_clearance_record(
                "secret_only",
                "default",
                "SECRET_ONLY_CANARY",
                ClearanceLevel::Secret,
                serde_json::json!({ "clearance": "secret" }),
            ))
            .await
            .unwrap();

        let sync = Arc::new(PeerMemorySync::new(store, "test-node".to_string()));
        init_memory_sync(sync);

        let (peer_url, received) = spawn_mock_peer_receiver().await;

        let resp = super::sync_push_handler(
            None,
            Json(SyncPeerRequest {
                peer_url,
                workspace_id: Some("default".to_string()),
                since: Some("0".to_string()),
            }),
        )
        .await
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["session"]["chunks_sent"], 0);
        assert!(
            received.lock().await.is_empty(),
            "peer must not receive an outbound HTTP request when all records exceed clearance"
        );
    }
}
