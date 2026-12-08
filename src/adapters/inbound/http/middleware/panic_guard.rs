//! Last-resort panic guard for the HTTP request path.
//!
//! A panicking handler must never abort the connection. This layer is installed
//! as the outermost middleware of the router: it turns any panic into a generic
//! `500 Internal Server Error` JSON response, logs it at error level and bumps a
//! process-wide counter operators can export.

use std::any::Any;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use tower_http::catch_panic::CatchPanicLayer;

/// Process-wide count of panics recovered by this layer.
static HTTP_PANICS: AtomicU64 = AtomicU64::new(0);

/// Number of request-path panics recovered since the process started.
pub fn panic_count() -> u64 {
    HTTP_PANICS.load(Ordering::Relaxed)
}

fn panic_message(panic: &(dyn Any + Send)) -> &str {
    if let Some(message) = panic.downcast_ref::<&str>() {
        message
    } else if let Some(message) = panic.downcast_ref::<String>() {
        message.as_str()
    } else {
        "non-string panic payload"
    }
}

fn handle_panic(panic: Box<dyn Any + Send + 'static>) -> Response {
    HTTP_PANICS.fetch_add(1, Ordering::Relaxed);
    tracing::error!(
        panic = panic_message(panic.as_ref()),
        "HTTP handler panicked; returning 500"
    );
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "status": "error",
            "message": "Internal server error",
        })),
    )
        .into_response()
}

/// Outermost layer: a panicking handler becomes a generic 500 response.
pub fn panic_guard_layer() -> CatchPanicLayer<fn(Box<dyn Any + Send + 'static>) -> Response> {
    CatchPanicLayer::custom(handle_panic as fn(Box<dyn Any + Send + 'static>) -> Response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use axum::routing::get;
    use axum::Router;
    use tower::ServiceExt;

    #[tokio::test]
    async fn panicking_route_returns_generic_500_and_increments_counter() {
        async fn boom() -> &'static str {
            panic!("handler failure")
        }
        let app = Router::new()
            .route("/boom", get(boom))
            .layer(panic_guard_layer());

        let before = panic_count();
        let response = app
            .oneshot(Request::get("/boom").body(Body::empty()).unwrap())
            .await
            .expect("a panic must become a response");

        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(panic_count() > before, "the panic counter must increase");

        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["status"], "error");
        assert_eq!(payload["message"], "Internal server error");
    }

    #[tokio::test]
    async fn healthy_route_passes_through_without_counting() {
        let app = Router::new()
            .route("/ok", get(|| async { "ok" }))
            .layer(panic_guard_layer());

        let before = panic_count();
        let response = app
            .oneshot(Request::get("/ok").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(panic_count(), before);
    }
}
