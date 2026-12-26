//! Security handlers for input scanning and threat detection.

use axum::{extract::State, http::StatusCode, response::Response, Extension, Json};
use xavier::adapters::inbound::http::routes::RootCredential;

use crate::cli::handlers::json_response;
use crate::cli::state::CliState;
use crate::cli::types::*;

/// Security scan handler.
pub async fn security_scan_handler(
    State(_state): State<CliState>,
    axum::Json(_payload): axum::Json<SecurityScanPayload>,
) -> impl axum::response::IntoResponse {
    Json(serde_json::json!({"status":"todo"}))
}

/// Creates a session for an authenticated root caller.
pub async fn session_create_handler(
    State(state): State<CliState>,
    root: Option<Extension<RootCredential>>,
) -> Response {
    if root.is_none() {
        return json_response(
            StatusCode::FORBIDDEN,
            serde_json::json!({"status":"error","message":"Root credential required"}),
        );
    }
    let session = state.session_manager.create_session();

    json_response(
        StatusCode::OK,
        serde_json::json!({
            "status": "ok",
            "session_id": session.id,
            "expires_at": session.expires_at,
        }),
    )
}

#[derive(serde::Deserialize)]
pub struct SecurityApprovePayload {
    pub action: String,
    pub target: String,
}

/// Security approve handler.
pub async fn security_approve_handler(
    State(_state): State<CliState>,
    Json(payload): Json<SecurityApprovePayload>,
) -> Response {
    // Use ApprovalStore instead of thread-unsafe environment variables
    xavier::security::APPROVAL_STORE.approve(&payload.action, &payload.target);

    json_response(
        StatusCode::OK,
        serde_json::json!({
            "status": "approved",
            "action": payload.action,
            "target": payload.target,
        }),
    )
}
