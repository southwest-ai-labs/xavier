//! Notification handlers for the CLI server.

use crate::cli::handlers::json_response;
use crate::cli::state::CliState;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    Json,
};
use std::convert::Infallible;
use std::time::Duration;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;
use xavier::notifications::NOTIFICATIONS;

/// List notifications handler.
pub async fn list_notifications_handler(State(_state): State<CliState>) -> Response {
    match NOTIFICATIONS.list_notifications().await {
        Ok(notifications) => json_response(
            StatusCode::OK,
            serde_json::to_value(notifications).unwrap_or_default(),
        ),
        Err(e) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({ "error": e.to_string() }),
        ),
    }
}

/// Server-Sent Events (SSE) streaming notifications handler.
pub async fn stream_notifications_handler(State(_state): State<CliState>) -> impl IntoResponse {
    let rx = NOTIFICATIONS.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|item| match item {
        Ok(notification) => {
            let data = serde_json::to_string(&notification).unwrap_or_default();
            Some(Ok::<Event, Infallible>(
                Event::default().event("notification").data(data),
            ))
        }
        Err(BroadcastStreamRecvError::Lagged(skipped)) => {
            tracing::warn!(skipped, "Notifications SSE stream lagged");
            None
        }
    });

    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keep-alive"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_create_subscription_payload_deserialization() {
        let json_data = serde_json::json!({
            "url": "https://example.com/webhook",
            "event_types": ["system", "memory"]
        });

        let payload: CreateSubscriptionPayload =
            serde_json::from_value(json_data).expect("Failed to deserialize payload");

        assert_eq!(payload.url, "https://example.com/webhook");
        assert_eq!(payload.event_types, vec!["system", "memory"]);
    }
}

use serde::Deserialize;

#[derive(Deserialize)]
pub struct CreateSubscriptionPayload {
    pub url: String,
    pub event_types: Vec<String>,
}

/// Create subscription handler.
pub async fn create_subscription_handler(
    State(_state): State<CliState>,
    claims: Option<axum::Extension<xavier::security::auth::Claims>>,
    Json(payload): Json<CreateSubscriptionPayload>,
) -> Response {
    use xavier::security::auth::Permission;
    match claims {
        None => {
            return json_response(
                StatusCode::UNAUTHORIZED,
                serde_json::json!({ "error": "Authentication required" }),
            );
        }
        Some(axum::Extension(c)) if !c.role.can_edit_config() => {
            return json_response(
                StatusCode::FORBIDDEN,
                serde_json::json!({ "error": "Insufficient permissions" }),
            );
        }
        _ => {}
    }
    if let Err(reason) = xavier::security::url_validator::validate_outbound_url(&payload.url) {
        return json_response(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": format!("Invalid webhook URL: {reason}") }),
        );
    }
    match NOTIFICATIONS
        .add_subscription(&payload.url, payload.event_types)
        .await
    {
        Ok(sub) => json_response(
            StatusCode::CREATED,
            serde_json::to_value(sub).unwrap_or_default(),
        ),
        Err(e) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({ "error": e.to_string() }),
        ),
    }
}

/// List subscriptions handler.
pub async fn list_subscriptions_handler(State(_state): State<CliState>) -> Response {
    match NOTIFICATIONS.list_subscriptions().await {
        Ok(subs) => json_response(
            StatusCode::OK,
            serde_json::to_value(subs).unwrap_or_default(),
        ),
        Err(e) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({ "error": e.to_string() }),
        ),
    }
}

/// Delete subscription handler.
pub async fn delete_subscription_handler(
    State(_state): State<CliState>,
    Path(id): Path<String>,
) -> Response {
    match NOTIFICATIONS.remove_subscription(&id).await {
        Ok(_) => json_response(StatusCode::OK, serde_json::json!({ "status": "ok" })),
        Err(e) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({ "error": e.to_string() }),
        ),
    }
}

/// Mark notification read handler.
pub async fn mark_notification_read_handler(
    State(_state): State<CliState>,
    Path(id): Path<String>,
) -> Response {
    match NOTIFICATIONS.mark_as_read(&id).await {
        Ok(_) => json_response(StatusCode::OK, serde_json::json!({ "status": "ok" })),
        Err(e) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({ "error": e.to_string() }),
        ),
    }
}

/// Mark all notifications read handler.
pub async fn mark_all_notifications_read_handler(State(_state): State<CliState>) -> Response {
    match NOTIFICATIONS.mark_all_as_read().await {
        Ok(_) => json_response(StatusCode::OK, serde_json::json!({ "status": "ok" })),
        Err(e) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({ "error": e.to_string() }),
        ),
    }
}

/// Delete all notifications handler.
pub async fn delete_all_notifications_handler(State(_state): State<CliState>) -> Response {
    match NOTIFICATIONS.delete_all().await {
        Ok(_) => json_response(StatusCode::OK, serde_json::json!({ "status": "ok" })),
        Err(e) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({ "error": e.to_string() }),
        ),
    }
}
