//! CLI commands for proxy management
//!
//! Provides the implementation and data structures for this module's
//! responsibilities within the Xavier cognitive memory system.
use crate::cli::http_setup::SessionInfo;
use crate::cli::state::CliState;
use crate::cli::utils::ProxyErrorWrapper;
use axum::{
    extract::{Json, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use subtle::ConstantTimeEq;
use tracing::warn;
use xavier::adapters::inbound::http::routes::RootCredential;
use xavier::domain::proxy::{GenericProxyRequest, ProxyChatCommand, ProxyError};

fn constant_time_str_eq(a: &str, b: &str) -> bool {
    let a_bytes = a.as_bytes();
    let b_bytes = b.as_bytes();
    if a_bytes.len() != b_bytes.len() {
        let _ = a_bytes.ct_eq(a_bytes);
        return false;
    }
    bool::from(a_bytes.ct_eq(b_bytes))
}

/// Binds a caller-supplied `lease_token` to the authenticated session.
///
/// - When the session authenticated with a temporary lease (`session.lease` is `Some`),
///   `requested` must be omitted (defaulting to the session's own lease token) or match
///   `auth_lease.token` in constant time. Any mismatch or `clavis:` prefix is rejected
///   with HTTP 403 (`ProxyError::SecretError`).
/// - When `session.lease` is `None`, any `clavis:` reference still requires `RootCredential`.
fn bind_lease_token(
    session: &SessionInfo,
    requested: Option<String>,
    root: Option<RootCredential>,
) -> Result<Option<String>, ProxyError> {
    if let Some(ref auth_lease) = session.lease {
        if auth_lease.token.starts_with("clavis:") {
            return Err(ProxyError::SecretError(
                "Lease session cannot access Clavis secrets".to_string(),
            ));
        }
        return match requested {
            None => Ok(Some(auth_lease.token.clone())),
            Some(req_token) => {
                if req_token.starts_with("clavis:") {
                    return Err(ProxyError::SecretError(
                        "Lease session cannot access Clavis secrets".to_string(),
                    ));
                }
                if !constant_time_str_eq(&req_token, &auth_lease.token) {
                    return Err(ProxyError::SecretError(
                        "Lease token does not match authenticated session lease".to_string(),
                    ));
                }
                Ok(Some(auth_lease.token.clone()))
            }
        };
    }

    if let Some(ref req_token) = requested {
        if req_token.starts_with("clavis:") && root.is_none() {
            return Err(ProxyError::SecretError(
                "Root credential required for Clavis secret resolution".to_string(),
            ));
        }
    }

    Ok(requested)
}

#[derive(Debug, Deserialize)]
pub struct ProxyChatRequest {
    pub model: String,
    pub messages: Vec<serde_json::Value>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<usize>,
    pub lease_token: Option<String>,
}

impl From<ProxyChatRequest> for ProxyChatCommand {
    fn from(req: ProxyChatRequest) -> Self {
        Self {
            model: req.model,
            messages: req.messages,
            temperature: req.temperature,
            max_tokens: req.max_tokens,
            lease_token: req.lease_token,
        }
    }
}

/// Chat proxy.
pub async fn chat_proxy(
    State(state): State<CliState>,
    axum::Extension(session): axum::Extension<SessionInfo>,
    root: Option<axum::extract::Extension<RootCredential>>,
    Json(mut req): Json<ProxyChatRequest>,
) -> Response {
    let root_cred = root.map(|axum::extract::Extension(r)| r);
    match bind_lease_token(&session, req.lease_token.take(), root_cred) {
        Ok(bound) => req.lease_token = bound,
        Err(e) => return ProxyErrorWrapper(e).into_response(),
    }

    match state
        .proxy_use_case
        .execute_secured_with_root(
            req.into(),
            session.is_ephemeral,
            state.secrets_engine.clone(),
            state.event_bus.clone(),
            root_cred,
        )
        .await
    {
        Ok(resp) => Json(resp).into_response(),
        Err(e) => ProxyErrorWrapper(e).into_response(),
    }
}

/// Chat batch proxy.
pub async fn chat_batch_proxy(
    State(state): State<CliState>,
    axum::Extension(session): axum::Extension<SessionInfo>,
    root: Option<axum::extract::Extension<RootCredential>>,
    Json(requests): Json<Vec<ProxyChatRequest>>,
) -> Response {
    let root_cred = root.map(|axum::extract::Extension(r)| r);
    let mut bound_requests = Vec::with_capacity(requests.len());
    for mut req in requests {
        match bind_lease_token(&session, req.lease_token.take(), root_cred) {
            Ok(bound) => {
                req.lease_token = bound;
                bound_requests.push(req);
            }
            Err(e) => return ProxyErrorWrapper(e).into_response(),
        }
    }

    let mut results = vec![serde_json::json!(null); bound_requests.len()];
    let mut join_set = tokio::task::JoinSet::new();

    for (idx, req) in bound_requests.into_iter().enumerate() {
        let use_case = state.proxy_use_case.clone();
        let secrets = state.secrets_engine.clone();
        let events = state.event_bus.clone();
        join_set.spawn(async move {
            let res = use_case
                .execute_secured_with_root(
                    req.into(),
                    session.is_ephemeral,
                    secrets,
                    events,
                    root_cred,
                )
                .await;
            (idx, res)
        });
    }

    while let Some(res) = join_set.join_next().await {
        match res {
            Ok((idx, Ok(val))) => {
                results[idx] = serde_json::to_value(val).unwrap_or(serde_json::json!(null));
            }
            Ok((idx, Err(e))) => {
                results[idx] = serde_json::json!({
                    "error": e.to_string(),
                    "status": match e {
                        ProxyError::RateLimited => 429,
                        ProxyError::RateLimitUnavailable(_) => 503,
                        ProxyError::SecretError(_) => 403,
                        ProxyError::InvalidRequest(_) => 400,
                        _ => 500,
                    }
                });
            }
            Err(e) => {
                warn!("Batch task failed: {e}");
            }
        }
    }

    (StatusCode::OK, Json(results)).into_response()
}

/// Revoke lease by opaque lease id in the path.
pub async fn revoke_lease_by_path(
    State(state): State<CliState>,
    axum::Extension(_session): axum::Extension<SessionInfo>,
    axum::extract::Path(lease_id): axum::extract::Path<String>,
) -> Response {
    crate::cli::handlers::secrets::revoke_by_id_response(&state, &lease_id, "Proxy Auto-Revoke API")
        .await
}

/// Generic proxy.
pub async fn generic_proxy(
    State(state): State<CliState>,
    axum::Extension(session): axum::Extension<SessionInfo>,
    root: Option<axum::extract::Extension<RootCredential>>,
    Json(mut req): Json<GenericProxyRequest>,
) -> Response {
    let root_cred = root.map(|axum::extract::Extension(r)| r);
    match bind_lease_token(&session, req.lease_token.take(), root_cred) {
        Ok(bound) => req.lease_token = bound,
        Err(e) => return ProxyErrorWrapper(e).into_response(),
    }

    match state
        .proxy_use_case
        .execute_generic_with_root(req, state.secrets_engine.clone(), root_cred)
        .await
    {
        Ok(resp) => Json(resp).into_response(),
        Err(e) => ProxyErrorWrapper(e).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xavier::coordination::secrets::SecretLease;

    fn lease_session(token: &str) -> SessionInfo {
        let now = jiff::Timestamp::now();
        SessionInfo {
            is_ephemeral: true,
            api_token: None,
            user_id: None,
            lease: Some(SecretLease {
                token: token.to_string(),
                secret_name: "SECRET_A".to_string(),
                secret_value: Some("val".to_string()),
                agent_id: "agent-a".to_string(),
                expires_at: now + jiff::Span::new().hours(1),
                created_at: now,
            }),
        }
    }

    fn non_lease_session() -> SessionInfo {
        SessionInfo {
            is_ephemeral: false,
            api_token: None,
            user_id: None,
            lease: None,
        }
    }

    #[test]
    fn lease_session_defaults_omitted_token_to_own_lease() {
        let session = lease_session("tok-a");
        let bound = bind_lease_token(&session, None, None).unwrap();
        assert_eq!(bound.as_deref(), Some("tok-a"));
    }

    #[test]
    fn lease_session_accepts_exact_matching_token() {
        let session = lease_session("tok-a");
        let bound = bind_lease_token(&session, Some("tok-a".to_string()), None).unwrap();
        assert_eq!(bound.as_deref(), Some("tok-a"));
    }

    #[test]
    fn lease_session_rejects_mismatched_token_and_clavis_prefix() {
        let session = lease_session("tok-a");
        assert!(matches!(
            bind_lease_token(&session, Some("tok-b".to_string()), None),
            Err(ProxyError::SecretError(_))
        ));
        assert!(matches!(
            bind_lease_token(&session, Some("clavis:any_key".to_string()), None),
            Err(ProxyError::SecretError(_))
        ));
    }

    #[test]
    fn non_lease_session_requires_root_for_clavis_prefix() {
        let session = non_lease_session();
        assert!(matches!(
            bind_lease_token(&session, Some("clavis:any_key".to_string()), None),
            Err(ProxyError::SecretError(_))
        ));
        let ok = bind_lease_token(
            &session,
            Some("clavis:any_key".to_string()),
            Some(RootCredential),
        )
        .unwrap();
        assert_eq!(ok.as_deref(), Some("clavis:any_key"));
    }
}
