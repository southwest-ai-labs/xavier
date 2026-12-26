//! Shared handling of daemon HTTP responses for CLI commands.
//!
//! A non-2xx answer or an unparseable body is an error carrying the real HTTP
//! status and server body; `main` prints it to stderr and exits non-zero. It never
//! substitutes a fabricated JSON value for what the server actually said.

use crate::cli::config::{auth_failed_message, is_auth_failure};
use anyhow::{anyhow, Result};
use reqwest::StatusCode;

/// Longest server body echoed back to the user.
const MAX_BODY_CHARS: usize = 2000;

/// Human-readable failure for a non-2xx daemon response. Each status class
/// gets its own explanation so a missing route (404) never reads like a
/// daemon crash (5xx).
pub fn http_failure_message(what: &str, status: StatusCode, body: &str) -> String {
    let code = status.as_u16();
    let reason = if is_auth_failure(status) {
        auth_failed_message(code)
    } else if code == 404 {
        "endpoint not found (HTTP 404): the running Xavier daemon does not serve this \
route; it may be older than this CLI. Restart or upgrade the daemon"
            .to_string()
    } else if status.is_server_error() {
        format!("Xavier daemon error (HTTP {code}): the server failed to handle the request")
    } else {
        format!("request rejected (HTTP {code})")
    };
    let body = body.trim();
    let body = if body.is_empty() {
        "<empty body>".to_string()
    } else if body.chars().count() > MAX_BODY_CHARS {
        format!(
            "{}… (truncated)",
            body.chars().take(MAX_BODY_CHARS).collect::<String>()
        )
    } else {
        body.to_string()
    };
    format!("{what} failed: {reason}\nserver response: {body}")
}

/// Read a daemon response as JSON, failing on any non-2xx status or a body
/// that is not JSON. The error carries the status and the real body; `main`
/// prints it once to stderr and exits non-zero.
pub async fn json_or_fail(response: reqwest::Response, what: &str) -> Result<serde_json::Value> {
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|e| anyhow!("{what} failed: could not read response body (HTTP {status}): {e}"))?;
    if !status.is_success() {
        return Err(anyhow!(http_failure_message(what, status, &text)));
    }
    serde_json::from_str(&text).map_err(|e| {
        anyhow!(
            "{what} failed: HTTP {} but the body is not JSON ({e})\nserver response: {}",
            status.as_u16(),
            text.chars().take(MAX_BODY_CHARS).collect::<String>()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::StatusCode as AxumStatus, routing::get, Router};

    #[test]
    fn not_found_and_server_error_messages_differ() {
        let nf = http_failure_message("index status", StatusCode::NOT_FOUND, "no route");
        let se = http_failure_message("index status", StatusCode::INTERNAL_SERVER_ERROR, "boom");
        assert!(nf.contains("HTTP 404") && nf.contains("endpoint not found"));
        assert!(se.contains("HTTP 500") && se.contains("daemon error"));
        assert!(nf.contains("server response: no route"));
        assert!(se.contains("server response: boom"));
        assert_ne!(
            nf.lines().next(),
            se.lines().next(),
            "404 and 500 must not share a diagnosis"
        );
    }

    #[test]
    fn auth_and_empty_body_are_reported() {
        let msg = http_failure_message("x", StatusCode::UNAUTHORIZED, "  ");
        assert!(msg.contains("AUTH_FAILED (HTTP 401)"));
        assert!(msg.contains("<empty body>"));
    }

    async fn serve(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn json_or_fail_never_fabricates_a_body() {
        let base = serve(
            Router::new()
                .route(
                    "/nf",
                    get(|| async { (AxumStatus::NOT_FOUND, "missing route") }),
                )
                .route(
                    "/se",
                    get(|| async { (AxumStatus::INTERNAL_SERVER_ERROR, "db locked") }),
                )
                .route("/html", get(|| async { "<html>not json</html>" }))
                .route(
                    "/ok",
                    get(|| async { axum::Json(serde_json::json!({"total_files": 7})) }),
                ),
        )
        .await;
        let client = reqwest::Client::new();
        let get = |p: &str| client.get(format!("{base}{p}")).send();

        let nf = json_or_fail(get("/nf").await.unwrap(), "t")
            .await
            .unwrap_err()
            .to_string();
        let se = json_or_fail(get("/se").await.unwrap(), "t")
            .await
            .unwrap_err()
            .to_string();
        assert!(
            nf.contains("HTTP 404") && nf.contains("missing route"),
            "{nf}"
        );
        assert!(se.contains("HTTP 500") && se.contains("db locked"), "{se}");
        assert_ne!(nf, se);

        let html = json_or_fail(get("/html").await.unwrap(), "t")
            .await
            .unwrap_err()
            .to_string();
        assert!(html.contains("not JSON"), "{html}");

        let ok = json_or_fail(get("/ok").await.unwrap(), "t").await.unwrap();
        assert_eq!(ok["total_files"], 7);
    }
}
