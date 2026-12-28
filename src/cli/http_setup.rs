//! Middleware and setup for the CLI HTTP server.
//!
//! This module implements authentication and rate-limiting middleware used by the
//! CLI's HTTP API. It ensures secure access via token validation and prevents
//! resource exhaustion through global rate limits.

use crate::cli::handlers::json_response;
use crate::cli::state::CliState;
use axum::{
    body::Body,
    extract::{ConnectInfo, OriginalUri, State},
    http::{HeaderMap, Method, Request, StatusCode},
    middleware::Next,
    response::Response,
};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tracing::warn;
use xavier::coordination::secrets::SecretLease;
use xavier::espacio::{can, SpaceAction, SpaceManager, SpaceRole};
use xavier::security::auth::{Claims, Permission};
use xavier::workspace::SpaceScopeError;

/// What a persistent `xav_` token must hold to reach a route.
///
/// The previous policy was a match with a `_ => true` arm, so every route
/// added after it inherited "allowed". An enum of requirements cannot be
/// extended by accident: a new route falls to `Read` or `Write` by method,
/// and the routes that must stay unreachable by scopes are named.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RequiredScope {
    Read,
    Write,
    /// No scope unlocks these — not even `all`. Root token only.
    RootOnly,
}

/// Second, independent layer behind the route-level role gate: prefixes a
/// scoped token can never reach, whatever its scopes say.
const ROOT_ONLY_PREFIXES: &[&str] = &[
    "/secrets/",
    "/security/tokens",
    "/v1/security/",
    // Persistent `xav_` API tokens (even with `all`), ephemeral sessions, and
    // `xsp_` space tokens are blocked here. Temporary lease tokens are admitted
    // through `lease_may_access` as a narrow capability exception: proxy
    // handlers bind them strictly to `SessionInfo.lease` (no cross-lease
    // substitution, no `clavis:` resolution) and `SecretEgressPolicy`.
    "/v1/proxy/request",
    // Clavis reads and writes the node's whole secret vault (JWT_PRIVATE_KEY,
    // DB_MASTER_KEY, node_secret_*). It used to stop at the role gate alone,
    // so a scoped `xav_` token holding `all` walked past the scope layer.
    "/v1/clavis",
    // Espacio admin plane (create, list all, get or delete any space). Space
    // tokens only pass the narrow own-space allowlist in
    // `space_token_may_access`, which also refuses these paths.
    "/api/v1/espacio/admin",
    // Invite redemption issues a member token: root only.
    "/api/v1/espacio/invites",
    // Auth recovery endpoints: root only.
    "/auth/recovery/",
];

/// POST routes that only read, so they need `read` and not `write`.
const READ_ONLY_POST_PREFIXES: &[&str] = &["/memory/search", "/v1/memories/search"];

/// Operational writes require configuration permission.
const CONFIG_WRITE_PREFIXES: &[&str] = &[
    "/v1/tasks/",
    "/xavier/agents/",
    "/xavier/openclaw/",
    "/memory/index-self",
    "/memory/manage",
    "/session/compact",
    "/v1/usage/",
];

fn requires_config_write(path: &str) -> bool {
    CONFIG_WRITE_PREFIXES.iter().any(|&prefix| {
        if prefix.ends_with('/') {
            path.starts_with(prefix)
        } else {
            path == prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|tail| tail.starts_with('/'))
        }
    })
}

fn read_only_post(path: &str) -> bool {
    READ_ONLY_POST_PREFIXES.iter().any(|p| path.starts_with(p))
        || matches!(
            path,
            "/code/find"
                | "/code/search"
                | "/code/memories"
                | "/code/context"
                | "/code/dependencies"
                | "/code/reverse-dependencies"
                | "/code/call-chain"
                | "/code/blast-radius"
                | "/code/situ"
                | "/memory/query"
                | "/v1/mesh/workspaces/query"
        )
}

pub(crate) async fn write_permission_middleware(req: Request<Body>, next: Next) -> Response {
    let path = req
        .extensions()
        .get::<OriginalUri>()
        .map_or_else(|| req.uri().path(), |uri| uri.0.path());
    let method = req.method();
    // The mesh handshake carries no Claims: auth_middleware exempts it
    // because the pairing secret is its credential (#4260). Without this the
    // claims check below would answer 403 to every exempted handshake.
    if *method == Method::POST && path == "/v1/mesh/handshake" {
        return next.run(req).await;
    }
    if matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) && !(*method == Method::POST && read_only_post(path))
    {
        let allowed = req.extensions().get::<Claims>().is_some_and(|claims| {
            if requires_config_write(path) {
                claims.role.can_edit_config()
            } else {
                claims.role.can_add_memory()
            }
        });
        if !allowed {
            return json_response(
                StatusCode::FORBIDDEN,
                serde_json::json!({"status":"error","message":"Insufficient permissions"}),
            );
        }
    }
    next.run(req).await
}

fn is_space_unlock_path(path: &str) -> bool {
    if let Some(rest) = path.strip_prefix("/api/v1/espacio/spaces/") {
        let trimmed = rest.trim_end_matches('/');
        if let Some((_id, tail)) = trimmed.split_once('/') {
            return tail == "unlock" || tail.starts_with("unlock/");
        }
    }
    false
}

pub(crate) fn required_scope(method: &Method, path: &str) -> RequiredScope {
    if path == "/v1/auth/session"
        || ROOT_ONLY_PREFIXES.iter().any(|p| path.starts_with(p))
        || is_space_unlock_path(path)
    {
        return RequiredScope::RootOnly;
    }
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
        || READ_ONLY_POST_PREFIXES.iter().any(|p| path.starts_with(p))
    {
        RequiredScope::Read
    } else {
        RequiredScope::Write
    }
}

pub(crate) fn token_satisfies(scopes: &[String], required: &RequiredScope) -> bool {
    let has = |scope: &str| scopes.iter().any(|s| s == scope);
    match required {
        RequiredScope::RootOnly => false,
        RequiredScope::Read => has("read") || has("all"),
        RequiredScope::Write => has("write") || has("all"),
    }
}

/// A lease token is a capability for the proxy, not a general session.
///
/// It is handed to a subprocess for one outbound call; it must not become a
/// node-wide session, so it is refused everywhere except `/v1/proxy/*`.
/// Although `/v1/proxy/request` is listed in [`ROOT_ONLY_PREFIXES`] (keeping
/// persistent `xav_` tokens, ephemeral sessions, and `xsp_` space tokens out),
/// temporary lease tokens are intentionally admitted here because the proxy
/// handlers strictly bind each request to `SessionInfo.lease` (constant-time
/// match, no `clavis:` lookup) and enforce `SecretEgressPolicy`.
pub(crate) fn lease_may_access(path: &str) -> bool {
    path.starts_with("/v1/proxy/")
}

/// Memory and MCP routes a space token may call, with the action each needs.
///
/// Every entry was audited (WP-13m): the handler works only through the
/// request's `WorkspaceContext` (or the explicit space-bound code in
/// `handlers::memory`), never through the node-global `CliState` stores.
/// Anything not listed stays refused: export, graph, decay, consolidate,
/// prune, evict, reindex, stats, sync, `/v1/memory/*` aliases and the rest.
fn space_memory_action(method: &Method, path: &str) -> Option<SpaceAction> {
    let post = *method == Method::POST;
    let get = matches!(*method, Method::GET | Method::HEAD);
    match path {
        "/memory/search" | "/v1/memories/search" if post => Some(SpaceAction::Read),
        "/memory/get" if get => Some(SpaceAction::Read),
        "/memory/add" | "/v1/memories" if post => Some(SpaceAction::Write),
        // The MCP handler re-checks the role per tool (search/get vs add).
        "/mcp/tools/call" if post => Some(SpaceAction::Read),
        _ if get => {
            let rest = path.strip_prefix("/v1/memories/")?;
            let (id, tail) = match rest.split_once('/') {
                Some((id, tail)) => (id, Some(tail)),
                None => (rest, None),
            };
            let literal_route = matches!(id, "graph" | "prune" | "search");
            let id_ok = !id.is_empty()
                && id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
            match tail {
                None | Some("outline") if id_ok && !literal_route => Some(SpaceAction::Read),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Whether a path is served from the space's own memory store (needs the
/// per-space `WorkspaceContext` extension).
fn space_path_needs_workspace(method: &Method, path: &str) -> bool {
    space_memory_action(method, path).is_some()
}

/// Path allowlist for `xsp_` space tokens, plus the role check.
///
/// Deny by default. A space token reaches only:
/// * `GET|HEAD /api/v1/espacio/spaces/{own}` (Read) and
///   `DELETE /api/v1/espacio/spaces/{own}` (Admin), for ITS OWN space, and
/// * the audited memory routes in [`space_memory_action`] (Reader: search and
///   get; Member and up: add), which run against the token's own space store.
///
/// Anything else, including any other sub-path, trailing slash or other
/// space, is refused.
///
/// Paths with encoded or dot segments are refused outright so no
/// normalisation step can turn an allowed path into another route.
pub(crate) fn space_token_may_access(
    path: &str,
    own_space_id: &str,
    role: SpaceRole,
    method: &Method,
) -> bool {
    if !path.starts_with('/')
        || path.contains('%')
        || path.contains('\\')
        || path.contains("//")
        || path.split('/').any(|seg| seg == "." || seg == "..")
    {
        return false;
    }
    if required_scope(method, path) == RequiredScope::RootOnly {
        return false;
    }
    if let Some(action) = space_memory_action(method, path) {
        return can(role, action);
    }
    let Some(id) = path.strip_prefix("/api/v1/espacio/spaces/") else {
        return false;
    };
    // WP-13n: link management of the OWN space, Admin only. Exactly
    // `{own}/links` (GET, POST) and `{own}/links/{link_id}` (DELETE).
    if let Some((space, tail)) = id.split_once('/') {
        if space != own_space_id {
            return false;
        }
        let ok = match (method, tail.split_once('/')) {
            (&Method::GET | &Method::POST, None) => {
                if tail == "members" || tail == "invites" {
                    return match *method {
                        Method::GET => can(role, SpaceAction::Read),
                        Method::POST => can(role, SpaceAction::ManageMembers),
                        _ => false,
                    };
                }
                tail == "links"
            }
            (&Method::DELETE, Some(("links", lid))) => {
                !lid.is_empty()
                    && lid
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            }
            (&Method::DELETE, Some(("members", mid))) => {
                let valid_mid = !mid.is_empty()
                    && mid
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
                if valid_mid {
                    return can(role, SpaceAction::ManageMembers);
                }
                false
            }
            (&Method::POST, Some(("members", rest))) => {
                if let Some((mid, "token")) = rest.split_once('/') {
                    let valid_mid = !mid.is_empty()
                        && mid
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
                    if valid_mid {
                        return can(role, SpaceAction::Admin);
                    }
                }
                false
            }
            _ => false,
        };
        return ok && can(role, SpaceAction::Admin);
    }
    // Exact match: no sub-path, no trailing slash, no prefix collision.
    if id != own_space_id {
        return false;
    }
    let action = match *method {
        Method::GET | Method::HEAD => SpaceAction::Read,
        Method::DELETE => SpaceAction::Admin,
        _ => return false,
    };
    can(role, action)
}

/// Claims role for a space token. Conservative: a role that may write maps
/// to `User`; Reader is `Readonly`. Never `Admin`.
pub(crate) fn claims_role_for(role: SpaceRole) -> xavier::security::auth::UserRole {
    if can(role, SpaceAction::Write) {
        xavier::security::auth::UserRole::User
    } else {
        xavier::security::auth::UserRole::Readonly
    }
}

/// Authenticate and gate a request that carries an `xsp_` token.
///
/// The `SpaceManager` is taken from a request extension installed by the
/// router. When none is installed (the production router mounts it later,
/// WP-13e) every `xsp_` token is refused with 401.
pub(crate) async fn handle_space_token(
    mut req: Request<Body>,
    token: &str,
    next: Next,
) -> Response {
    let unauthorized = || {
        json_response(
            StatusCode::UNAUTHORIZED,
            serde_json::json!({"status":"error","message":"Unauthorized"}),
        )
    };
    let forbidden = || {
        json_response(
            StatusCode::FORBIDDEN,
            serde_json::json!({"status":"error","message":"Forbidden"}),
        )
    };
    let Some(manager) = req.extensions().get::<Arc<SpaceManager>>().cloned() else {
        return unauthorized();
    };
    let auth = match xavier::espacio::tokens::verify_with_manager(&manager, token).await {
        Ok(a) => a,
        Err(_) => return unauthorized(),
    };
    // An explicit space header must agree with the token (403, never 404).
    if let Some(h) = req.headers().get("X-Xavier-Space") {
        if h.as_bytes() != auth.space_id.as_bytes() {
            return forbidden();
        }
    }
    if !space_token_may_access(req.uri().path(), &auth.space_id, auth.role, req.method()) {
        return forbidden();
    }
    // Memory and MCP routes run against the token's own space store. The
    // context is resolved per request and OVERWRITES any default context
    // layered outside this middleware; there is no fallback to the default
    // workspace: locked -> 423, anything else -> refused.
    if space_path_needs_workspace(req.method(), req.uri().path()) {
        match xavier::workspace::space_workspace_context(&manager, &auth.space_id).await {
            Ok(ctx) => {
                req.extensions_mut().insert(ctx);
            }
            Err(SpaceScopeError::Locked) => {
                return json_response(
                    StatusCode::LOCKED,
                    serde_json::json!({"status":"error","message":"Space is locked"}),
                );
            }
            Err(SpaceScopeError::EncryptionPending) => {
                return json_response(
                    StatusCode::NOT_IMPLEMENTED,
                    serde_json::json!({
                        "status": "error",
                        "message": "space key ring unavailable"
                    }),
                );
            }
            Err(SpaceScopeError::Unavailable) => return forbidden(),
        }
    }
    let claims_role = claims_role_for(auth.role);
    req.extensions_mut().insert(SessionInfo {
        is_ephemeral: false,
        api_token: None,
        user_id: Some(auth.member_id.clone()),
        lease: None,
    });
    req.extensions_mut()
        .insert(xavier::security::auth::Claims::new(
            auth.member_id.clone(),
            "space_token@swal.dev".to_string(),
            claims_role,
            jiff::Span::new().hours(1),
        ));
    req.extensions_mut().insert(auth);
    next.run(with_memory_write_caller(req)).await
}

/// Maloca reads are authenticated by default; only the status reads listed in
/// `MALOCA_PUBLIC_READ_PATHS` are public.
const MALOCA_PUBLIC_READ_PATHS: &[&str] = &[
    "pack",
    "backlog",
    "mesh",
    "nodes",
    "params",
    "feed/status",
    "challenges/stats",
    "challenges/training-gate",
    "registry",
    "models/health",
];

pub fn maloca_read_requires_auth(path: &str) -> bool {
    let rest = path
        .strip_prefix("/v1/maloca/")
        .or_else(|| path.strip_prefix("/maloca/"));
    let Some(rest) = rest else {
        return true;
    };
    !MALOCA_PUBLIC_READ_PATHS.iter().any(|public| {
        rest.strip_prefix(public)
            .is_some_and(|tail| tail.is_empty() || tail.starts_with('/'))
    })
}

/// Auth gate for Maloca's endpoints (`/maloca/*`, `/v1/maloca/*`).
///
/// Reads are authenticated by default. Only the node/network status reads in
/// [`MALOCA_PUBLIC_READ_PATHS`] pass without a token (see
/// [`maloca_read_requires_auth`]); the panel sends its token and prompts for
/// one on 401. Every mutating verb goes through [`auth_middleware`]. OPTIONS
/// passes through unchanged; CORS preflight is handled by the `CorsLayer`
/// wrapping this middleware.
pub async fn maloca_mutation_auth_middleware(
    state: State<CliState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    // Only the status reads in MALOCA_PUBLIC_READ_PATHS stay public (both
    // `/maloca/*` and `/v1/maloca/*` spellings). Every other read and every
    // write falls through to `auth_middleware` below.
    // OPTIONS is CORS preflight: it carries no content and must never be
    // turned into a 401 by this gate, on any path.
    let is_read = matches!(*req.method(), Method::GET | Method::HEAD);
    if *req.method() == Method::OPTIONS || (is_read && !maloca_read_requires_auth(req.uri().path()))
    {
        return next.run(req).await;
    }
    auth_middleware(state, req, next).await
}

fn malformed_credential_response(message: &str) -> Response {
    json_response(
        StatusCode::BAD_REQUEST,
        serde_json::json!({"status":"error","message": message}),
    )
}

/// Extracts the presented credential from `X-Xavier-Token` or
/// `Authorization: Bearer <token>`. Fail-closed: a header that is present but
/// not valid UTF-8, an `Authorization` value without the `Bearer ` scheme or
/// with an empty/whitespace-only token, duplicate credential headers, or both
/// headers carrying different values is an explicit 400 — never silently
/// treated as an absent header or resolved ambiguously.
#[allow(clippy::result_large_err)]
fn extract_provided_token(headers: &HeaderMap) -> Result<&str, Response> {
    let mut x_values = headers.get_all("X-Xavier-Token").iter();
    let x_value = x_values.next();
    if x_values.next().is_some() {
        return Err(malformed_credential_response(
            "Malformed credential header: duplicate X-Xavier-Token header",
        ));
    }
    let mut auth_values = headers.get_all("Authorization").iter();
    let auth_value = auth_values.next();
    if auth_values.next().is_some() {
        return Err(malformed_credential_response(
            "Malformed credential header: duplicate Authorization header",
        ));
    }

    let x_token = match x_value {
        Some(value) => Some(value.to_str().map_err(|_| {
            malformed_credential_response(
                "Malformed credential header: X-Xavier-Token is not valid UTF-8",
            )
        })?),
        None => None,
    };
    let auth_token = match auth_value {
        Some(value) => {
            let raw = value.to_str().map_err(|_| {
                malformed_credential_response(
                    "Malformed credential header: Authorization is not valid UTF-8",
                )
            })?;
            let bearer = raw.strip_prefix("Bearer ").ok_or_else(|| {
                malformed_credential_response(
                    "Malformed credential header: Authorization must use the Bearer scheme",
                )
            })?;
            if bearer.trim().is_empty() {
                return Err(malformed_credential_response(
                    "Malformed credential header: Authorization Bearer token is empty",
                ));
            }
            Some(bearer)
        }
        None => None,
    };
    match (x_token, auth_token) {
        (Some(x), Some(a)) if x != a => Err(malformed_credential_response(
            "Ambiguous credential headers: X-Xavier-Token and Authorization disagree",
        )),
        (Some(x), _) => Ok(x),
        (None, Some(a)) => Ok(a),
        (None, None) => Ok(""),
    }
}

/// Auth middleware.
pub async fn auth_middleware(
    State(state): State<CliState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let path = req.uri().path();
    // #4152: exact (method, raw path) allowlist, evaluated before routing.
    // Malformed/traversal paths are rejected with 400; everything else not
    // explicitly public falls through to authentication (fail-closed).
    match xavier_auth_guard::PublicRoutePolicy::default().evaluate(req.method().as_str(), path) {
        xavier_auth_guard::RouteAccessDecision::AllowPublic => {
            let mut req = req;
            if req.uri().path() == "/v1/mesh/handshake"
                && extract_provided_token(req.headers())
                    .is_ok_and(|token| state.xavier_token.verify(token))
            {
                req.extensions_mut()
                    .insert(xavier::server::v1_api::NodeTokenHolder);
            }
            return next.run(with_memory_write_caller(req)).await;
        }
        xavier_auth_guard::RouteAccessDecision::RejectMalformedPath => {
            return json_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({"status":"error","message":"Malformed path"}),
            );
        }
        xavier_auth_guard::RouteAccessDecision::RequireAuth => {}
    }

    // #4147: the root token is resolved once at startup into `state`; never
    // re-read the environment per request. An unconfigured cache fails closed.
    if !state.xavier_token.is_configured() {
        return json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({"status":"error","message":"Security token not configured"}),
        );
    }

    let provided_token_str = match extract_provided_token(req.headers()) {
        Ok(token) => token,
        Err(resp) => return resp,
    };

    // 1. Check Root Token (constant-time against the startup-cached token)
    if state.xavier_token.verify(provided_token_str) {
        // Root token bypasses RBAC for now as "Super Admin"
        let mut req = req;
        // Marker only this branch inserts: root-only surfaces (espacio admin)
        // require it rather than trusting a claimed role.
        req.extensions_mut()
            .insert(xavier::adapters::inbound::http::routes::RootCredential);
        req.extensions_mut().insert(SessionInfo {
            is_ephemeral: false,
            api_token: None,
            user_id: None,
            lease: None,
        });
        req.extensions_mut()
            .insert(xavier::security::auth::Claims::new(
                "root".to_string(),
                "admin@swal.dev".to_string(),
                xavier::security::auth::UserRole::Admin,
                jiff::Span::new().hours(1),
            ));
        return next.run(with_memory_write_caller(req)).await;
    }

    // 1b. Space-scoped tokens (WP-13l). Terminal: a token with this prefix is
    // never retried against the other schemes.
    if provided_token_str.starts_with("xsp_") {
        let token = provided_token_str.to_string();
        return handle_space_token(req, &token, next).await;
    }

    // 2. Check Lease Token (F3 - Proxy Authentication)
    if let Some(lease) = state.secrets_engine.get_lease(provided_token_str).await {
        if !lease.is_expired() {
            let path = req.uri().path();
            if !lease_may_access(path) {
                return json_response(
                    StatusCode::FORBIDDEN,
                    serde_json::json!({
                        "status": "error",
                        "message": "Lease tokens are only valid for /v1/proxy"
                    }),
                );
            }
            let mut req = req;
            req.extensions_mut().insert(SessionInfo {
                is_ephemeral: true,
                api_token: None,
                user_id: None,
                lease: Some(lease),
            });
            req.extensions_mut()
                .insert(xavier::security::auth::Claims::new(
                    "agent_lease".to_string(),
                    "agent@swal.dev".to_string(),
                    xavier::security::auth::UserRole::User,
                    jiff::Span::new().hours(1),
                ));
            return next.run(with_memory_write_caller(req)).await;
        }
    }

    // 3. Check Ephemeral Session (Zero-Trust Frontend)
    if state.session_manager.validate_session(provided_token_str) {
        if required_scope(req.method(), req.uri().path()) == RequiredScope::RootOnly {
            return json_response(
                StatusCode::FORBIDDEN,
                serde_json::json!({"status":"error","message":"Insufficient scopes"}),
            );
        }
        let mut req = req;
        req.extensions_mut().insert(SessionInfo {
            is_ephemeral: true,
            api_token: None,
            user_id: None,
            lease: None,
        });
        req.extensions_mut()
            .insert(xavier::security::auth::Claims::new(
                "ephemeral_session".to_string(),
                "session@swal.dev".to_string(),
                xavier::security::auth::UserRole::User,
                jiff::Span::new().hours(1),
            ));
        return next.run(with_memory_write_caller(req)).await;
    }

    // 4. Check Persistent API Tokens
    if provided_token_str.starts_with("xav_") {
        let store = xavier::security::tokens::TokenStore::new();
        if let Ok(Some(token_meta)) = store.validate_token(provided_token_str).await {
            // Scope validation. Deny by default: the requirement is derived
            // from the method and the path, not from a list of allowed
            // paths, so a route nobody classified comes out closed.
            let required = required_scope(req.method(), path);
            if !token_satisfies(&token_meta.scopes, &required) {
                return json_response(
                    StatusCode::FORBIDDEN,
                    serde_json::json!({"status":"error","message":"Insufficient scopes"}),
                );
            }

            let mut req = req;
            req.extensions_mut().insert(SessionInfo {
                is_ephemeral: false,
                api_token: Some(token_meta),
                user_id: None,
                lease: None,
            });
            req.extensions_mut()
                .insert(xavier::security::auth::Claims::new(
                    "api_token".to_string(),
                    "api_token@swal.dev".to_string(),
                    xavier::security::auth::UserRole::User,
                    jiff::Span::new().hours(1),
                ));
            return next.run(with_memory_write_caller(req)).await;
        }
    }

    // 5. Check JWT Tokens
    if let Ok(secret) = std::env::var("XAVIER_JWT_SECRET") {
        if let Ok(claims) =
            xavier::security::auth::validate_jwt(provided_token_str, secret.as_bytes())
        {
            if required_scope(req.method(), req.uri().path()) == RequiredScope::RootOnly {
                return json_response(
                    StatusCode::FORBIDDEN,
                    serde_json::json!({"status":"error","message":"Insufficient scopes"}),
                );
            }
            let mut req = req;
            req.extensions_mut().insert(SessionInfo {
                is_ephemeral: false,
                api_token: None,
                user_id: Some(claims.sub.clone()),
                lease: None,
            });
            req.extensions_mut().insert(claims);
            return next.run(with_memory_write_caller(req)).await;
        }
    }

    json_response(
        StatusCode::UNAUTHORIZED,
        serde_json::json!({"status":"error","message":"Unauthorized"}),
    )
}

fn with_memory_write_caller(mut req: Request<Body>) -> Request<Body> {
    use xavier::adapters::inbound::http::middleware::rate_limit::{
        memory_write_caller_key, MemoryWriteCallerKey,
    };
    let session = req.extensions().get::<SessionInfo>();
    let claims = req.extensions().get::<xavier::security::auth::Claims>();
    let ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0);
    let key = memory_write_caller_key(
        session
            .and_then(|s| s.api_token.as_ref())
            .map(|t| t.id.as_str()),
        session
            .and_then(|s| s.lease.as_ref())
            .map(|l| l.agent_id.as_str()),
        claims.map(|c| c.sub.as_str()),
        ip,
    );
    req.extensions_mut().insert(MemoryWriteCallerKey(key));
    req
}

#[derive(Clone, Debug)]
pub struct SessionInfo {
    pub is_ephemeral: bool,
    pub api_token: Option<xavier::security::tokens::ApiTokenMetadata>,
    pub user_id: Option<String>,
    pub lease: Option<SecretLease>,
}

/// Rate limit middleware.
/// Limitador de `/auth/*` EN MEMORIA (ventana fija de 60 s).
///
/// No consulta la base a proposito. El conteo anterior vivia en la tabla `rate_limit_usage` y en un
/// nodo cargado la escritura del conteo fallaba en silencio: medido en vivo, 25 intentos de login
/// seguidos no dejaron NI UNA fila nueva y jamas aparecio un 429. La puerta de la fuerza bruta no
/// puede depender de una escritura que puede fallar.
static AUTH_LIMITER: LazyLock<Mutex<HashMap<String, (Instant, u32)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Nucleo de ventana fija. Separado para poder probarlo sin esperar 60 s reales.
fn auth_window_allow(
    ventanas: &mut HashMap<String, (Instant, u32)>,
    clave: &str,
    limite: u32,
    ahora: Instant,
    ventana: Duration,
) -> bool {
    match ventanas.get_mut(clave) {
        Some((inicio, cuenta)) => {
            if ahora.duration_since(*inicio) >= ventana {
                *inicio = ahora;
                *cuenta = 1;
                1 <= limite
            } else {
                *cuenta += 1;
                *cuenta <= limite
            }
        }
        // Primera peticion de esta clave: tambien respeta el limite (con limite 0 se corta).
        None => {
            ventanas.insert(clave.to_string(), (ahora, 1));
            1 <= limite
        }
    }
}

/// Most distinct clients tracked by [`AUTH_LIMITER`] at once.
const AUTH_LIMITER_MAX_KEYS: usize = 100_000;
/// Above this size, expired windows are pruned on each new client.
const AUTH_LIMITER_PRUNE_AT: usize = 10_000;

/// [`auth_window_allow`] with a bounded map: expired windows are pruned once
/// the map grows, and a new client is refused while the map is full.
fn auth_window_allow_bounded(
    ventanas: &mut HashMap<String, (Instant, u32)>,
    clave: &str,
    limite: u32,
    ahora: Instant,
    ventana: Duration,
    max_keys: usize,
    prune_at: usize,
) -> bool {
    if !ventanas.contains_key(clave) {
        if ventanas.len() >= prune_at {
            ventanas.retain(|_, (inicio, _)| ahora.duration_since(*inicio) < ventana);
        }
        if ventanas.len() >= max_keys {
            return false;
        }
    }
    auth_window_allow(ventanas, clave, limite, ahora, ventana)
}

/// Registra un intento de `/auth/*` y dice si se permite (ventana real de 60 s).
fn auth_rate_allow(provider: &str, limite: u32) -> bool {
    let mut m = AUTH_LIMITER.lock().unwrap_or_else(|e| e.into_inner());
    auth_window_allow_bounded(
        &mut m,
        provider,
        limite,
        Instant::now(),
        Duration::from_secs(60),
        AUTH_LIMITER_MAX_KEYS,
        AUTH_LIMITER_PRUNE_AT,
    )
}

/// Client key for the auth limiter. `X-Forwarded-For` is honoured only when
/// the TCP peer is a trusted proxy (`XAVIER_TRUSTED_PROXIES`), as in the
/// general rate limiter.
fn auth_client_key(peer: Option<std::net::IpAddr>, headers: &axum::http::HeaderMap) -> String {
    let Some(peer) = peer else {
        return "api_gateway".to_string();
    };
    if xavier::adapters::inbound::http::middleware::rate_limit::is_trusted_proxy(peer) {
        if let Some(client) = headers
            .get("x-forwarded-for")
            .and_then(|h| h.to_str().ok())
            .and_then(|v| v.split(',').next())
            .and_then(|v| v.trim().parse::<std::net::IpAddr>().ok())
        {
            return format!("ip:{client}");
        }
    }
    format!("ip:{peer}")
}

/// Limitador de tasa EXCLUSIVO del nido de autenticacion.
///
/// Se monta con `from_fn` sobre el router de `auth_routes`, es decir DENTRO del nest `/auth`, y por
/// eso no mira el path: axum recorta el prefijo al enrutar hacia el router anidado, de modo que
/// dentro de esta capa la ruta es `/login` y no `/auth/login`. Comprobado a golpes: la condicion
/// `path.starts_with("/auth/")` jamas era cierta aqui y el limite no disparaba nunca.
///
/// Como todo lo que entra en este nest es autenticacion, se limita todo por igual. El contador es en
/// memoria (ver AUTH_LIMITER) y el tope por defecto es 20 por minuto (XAVIER_AUTH_RATE_LIMIT).
pub async fn auth_rate_limit_middleware(req: Request<Body>, next: Next) -> Response {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|addr| addr.0.ip());
    let mut provider = auth_client_key(peer, req.headers());
    if let Some(session) = req.extensions().get::<SessionInfo>() {
        if let Some(lease) = &session.lease {
            provider = format!("agent:{}", lease.agent_id);
        }
    }

    let limite = std::env::var("XAVIER_AUTH_RATE_LIMIT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);
    if !auth_rate_allow(&provider, limite) {
        warn!("Auth rate limit exceeded for {}", provider);
        return json_response(
            StatusCode::TOO_MANY_REQUESTS,
            serde_json::json!({
                "status": "error",
                "message": format!(
                    "Demasiados intentos de autenticacion. Maximo {} por minuto.",
                    limite
                ),
            }),
        );
    }

    next.run(req).await
}

/// Admission verdict for a single rate-limit read.
///
/// `Unavailable` is a refusal. Both `Err` arms below used to log and let the
/// request through, so an unreachable metrics DB silently turned every limit
/// into "unlimited". A limiter that cannot answer now refuses.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RateLimitVerdict {
    Allow,
    /// Over the limit. `retry_after` is set when the limiter knows the deadline.
    Limited {
        retry_after: Option<String>,
    },
    Unavailable,
}

/// Reads the proxy RPM counter: `Ok(true)` may pass, `Ok(false)` is over the
/// limit, and an unreadable limiter is `Unavailable` (never an implicit allow).
fn rpm_verdict(result: anyhow::Result<bool>) -> RateLimitVerdict {
    match result {
        Ok(true) => RateLimitVerdict::Allow,
        Ok(false) => RateLimitVerdict::Limited { retry_after: None },
        Err(_) => RateLimitVerdict::Unavailable,
    }
}

/// Reads the global cooldown: only an absent or already-expired deadline read
/// successfully allows the request. A failed read is `Unavailable`.
fn cooldown_verdict(
    result: anyhow::Result<Option<jiff::Timestamp>>,
    now: jiff::Timestamp,
) -> RateLimitVerdict {
    match result {
        Ok(None) => RateLimitVerdict::Allow,
        Ok(Some(until)) if until <= now => RateLimitVerdict::Allow,
        Ok(Some(until)) => RateLimitVerdict::Limited {
            retry_after: Some(until.to_string()),
        },
        Err(_) => RateLimitVerdict::Unavailable,
    }
}

/// 503 for an unreadable limiter. The request is refused until the limiter can
/// answer again; there is no per-request state to initialise, so the very first
/// request behaves like any other: `CliState` builds `RateLimitManager` at
/// startup (which connects the metrics DB), and if that DB is unreachable the
/// first request is a 503 rather than an unlimited pass.
fn limiter_unavailable() -> Response {
    json_response(
        StatusCode::SERVICE_UNAVAILABLE,
        serde_json::json!({
            "status": "error",
            "message": "Rate limiter unavailable; request refused (fail-closed).",
        }),
    )
}

/// Limitador de tasa que SI se ejecuta en este servidor.
///
/// Lo trae `server.rs` por el import glob `pub use crate::cli::http_setup::*` y lo monta con
/// `from_fn_with_state` sobre los grupos de rutas, incluido el nest de `/auth`.
///
/// OJO: `crate::middleware::token_bucket::rate_limit_middleware` es OTRA funcion con la misma
/// intencion, y la usan las rutas del crate lib (`src/adapters/inbound/http/routes.rs:272`).
/// Parchear la que no corresponde no cambia nada de lo que llega por HTTP a este servidor: eso ya
/// paso dos veces, asi que si tocas limites, comprueba PRIMERO cual esta montado donde.
pub async fn rate_limit_middleware(
    State(state): State<CliState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let path = req.uri().path();

    // Default provider based on IP if available
    let mut provider = if let Some(addr) = req.extensions().get::<ConnectInfo<SocketAddr>>() {
        format!("ip:{}", addr.0.ip())
    } else {
        "api_gateway".to_string()
    };

    // Override with agent_id if lease is present
    if let Some(session) = req.extensions().get::<SessionInfo>() {
        if let Some(lease) = &session.lease {
            provider = format!("agent:{}", lease.agent_id);
        }
    }

    // F3: Proxy RPM Rate Limiting. Pre-flight now only *reserves* the slot
    // in memory (#4148 review B4): the old pre-track persisted a hardcoded
    // 200 and the post-flight below persisted the real status, so one
    // proxied request was counted twice. The reservation is what concurrent
    // pre-checks see; the single persisted write happens post-flight via
    // `track_reserved_request`.
    let mut proxy_reserved = false;
    if path.starts_with("/v1/proxy/") {
        let limit = std::env::var("XAVIER_PROXY_RATE_LIMIT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(60);

        match rpm_verdict(state.rate_manager.reserve_rpm_limit(&provider, limit).await) {
            RateLimitVerdict::Allow => {
                proxy_reserved = true;
            }
            RateLimitVerdict::Limited { .. } => {
                warn!("Proxy rate limit exceeded for {}", provider);
                return json_response(
                    StatusCode::TOO_MANY_REQUESTS,
                    serde_json::json!({
                        "status": "error",
                        "message": "Proxy rate limit exceeded. Max 60 requests per minute.",
                    }),
                );
            }
            RateLimitVerdict::Unavailable => {
                warn!(
                    "Proxy rate limit unreadable for {}; refusing request (fail-closed)",
                    provider
                );
                return limiter_unavailable();
            }
        }
    }

    match cooldown_verdict(
        state
            .rate_manager
            .get_status(&provider)
            .await
            .map(|status| status.rate_limited_until),
        jiff::Timestamp::now(),
    ) {
        RateLimitVerdict::Allow => {}
        RateLimitVerdict::Limited { retry_after } => {
            warn!("Global rate limit reached, blocking request");
            let mut body = serde_json::json!({
                "status": "error",
                "message": "Rate limit exceeded. Please try again later.",
            });
            if let Some(retry_after) = retry_after {
                body["retry_after"] = serde_json::Value::String(retry_after);
            }
            return json_response(StatusCode::TOO_MANY_REQUESTS, body);
        }
        RateLimitVerdict::Unavailable => {
            warn!(
                "Global rate limit unreadable for {}; refusing request (fail-closed)",
                provider
            );
            return limiter_unavailable();
        }
    }

    let response = next.run(req).await;

    // Persist exactly once (#4148 review B4): a reserved proxy request was
    // already counted in memory at pre-flight, so its post-flight write must
    // not record in memory again. Unreserved requests keep the plain
    // persist-plus-record path. A failed persist stays visible at warn
    // level, as before, and never double-counts.
    let status = response.status().as_u16();
    let tracked = if proxy_reserved {
        state
            .rate_manager
            .track_reserved_request(&provider, 1, status, 0.0, false)
            .await
    } else {
        state
            .rate_manager
            .track_request(&provider, 1, status, 0.0, false)
            .await
    };
    if let Err(e) = tracked {
        warn!("Failed to track rate limit usage: {}", e);
    }

    response
}

/// The regression pinned here: every `Err` from the limiter used to reach
/// `next.run(req)` unharmed. The verdict type makes that shape unrepresentable,
/// and these tests fail if someone reintroduces an `Err` arm that allows.
#[cfg(test)]
mod rate_limit_verdict_tests {
    use super::{cooldown_verdict, rpm_verdict, RateLimitVerdict};
    use jiff::{Span, Timestamp};

    #[test]
    fn proxy_rpm_read_failure_is_a_refusal() {
        assert_eq!(
            rpm_verdict(Err(anyhow::anyhow!("metrics db unreachable"))),
            RateLimitVerdict::Unavailable
        );
    }

    #[test]
    fn proxy_rpm_success_arms_are_unchanged() {
        assert_eq!(rpm_verdict(Ok(true)), RateLimitVerdict::Allow);
        assert_eq!(
            rpm_verdict(Ok(false)),
            RateLimitVerdict::Limited { retry_after: None }
        );
    }

    #[test]
    fn global_cooldown_read_failure_is_a_refusal() {
        assert_eq!(
            cooldown_verdict(
                Err(anyhow::anyhow!("metrics db unreachable")),
                Timestamp::now()
            ),
            RateLimitVerdict::Unavailable
        );
    }

    #[test]
    fn global_cooldown_allows_only_absent_or_expired() {
        let now = Timestamp::now();
        assert_eq!(cooldown_verdict(Ok(None), now), RateLimitVerdict::Allow);
        assert_eq!(
            cooldown_verdict(Ok(Some(now - Span::new().minutes(1))), now),
            RateLimitVerdict::Allow
        );

        let until = now + Span::new().minutes(5);
        match cooldown_verdict(Ok(Some(until)), now) {
            RateLimitVerdict::Limited { retry_after } => {
                assert_eq!(retry_after.as_deref(), Some(until.to_string().as_str()));
            }
            other => panic!("active cooldown must limit, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod auth_limit_tests {
    use super::auth_window_allow;
    use super::{auth_client_key, auth_window_allow_bounded};

    #[test]
    fn auth_limiter_prunes_expired_windows_and_caps_new_clients() {
        let mut v = std::collections::HashMap::new();
        let t0 = std::time::Instant::now();
        let ventana = std::time::Duration::from_secs(60);
        assert!(auth_window_allow_bounded(&mut v, "a", 5, t0, ventana, 2, 2));
        assert!(auth_window_allow_bounded(&mut v, "b", 5, t0, ventana, 2, 2));
        // Full and nothing expired: a new client is refused, known ones are not.
        assert!(!auth_window_allow_bounded(
            &mut v, "c", 5, t0, ventana, 2, 2
        ));
        assert!(auth_window_allow_bounded(&mut v, "a", 5, t0, ventana, 2, 2));
        // After the window, expired entries are pruned to make room.
        let later = t0 + ventana;
        assert!(auth_window_allow_bounded(
            &mut v, "c", 5, later, ventana, 2, 2
        ));
        assert_eq!(v.len(), 1);
    }

    #[test]
    #[serial_test::serial]
    fn auth_client_key_trusts_forwarded_for_only_from_trusted_proxies() {
        let mut h1 = axum::http::HeaderMap::new();
        h1.insert("x-forwarded-for", "203.0.113.7".parse().unwrap());
        let mut h2 = axum::http::HeaderMap::new();
        h2.insert("x-forwarded-for", "198.51.100.9".parse().unwrap());
        let proxy: std::net::IpAddr = "127.0.0.1".parse().unwrap();

        let previous = std::env::var_os("XAVIER_TRUSTED_PROXIES");
        std::env::remove_var("XAVIER_TRUSTED_PROXIES");
        let untrusted = (
            auth_client_key(Some(proxy), &h1),
            auth_client_key(Some(proxy), &h2),
        );
        std::env::set_var("XAVIER_TRUSTED_PROXIES", "127.0.0.1");
        let trusted = (
            auth_client_key(Some(proxy), &h1),
            auth_client_key(Some(proxy), &h2),
        );
        match previous {
            Some(value) => std::env::set_var("XAVIER_TRUSTED_PROXIES", value),
            None => std::env::remove_var("XAVIER_TRUSTED_PROXIES"),
        }

        assert_eq!(untrusted.0, "ip:127.0.0.1");
        assert_eq!(untrusted.0, untrusted.1, "header must be ignored");
        assert_eq!(trusted.0, "ip:203.0.113.7");
        assert_ne!(trusted.0, trusted.1);
    }
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    #[test]
    fn corta_al_llegar_al_limite_y_reabre_en_la_ventana_siguiente() {
        let mut v = HashMap::new();
        let t0 = Instant::now();
        let ventana = Duration::from_secs(60);
        assert!(auth_window_allow(&mut v, "k", 3, t0, ventana));
        assert!(auth_window_allow(&mut v, "k", 3, t0, ventana));
        assert!(auth_window_allow(&mut v, "k", 3, t0, ventana));
        assert!(!auth_window_allow(&mut v, "k", 3, t0, ventana));
        assert!(!auth_window_allow(
            &mut v,
            "k",
            3,
            t0 + Duration::from_secs(59),
            ventana
        ));
        assert!(auth_window_allow(
            &mut v,
            "k",
            3,
            t0 + Duration::from_secs(61),
            ventana
        ));
    }

    #[test]
    fn cada_clave_cuenta_aparte() {
        let mut v = HashMap::new();
        let t0 = Instant::now();
        let ventana = Duration::from_secs(60);
        assert!(auth_window_allow(&mut v, "a", 1, t0, ventana));
        assert!(!auth_window_allow(&mut v, "a", 1, t0, ventana));
        assert!(auth_window_allow(&mut v, "b", 1, t0, ventana));
    }

    #[test]
    fn limite_cero_corta_siempre() {
        let mut v = HashMap::new();
        let t0 = Instant::now();
        assert!(!auth_window_allow(
            &mut v,
            "k",
            0,
            t0,
            Duration::from_secs(60)
        ));
    }
}

#[cfg(test)]
mod scope_policy_tests {
    use super::{
        lease_may_access, required_scope, space_token_may_access, token_satisfies, RequiredScope,
        SpaceRole,
    };
    use axum::http::Method;

    fn scopes(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn ningun_scope_abre_las_rutas_de_secretos() {
        // `all` used to be the universal key: the old policy granted it to
        // anything that was not a memory route, which included /secrets/*.
        for scope_list in [
            vec!["all"],
            vec!["read", "write", "all"],
            vec!["read", "write", "admin", "secrets", "proxy"],
        ] {
            for path in [
                "/secrets/exec",
                "/secrets/lend",
                "/secrets/leases",
                "/secrets/revoke",
                "/secrets/history",
                "/security/tokens/abc/rotate",
                "/v1/security/approve",
                "/v1/proxy/request",
            ] {
                let required = required_scope(&Method::POST, path);
                assert_eq!(
                    required,
                    RequiredScope::RootOnly,
                    "{path} must be root-only"
                );
                assert!(
                    !token_satisfies(&scopes(&scope_list), &required),
                    "{scope_list:?} must not unlock {path}"
                );
            }
        }
    }

    #[test]
    fn una_ruta_nueva_cae_en_lectura_o_escritura_nunca_abierta() {
        // The regression: a route nobody classified used to inherit
        // `_ => true`. An unknown POST must now demand `write`.
        assert_eq!(
            required_scope(&Method::POST, "/some/route/added/later"),
            RequiredScope::Write
        );
        assert_eq!(
            required_scope(&Method::GET, "/some/route/added/later"),
            RequiredScope::Read
        );
        // A path that merely looks similar is not covered by the secret list.
        assert_eq!(
            required_scope(&Method::POST, "/secretsomething/else"),
            RequiredScope::Write
        );
    }

    #[test]
    fn memoria_conserva_sus_permisos() {
        let read = scopes(&["read"]);
        let write = scopes(&["write"]);
        let all = scopes(&["all"]);
        for path in ["/memory/search", "/v1/memories/search"] {
            // POST search only reads.
            let required = required_scope(&Method::POST, path);
            assert_eq!(required, RequiredScope::Read);
            assert!(token_satisfies(&read, &required));
            assert!(token_satisfies(&all, &required));
        }
        let required = required_scope(&Method::POST, "/memory/add");
        assert_eq!(required, RequiredScope::Write);
        assert!(token_satisfies(&write, &required));
        assert!(token_satisfies(&all, &required));
        assert!(!token_satisfies(&read, &required));
    }

    #[test]
    fn un_lease_solo_sirve_para_el_proxy() {
        assert!(lease_may_access("/v1/proxy/chat/completions"));
        assert!(lease_may_access("/v1/proxy/request"));
        for path in [
            "/secrets/exec",
            "/secrets/lend",
            "/memory/search",
            "/health",
            "/v1/security/approve",
            "/security/tokens",
        ] {
            assert!(!lease_may_access(path), "a lease must not reach {path}");
        }
    }

    /// D2: `/v1/clavis` reads and writes the node's whole secret vault
    /// (JWT_PRIVATE_KEY, DB_MASTER_KEY, node_secret_*), yet it was absent
    /// from `ROOT_ONLY_PREFIXES`. A scoped `xav_` token carrying `all` — the
    /// scope the old `_ => true` arm granted everywhere — therefore cleared
    /// the scope layer and only the role gate stood in front of the vault,
    /// where `/secrets/*` has to agree on three layers.
    #[test]
    fn space_unlock_is_root_only_and_never_a_space_token_path() {
        let path = "/api/v1/espacio/spaces/esp_a/unlock";
        assert_eq!(required_scope(&Method::POST, path), RequiredScope::RootOnly);
        assert!(!token_satisfies(
            &scopes(&["all"]),
            &RequiredScope::RootOnly
        ));
        assert!(!space_token_may_access(
            path,
            "esp_a",
            SpaceRole::Admin,
            &Method::POST
        ));
        assert!(!space_token_may_access(
            path,
            "esp_a",
            SpaceRole::Member,
            &Method::POST
        ));
    }

    #[test]
    fn invite_accept_is_root_only_and_never_a_space_token_path() {
        let path = "/api/v1/espacio/invites/01ABC/accept";
        assert_eq!(required_scope(&Method::POST, path), RequiredScope::RootOnly);
        assert!(!token_satisfies(
            &scopes(&["all"]),
            &RequiredScope::RootOnly
        ));
        assert!(!space_token_may_access(
            path,
            "esp_a",
            SpaceRole::Admin,
            &Method::POST
        ));
    }

    #[test]
    fn clavis_es_root_only_para_todos_los_scopes() {
        for scope_list in [
            vec!["all"],
            vec!["read", "write", "all"],
            vec!["read", "write", "admin", "secrets", "proxy"],
        ] {
            for path in ["/v1/clavis/keys/api_key_openai", "/v1/clavis/proxy"] {
                let required = required_scope(&Method::GET, path);
                assert_eq!(
                    required,
                    RequiredScope::RootOnly,
                    "{path} must be root-only"
                );
                // POST is the verb the proxy route and the PUT on keys use.
                assert_eq!(required_scope(&Method::POST, path), RequiredScope::RootOnly);
                assert_eq!(required_scope(&Method::PUT, path), RequiredScope::RootOnly);
                assert!(
                    !token_satisfies(&scopes(&scope_list), &required),
                    "{scope_list:?} must not unlock {path}"
                );
            }
        }
    }

    /// `ROOT_ONLY_PREFIXES` is matched with `starts_with`, and this entry
    /// carries no trailing `/` on purpose: it also covers the bare
    /// `/v1/clavis`, so a route mounted at the root of the Clavis namespace is
    /// root-only without anyone remembering to list it. The cost is that
    /// `/v1/clavisomething` is denied too — no such route exists, and denying
    /// it is the direction that fails safe. Pinned so that switching to
    /// `"/v1/clavis/"` to narrow the match cannot happen by accident: it would
    /// re-open `/v1/clavis` itself.
    #[test]
    fn el_prefijo_clavis_cubre_todo_el_namespace_incluso_el_bare() {
        for path in [
            "/v1/clavis",
            "/v1/clavis/proxy",
            "/v1/clavis/keys/api_key_openai",
            "/v1/clavis/keys/JWT_PRIVATE_KEY",
        ] {
            assert_eq!(
                required_scope(&Method::POST, path),
                RequiredScope::RootOnly,
                "{path} is inside the Clavis namespace and must stay root-only"
            );
        }
    }
}

#[cfg(test)]
mod space_token_tests {
    use super::*;
    use axum::{middleware::from_fn_with_state, routing::any, Extension, Router};
    use tower::ServiceExt;
    use xavier::espacio::tokens::create_space_with_owner_token;
    use xavier::espacio::SpaceContext;

    const OWN: &str = "esp_a";
    const ROOT: &str = "test-token";
    const OWN_PATH: &str = "/api/v1/espacio/spaces/esp_a";

    /// Minimal `CliState` for driving the real `auth_middleware`.
    async fn test_state() -> (CliState, tempfile::TempDir) {
        use crate::cli::state::CodeGraphState;
        use crate::codebase::connection_manager::ConnectionManager;
        use crate::coordination::KeyLendingEngine;
        use crate::secrets::audit::QmdAuditLogger;
        use parking_lot::Mutex;
        use tokio::sync::RwLock as AsyncRwLock;
        use xavier::agents::provider::router::{ProviderKind, ProviderRouter};
        use xavier::agents::rate_limit::RateLimitManager;
        use xavier::app::proxy_use_case::ProxyUseCase;
        use xavier::app::qmd_memory_adapter::QmdMemoryAdapter;
        use xavier::app::security_service::SecurityService;
        use xavier::codebase::conversations_db::ConversationsDb;
        use xavier::coordination::{SimpleAgentRegistry, XavierEventBus};
        use xavier::embedding::NoopEmbedder;
        use xavier::memory::agent_indexer::AgentIndexer;
        use xavier::memory::file_indexer::{FileIndexer, FileIndexerConfig};
        use xavier::memory::openclaw_indexer::OpenClawAgentIndexer;
        use xavier::memory::qmd_memory::QmdMemory;
        use xavier::memory::sqlite_vec_store::{
            VecSqliteMemoryStore, VecSqliteStoreConfig, DEFAULT_EMBEDDING_DIMENSIONS,
        };
        use xavier::observability::UsageCounters;
        use xavier::security::sessions::SessionManager;
        use xavier::tasks::store::{InMemoryTaskStore, TaskService};

        let dir = tempfile::tempdir().expect("tempdir");
        let project_id = format!("test_space_token_auth_{}", uuid::Uuid::new_v4());
        ConnectionManager::global()
            .connect_with_path(&project_id, dir.path().join("metrics.db"))
            .expect("isolated metrics db");
        let audit = Box::new(QmdAuditLogger::for_project(&project_id));
        audit.init_schema_async().await.expect("audit schema");
        let engine =
            Arc::new(KeyLendingEngine::new(audit, None).with_leases_project(project_id.clone()));

        let docs = Arc::new(AsyncRwLock::new(Vec::new()));
        let qmd_memory = Arc::new(QmdMemory::new_with_workspace(docs, "test-ws"));
        let memory_port = Arc::new(QmdMemoryAdapter::new(Arc::clone(&qmd_memory)));
        let store = Arc::new(
            VecSqliteMemoryStore::new(VecSqliteStoreConfig {
                path: dir.path().join("vec_store.db"),
                embedding_dimensions: DEFAULT_EMBEDDING_DIMENSIONS,
            })
            .await
            .expect("vec store"),
        );
        let cg_db = Arc::new(::code_graph::db::CodeGraphDB::in_memory().expect("code graph db"));
        let cg_state = Arc::new(AsyncRwLock::new(CodeGraphState {
            db: cg_db.clone(),
            indexer: Arc::new(::code_graph::indexer::Indexer::new(cg_db.clone())),
            query: Arc::new(::code_graph::query::QueryEngine::new(cg_db)),
        }));
        let state = CliState {
            memory: memory_port,
            qmd_memory,
            store,
            workspace_id: "test-ws".to_string(),
            workspace_dir: dir.path().to_path_buf(),
            state_dir: dir.path().to_path_buf(),
            auth_db: None,
            code_graph: cg_state,
            security: Arc::new(SecurityService::new()),
            security_scan: Arc::new(SecurityService::new()),
            _time_store: None,
            agent_registry: SimpleAgentRegistry::new(None),
            panel_store: Arc::new(
                ConversationsDb::open_in_memory("test-project")
                    .await
                    .expect("panel store"),
            ),
            secrets_engine: engine,
            event_bus: XavierEventBus::new(10),
            tasks: Arc::new(TaskService::new(Arc::new(InMemoryTaskStore::new()))),
            rate_manager: Arc::new(RateLimitManager::new()),
            prompt_cache: Arc::new(Mutex::new(std::collections::HashMap::new())),
            http_client: reqwest::Client::new(),
            proxy_use_case: Arc::new(ProxyUseCase::new(
                Arc::new(RateLimitManager::new()),
                Arc::new(Mutex::new(std::collections::HashMap::new())),
            )),
            usage_counters: Arc::new(UsageCounters::new()),
            session_manager: Arc::new(SessionManager::new(60)),
            provider_router: Arc::new(AsyncRwLock::new(ProviderRouter::new(ProviderKind::OpenAI))),
            embedder: Arc::new(NoopEmbedder),
            agent_indexer: Arc::new(AgentIndexer::new(FileIndexer::new(
                FileIndexerConfig::default(),
                None,
            ))),
            auth_store: None,
            xavier_token: xavier_auth_guard::CachedXavierToken::from_startup_value(Some(
                xavier::security::auth::resolve_xavier_token(),
            )),
            openclaw_indexer: Arc::new(OpenClawAgentIndexer::new(Arc::new(NoopEmbedder))),
            multi_db: xavier::storage::multi_db::MultiDbManager::new(),
            system_scan_cache: Arc::new(AsyncRwLock::new(None)),
            maloca: xavier::maloca::MalocaStore::open(&dir.path().join("maloca")),
        };
        (state, dir)
    }

    /// #4237 review M3: the production router mounts F12 on the workspace root
    /// of the CLI state it was built with, through the same empty/relative guard
    /// as the CLI mint helper. With `state.workspace_dir` on the guard path, a
    /// bare `state.workspace_dir.join("data")` would point the join route at a
    /// cwd-relative file and the secret the CLI minted would not redeem.
    #[tokio::test]
    #[serial_test::serial]
    async fn production_app_mounts_f12_on_the_state_workspace_root() {
        use crate::cli::server::{build_app, AppDeps};
        use xavier::mesh::pairing_registry::{
            canonical_registry_path, f12_data_dir, f12_data_dir_for, PairingSecretRegistry,
        };
        use xavier::workspace::{WorkspaceContext, WorkspaceState};

        let _env = crate::settings::tests::TempEnv::new();
        let tmp = tempfile::tempdir().expect("tempdir");
        let data_root = tmp.path().join("data-root");
        std::env::set_var("XAVIER_DATA_DIR", &data_root);
        // The guard case: an empty settings workspace dir resolves the data root,
        // so the helper and the CLI entry point agree by design.
        std::env::set_var("XAVIER_WORKSPACE_DIR", "");
        let mut settings = xavier::settings::XavierSettings::default();
        settings.license.mesh_accepted = true;
        let config_path = tmp.path().join("xavier.config.json");
        std::fs::write(&config_path, serde_json::to_string(&settings).unwrap()).unwrap();
        std::env::set_var("XAVIER_CONFIG_PATH", &config_path);
        let _token = TokenGuard::set(ROOT);

        let (mut state, _tmp_state) = test_state().await;
        // Relative is the same branch of the guard as empty; keeping it under
        // `target/` keeps the router's other mounts out of the repo `data/`.
        state.workspace_dir =
            std::path::PathBuf::from(format!("target/f12-m3-{}", std::process::id()));

        assert_eq!(
            f12_data_dir_for(&state.workspace_dir),
            f12_data_dir(),
            "the CLI state root and the mint helper must resolve one registry"
        );

        let workspace = WorkspaceState::new_minimal(
            state.workspace_id.clone(),
            state.workspace_dir.clone(),
            Arc::clone(&state.qmd_memory),
            Arc::clone(&state.store),
        )
        .await;
        let deps = AppDeps {
            workspace_ctx: WorkspaceContext {
                workspace_id: state.workspace_id.clone(),
                workspace: Arc::new(workspace),
            },
            space_manager: None,
            maloca_router: Router::new(),
            event_bus_for_ws: state.event_bus.clone(),
            no_ui: true,
        };
        let app = build_app(state, deps);

        let created = post_json_with_token(
            &app,
            "/v1/f12/networks",
            ROOT,
            r#"{"id":"net-m3","name":"M3 Net","owner_node":"node-owner"}"#,
        )
        .await;
        assert_eq!(created, StatusCode::CREATED);

        // The entry point `xavier mesh pairing-code` uses when no daemon answers.
        let secret = format!("secret-m3-{}", uuid::Uuid::new_v4());
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        PairingSecretRegistry::mint(&secret, now_secs + 3600).expect("mint");
        assert!(
            canonical_registry_path().exists(),
            "the mint must land on the canonical registry"
        );

        let joined = post_json_with_token(
            &app,
            "/v1/f12/networks/net-m3/join",
            ROOT,
            &format!(r#"{{"node_id":"node-m3","pairing_secret":"{secret}"}}"#),
        )
        .await;
        assert_eq!(
            joined,
            StatusCode::OK,
            "the served F12 state must read the registry the CLI minted"
        );
    }

    /// Production router over a loaded index: a parent, its child and a survivor.
    async fn deletion_app() -> (
        Router,
        CliState,
        Arc<xavier::workspace::WorkspaceState>,
        tempfile::TempDir,
    ) {
        use crate::cli::server::{build_app, AppDeps};
        use xavier::memory::qmd_memory::QmdMemory;
        use xavier::memory::store::{MemoryRecord, MemoryStore};
        use xavier::workspace::WorkspaceContext;

        let (state, tmp) = test_state().await;
        for (id, path, parent) in [
            ("doomed", "drop/parent", None),
            ("doomed-child", "drop-child/part", Some("doomed")),
            ("survivor", "keep/other", None),
        ] {
            state
                .store
                .put(MemoryRecord {
                    id: id.to_string(),
                    workspace_id: state.workspace_id.clone(),
                    path: path.to_string(),
                    content: format!("turquoise lighthouse {id}"),
                    metadata: serde_json::json!({}),
                    parent_id: parent.map(str::to_string),
                    ..Default::default()
                })
                .await
                .expect("seed record");
        }
        state.qmd_memory.set_store(Arc::clone(&state.store)).await;
        state.qmd_memory.init().await.expect("load index");
        assert_eq!(state.qmd_memory.all_documents().await.len(), 3);

        // The served workspace has its own index and graph over the same store.
        let pool = QmdMemory::new_lazy(state.workspace_id.clone());
        pool.set_store(Arc::clone(&state.store)).await;
        let workspace = Arc::new(
            xavier::workspace::WorkspaceState::new_minimal(
                state.workspace_id.clone(),
                state.workspace_dir.clone(),
                Arc::new(pool),
                Arc::clone(&state.store),
            )
            .await,
        );
        assert_eq!(workspace.memory.all_documents().await.len(), 3);
        for id in ["doomed", "survivor"] {
            workspace
                .index_memory_entities(id, "Alice works at Acme", &serde_json::json!({}))
                .await
                .expect("index entities");
        }
        let deps = AppDeps {
            workspace_ctx: WorkspaceContext {
                workspace_id: state.workspace_id.clone(),
                workspace: Arc::clone(&workspace),
            },
            space_manager: None,
            maloca_router: Router::new(),
            event_bus_for_ws: state.event_bus.clone(),
            no_ui: true,
        };
        (build_app(state.clone(), deps), state, workspace, tmp)
    }

    async fn search_body(app: &Router) -> String {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/memory/search")
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {ROOT}"))
                    .body(Body::from(r#"{"query":"turquoise lighthouse","limit":10}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    async fn assert_only_survivor_is_searchable(
        app: &Router,
        state: &CliState,
        workspace: &xavier::workspace::WorkspaceState,
    ) {
        let body = search_body(app).await;
        assert!(body.contains("keep/other"), "{body}");
        assert!(!body.contains("drop"), "deleted memory returned: {body}");
        let left = state.qmd_memory.all_documents().await;
        assert_eq!(left.len(), 1, "stats count the same index");
        let left = workspace.memory.all_documents().await;
        assert_eq!(left.len(), 1, "the v1 and MCP routes read this index");
        let left = workspace.entity_graph.memory_ids().await;
        assert_eq!(left, ["survivor".to_string()].into(), "entity graph");
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn deleted_memory_leaves_search_at_once_production_router() {
        let _token = TokenGuard::set(ROOT);
        let (app, state, workspace, _tmp) = deletion_app().await;
        // Warm the search cache, so a stale cached answer would show as well.
        assert!(search_body(&app).await.contains("drop/parent"));

        let body = r#"{"id":"doomed"}"#;
        let status = post_json_with_token(&app, "/memory/delete", ROOT, body).await;
        assert_eq!(status, StatusCode::OK);
        assert_only_survivor_is_searchable(&app, &state, &workspace).await;
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn pruned_memory_leaves_search_at_once_production_router() {
        let _token = TokenGuard::set(ROOT);
        let (app, state, workspace, tmp) = deletion_app().await;
        // The prune handler opens the store the environment points at.
        let db = tmp.path().join("vec_store.db");
        let _db = EnvRestore::set("XAVIER_MEMORY_VEC_PATH", db.to_str().unwrap());
        assert!(search_body(&app).await.contains("drop/parent"));

        let body = r#"{"prefix":"drop/","dry_run":true}"#;
        let status = post_json_with_token(&app, "/memory/prune", ROOT, body).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            state.qmd_memory.all_documents().await.len(),
            3,
            "a dry run must not touch the index"
        );

        let body = r#"{"prefix":"drop/"}"#;
        let status = post_json_with_token(&app, "/memory/prune", ROOT, body).await;
        assert_eq!(status, StatusCode::OK);
        assert_only_survivor_is_searchable(&app, &state, &workspace).await;
    }

    /// `POST` with a JSON body through the auth layer, for the production-router
    /// tests that need one.
    async fn post_json_with_token(app: &Router, path: &str, token: &str, body: &str) -> StatusCode {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(path)
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        resp.status()
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn operational_write_permissions_production_router() {
        use crate::cli::server::{build_app, AppDeps};
        use xavier::workspace::{WorkspaceContext, WorkspaceState};

        let _token = TokenGuard::set(ROOT);
        let _clearance = EnvRestore::set("XAVIER_REQUIRED_CLEARANCE_ROUTES", r#"{"routes":[]}"#);
        let (state, _tmp) = test_state().await;
        let session = state.session_manager.create_session();

        let workspace = WorkspaceState::new_minimal(
            state.workspace_id.clone(),
            state.workspace_dir.clone(),
            Arc::clone(&state.qmd_memory),
            Arc::clone(&state.store),
        )
        .await;
        let deps = AppDeps {
            workspace_ctx: WorkspaceContext {
                workspace_id: state.workspace_id.clone(),
                workspace: Arc::new(workspace),
            },
            space_manager: None,
            maloca_router: Router::new(),
            event_bus_for_ws: state.event_bus.clone(),
            no_ui: true,
        };
        let app = build_app(state, deps);

        let mut failures = Vec::new();
        for path in [
            "/v1/tasks/test-id/run",
            "/v1/tasks/sync",
            "/xavier/agents/register",
            "/xavier/agents/index",
            "/xavier/agents/sync",
            "/xavier/agents/test-id/push",
            "/xavier/agents/test-id/heartbeat",
            "/xavier/agents/test-id/unregister",
            "/xavier/agents/test-id/task/complete",
            "/xavier/agents/test-id/task/failed",
            "/xavier/openclaw/index",
            "/memory/index-self",
            "/memory/manage",
            "/session/compact",
            "/v1/usage/update",
            "/v1/usage/cooldown",
            "/v1/usage/track",
        ] {
            let user = call(&app, "POST", path, &session.id).await;
            let root = call(&app, "POST", path, ROOT).await;
            if user != StatusCode::FORBIDDEN
                || matches!(root, StatusCode::FORBIDDEN | StatusCode::METHOD_NOT_ALLOWED)
            {
                failures.push(format!("{path} returned User {user}, root {root}"));
            }
        }
        assert!(
            failures.is_empty(),
            "{} failing route cases\n{}",
            failures.len(),
            failures.join("\n")
        );

        let secret = "write-permissions-test-secret";
        let _secret = EnvRestore::set("XAVIER_JWT_SECRET", secret);
        let reader = jwt_for(xavier::security::auth::UserRole::Readonly, secret);
        for path in ["/panel/api/chat", "/memory/export-pack"] {
            assert_eq!(
                call(&app, "POST", path, &reader).await,
                StatusCode::FORBIDDEN,
                "{path}"
            );
            assert_ne!(
                call(&app, "POST", path, &session.id).await,
                StatusCode::FORBIDDEN,
                "{path}"
            );
        }
        for path in ["/memory/search", "/memory/query", "/code/find"] {
            assert_eq!(
                call(&app, "POST", path, &reader).await,
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "{path} should reach the JSON extractor"
            );
        }
    }

    #[test]
    fn single_line_mutating_routes_have_reviewed_permissions() {
        // List the existing single-line routes that use the default write permission.
        let default_writes = [
            "/memory/timeline/query",
            "/mcp/tools/call",
            "/memory/export-pack",
            "/v1/embeddings",
            "/v1/auth/session",
            "/login",
            "/register",
            "/refresh",
            "/logout",
            "/recover",
            "/totp/verify",
            "/totp/setup",
            "/security/scan",
            "/xavier/events/session",
            "/xavier/time/metric",
            "/xavier/sync/check",
            "/xavier/verify/save",
            "/panel/api/widgets",
            "/panel/api/graph",
            "/v1/mesh/peers/decode",
            "/panel/api/chat",
            "/plugins/sync",
        ];
        let route = regex::Regex::new(r#"^\s*\.route\("([^"]+)",.*\b(post|put|patch|delete)\("#)
            .expect("single-line route pattern");
        let source = include_str!("server.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("production server source");
        let mut unreviewed = Vec::new();
        for line in source.lines() {
            if let Some(route) = route.captures(line) {
                let path = &route[1];
                let method = &route[2];
                let covered = requires_config_write(path)
                    || ROOT_ONLY_PREFIXES.iter().any(|p| path.starts_with(p))
                    || line.contains("require_permission(")
                    || (method == "post"
                        && (read_only_post(path) || default_writes.contains(&path)));
                if !covered {
                    unreviewed.push(line.trim());
                }
            }
        }
        assert!(unreviewed.is_empty(), "Unreviewed routes: {unreviewed:?}");
    }

    struct TokenGuard(Option<String>);

    impl TokenGuard {
        fn set(value: &str) -> Self {
            let prev = std::env::var("XAVIER_TOKEN").ok();
            std::env::set_var("XAVIER_TOKEN", value);
            Self(prev)
        }
    }

    impl Drop for TokenGuard {
        fn drop(&mut self) {
            match self.0.take() {
                Some(v) => std::env::set_var("XAVIER_TOKEN", v),
                None => std::env::remove_var("XAVIER_TOKEN"),
            }
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn http_auth_requires_configured_token() {
        xavier::isolate_test_process!();
        let _guard = TokenGuard::set("");
        let (state, _tmp) = test_state().await;
        assert!(crate::cli::config::resolve_http_token().unwrap().is_empty());
        assert!(!state.xavier_token.is_configured());
        let app = Router::new()
            .fallback(any(echo))
            .layer(from_fn_with_state(state, auth_middleware));
        for header in [
            None,
            Some(("X-Xavier-Token", "")),
            Some(("Authorization", "Bearer ")),
        ] {
            let (status, body) = send(&app, "POST", "/memory/add", "", Hdr::XToken, header).await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(body["message"], "Security token not configured");
        }
        assert_eq!(call(&app, "GET", "/health", "").await, StatusCode::OK);

        // Caching (#4147): mutating the env after startup does NOT turn this
        // unconfigured state into an accepting one; it stays 500/fail-closed.
        std::env::set_var("XAVIER_TOKEN", ROOT);
        let (status, _) = send(&app, "POST", "/memory/add", ROOT, Hdr::XToken, None).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);

        // A fresh state that captured ROOT at startup accepts ROOT.
        let (state_root, _tmp_root) = test_state().await;
        let app_root = Router::new()
            .fallback(any(echo))
            .layer(from_fn_with_state(state_root, auth_middleware));
        assert_eq!(
            call(&app_root, "POST", "/memory/add", ROOT).await,
            StatusCode::OK
        );
    }

    /// #4260: `POST /v1/mesh/handshake` is credentialed by the pairing secret,
    /// not by this node's token, so auth_middleware (and the claims-based
    /// write gate behind it) must not answer 401/403 when a peer presents a
    /// different node's token, or no token at all. Protected routes keep
    /// answering 401 for a wrong token.
    #[tokio::test]
    #[serial_test::serial]
    async fn mesh_handshake_is_exempt_from_auth_middleware() {
        xavier::isolate_test_process!();
        let _guard = TokenGuard::set(ROOT);
        let (state, _tmp) = test_state().await;
        // The production layering for protected routes, minus clearance and
        // rate limiting: write_permission runs inside auth_middleware.
        let app = Router::new()
            .fallback(any(echo))
            .layer(axum::middleware::from_fn(write_permission_middleware))
            .layer(from_fn_with_state(state, auth_middleware));
        for hdr in [Hdr::XToken, Hdr::Bearer] {
            let (status, _) = send(
                &app,
                "POST",
                "/v1/mesh/handshake",
                "other-node-token",
                hdr,
                None,
            )
            .await;
            assert_eq!(
                status,
                StatusCode::OK,
                "a foreign node token must not 401 the handshake"
            );
            let (status, _) = send(&app, "POST", "/v1/mesh/handshake", "", hdr, None).await;
            assert_eq!(
                status,
                StatusCode::OK,
                "no node token must not 401 the handshake"
            );
            let (status, _) =
                send(&app, "POST", "/memory/add", "other-node-token", hdr, None).await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "protected routes still reject a wrong token"
            );
        }
        // Only POST is exempt: any other verb on the path stays authenticated.
        assert_eq!(
            send(
                &app,
                "GET",
                "/v1/mesh/handshake",
                "other-node-token",
                Hdr::XToken,
                None
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn mesh_handshake_marks_only_the_real_node_token() {
        xavier::isolate_test_process!();
        let _guard = TokenGuard::set(ROOT);
        let (state, _tmp) = test_state().await;
        async fn holder(
            marker: Option<axum::Extension<xavier::server::v1_api::NodeTokenHolder>>,
        ) -> StatusCode {
            if marker.is_some() {
                StatusCode::ACCEPTED
            } else {
                StatusCode::NO_CONTENT
            }
        }
        let app = Router::new()
            .route("/v1/mesh/handshake", axum::routing::post(holder))
            .layer(from_fn_with_state(state, auth_middleware));
        for (token, expected) in [
            (ROOT, StatusCode::ACCEPTED),
            ("other-node-token", StatusCode::NO_CONTENT),
            ("", StatusCode::NO_CONTENT),
        ] {
            let (status, _) =
                send(&app, "POST", "/v1/mesh/handshake", token, Hdr::XToken, None).await;
            assert_eq!(status, expected, "token {token:?}");
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn skill_audit_requires_auth_and_configured_manifest() {
        xavier::isolate_test_process!();
        let _token = TokenGuard::set(ROOT);
        let (state, _tmp) = test_state().await;
        let _manifest = EnvRestore {
            key: "XAVIER_SKILL_MANIFEST",
            prev: std::env::var_os("XAVIER_SKILL_MANIFEST"),
        };
        std::env::remove_var("XAVIER_SKILL_MANIFEST");
        let app = crate::cli::server::skill_api_routes()
            .layer(from_fn_with_state(state.clone(), auth_middleware))
            .with_state(state);
        let status = call(&app, "GET", "/api/skill/audit", "").await;
        assert!(matches!(
            status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ));
        assert_eq!(
            call(&app, "GET", "/api/skill/audit", ROOT).await,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn skill_audit_authenticated_returns_redacted_report() {
        xavier::isolate_test_process!();
        let _token = TokenGuard::set(ROOT);
        let (state, _tmp) = test_state().await;
        let fixture = tempfile::tempdir().unwrap();
        let sources = fixture.path().join("sources");
        let targets = fixture.path().join("targets");
        let package = sources.join("demo");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::create_dir_all(&targets).unwrap();
        let skill = package.join("SKILL.md");
        const MARKER: &str = "UNIQUE-BODY-MARKER-7f3a";
        std::fs::write(&skill, format!("---\nname: demo\n---\n{MARKER}\n")).unwrap();
        let manifest = fixture.path().join("manifest.toml");
        std::fs::write(
            &manifest,
            format!(
                r#"version = 1
[sources]
fixture = "{}"
[[targets]]
id = "fixture"
root = "{}"
tools = ["codex"]
mode = "symlink"
[[placements]]
source = "fixture"
targets = ["fixture"]
path = "demo"
name = "demo"
"#,
                sources.display(),
                targets.display()
            ),
        )
        .unwrap();
        let _manifest = EnvRestore::set("XAVIER_SKILL_MANIFEST", manifest.to_str().unwrap());
        let app = crate::cli::server::skill_api_routes()
            .layer(from_fn_with_state(state.clone(), auth_middleware))
            .with_state(state);
        let status = call(&app, "GET", "/api/skill/audit", "").await;
        assert!(matches!(
            status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ));
        let before = [&skill, &manifest].map(|path| std::fs::read(path).unwrap());
        let (status, body) = send(&app, "GET", "/api/skill/audit", ROOT, Hdr::Bearer, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["packages_audited"], 1);
        let findings = body["findings"].as_array().unwrap();
        assert!(!findings.is_empty());
        for finding in findings {
            for field in ["rule", "severity", "package", "location", "detail"] {
                assert!(finding[field].is_string(), "missing string field: {field}");
            }
        }
        assert!(!serde_json::to_string(&body).unwrap().contains(MARKER));
        let after = [&skill, &manifest].map(|path| std::fs::read(path).unwrap());
        assert_eq!(before, after, "audit must leave fixture files unchanged");
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn skill_usage_authenticated_route_is_read_only() {
        xavier::isolate_test_process!();
        let fixture = tempfile::tempdir().unwrap();
        let _data = EnvRestore::set("XAVIER_DATA_DIR", fixture.path().to_str().unwrap());
        let _token = TokenGuard::set(ROOT);
        let (state, _tmp) = test_state().await;
        let app = crate::cli::server::skill_api_routes()
            .layer(from_fn_with_state(state.clone(), auth_middleware))
            .with_state(state);
        let status = call(&app, "GET", "/api/skill/usage", "").await;
        assert!(matches!(
            status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ));
        let (status, body) = send(&app, "GET", "/api/skill/usage", ROOT, Hdr::Bearer, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["skills"], serde_json::json!([]));
        assert!(!xavier::api::skills::skill_usage_db_path().exists());
    }

    struct EnvRestore {
        key: &'static str,
        prev: Option<std::ffi::OsString>,
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn skill_clearance_authenticated_production_routes() {
        use xavier::security::auth::UserRole;
        xavier::isolate_test_process!();
        let _skill_env = crate::context::skill_registry::env_lock().lock().await;
        let fixture = tempfile::tempdir().unwrap();
        let package = fixture.path().join("skills").join("clearance-fixture");
        std::fs::create_dir_all(&package).unwrap();
        const NAME: &str = "clearance-fixture";
        const INSTRUCTIONS: &str = "CONFIDENTIAL-FIXTURE-INSTRUCTIONS";
        std::fs::write(
            package.join("SKILL.md"),
            format!(
                "---\nname: {NAME}\ndescription: Clearance fixture confidential orchestration\nclearance: confidential\n---\n{INSTRUCTIONS}\n"
            ),
        )
        .unwrap();
        let _store = EnvRestore::set(
            "XAVIER_SKILL_STORE",
            fixture.path().join("skills").to_str().unwrap(),
        );
        let _data = EnvRestore::set("XAVIER_DATA_DIR", fixture.path().to_str().unwrap());
        let _routes = EnvRestore::set("XAVIER_REQUIRED_CLEARANCE_ROUTES", r#"{"routes":[]}"#);
        let _secret = EnvRestore::set("XAVIER_JWT_SECRET", PUSH_SECRET);
        let _root = TokenGuard::set(ROOT);
        let (state, _state_dir) = test_state().await;
        let workspace = xavier::workspace::WorkspaceContext {
            workspace_id: fixture.path().to_str().unwrap().to_string(),
            workspace: Arc::new(
                xavier::workspace::WorkspaceState::new_minimal(
                    state.workspace_id.clone(),
                    state.workspace_dir.clone(),
                    state.qmd_memory.clone(),
                    state.store.clone(),
                )
                .await,
            ),
        };
        let thread = workspace
            .workspace
            .conversations_db
            .create_thread(Some("clearance fusion"), None, Some("test"))
            .await
            .unwrap();
        workspace
            .workspace
            .conversations_db
            .store_message(
                &thread.id,
                "user",
                "Clearance fixture confidential orchestration",
                None,
                None,
                None,
                None,
                Some(20),
            )
            .await
            .unwrap();
        let app = crate::cli::server::skill_api_routes()
            .merge(xavier::server::http::context::context_regenerate_routes())
            .layer(Extension(workspace))
            .layer(axum::middleware::from_fn(
                xavier::adapters::inbound::http::middleware::clearance::clearance_session_middleware,
            ))
            .layer(from_fn_with_state(state.clone(), auth_middleware))
            .with_state(state);
        let readonly = jwt_for(UserRole::Readonly, PUSH_SECRET);
        for endpoint in ["/api/skill/list", "/skills"] {
            let (status, body) = send(&app, "GET", endpoint, &readonly, Hdr::Bearer, None).await;
            assert_eq!(status, StatusCode::OK);
            assert!(
                body["skills"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|skill| skill["name"] != NAME),
                "readonly identity must not list Confidential skills at {endpoint}"
            );
        }
        let response = add_with_jwt(
            &app,
            "/api/skill/dispatch",
            &readonly,
            serde_json::json!({"task": "clearance-fixture confidential orchestration"}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["data"]["skill_name"], "_none");
        assert!(!body.to_string().contains(NAME));
        let response = add_with_jwt(
            &app,
            "/v1/context/regenerate",
            &readonly,
            serde_json::json!({"session_id": thread.id, "depth": "deep"}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(!body["context"].as_str().unwrap().contains(NAME));
        for token in [
            jwt_for(UserRole::User, PUSH_SECRET),
            jwt_for(UserRole::Admin, PUSH_SECRET),
            ROOT.to_string(),
        ] {
            for endpoint in ["/api/skill/list", "/skills"] {
                let (status, body) = send(&app, "GET", endpoint, &token, Hdr::Bearer, None).await;
                assert_eq!(status, StatusCode::OK);
                assert!(body["skills"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|skill| skill["name"] == NAME));
            }
            let response = add_with_jwt(
                &app,
                "/api/skill/dispatch",
                &token,
                serde_json::json!({"task": "clearance-fixture confidential orchestration"}),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["ok"], true);
            assert_eq!(body["data"]["skill_name"], NAME);
            assert!(body["data"]["context_pack"]["system_instructions"]
                .as_str()
                .unwrap()
                .contains(NAME));
            let response = add_with_jwt(
                &app,
                "/v1/context/regenerate",
                &token,
                serde_json::json!({"session_id": thread.id, "depth": "deep"}),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert!(body["context"].as_str().unwrap().contains(NAME), "{body}");
        }
    }

    impl EnvRestore {
        fn set(key: &'static str, value: &str) -> Self {
            let prev = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, prev }
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn write_subject(label: &str) -> String {
        format!("{label}-{}", uuid::Uuid::new_v4())
    }

    async fn memory_write_response(
        app: &Router,
        endpoint: &str,
        subject: &str,
        role: xavier::security::auth::UserRole,
        path: &str,
        clearance: &str,
    ) -> Response {
        let mut request = Request::builder()
            .method("POST")
            .uri(endpoint)
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "path": path, "content": "A useful project note.",
                    "metadata": {"clearance": clearance}
                })
                .to_string(),
            ))
            .unwrap();
        request
            .extensions_mut()
            .insert(xavier::security::clearance::role_clearance(role));
        request
            .extensions_mut()
            .insert(xavier::security::auth::Claims::new(
                subject.to_string(),
                "test@example.invalid".to_string(),
                role,
                jiff::Span::new().minutes(1),
            ));
        app.clone().oneshot(request).await.unwrap()
    }

    fn memory_write_router(state: CliState) -> Router {
        Router::new()
            .route(
                "/v1/memories",
                axum::routing::post(crate::cli::handlers::memory::add_handler),
            )
            .route(
                "/memory/add",
                axum::routing::post(crate::cli::handlers::memory::add_handler),
            )
            .with_state(state)
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn memory_write_clearance_hardened() {
        xavier::isolate_test_process!();
        use xavier::security::auth::UserRole;
        let _rpm = EnvRestore::set("XAVIER_MEMORY_WRITE_RPM", "600");
        crate::adapters::inbound::http::middleware::rate_limit::reset_memory_write_limiter();
        let (state, _tmp) = test_state().await;
        let app = memory_write_router(state);
        for endpoint in ["/v1/memories", "/memory/add"] {
            let tag = endpoint.trim_start_matches('/').replace('/', "-");
            assert_eq!(
                memory_write_response(
                    &app,
                    endpoint,
                    &write_subject(&format!("high-{tag}")),
                    UserRole::User,
                    "notes/high",
                    "top_secret"
                )
                .await
                .status(),
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                memory_write_response(
                    &app,
                    endpoint,
                    &write_subject(&format!("default-{tag}")),
                    UserRole::User,
                    "notes/default",
                    "internal"
                )
                .await
                .status(),
                StatusCode::OK
            );
            assert_eq!(
                memory_write_response(
                    &app,
                    endpoint,
                    &write_subject(&format!("admin-{tag}")),
                    UserRole::Admin,
                    "notes/admin",
                    "top_secret"
                )
                .await
                .status(),
                StatusCode::OK
            );
            assert_eq!(
                memory_write_response(
                    &app,
                    endpoint,
                    &write_subject(&format!("segment-{tag}")),
                    UserRole::User,
                    "segments/seg-admin/note",
                    "internal"
                )
                .await
                .status(),
                StatusCode::FORBIDDEN,
                "a user writing under seg-admin stays forbidden after metadata normalization"
            );
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn memory_write_clearance_production_router() {
        xavier::isolate_test_process!();
        let _rpm = EnvRestore::set("XAVIER_MEMORY_WRITE_RPM", "600");
        let _routes = EnvRestore::set("XAVIER_REQUIRED_CLEARANCE_ROUTES", r#"{"routes":[]}"#);
        let _secret = EnvRestore::set("XAVIER_JWT_SECRET", "memory-write-production-router-secret");
        let _token = EnvRestore::set("XAVIER_TOKEN", "memory-write-production-root-token");
        crate::adapters::inbound::http::middleware::rate_limit::reset_memory_write_limiter();
        let (state, _tmp) = test_state().await;
        let protected = crate::cli::server::memory_routes()
            .merge(crate::cli::server::memory_large_body_routes())
            .layer(axum::middleware::from_fn(
                xavier::adapters::inbound::http::middleware::clearance::clearance_session_middleware,
            ))
            .layer(from_fn_with_state(state.clone(), auth_middleware));
        let app = Router::new().merge(protected).with_state(state);
        let user = xavier::security::auth::User::new(
            "user@example.invalid".to_string(),
            "User".to_string(),
            xavier::security::auth::UserRole::User,
        );
        let jwt =
            xavier::security::auth::generate_jwt(&user, b"memory-write-production-router-secret")
                .expect("user jwt");
        assert_eq!(
            production_memory_write(&app, "/v1/memories", &jwt, "notes/prod-high", "top_secret")
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            production_memory_write(&app, "/memory/add", &jwt, "notes/prod-ok", "internal")
                .await
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            production_memory_write(
                &app,
                "/v1/memories",
                &jwt,
                "segments/seg-admin/note",
                "internal"
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn v1_memories_import_production_router() {
        use xavier::security::auth::{generate_jwt, User, UserRole};
        use xavier::workspace::{WorkspaceConfig, WorkspaceContext, WorkspaceState};
        xavier::isolate_test_process!();
        let _secret = EnvRestore::set("XAVIER_JWT_SECRET", "v1-import-prod-secret");
        let _token = EnvRestore::set("XAVIER_TOKEN", "v1-import-prod-root-token");
        let (state, _tmp) = test_state().await;
        let cfg = WorkspaceConfig {
            id: state.workspace_id.clone(),
            memory_backend: xavier::memory::store::MemoryBackend::Memory,
            ..WorkspaceConfig::from_env()
        };
        let ws = WorkspaceState::new(cfg, Default::default(), &state.workspace_dir)
            .await
            .unwrap();
        let ctx = WorkspaceContext {
            workspace_id: state.workspace_id.clone(),
            workspace: Arc::new(ws),
        };
        let app = crate::cli::server::memory_large_body_routes()
            .layer(axum::Extension(ctx))
            .layer(axum::middleware::from_fn(
                xavier::adapters::inbound::http::middleware::clearance::clearance_session_middleware,
            ))
            .layer(from_fn_with_state(state.clone(), auth_middleware))
            .with_state(state);
        let tok = |role| {
            generate_jwt(
                &User::new("u@example.invalid".into(), "U".into(), role),
                b"v1-import-prod-secret",
            )
            .unwrap()
        };
        let req = |jwt: String| {
            Request::builder()
                .method("POST")
                .uri("/v1/memories/import")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {jwt}"))
                .body(Body::from(
                    r#"{"format":"mem0","records":[{"id":"m1","memory":"ok"}]}"#,
                ))
                .unwrap()
        };
        let r1 = app
            .clone()
            .oneshot(req(tok(UserRole::Readonly)))
            .await
            .unwrap();
        assert_eq!(r1.status(), StatusCode::FORBIDDEN);
        let r2 = app.oneshot(req(tok(UserRole::User))).await.unwrap();
        assert_eq!(r2.status(), StatusCode::OK);
    }

    async fn production_memory_write(
        app: &Router,
        endpoint: &str,
        jwt: &str,
        path: &str,
        clearance: &str,
    ) -> Response {
        let request = Request::builder()
            .method("POST")
            .uri(endpoint)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {jwt}"))
            .body(Body::from(
                serde_json::json!({
                    "path": path,
                    "content": "A useful project note.",
                    "metadata": {"clearance": clearance}
                })
                .to_string(),
            ))
            .unwrap();
        app.clone().oneshot(request).await.unwrap()
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn memory_write_rate_hardened() {
        xavier::isolate_test_process!();
        use xavier::security::auth::UserRole;
        let _rpm = EnvRestore::set("XAVIER_MEMORY_WRITE_RPM", "2");
        crate::adapters::inbound::http::middleware::rate_limit::reset_memory_write_limiter();
        let (state, _tmp) = test_state().await;
        let app = memory_write_router(state);
        let subject = write_subject("rate");
        for endpoint in ["/v1/memories", "/memory/add"] {
            assert_eq!(
                memory_write_response(
                    &app,
                    endpoint,
                    &subject,
                    UserRole::User,
                    "notes/rate",
                    "internal"
                )
                .await
                .status(),
                StatusCode::OK
            );
        }
        let response = memory_write_response(
            &app,
            "/v1/memories",
            &subject,
            UserRole::User,
            "notes/rate",
            "internal",
        )
        .await;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(
            response
                .headers()
                .get("retry-after")
                .unwrap()
                .to_str()
                .unwrap()
                .parse::<u64>()
                .unwrap()
                > 0
        );
        assert_eq!(
            memory_write_response(
                &app,
                "/v1/memories",
                &write_subject("rate-other"),
                UserRole::User,
                "notes/other",
                "internal"
            )
            .await
            .status(),
            StatusCode::OK
        );
        std::env::set_var("XAVIER_MEMORY_WRITE_RPM", "0");
        crate::adapters::inbound::http::middleware::rate_limit::reset_memory_write_limiter();
        for _ in 0..3 {
            assert_eq!(
                memory_write_response(
                    &app,
                    "/memory/add",
                    &subject,
                    UserRole::User,
                    "notes/disabled",
                    "internal"
                )
                .await
                .status(),
                StatusCode::OK
            );
        }
    }

    // ── Sync push write controls (production route table) ────────────────────

    fn write_router_with_clearance(state: CliState) -> Router {
        let protected = crate::cli::server::memory_routes()
            .merge(crate::cli::server::memory_large_body_routes())
            .layer(axum::middleware::from_fn(
                xavier::adapters::inbound::http::middleware::clearance::clearance_session_middleware,
            ))
            .layer(from_fn_with_state(state.clone(), auth_middleware));
        Router::new().merge(protected).with_state(state)
    }

    fn write_router_auth_only(state: CliState) -> Router {
        let protected = crate::cli::server::memory_routes()
            .merge(crate::cli::server::memory_large_body_routes())
            .layer(from_fn_with_state(state.clone(), auth_middleware));
        Router::new().merge(protected).with_state(state)
    }

    fn jwt_for(role: xavier::security::auth::UserRole, secret: &str) -> String {
        let user = xavier::security::auth::User::new(
            format!("push-{role:?}@example.invalid"),
            "Push".to_string(),
            role,
        );
        xavier::security::auth::generate_jwt(&user, secret.as_bytes()).expect("jwt")
    }

    fn push_body(
        workspace_id: &str,
        path: &str,
        typed_clearance: Option<&str>,
        metadata_clearance: Option<&str>,
    ) -> String {
        use crate::memory::store::MemoryRecord;
        use crate::memory::sync::{ChunkDiff, DiffAction};
        let mut metadata = serde_json::Map::new();
        if let Some(level) = metadata_clearance {
            metadata.insert(
                "clearance".to_string(),
                serde_json::Value::String(level.to_string()),
            );
        }
        let record = MemoryRecord {
            workspace_id: workspace_id.to_string(),
            path: path.to_string(),
            content: "A useful project note.".to_string(),
            metadata: serde_json::Value::Object(metadata),
            clearance: typed_clearance
                .map(xavier::security::clearance::ClearanceLevel::parse)
                .unwrap_or_default(),
            ..Default::default()
        };
        let diff = ChunkDiff {
            chunk_hash: "hash".to_string(),
            namespace: workspace_id.to_string(),
            action: DiffAction::Add,
            data: Some(serde_json::to_vec(&record).expect("serialise record")),
            timestamp: std::time::SystemTime::now(),
            record_path: None,
        };
        serde_json::to_string(&vec![diff]).expect("push body")
    }

    async fn push_with_jwt(app: &Router, jwt: &str, body: String) -> Response {
        let request = Request::builder()
            .method("POST")
            .uri("/v1/memory/push")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {jwt}"))
            .body(Body::from(body))
            .unwrap();
        app.clone().oneshot(request).await.unwrap()
    }

    async fn add_with_jwt(
        app: &Router,
        endpoint: &str,
        jwt: &str,
        body: serde_json::Value,
    ) -> Response {
        let request = Request::builder()
            .method("POST")
            .uri(endpoint)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {jwt}"))
            .body(Body::from(body.to_string()))
            .unwrap();
        app.clone().oneshot(request).await.unwrap()
    }

    const PUSH_SECRET: &str = "memory-push-production-router-secret";

    #[tokio::test]
    #[serial_test::serial]
    async fn memory_push_write_controls_production_router() {
        use crate::memory::store::MemoryStore;
        xavier::isolate_test_process!();
        let _rpm = EnvRestore::set("XAVIER_MEMORY_WRITE_RPM", "600");
        let _routes = EnvRestore::set("XAVIER_REQUIRED_CLEARANCE_ROUTES", r#"{"routes":[]}"#);
        let _secret = EnvRestore::set("XAVIER_JWT_SECRET", PUSH_SECRET);
        let _token = EnvRestore::set("XAVIER_TOKEN", "memory-push-production-root-token");
        crate::adapters::inbound::http::middleware::rate_limit::reset_memory_write_limiter();
        let (state, _tmp) = test_state().await;
        let store = state.store.clone();
        let app = write_router_with_clearance(state);

        // A read-only identity cannot reach the sync write path at all.
        assert_eq!(
            push_with_jwt(
                &app,
                &jwt_for(xavier::security::auth::UserRole::Readonly, PUSH_SECRET),
                push_body("test-ws", "sync/readonly", None, Some("internal"))
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );

        let user = jwt_for(xavier::security::auth::UserRole::User, PUSH_SECRET);
        // A typed clearance above the caller ceiling is refused.
        assert_eq!(
            push_with_jwt(
                &app,
                &user,
                push_body(
                    "test-ws",
                    "sync/typed-high",
                    Some("top_secret"),
                    Some("internal")
                )
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
        // metadata.clearance above the caller ceiling is refused too.
        assert_eq!(
            push_with_jwt(
                &app,
                &user,
                push_body("test-ws", "sync/meta-high", None, Some("top_secret"))
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
        assert!(store
            .get("test-ws", "sync/typed-high")
            .await
            .unwrap()
            .is_none());
        assert!(store
            .get("test-ws", "sync/meta-high")
            .await
            .unwrap()
            .is_none());

        // Within the ceiling: accepted and persisted.
        assert_eq!(
            push_with_jwt(
                &app,
                &user,
                push_body("test-ws", "sync/within", None, Some("internal"))
            )
            .await
            .status(),
            StatusCode::OK
        );
        let stored = store
            .get("test-ws", "sync/within")
            .await
            .unwrap()
            .expect("accepted record is persisted");
        assert_eq!(stored.content, "A useful project note.");
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn memory_push_rate_budget_production_router() {
        xavier::isolate_test_process!();
        let _rpm = EnvRestore::set("XAVIER_MEMORY_WRITE_RPM", "1");
        let _routes = EnvRestore::set("XAVIER_REQUIRED_CLEARANCE_ROUTES", r#"{"routes":[]}"#);
        let _secret = EnvRestore::set("XAVIER_JWT_SECRET", PUSH_SECRET);
        let _token = EnvRestore::set("XAVIER_TOKEN", "memory-push-production-root-token");
        crate::adapters::inbound::http::middleware::rate_limit::reset_memory_write_limiter();
        let (state, _tmp) = test_state().await;
        let app = write_router_with_clearance(state);
        let user = jwt_for(xavier::security::auth::UserRole::User, PUSH_SECRET);
        assert_eq!(
            push_with_jwt(
                &app,
                &user,
                push_body("test-ws", "sync/rate-one", None, Some("internal"))
            )
            .await
            .status(),
            StatusCode::OK
        );
        let response = push_with_jwt(
            &app,
            &user,
            push_body("test-ws", "sync/rate-two", None, Some("internal")),
        )
        .await;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(
            response
                .headers()
                .get("retry-after")
                .unwrap()
                .to_str()
                .unwrap()
                .parse::<u64>()
                .unwrap()
                > 0
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn v1_consolidate_requires_delete_permission() {
        xavier::isolate_test_process!();
        let _secret = EnvRestore::set("XAVIER_JWT_SECRET", PUSH_SECRET);
        let _token = EnvRestore::set("XAVIER_TOKEN", "memory-push-production-root-token");
        let (state, _tmp) = test_state().await;
        let app = write_router_auth_only(state);
        let readonly = jwt_for(xavier::security::auth::UserRole::Readonly, PUSH_SECRET);
        assert_eq!(
            add_with_jwt(
                &app,
                "/v1/memories/consolidate",
                &readonly,
                serde_json::json!({})
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn memory_write_without_caller_clearance_fails_closed() {
        xavier::isolate_test_process!();
        let _rpm = EnvRestore::set("XAVIER_MEMORY_WRITE_RPM", "600");
        let _routes = EnvRestore::set("XAVIER_REQUIRED_CLEARANCE_ROUTES", r#"{"routes":[]}"#);
        let _secret = EnvRestore::set("XAVIER_JWT_SECRET", PUSH_SECRET);
        let _token = EnvRestore::set("XAVIER_TOKEN", "memory-push-production-root-token");
        crate::adapters::inbound::http::middleware::rate_limit::reset_memory_write_limiter();
        let (state, _tmp) = test_state().await;
        // No clearance middleware: the handler must fall back to the lowest ceiling.
        let app = write_router_auth_only(state);
        let admin = jwt_for(xavier::security::auth::UserRole::Admin, PUSH_SECRET);
        assert_eq!(
            add_with_jwt(
                &app,
                "/v1/memories",
                &admin,
                serde_json::json!({
                    "path": "notes/no-caller-high",
                    "content": "A useful project note.",
                    "metadata": {"clearance": "internal"}
                })
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            add_with_jwt(
                &app,
                "/v1/memories",
                &admin,
                serde_json::json!({
                    "path": "notes/no-caller-ok",
                    "content": "A useful project note.",
                    "metadata": {"clearance": "unclassified"}
                })
            )
            .await
            .status(),
            StatusCode::OK
        );
        assert_eq!(
            push_with_jwt(
                &app,
                &admin,
                push_body("test-ws", "sync/no-caller-high", None, Some("internal"))
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            push_with_jwt(
                &app,
                &admin,
                push_body("test-ws", "sync/no-caller-ok", None, Some("unclassified"))
            )
            .await
            .status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn mcp_tools_call_without_caller_clearance_fails_closed() {
        xavier::isolate_test_process!();
        let _rpm = EnvRestore::set("XAVIER_MEMORY_WRITE_RPM", "600");
        let _routes = EnvRestore::set("XAVIER_REQUIRED_CLEARANCE_ROUTES", r#"{"routes":[]}"#);
        let _secret = EnvRestore::set("XAVIER_JWT_SECRET", PUSH_SECRET);
        let _token = EnvRestore::set("XAVIER_TOKEN", "memory-push-production-root-token");
        crate::adapters::inbound::http::middleware::rate_limit::reset_memory_write_limiter();
        let (state, _tmp) = test_state().await;
        let workspace_state = Arc::new(
            xavier::workspace::WorkspaceState::new(
                xavier::workspace::WorkspaceConfig::from_env(),
                xavier::agents::RuntimeConfig::default(),
                state.workspace_dir.clone(),
            )
            .await
            .expect("workspace state"),
        );
        let workspace = xavier::workspace::WorkspaceContext {
            workspace_id: state.workspace_id.clone(),
            workspace: workspace_state,
        };
        let app = Router::new()
            .route(
                "/mcp/tools/call",
                axum::routing::post(crate::cli::handlers::workspace::mcp_tools_call_handler),
            )
            .layer(Extension(workspace))
            .layer(from_fn_with_state(state.clone(), auth_middleware))
            .with_state(state);
        let admin = jwt_for(xavier::security::auth::UserRole::Admin, PUSH_SECRET);
        // No clearance middleware: the tools/call caller must fall back to the
        // lowest ceiling, so an internal write is refused.
        let response = add_with_jwt(
            &app,
            "/mcp/tools/call",
            &admin,
            serde_json::json!({
                "name": "create_memory",
                "arguments": {
                    "path": "notes/mcp-no-caller",
                    "content": "A useful project note.",
                    "metadata": {"clearance": "internal"}
                }
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("clearance"),
            "{body}"
        );
        // Unclassified is within the fallback ceiling.
        assert_eq!(
            add_with_jwt(
                &app,
                "/mcp/tools/call",
                &admin,
                serde_json::json!({
                    "name": "create_memory",
                    "arguments": {
                        "path": "notes/mcp-no-caller-ok",
                        "content": "A useful project note.",
                        "metadata": {"clearance": "unclassified"}
                    }
                })
            )
            .await
            .status(),
            StatusCode::OK
        );
    }

    /// #4148 review B4: one proxied request through the real
    /// `rate_limit_middleware` must increment the persisted count and the
    /// in-memory count by exactly 1 each (the old pre-track with a hardcoded
    /// 200 plus the post-track with the real status counted it twice).
    #[tokio::test]
    #[serial_test::serial]
    async fn proxy_request_through_rate_limit_middleware_counts_exactly_once() {
        use crate::codebase::connection_manager::ConnectionManager;
        use xavier::agents::rate_limit::RateLimitManager;

        let previous_limit = std::env::var_os("XAVIER_PROXY_RATE_LIMIT");
        std::env::set_var("XAVIER_PROXY_RATE_LIMIT", "60");

        let (mut state, _tmp) = test_state().await;
        let project_id = format!("test_proxy_once_{}", uuid::Uuid::new_v4());
        let manager = RateLimitManager::new_with_project(&project_id);
        manager.init_schema_async().await.unwrap();
        let manager = Arc::new(manager);
        state.rate_manager = manager.clone();

        async fn created(_req: Request<Body>) -> Response {
            json_response(StatusCode::CREATED, serde_json::json!({"ok": true}))
        }
        let app = Router::new()
            .route("/v1/proxy/chat/completions", axum::routing::post(created))
            .layer(from_fn_with_state(state, rate_limit_middleware));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/proxy/chat/completions")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        match previous_limit {
            Some(value) => std::env::set_var("XAVIER_PROXY_RATE_LIMIT", value),
            None => std::env::remove_var("XAVIER_PROXY_RATE_LIMIT"),
        }
        assert_eq!(response.status(), StatusCode::CREATED);

        // Persisted exactly once, with the real post-flight status (201, not
        // the old hardcoded pre-track 200). No ConnectInfo/lease in this
        // request, so the middleware keys it as `api_gateway`.
        let (rows, requests, status_code): (i64, i64, i64) = ConnectionManager::global()
            .with_conn(&project_id, move |conn| {
                let row = conn.query_row(
                    "SELECT COUNT(*), COALESCE(SUM(COALESCE(request_count, 0)), 0),
                            COALESCE(MAX(status_code), 0)
                     FROM rate_limit_usage WHERE provider = 'api_gateway'",
                    (),
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
                Ok(row)
            })
            .await
            .unwrap();
        assert_eq!(
            rows, 1,
            "one proxied request must persist one aggregated row"
        );
        assert_eq!(requests, 1, "persisted request_count must be exactly 1");
        assert_eq!(status_code, 201, "persisted status must be the real status");

        // In memory exactly once too: a limit of 1 is exhausted, 2 fits.
        assert!(
            !manager.check_rpm_limit("api_gateway", 1).await.unwrap(),
            "1 counted request must exhaust a limit of 1"
        );
        assert!(
            manager.check_rpm_limit("api_gateway", 2).await.unwrap(),
            "exactly 1 in-memory request must fit a limit of 2 (double-count would deny)"
        );
    }

    async fn echo(req: Request<Body>) -> Response {
        let ctx = req.extensions().get::<SpaceContext>().cloned();
        let claims = req
            .extensions()
            .get::<xavier::security::auth::Claims>()
            .map(|c| format!("{:?}", c.role));
        json_response(
            StatusCode::OK,
            serde_json::json!({
                "space": ctx.as_ref().map(|c| c.space_id.clone()),
                "member": ctx.as_ref().map(|c| c.member_id.clone()),
                "role": ctx.as_ref().map(|c| c.role.as_str()),
                "claims_role": claims,
            }),
        )
    }

    /// How the token is presented.
    #[derive(Clone, Copy)]
    enum Hdr {
        Bearer,
        XToken,
    }

    struct Fixture {
        manager: Arc<SpaceManager>,
        app: Router,
        bare: Router,
        admin_a: String,
        admin_b: String,
        _tmp: tempfile::TempDir,
        _tmp_state: tempfile::TempDir,
    }

    async fn fixture() -> Fixture {
        std::env::set_var("XAVIER_TOKEN", ROOT);
        let tmp = tempfile::tempdir().unwrap();
        let manager = Arc::new(SpaceManager::open(tmp.path()));
        let mut raws = Vec::new();
        for (id, owner) in [(OWN, "alice"), ("esp_b", "bob")] {
            let (_, raw) = create_space_with_owner_token(
                &manager,
                id.into(),
                id.into(),
                "".into(),
                owner.into(),
                false,
            )
            .await
            .unwrap();
            raws.push(raw);
        }
        let (state, tmp_state) = test_state().await;
        // The REAL middleware, with the same layering the router uses.
        let build = |with_manager: bool| {
            let r = Router::new()
                .fallback(any(echo))
                .layer(from_fn_with_state(state.clone(), auth_middleware));
            if with_manager {
                r.layer(Extension(manager.clone()))
            } else {
                r
            }
        };
        let app = build(true);
        let bare = build(false);
        let admin_b = raws.pop().unwrap();
        let admin_a = raws.pop().unwrap();
        Fixture {
            manager,
            app,
            bare,
            admin_a,
            admin_b,
            _tmp: tmp,
            _tmp_state: tmp_state,
        }
    }

    async fn send(
        app: &Router,
        method: &str,
        path: &str,
        token: &str,
        hdr: Hdr,
        extra: Option<(&str, &str)>,
    ) -> (StatusCode, serde_json::Value) {
        let mut b = Request::builder().method(method).uri(path);
        if !token.is_empty() {
            b = match hdr {
                Hdr::Bearer => b.header("Authorization", format!("Bearer {token}")),
                Hdr::XToken => b.header("X-Xavier-Token", token),
            };
        }
        if let Some((k, v)) = extra {
            b = b.header(k, v);
        }
        let resp = app
            .clone()
            .oneshot(b.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    async fn call(app: &Router, method: &str, path: &str, token: &str) -> StatusCode {
        send(app, method, path, token, Hdr::Bearer, None).await.0
    }

    fn issue(
        f: &Fixture,
        space: &str,
        member: &str,
        role: SpaceRole,
    ) -> xavier::espacio::tokens::IssuedToken {
        let s = f.manager.stores().get(space).unwrap();
        s.add_member(member, role).unwrap();
        s.issue_token(space, member, role, None).unwrap()
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn real_middleware_accepts_both_header_forms_and_keeps_branch_order() {
        let f = fixture().await;
        for hdr in [Hdr::Bearer, Hdr::XToken] {
            let (st, body) = send(&f.app, "GET", OWN_PATH, &f.admin_a, hdr, None).await;
            assert_eq!(st, StatusCode::OK);
            assert_eq!(body["space"], "esp_a");
            assert_eq!(body["member"], "alice");
            assert_eq!(body["role"], "admin");
            // The root token still wins first and carries no space context.
            let (st, body) = send(&f.app, "GET", "/anything", ROOT, hdr, None).await;
            assert_eq!(st, StatusCode::OK);
            assert!(body["space"].is_null());
            assert_eq!(body["claims_role"], "Admin");
            // A forged xsp_ token is terminal: 401, not retried elsewhere.
            let forged = format!("xsp_esp_a_{}", "A".repeat(43));
            let (st, _) = send(&f.app, "GET", OWN_PATH, &forged, hdr, None).await;
            assert_eq!(st, StatusCode::UNAUTHORIZED);
            // No token / junk token.
            assert_eq!(
                send(&f.app, "GET", OWN_PATH, "", hdr, None).await.0,
                StatusCode::UNAUTHORIZED
            );
            assert_eq!(
                send(&f.app, "GET", OWN_PATH, "junk", hdr, None).await.0,
                StatusCode::UNAUTHORIZED
            );
        }
        // /health stays open and never needs a token.
        assert_eq!(call(&f.app, "GET", "/health", "").await, StatusCode::OK);
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn space_token_is_403_on_workspace_global_memory_and_mcp_routes() {
        // Routes NOT audited as space-scoped (WP-13m) stay refused for every role.
        let f = fixture().await;
        let tokens = [
            f.admin_a.clone(),
            issue(&f, OWN, "mod", SpaceRole::Moderator).raw,
            issue(&f, OWN, "mem", SpaceRole::Member).raw,
            issue(&f, OWN, "rdr", SpaceRole::Reader).raw,
        ];
        for tok in &tokens {
            for hdr in [Hdr::Bearer, Hdr::XToken] {
                for (m, p) in [
                    ("GET", "/memory/search"),
                    ("GET", "/memory/export"),
                    ("GET", "/memory/export-markdown"),
                    ("POST", "/memory/decay"),
                    ("POST", "/memory/consolidate"),
                    ("POST", "/memory/prune"),
                    ("POST", "/memory/update"),
                    ("POST", "/memory/delete"),
                    ("POST", "/memory/reindex"),
                    ("GET", "/memory/stats"),
                    ("GET", "/memory/graph/view"),
                    ("GET", "/v1/memories"),
                    ("GET", "/v1/memories/graph"),
                    ("POST", "/v1/memories/prune"),
                    ("GET", "/v1/graph/export"),
                    ("POST", "/v1/memory/search"),
                    ("DELETE", "/v1/memories/x"),
                    ("GET", "/mcp/tools"),
                    ("POST", "/mcp"),
                    ("GET", "/mcp"),
                ] {
                    assert_eq!(
                        send(&f.app, m, p, tok, hdr, None).await.0,
                        StatusCode::FORBIDDEN,
                        "{m} {p}"
                    );
                }
            }
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn claims_never_exceed_user_and_reader_is_readonly() {
        let f = fixture().await;
        let cases = [
            (f.admin_a.clone(), "User"),
            (issue(&f, OWN, "mod", SpaceRole::Moderator).raw, "User"),
            (issue(&f, OWN, "mem", SpaceRole::Member).raw, "User"),
            (issue(&f, OWN, "rdr", SpaceRole::Reader).raw, "Readonly"),
        ];
        for (tok, want) in cases {
            let (st, body) = send(&f.app, "GET", OWN_PATH, &tok, Hdr::Bearer, None).await;
            assert_eq!(st, StatusCode::OK);
            assert_eq!(body["claims_role"], want);
            assert_ne!(body["claims_role"], "Admin");
        }
        assert_eq!(
            claims_role_for(SpaceRole::Reader),
            xavier::security::auth::UserRole::Readonly
        );
        for r in [SpaceRole::Moderator, SpaceRole::Member] {
            assert_eq!(claims_role_for(r), xavier::security::auth::UserRole::User);
        }
        assert_eq!(
            claims_role_for(SpaceRole::Admin),
            xavier::security::auth::UserRole::User
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn token_of_a_is_403_on_b_and_unknown_sub_paths_are_403() {
        let f = fixture().await;
        // #4152: traversal is rejected by PublicRoutePolicy (400) before the
        // space-token check can even run; still a denial, never a pass.
        for p in [
            "/api/v1/espacio/spaces/esp_a/../esp_b",
            "/api/v1/espacio/spaces/esp_a/%2e%2e/esp_b",
        ] {
            assert_eq!(
                call(&f.app, "GET", p, &f.admin_a).await,
                StatusCode::BAD_REQUEST,
                "GET {p}"
            );
        }
        for (m, p) in [
            ("GET", "/api/v1/espacio/spaces/esp_b"),
            ("DELETE", "/api/v1/espacio/spaces/esp_b"),
            ("GET", "/api/v1/espacio/spaces/esp_nonexistent"),
            ("GET", "/api/v1/espacio/spaces"),
            ("POST", "/api/v1/espacio/spaces"),
            ("GET", "/api/v1/espacio/spaces/"),
            ("GET", "/api/v1/espacio/admin/spaces"),
            ("GET", "/api/v1/espacio/spaces/esp_ab"),
            // Unknown sub-paths under the OWN space are denied too.
            ("GET", "/api/v1/espacio/spaces/esp_a/"),
            ("GET", "/api/v1/espacio/spaces/esp_a/tokens"),
            ("GET", "/api/v1/espacio/spaces/esp_a/keys"),
            ("POST", "/api/v1/espacio/spaces/esp_a/messages"),
            ("POST", "/api/v1/espacio/spaces/esp_a/unlock"),
            ("GET", "/api/v1/espacio/spaces/esp_a/isolation/esp_b"),
            ("GET", "/api/v1/espacio/spaces/esp_a/whatever/deep/path"),
            // Verbs without a route.
            ("POST", "/api/v1/espacio/spaces/esp_a"),
            ("PUT", "/api/v1/espacio/spaces/esp_a"),
            ("PATCH", "/api/v1/espacio/spaces/esp_a"),
        ] {
            assert_eq!(
                call(&f.app, m, p, &f.admin_a).await,
                StatusCode::FORBIDDEN,
                "{m} {p}"
            );
        }
        assert_eq!(
            call(
                &f.app,
                "POST",
                "/api/v1/espacio/spaces/esp_a/invites",
                &f.admin_b
            )
            .await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call(&f.app, "GET", OWN_PATH, &f.admin_b).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call(&f.app, "GET", OWN_PATH, &f.admin_a).await,
            StatusCode::OK
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn space_header_mismatch_is_403() {
        let f = fixture().await;
        let (st, _) = send(
            &f.app,
            "GET",
            OWN_PATH,
            &f.admin_a,
            Hdr::Bearer,
            Some(("X-Xavier-Space", "esp_b")),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        let (st, _) = send(
            &f.app,
            "GET",
            OWN_PATH,
            &f.admin_a,
            Hdr::Bearer,
            Some(("X-Xavier-Space", "esp_a")),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn sensitive_and_admin_routes_are_403_even_for_space_admin() {
        let f = fixture().await;
        let mut toks = vec![f.admin_a.clone()];
        for role in [SpaceRole::Moderator, SpaceRole::Member, SpaceRole::Reader] {
            toks.push(issue(&f, OWN, &format!("u_{}", role.as_str()), role).raw);
        }
        for tok in toks {
            for (m, p) in [
                ("GET", "/v1/clavis/keys/api_key_openai"),
                ("POST", "/v1/clavis/proxy"),
                ("GET", "/v1/clavis"),
                ("POST", "/secrets/exec"),
                ("GET", "/secrets/leases"),
                ("POST", "/v1/training/start"),
                ("GET", "/v1/training/jobs"),
                ("GET", "/v1/security/approve"),
                ("POST", "/security/tokens"),
                ("POST", "/v1/proxy/request"),
                ("GET", "/health-ish"),
                ("GET", "/memorybank"),
                ("GET", "/v1/memoriesx"),
            ] {
                assert_eq!(call(&f.app, m, p, &tok).await, StatusCode::FORBIDDEN, "{p}");
            }
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn bad_tokens_are_401() {
        let f = fixture().await;
        let good = "A".repeat(43);
        let secret = f.admin_a.strip_prefix("xsp_esp_a_").unwrap().to_string();
        let s = f.manager.stores().get(OWN).unwrap();
        let revoked = issue(&f, OWN, "rev", SpaceRole::Member);
        s.revoke_token(&revoked.token_id).unwrap();
        let expired = s
            .issue_token(
                OWN,
                "rev",
                SpaceRole::Member,
                Some(jiff::Timestamp::now() - jiff::Span::new().seconds(5)),
            )
            .unwrap();
        let bad: Vec<(&str, String)> = vec![
            ("revoked", revoked.raw),
            ("expired", expired.raw),
            ("forged", format!("xsp_esp_a_{good}")),
            ("wrong-space-prefix", format!("xsp_esp_b_{secret}")),
            ("unknown-space", format!("xsp_nope_{secret}")),
            ("no-secret", "xsp_esp_a_".into()),
            ("short", format!("xsp_esp_a_{}", "A".repeat(42))),
            ("traversal", format!("xsp_../x_{good}")),
            ("prefix-only", "xsp_".into()),
        ];
        for (name, tok) in bad {
            assert_eq!(
                call(&f.app, "GET", OWN_PATH, &tok).await,
                StatusCode::UNAUTHORIZED,
                "{name}"
            );
        }
        // A removed member's token is dead too.
        let gone = issue(&f, OWN, "gone", SpaceRole::Member);
        s.remove_member("gone").unwrap();
        assert_eq!(
            call(&f.app, "GET", OWN_PATH, &gone.raw).await,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn without_a_space_manager_every_xsp_token_is_401() {
        let f = fixture().await;
        for hdr in [Hdr::Bearer, Hdr::XToken] {
            assert_eq!(
                send(&f.bare, "GET", OWN_PATH, &f.admin_a, hdr, None)
                    .await
                    .0,
                StatusCode::UNAUTHORIZED
            );
        }
        // Root still works on the bare router.
        assert_eq!(call(&f.bare, "GET", "/x", ROOT).await, StatusCode::OK);
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn deleted_space_invalidates_its_tokens() {
        let f = fixture().await;
        f.manager.delete(OWN).await.unwrap();
        assert_eq!(
            call(&f.app, "GET", OWN_PATH, &f.admin_a).await,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn roles_gate_read_and_delete_on_the_own_space() {
        let f = fixture().await;
        let reader = issue(&f, OWN, "rita", SpaceRole::Reader);
        let member = issue(&f, OWN, "mia", SpaceRole::Member);
        let moderator = issue(&f, OWN, "moe", SpaceRole::Moderator);
        for t in [&reader.raw, &member.raw, &moderator.raw, &f.admin_a] {
            assert_eq!(call(&f.app, "GET", OWN_PATH, t).await, StatusCode::OK);
            assert_eq!(call(&f.app, "HEAD", OWN_PATH, t).await, StatusCode::OK);
        }
        for t in [&reader.raw, &member.raw, &moderator.raw] {
            assert_eq!(
                call(&f.app, "DELETE", OWN_PATH, t).await,
                StatusCode::FORBIDDEN
            );
        }
        assert_eq!(
            call(&f.app, "DELETE", OWN_PATH, &f.admin_a).await,
            StatusCode::OK
        );
    }

    #[test]
    fn allowlist_unit() {
        let g = Method::GET;
        assert!(space_token_may_access(OWN_PATH, OWN, SpaceRole::Reader, &g));
        // Only the audited memory routes are open, with the role they need.
        let p = Method::POST;
        for (m, path, role, want) in [
            (&p, "/memory/search", SpaceRole::Reader, true),
            (&g, "/memory/get", SpaceRole::Reader, true),
            (&p, "/v1/memories/search", SpaceRole::Reader, true),
            (&g, "/v1/memories/abc-1.x", SpaceRole::Reader, true),
            (&g, "/v1/memories/abc/outline", SpaceRole::Reader, true),
            (&p, "/memory/add", SpaceRole::Reader, false),
            (&p, "/memory/add", SpaceRole::Member, true),
            (&p, "/v1/memories", SpaceRole::Reader, false),
            (&p, "/v1/memories", SpaceRole::Moderator, true),
            (&g, "/v1/memories/graph", SpaceRole::Admin, false),
            (&g, "/v1/memories/prune", SpaceRole::Admin, false),
            (&g, "/v1/memories/a/b", SpaceRole::Admin, false),
            (&g, "/memory/export", SpaceRole::Admin, false),
            (&p, "/memory/decay", SpaceRole::Admin, false),
            (&p, "/memory/prune", SpaceRole::Admin, false),
            (&g, "/memory/graph/view", SpaceRole::Admin, false),
            (&g, "/v1/graph/export", SpaceRole::Admin, false),
            (&g, "/mcp", SpaceRole::Admin, false),
            (&p, "/mcp", SpaceRole::Admin, false),
            (&p, "/mcp/tools/call", SpaceRole::Reader, true),
            (
                &g,
                "/api/v1/espacio/spaces/esp_a/members",
                SpaceRole::Reader,
                true,
            ),
            (
                &p,
                "/api/v1/espacio/spaces/esp_a/members",
                SpaceRole::Reader,
                false,
            ),
            (
                &p,
                "/api/v1/espacio/spaces/esp_a/members",
                SpaceRole::Member,
                false,
            ),
            (
                &p,
                "/api/v1/espacio/spaces/esp_a/members",
                SpaceRole::Moderator,
                true,
            ),
            (
                &p,
                "/api/v1/espacio/spaces/esp_a/members",
                SpaceRole::Admin,
                true,
            ),
        ] {
            assert_eq!(
                space_token_may_access(path, OWN, role, m),
                want,
                "{m} {path} {role:?}"
            );
        }
        assert!(!space_token_may_access(
            "/v1/clavis",
            OWN,
            SpaceRole::Admin,
            &g
        ));
        assert!(!space_token_may_access(
            "memory/search",
            OWN,
            SpaceRole::Admin,
            &g
        ));
        assert!(!space_token_may_access(
            OWN_PATH,
            OWN,
            SpaceRole::Admin,
            &Method::POST
        ));
    }

    // ---- MALOCAPRIV: personal introspection/challenge reads need a credential ----

    const PROTECTED_READS: &[&str] = &[
        #[cfg(feature = "experimental-humanchallenge")]
        "/v1/maloca/introspection/pending-votes",
        #[cfg(feature = "experimental-humanchallenge")]
        "/v1/maloca/introspection/available",
        #[cfg(feature = "experimental-humanchallenge")]
        "/v1/maloca/introspection/some-session-id",
        #[cfg(feature = "experimental-humanchallenge")]
        "/v1/maloca/challenges/list",
    ];
    const PUBLIC_READS: &[&str] = &[
        #[cfg(feature = "experimental-humanchallenge")]
        "/v1/maloca/challenges/stats",
        #[cfg(feature = "experimental-humanchallenge")]
        "/v1/maloca/challenges/training-gate",
        "/v1/maloca/registry",
    ];
    /// Public (no token needed) but answers 501: the model router is a
    /// documented placeholder (docs/FEATURE_STATUS.md#maloca-model-router).
    const PUBLIC_UNSUPPORTED_READS: &[&str] = &["/v1/maloca/models/health"];

    async fn maloca_app() -> (Router, tempfile::TempDir) {
        std::env::set_var("XAVIER_TOKEN", ROOT);
        let (state, tmp) = test_state().await;
        let app = xavier::server::maloca::v1_maloca_router(None, None)
            .layer(from_fn_with_state(state, maloca_mutation_auth_middleware));
        (app, tmp)
    }

    #[test]
    fn maloca_read_classification_is_segment_exact() {
        assert!(maloca_read_requires_auth("/v1/maloca/introspection"));
        assert!(maloca_read_requires_auth("/v1/maloca/introspection/x"));
        assert!(maloca_read_requires_auth("/v1/maloca/challenges/list"));
        assert!(maloca_read_requires_auth("/v1/maloca/introspectionx"));
        assert!(!maloca_read_requires_auth("/v1/maloca/challenges/stats"));
        assert!(!maloca_read_requires_auth("/v1/maloca/registry"));
        assert!(maloca_read_requires_auth("/maloca/consent/node-1"));
        assert!(maloca_read_requires_auth("/maloca/votes"));
        assert!(maloca_read_requires_auth("/maloca/votesx"));
        assert!(!maloca_read_requires_auth("/maloca/mesh"));
        assert!(!maloca_read_requires_auth("/maloca/feed/status"));
        assert!(maloca_read_requires_auth("/maloca/feed"));
        assert!(maloca_read_requires_auth("/maloca/meshx"));
        // Unknown and memory-bearing reads need a token by default.
        assert!(maloca_read_requires_auth("/maloca/new-thing"));
        assert!(maloca_read_requires_auth("/maloca/beliefs"));
        assert!(maloca_read_requires_auth("/maloca/timeline"));
    }

    const LEGACY_PROTECTED_READS: &[&str] = &[
        "/maloca/support",
        "/maloca/reviews",
        "/maloca/inbox",
        "/maloca/rewards",
        "/maloca/proposals",
        "/maloca/votes",
        "/maloca/decisions",
        "/maloca/manager-actions",
        "/maloca/consent",
    ];
    const LEGACY_PUBLIC_READS: &[&str] = &[
        "/maloca/pack",
        "/maloca/backlog",
        "/maloca/mesh",
        "/maloca/nodes",
        "/maloca/params",
        "/maloca/feed/status",
    ];

    #[tokio::test]
    #[serial_test::serial]
    async fn maloca_legacy_personal_reads_require_auth() {
        std::env::set_var("XAVIER_TOKEN", ROOT);
        let (state, _tmp) = test_state().await;
        let app = xavier::maloca::nested_router::<()>(state.maloca.clone())
            .layer(from_fn_with_state(state, maloca_mutation_auth_middleware));
        for path in LEGACY_PROTECTED_READS {
            assert_eq!(
                call(&app, "GET", path, "").await,
                StatusCode::UNAUTHORIZED,
                "GET {path} must be 401 without a token"
            );
            assert_eq!(
                call(&app, "GET", path, "wrong-token").await,
                StatusCode::UNAUTHORIZED,
                "{path} with a bad token"
            );
            assert_eq!(
                call(&app, "GET", path, ROOT).await,
                StatusCode::OK,
                "{path} with root token"
            );
        }
        assert_eq!(
            call(&app, "GET", "/maloca/consent/node-1", "").await,
            StatusCode::UNAUTHORIZED
        );
        for path in LEGACY_PUBLIC_READS {
            assert_eq!(
                call(&app, "GET", path, "").await,
                StatusCode::OK,
                "{path} must stay public"
            );
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn maloca_personal_reads_require_auth_and_public_reads_do_not() {
        let (app, _tmp) = maloca_app().await;
        for path in PROTECTED_READS {
            for m in ["GET", "HEAD"] {
                assert_eq!(
                    call(&app, m, path, "").await,
                    StatusCode::UNAUTHORIZED,
                    "{m} {path} must be 401 without a token"
                );
            }
            assert_eq!(
                call(&app, "GET", path, "wrong-token").await,
                StatusCode::UNAUTHORIZED,
                "{path} with a bad token"
            );
            let (st, _) = send(&app, "GET", path, ROOT, Hdr::XToken, None).await;
            assert!(
                st == StatusCode::OK || st == StatusCode::NOT_FOUND,
                "{path} with root token gave {st}"
            );
            // 404 only for an unknown session id, never for the list-style reads.
            if !path.ends_with("some-session-id") {
                assert_eq!(st, StatusCode::OK, "{path} with root token");
            }
            assert_eq!(call(&app, "GET", path, ROOT).await, st);
        }
        for path in PUBLIC_READS {
            assert_eq!(
                call(&app, "GET", path, "").await,
                StatusCode::OK,
                "{path} must stay public"
            );
        }
        for path in PUBLIC_UNSUPPORTED_READS {
            assert_eq!(
                call(&app, "GET", path, "").await,
                StatusCode::NOT_IMPLEMENTED,
                "{path} must stay public (no 401) and report 501 unsupported"
            );
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn maloca_personal_reads_accept_readonly_jwt() {
        let (app, _tmp) = maloca_app().await;
        let secret = "maloca-priv-test-secret-0123456789";
        std::env::set_var("XAVIER_JWT_SECRET", secret);
        let user = xavier::security::auth::User::new(
            "ro@example.invalid".into(),
            "ro".into(),
            xavier::security::auth::UserRole::Readonly,
        );
        let jwt = xavier::security::auth::generate_jwt(&user, secret.as_bytes()).unwrap();
        let mut results = Vec::new();
        for path in PROTECTED_READS {
            results.push((path, call(&app, "GET", path, &jwt).await));
        }
        std::env::remove_var("XAVIER_JWT_SECRET");
        for (path, st) in results {
            assert_ne!(st, StatusCode::UNAUTHORIZED, "{path} with readonly JWT");
            assert_ne!(st, StatusCode::FORBIDDEN, "{path} with readonly JWT");
        }
    }

    #[test]
    fn space_admin_token_can_create_invites_of_own_space() {
        let path = "/api/v1/espacio/spaces/esp_a/invites";
        assert!(space_token_may_access(
            path,
            "esp_a",
            SpaceRole::Admin,
            &Method::POST
        ));
        assert!(space_token_may_access(
            path,
            "esp_a",
            SpaceRole::Moderator,
            &Method::POST
        ));
    }

    #[test]
    fn reader_token_cannot_create_invites() {
        let path = "/api/v1/espacio/spaces/esp_a/invites";
        assert!(!space_token_may_access(
            path,
            "esp_a",
            SpaceRole::Reader,
            &Method::POST
        ));
        assert!(!space_token_may_access(
            path,
            "esp_a",
            SpaceRole::Member,
            &Method::POST
        ));

        // But reader can GET
        assert!(space_token_may_access(
            path,
            "esp_a",
            SpaceRole::Reader,
            &Method::GET
        ));
    }

    #[test]
    fn space_token_cannot_accept_invites() {
        let path = "/api/v1/espacio/invites/inv_123/accept";
        assert!(!space_token_may_access(
            path,
            "esp_a",
            SpaceRole::Admin,
            &Method::POST
        ));
    }

    #[test]
    fn space_token_cannot_read_another_spaces_invites() {
        let path = "/api/v1/espacio/spaces/esp_b/invites";
        assert!(!space_token_may_access(
            path,
            "esp_a",
            SpaceRole::Admin,
            &Method::GET
        ));
    }

    // ── Fase B (#4147/#4152): real auth_middleware wiring tests ───────────────

    /// Build a state whose startup-cached token is exactly `token` (None models
    /// an unconfigured `XAVIER_TOKEN`), independent of the ambient env.
    async fn faseb_state_with_token(token: Option<&str>) -> (CliState, tempfile::TempDir) {
        let (mut state, tmp) = test_state().await;
        state.xavier_token =
            xavier_auth_guard::CachedXavierToken::from_startup_value(token.map(|t| t.to_string()));
        (state, tmp)
    }

    /// Same shape as the production router for the auth layer: dummy echo
    /// handler behind the real `auth_middleware`, so status codes are decided
    /// by the middleware and never by a missing route.
    fn faseb_app(state: &CliState) -> Router {
        Router::new()
            .fallback(any(echo))
            .layer(from_fn_with_state(state.clone(), auth_middleware))
    }

    const FASEB_TOKEN: &str = "faseb-cached-root-token-7f3a";

    /// (a) protected route without token -> 401; (b) wrong token -> 401;
    /// (c) correct token (both header forms) -> reaches the handler (200).
    #[tokio::test]
    #[serial_test::serial]
    async fn faseb_protected_route_requires_token_and_rejects_wrong_token() {
        let (state, _tmp) = faseb_state_with_token(Some(FASEB_TOKEN)).await;
        let app = faseb_app(&state);

        // (a) No credential at all -> 401, never reaches the fallback echo.
        for (method, path) in [
            ("POST", "/memory/add"),
            ("GET", "/v1/memories"),
            ("GET", "/v1/studio/anything"),
        ] {
            let (st, _) = send(&app, method, path, "", Hdr::XToken, None).await;
            assert_eq!(
                st,
                StatusCode::UNAUTHORIZED,
                "{method} {path} without token"
            );
        }

        // (b) Wrong token, in either supported header -> 401.
        for hdr in [Hdr::XToken, Hdr::Bearer] {
            let (st, _) = send(&app, "POST", "/memory/add", "wrong-token", hdr, None).await;
            assert_eq!(st, StatusCode::UNAUTHORIZED, "wrong token must be denied");
        }

        // (c) The startup-cached token is accepted -> dummy handler runs (200).
        for hdr in [Hdr::XToken, Hdr::Bearer] {
            let (st, _) = send(&app, "POST", "/memory/add", FASEB_TOKEN, hdr, None).await;
            assert_eq!(st, StatusCode::OK, "cached root token must pass");
        }
    }

    /// (d) Malformed / traversal / encoded-dot paths -> 400 from the allowlist
    /// gate, regardless of whether a valid token is attached.
    #[tokio::test]
    #[serial_test::serial]
    async fn faseb_malformed_paths_are_rejected_with_400() {
        let (state, _tmp) = faseb_state_with_token(Some(FASEB_TOKEN)).await;
        let app = faseb_app(&state);

        for path in [
            "/health/../v1/memories",
            "/v1//memories",
            "/v1/%2e%2e/secrets",
            "/v1/memories/..%2fsecrets",
        ] {
            for token in ["", FASEB_TOKEN] {
                let (st, body) = send(&app, "GET", path, token, Hdr::XToken, None).await;
                assert_eq!(st, StatusCode::BAD_REQUEST, "{path} token={token:?}");
                assert_eq!(body["message"], "Malformed path", "{path}");
            }
        }
    }

    /// (e) `/v1/studio/*` is never on the public allowlist: every credential
    /// state without a valid token is 401 (a valid root token still passes).
    #[tokio::test]
    #[serial_test::serial]
    async fn faseb_studio_routes_are_never_public() {
        let (state, _tmp) = faseb_state_with_token(Some(FASEB_TOKEN)).await;
        let app = faseb_app(&state);

        for method in ["GET", "POST", "PUT", "DELETE"] {
            for token in ["", "not-a-valid-token"] {
                let (st, _) = send(
                    &app,
                    method,
                    "/v1/studio/anything",
                    token,
                    Hdr::XToken,
                    None,
                )
                .await;
                assert_eq!(
                    st,
                    StatusCode::UNAUTHORIZED,
                    "{method} /v1/studio/anything token={token:?}"
                );
            }
        }
        let (st, _) = send(
            &app,
            "GET",
            "/v1/studio/anything",
            FASEB_TOKEN,
            Hdr::XToken,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    /// (f) Unconfigured cached token (`from_startup_value(None)`) fails closed
    /// with 500 "Security token not configured" for any presented credential,
    /// and never lets a request reach the handler (no 2xx).
    #[tokio::test]
    #[serial_test::serial]
    async fn faseb_unconfigured_token_always_denies() {
        let (state, _tmp) = faseb_state_with_token(None).await;
        assert!(!state.xavier_token.is_configured());
        let app = faseb_app(&state);

        for token in ["", "anything", "xav_anything", "xsp_esp_a_anything"] {
            for hdr in [Hdr::XToken, Hdr::Bearer] {
                let (st, body) = send(&app, "POST", "/memory/add", token, hdr, None).await;
                assert_eq!(
                    st,
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "unconfigured token must deny, token={token:?}"
                );
                assert_ne!(st, StatusCode::OK);
                assert_eq!(body["message"], "Security token not configured");
            }
        }
        for method in ["GET", "POST"] {
            let (st, _) = send(
                &app,
                method,
                "/v1/studio/anything",
                FASEB_TOKEN,
                Hdr::XToken,
                None,
            )
            .await;
            assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
        }
    }

    /// (g) Caching (#4147): the token captured at state construction is the
    /// only accepted root token. Changing `XAVIER_TOKEN` in the environment
    /// afterwards neither grants the rotated value nor revokes the cached one.
    #[tokio::test]
    #[serial_test::serial]
    async fn faseb_cached_token_ignores_env_changes_after_startup() {
        const STARTUP: &str = "faseb-startup-token-1111";
        const ROTATED: &str = "faseb-rotated-env-token-2222";
        let _guard = TokenGuard::set(STARTUP);
        let (state, _tmp) = test_state().await;
        assert!(state.xavier_token.verify(STARTUP));

        std::env::set_var("XAVIER_TOKEN", ROTATED);
        let app = faseb_app(&state);

        let (st, _) = send(&app, "GET", "/v1/memories", ROTATED, Hdr::XToken, None).await;
        assert_eq!(
            st,
            StatusCode::UNAUTHORIZED,
            "post-startup env token must not be accepted"
        );
        let (st, _) = send(&app, "GET", "/v1/memories", STARTUP, Hdr::XToken, None).await;
        assert_eq!(
            st,
            StatusCode::OK,
            "startup-cached token must keep working after env change"
        );
    }

    /// Malformed credential headers must be rejected explicitly (400), never
    /// treated as absent and never bypassed by a valid second header.
    #[tokio::test]
    #[serial_test::serial]
    async fn faseb_malformed_credential_headers_are_rejected_explicitly() {
        use axum::http::HeaderValue;

        async fn send_headers(
            app: &Router,
            x_token: Option<HeaderValue>,
            auth: Option<HeaderValue>,
        ) -> (StatusCode, serde_json::Value) {
            let mut builder = Request::builder().method("GET").uri("/v1/memories");
            if let Some(value) = x_token {
                builder = builder.header("X-Xavier-Token", value);
            }
            if let Some(value) = auth {
                builder = builder.header("Authorization", value);
            }
            let resp = app
                .clone()
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = resp.status();
            let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
                .await
                .unwrap();
            (status, serde_json::from_slice(&bytes).unwrap_or_default())
        }

        let (state, _tmp) = faseb_state_with_token(Some(FASEB_TOKEN)).await;
        let app = faseb_app(&state);
        let invalid_utf8 = || HeaderValue::from_bytes(b"\xc3\x28").expect("obs-text header");
        let valid_x = || HeaderValue::from_static(FASEB_TOKEN);
        let valid_bearer = || HeaderValue::from_str(&format!("Bearer {FASEB_TOKEN}")).unwrap();

        // Non-UTF-8 X-Xavier-Token must not be skipped in favour of a valid Authorization.
        let (st, body) = send_headers(&app, Some(invalid_utf8()), Some(valid_bearer())).await;
        assert_eq!(
            st,
            StatusCode::BAD_REQUEST,
            "invalid UTF-8 X header: {body}"
        );
        assert!(body["message"]
            .as_str()
            .unwrap_or("")
            .contains("X-Xavier-Token"));

        // Non-UTF-8 Authorization must not be skipped in favour of a valid X-Xavier-Token.
        let (st, body) = send_headers(&app, Some(valid_x()), Some(invalid_utf8())).await;
        assert_eq!(
            st,
            StatusCode::BAD_REQUEST,
            "invalid UTF-8 Authorization: {body}"
        );
        assert!(body["message"]
            .as_str()
            .unwrap_or("")
            .contains("Authorization"));

        // Authorization without the exact `Bearer ` scheme is rejected explicitly,
        // even when a valid X-Xavier-Token is also present.
        for raw in [
            FASEB_TOKEN.to_string(),
            format!("Token {FASEB_TOKEN}"),
            format!("bearer {FASEB_TOKEN}"),
        ] {
            let bad_auth = HeaderValue::from_str(&raw).unwrap();
            let (st, body) = send_headers(&app, Some(valid_x()), Some(bad_auth.clone())).await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "bad scheme {raw:?}: {body}");
            let (st, body) = send_headers(&app, None, Some(bad_auth)).await;
            assert_eq!(
                st,
                StatusCode::BAD_REQUEST,
                "bad scheme alone {raw:?}: {body}"
            );
        }

        // Positive controls: valid header forms still authenticate.
        let (st, _) = send_headers(&app, Some(valid_x()), None).await;
        assert_eq!(st, StatusCode::OK);
        let (st, _) = send_headers(&app, None, Some(valid_bearer())).await;
        assert_eq!(st, StatusCode::OK);
        let (st, _) = send_headers(&app, Some(valid_x()), Some(valid_bearer())).await;
        assert_eq!(st, StatusCode::OK);
    }

    /// Empty/whitespace Bearer tokens, duplicate credential headers, and
    /// conflicting `X-Xavier-Token` / `Authorization` values are explicit 400s.
    /// Public routes stay unaffected because policy evaluation runs first.
    #[tokio::test]
    #[serial_test::serial]
    async fn faseb_credential_header_ambiguity_and_empty_bearer_are_rejected() {
        use axum::http::HeaderValue;

        async fn send_raw(
            app: &Router,
            method: &str,
            path: &str,
            headers: &[(&str, HeaderValue)],
        ) -> (StatusCode, serde_json::Value) {
            let mut builder = Request::builder().method(method).uri(path);
            for (name, value) in headers {
                builder = builder.header(*name, value.clone());
            }
            let resp = app
                .clone()
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = resp.status();
            let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
                .await
                .unwrap();
            (status, serde_json::from_slice(&bytes).unwrap_or_default())
        }

        let (state, _tmp) = faseb_state_with_token(Some(FASEB_TOKEN)).await;
        let app = faseb_app(&state);
        let valid_x = || HeaderValue::from_static(FASEB_TOKEN);
        let valid_bearer = || HeaderValue::from_str(&format!("Bearer {FASEB_TOKEN}")).unwrap();
        let other_x = HeaderValue::from_static("other-token");

        // Authorization: Bearer with an empty or whitespace-only token -> 400.
        for raw in ["Bearer ", "Bearer    ", "Bearer \t"] {
            let auth = HeaderValue::from_str(raw).unwrap();
            let (st, body) =
                send_raw(&app, "GET", "/v1/memories", &[("Authorization", auth)]).await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "raw {raw:?}: {body}");
            assert!(body["message"].as_str().unwrap_or("").contains("Bearer"));
            // Still rejected even alongside a valid X-Xavier-Token.
            let (st, _) = send_raw(
                &app,
                "GET",
                "/v1/memories",
                &[
                    ("X-Xavier-Token", valid_x()),
                    ("Authorization", HeaderValue::from_str(raw).unwrap()),
                ],
            )
            .await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "valid x + raw {raw:?}");
        }

        // Duplicate X-Xavier-Token headers -> 400 (same or different values).
        for second in [valid_x(), other_x.clone()] {
            let (st, body) = send_raw(
                &app,
                "GET",
                "/v1/memories",
                &[("X-Xavier-Token", valid_x()), ("X-Xavier-Token", second)],
            )
            .await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "dup X: {body}");
            assert!(body["message"].as_str().unwrap_or("").contains("duplicate"));
        }
        // Duplicate Authorization headers -> 400.
        let (st, body) = send_raw(
            &app,
            "GET",
            "/v1/memories",
            &[
                ("Authorization", valid_bearer()),
                ("Authorization", valid_bearer()),
            ],
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "dup Authorization: {body}");
        assert!(body["message"].as_str().unwrap_or("").contains("duplicate"));
        let (st, _) = send_raw(
            &app,
            "GET",
            "/v1/memories",
            &[
                ("Authorization", HeaderValue::from_str("Bearer ").unwrap()),
                ("Authorization", HeaderValue::from_static("Bearer x")),
            ],
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        // Supplying both headers with different values is ambiguous -> 400.
        let (st, body) = send_raw(
            &app,
            "GET",
            "/v1/memories",
            &[
                ("X-Xavier-Token", valid_x()),
                (
                    "Authorization",
                    HeaderValue::from_str("Bearer other-token").unwrap(),
                ),
            ],
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "conflicting headers: {body}");
        assert!(body["message"].as_str().unwrap_or("").contains("Ambiguous"));

        // Positive control: matching values in both headers still authenticate.
        let (st, _) = send_raw(
            &app,
            "GET",
            "/v1/memories",
            &[
                ("X-Xavier-Token", valid_x()),
                ("Authorization", valid_bearer()),
            ],
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        // Public routes are unaffected: policy evaluation precedes parsing.
        let public_header_sets = [
            vec![
                ("X-Xavier-Token", valid_x()),
                ("X-Xavier-Token", other_x.clone()),
            ],
            vec![
                ("X-Xavier-Token", valid_x()),
                (
                    "Authorization",
                    HeaderValue::from_str("Bearer other-token").unwrap(),
                ),
            ],
            vec![("Authorization", HeaderValue::from_str("Bearer ").unwrap())],
        ];
        for headers in public_header_sets {
            let (st, _) = send_raw(&app, "GET", "/health", &headers).await;
            assert_eq!(st, StatusCode::OK, "public /health must stay reachable");
        }
    }

    /// (h) The public allowlist is method-exact: POST/PUT /health are not
    /// public, while GET/HEAD /health and GET /headless/health stay public.
    #[tokio::test]
    #[serial_test::serial]
    async fn faseb_public_allowlist_is_method_exact() {
        let (state, _tmp) = faseb_state_with_token(Some(FASEB_TOKEN)).await;
        let app = faseb_app(&state);

        for (method, path) in [
            ("POST", "/health"),
            ("PUT", "/health"),
            ("POST", "/headless/health"),
            ("GET", "/v1/mesh/workspaces/query"),
            ("POST", "/mesh/public/nodes"),
        ] {
            let (st, _) = send(&app, method, path, "", Hdr::XToken, None).await;
            assert_eq!(
                st,
                StatusCode::UNAUTHORIZED,
                "{method} {path} must NOT be public"
            );
        }
        for (method, path) in [
            ("GET", "/health"),
            ("HEAD", "/health"),
            ("GET", "/headless/health"),
            ("HEAD", "/headless/health"),
            ("POST", "/v1/mesh/workspaces/query"),
            ("GET", "/mesh/public/nodes"),
            ("GET", "/v1/mesh/public/nodes"),
            ("GET", "/node/founder/status"),
            ("GET", "/v1/node/founder/status"),
        ] {
            let (st, _) = send(&app, method, path, "", Hdr::XToken, None).await;
            assert_eq!(st, StatusCode::OK, "{method} {path} must stay public");
        }
    }

    #[tokio::test]
    async fn cross_surface_search_limits_and_json_parity() {
        use axum::{routing::post, Extension};
        use clap::Parser;
        use serde_json::{json, Value};
        use xavier::cli::{
            commands::enums::Command, handlers::memory::memory_query_handler, state::Cli,
        };
        use xavier::memory::{
            qmd_memory::MemoryDocument,
            store::{MemoryRecord, MemoryStore},
        };
        use xavier::security::{
            auth::{Claims, UserRole},
            clearance::ClearanceLevel,
        };
        use xavier::server::mcp::{
            server::handle_tool_call,
            tools_memory::{with_mcp_caller, McpCaller},
        };

        let (cli, _tmp) = test_state().await;
        let (app_st, ws) = crate::server::mcp::tests::test_state().await;
        let q = "signed mesh manifest";
        let mem = &ws.workspace.memory;
        for (p, c, s) in [
            ("notes/a", "Parity: signed mesh manifest alpha", "s-p"),
            ("notes/b", "Parity: signed mesh manifest beta", "s-p"),
        ] {
            let m = json!({"kind": "decision", "session_id": s});
            mem.add_document(p.into(), c.into(), m.clone())
                .await
                .unwrap();
            let d = MemoryDocument {
                path: p.into(),
                content: c.into(),
                metadata: m,
                ..Default::default()
            };
            let rec = MemoryRecord::from_document(&cli.workspace_id, &d, true, None);
            cli.store.put(rec).await.unwrap();
        }

        let clr = ClearanceLevel::TopSecret;
        let app = crate::cli::server::memory_routes()
            .route("/memory/query", post(memory_query_handler))
            .layer(Extension(ws.clone()))
            .layer(Extension(clr))
            .with_state(cli);
        let post_j = |u: &str, b: Value| {
            let (app, u) = (app.clone(), u.to_string());
            async move {
                let req = Request::builder()
                    .method("POST")
                    .uri(&u)
                    .header("content-type", "application/json")
                    .body(Body::from(b.to_string()))
                    .unwrap();
                let resp = app.oneshot(req).await.unwrap();
                let st = resp.status();
                let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
                    .await
                    .unwrap();
                (
                    st,
                    serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
                )
            }
        };

        // v1 search clamps limit 0 -> 1 and allows 500 -> 100
        let (st, v0) = post_j("/v1/memories/search", json!({"query": q, "limit": 0})).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v0["results"].as_array().unwrap().len(), 1);
        assert!(v0["results"][0].get("content").is_none());
        let (st, v500) = post_j("/v1/memories/search", json!({"query": q, "limit": 500})).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v500["results"].as_array().unwrap().len(), 2);

        // POST /memory/query truncates merged results to limit
        let (st, mq) = post_j("/memory/query", json!({"query": q, "limit": 1})).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(mq["count"], 1);
        assert_eq!(mq["results"].as_array().unwrap().len(), 1);

        // CLI --json flag on both search and recall
        let s = Cli::try_parse_from(["xavier", "search", q, "-n", "500", "--json"]).unwrap();
        let s_json = s.json_output();
        let Some(Command::Search { max_results, .. }) = s.cmd else {
            panic!()
        };
        assert_eq!((max_results, s_json), (Some(500), true));
        let r = Cli::try_parse_from(["xavier", "recall", q, "--limit", "500", "--json"]).unwrap();
        let Some(Command::Recall { limit, json, .. }) = r.cmd else {
            panic!()
        };
        assert_eq!((limit, json), (500, true));

        let sp = jiff::Span::new().hours(1);
        let cl = Claims::new("u".into(), "u@x".into(), UserRole::Admin, sp);
        let ca = McpCaller {
            space: None,
            clearance: clr,
        };
        let mcp = |t: &str, a: Value| {
            let (s, w, c, m) = (app_st.clone(), ws.clone(), cl.clone(), ca.clone());
            let n = t.to_string();
            async move {
                with_mcp_caller(m, handle_tool_call(s, w, Some(&c), &n, a))
                    .await
                    .unwrap()
            }
        };

        // MCP mem_search clamps limit to 100 and keeps candidates without duplicating results
        let m_arg = json!({"query": q, "limit": 200});
        let ms = &mcp("mem_search", m_arg).await["structuredContent"];
        assert_eq!(ms["limit"], 100);
        assert!(ms["candidates"].is_array());
        assert!(ms.get("results").is_none());

        // MCP xavier_context_search accepts limit 100, rejects 101, and returns structured snippet + id without full content
        let c_arg = json!({"query": q, "session_id": "s-p", "limit": 100});
        let c = mcp("xavier_context_search", c_arg).await;
        assert_eq!(c["isError"], false);
        let first = &c["structuredContent"]["results"][0];
        assert!(first["id"].is_string());
        assert!(first["snippet"].as_str().is_some_and(|s| s.contains(q)));
        assert!(first.get("content").is_none());
        assert!(first["score"].is_number());
        let bad = mcp("xavier_context_search", json!({"query": q, "limit": 101})).await;
        assert_eq!(bad["isError"], true);
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn mesh_and_f12_admin_routes_enforce_rbac_on_production_router() {
        use crate::cli::server::{build_app, AppDeps};
        use xavier::security::auth::UserRole;
        use xavier::workspace::{WorkspaceContext, WorkspaceState};

        xavier::isolate_test_process!();
        const SECRET: &str = "mesh-f12-rbac-production-jwt-secret";
        const ROOT: &str = "mesh-f12-rbac-production-root-token";
        let _secret = EnvRestore::set("XAVIER_JWT_SECRET", SECRET);
        let _token = EnvRestore::set("XAVIER_TOKEN", ROOT);

        let (state, _tmp) = test_state().await;
        let ws = WorkspaceState::new_minimal(
            state.workspace_id.clone(),
            state.workspace_dir.clone(),
            Arc::clone(&state.qmd_memory),
            Arc::clone(&state.store),
        )
        .await;
        let app = build_app(
            state.clone(),
            AppDeps {
                workspace_ctx: WorkspaceContext {
                    workspace_id: state.workspace_id.clone(),
                    workspace: Arc::new(ws),
                },
                space_manager: None,
                maloca_router: Router::new(),
                event_bus_for_ws: state.event_bus.clone(),
                no_ui: true,
            },
        );

        use StatusCode as S;
        let ro = format!("Bearer {}", jwt_for(UserRole::Readonly, SECRET));
        let user = format!("Bearer {}", jwt_for(UserRole::User, SECRET));
        let admin = format!("Bearer {}", jwt_for(UserRole::Admin, SECRET));

        async fn req(
            app: &Router,
            m: &str,
            uri: &str,
            tok: Option<&str>,
            body: Option<&str>,
        ) -> (StatusCode, serde_json::Value) {
            let mut b = Request::builder().method(m).uri(uri);
            if let Some(t) = tok {
                let h = if t.starts_with("Bearer ") {
                    "authorization"
                } else {
                    "x-xavier-token"
                };
                b = b.header(h, t);
            }
            let r = match body {
                Some(s) => b
                    .header("content-type", "application/json")
                    .body(Body::from(s.to_string())),
                None => b.body(Body::empty()),
            };
            let resp = app.clone().oneshot(r.unwrap()).await.unwrap();
            let st = resp.status();
            let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
                .await
                .unwrap();
            (st, serde_json::from_slice(&bytes).unwrap_or_default())
        }

        let sm = r#"{"id":"net-seed-1","name":"Seed Mesh","template":"enterprise","is_host":true,"is_public":false}"#;
        let rm = r#"{"id":"net-root-1","name":"Root Mesh","template":"enterprise","is_host":true,"is_public":false}"#;
        let sf = r#"{"id":"f1","name":"Seed F12","owner_node":"node-owner"}"#;
        let m1 = r#"{"node_id":"node-marker-1"}"#;
        let g1 = r#"{"resource_id":"res-1","target_node":"node-marker-1","permission":"manage"}"#;
        let p1 = r#"{"title":"marker-proposal","description":"verification marker","category":"policy","required_endorsement":"core"}"#;
        let e1 = r#"{"node_id":"node-marker-1","badge":"core"}"#;

        let mut grant_id = String::new();
        for (m, p, b, ok) in [
            ("POST", "/v1/mesh/networks", Some(sm), S::CREATED),
            ("GET", "/v1/mesh/networks/net-seed-1/invite", None, S::OK),
            ("POST", "/v1/f12/networks", Some(sf), S::CREATED),
            ("POST", "/v1/f12/networks/f1/members", Some(m1), S::OK),
            ("POST", "/v1/f12/networks/f1/grants", Some(g1), S::CREATED),
            ("POST", "/v1/mesh/dao/proposals", Some(p1), S::CREATED),
            ("POST", "/v1/mesh/dao/endorsements", Some(e1), S::CREATED),
        ] {
            assert_eq!(req(&app, m, p, None, b).await.0, S::UNAUTHORIZED, "{m} {p}");
            for tok in [&ro, &user] {
                let st = req(&app, m, p, Some(tok), b).await.0;
                assert_eq!(st, S::FORBIDDEN, "{m} {p}");
            }
            let (st, json) = req(&app, m, p, Some(&admin), b).await;
            assert_eq!(st, ok, "{m} {p} admin");
            if p.ends_with("/grants") {
                grant_id = json["id"].as_str().expect("grant id").to_string();
            }
        }

        // Root token succeeds on admin route
        let st = req(&app, "POST", "/v1/mesh/networks", Some(ROOT), Some(rm))
            .await
            .0;
        assert_eq!(st, S::CREATED);

        // DELETE /v1/f12/networks/{id}/grants/{grant_id}
        let rev = format!("/v1/f12/networks/f1/grants/{grant_id}");
        let st = req(&app, "DELETE", &rev, None, None).await.0;
        assert_eq!(st, S::UNAUTHORIZED);
        for tok in [&ro, &user] {
            let st = req(&app, "DELETE", &rev, Some(tok), None).await.0;
            assert_eq!(st, S::FORBIDDEN);
        }
        assert_eq!(req(&app, "DELETE", &rev, Some(&admin), None).await.0, S::OK);

        // Read-only listing routes remain accessible to Readonly and User JWTs
        for tok in [&ro, &user] {
            for p in [
                "/v1/mesh/networks",
                "/v1/f12/networks",
                "/v1/mesh/dao/proposals",
                "/v1/mesh/dao/endorsements",
            ] {
                let st = req(&app, "GET", p, Some(tok), None).await.0;
                assert_eq!(st, S::OK, "GET {p}");
            }
        }
    }
}
