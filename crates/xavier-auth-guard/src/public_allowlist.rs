use serde::{Deserialize, Serialize};

/// Policy governing the minimal set of unauthenticated HTTP endpoints (closes #4152).
/// Uses EXACT `(METHOD, PATH)` matching — NEVER `starts_with` prefixes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicRoutePolicy {
    /// Mirrors `XAVIER_AUTH_ALLOW_REGISTRATION` (PR #4314, fail-closed default = false).
    pub allow_open_registration: bool,
    /// Optional opt-in for scraping `/metrics` without token (default = false, fail-closed).
    pub expose_metrics_publicly: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteAccessDecision {
    AllowPublic,
    RequireAuth,
    RejectMalformedPath,
}

impl PublicRoutePolicy {
    /// Evaluates whether an incoming `(method, raw_path)` may bypass `auth_middleware`.
    /// Rejects any traversal, encoded dot/slash, null byte, or double-slash smuggling attempt.
    pub fn evaluate(&self, method: &str, raw_path: &str) -> RouteAccessDecision {
        let path_only = raw_path.split('?').next().unwrap_or(raw_path);
        if is_suspicious_path(path_only) {
            return RouteAccessDecision::RejectMalformedPath;
        }

        match (method, path_only) {
            // The handler checks the signed grant, peer proof and replay ID.
            ("POST", "/v1/mesh/workspaces/query")
            // A joining node cannot hold this node's token (#4260). The handler
            // requires a valid signature plus a pairing secret or a known peer.
            | ("POST", "/v1/mesh/handshake")
            | ("GET" | "HEAD", "/health" | "/headless/health")
            | (
                "GET",
                "/mesh/public/nodes"
                | "/v1/mesh/public/nodes"
                | "/node/founder/status"
                | "/v1/node/founder/status",
            ) => RouteAccessDecision::AllowPublic,
            // Registration gated explicitly by XAVIER_AUTH_ALLOW_REGISTRATION
            ("POST", "/auth/register") if self.allow_open_registration => {
                RouteAccessDecision::AllowPublic
            }
            // Metrics only public if explicitly opted in
            ("GET", "/metrics") if self.expose_metrics_publicly => RouteAccessDecision::AllowPublic,
            // Everything else (including /v1/memories, /memory/search, /code/*, /v1/mesh/peers/*, /secrets)
            // requires authentication (fail-closed).
            _ => RouteAccessDecision::RequireAuth,
        }
    }
}

fn is_suspicious_path(path: &str) -> bool {
    if !path.starts_with('/') {
        return true;
    }
    let lower = path.to_ascii_lowercase();
    if path.contains("..")
        || path.contains("//")
        || path.contains('\\')
        || path.contains('\0')
        || lower.contains("%2e")
        || lower.contains("%5c")
        || lower.contains("%00")
    {
        return true;
    }
    if lower.contains("%2f") {
        let is_v1_memory_id = lower.strip_prefix("/v1/memories/").is_some_and(|rest| {
            !rest.is_empty()
                && !rest.contains('/')
                && !rest.starts_with("%2f")
                && !rest.contains("%2f%2f")
        });
        return !is_v1_memory_id;
    }
    false
}
