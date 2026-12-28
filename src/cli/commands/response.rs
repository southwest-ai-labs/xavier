//! Shared handling of daemon HTTP responses for CLI commands.
//!
//! A non-2xx answer or an unparseable body is an error carrying the real HTTP
//! status and server body; `main` prints it to stderr and exits non-zero. It never
//! substitutes a fabricated JSON value for what the server actually said.

use crate::cli::config::{auth_failed_message, is_auth_failure};
use anyhow::{anyhow, Result};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use std::time::Instant;

/// Uniform JSON output envelope emitted on stdout when global `--json` / `--agent` is active.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JsonEnvelope<T = serde_json::Value> {
    pub status: String,
    pub command: String,
    pub duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonErrorBody>,
}

/// Structured error payload inside a [`JsonEnvelope`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JsonErrorBody {
    pub code: String,
    pub message: String,
    pub exit_code: i32,
}

impl<T: Serialize> JsonEnvelope<T> {
    /// Build a success envelope for `command`.
    pub fn ok(command: impl Into<String>, duration_ms: u64, data: T) -> Self {
        Self {
            status: "ok".to_string(),
            command: command.into(),
            duration_ms,
            data: Some(data),
            error: None,
        }
    }
}

impl JsonEnvelope<serde_json::Value> {
    /// Build an error envelope for `command`.
    pub fn err(
        command: impl Into<String>,
        duration_ms: u64,
        code: impl Into<String>,
        message: impl Into<String>,
        exit_code: i32,
    ) -> Self {
        Self {
            status: "error".to_string(),
            command: command.into(),
            duration_ms,
            data: None,
            error: Some(JsonErrorBody {
                code: code.into(),
                message: message.into(),
                exit_code,
            }),
        }
    }
}

/// Elapsed duration in milliseconds clamped to `u64`.
pub fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Map a CLI error to a machine-readable error code and standard exit code
/// matching `docs/CLI.md` (`1` op failure, `2` usage/config, `3` auth, `4` unreachable, `5` unsupported).
pub fn classify_cli_error(err: &anyhow::Error) -> (&'static str, i32) {
    let msg = err.to_string();
    let lower = msg.to_ascii_lowercase();
    if msg.contains("AUTH_FAILED")
        || msg.contains("HTTP 401")
        || msg.contains("HTTP 403")
        || lower.contains("unauthorized")
        || lower.contains("forbidden")
        || lower.contains("xavier_token")
    {
        ("AUTH_FAILED", 3)
    } else if msg.contains("CONNECTION_REFUSED")
        || lower.contains("connection refused")
        || lower.contains("connection failed")
        || lower.contains("failed to reach xavier server")
        || lower.contains("timed out")
        || lower.contains("dns error")
        || lower.contains("error sending request")
    {
        ("CONNECTION_FAILED", 4)
    } else if lower.contains("invalid argument")
        || lower.contains("invalid xavier configuration")
        || lower.contains("xavier_data_dir looks like")
    {
        ("INVALID_ARGUMENT", 2)
    } else if lower.contains("not available in this version")
        || lower.contains("not supported on this version")
    {
        ("UNSUPPORTED", 5)
    } else {
        ("COMMAND_FAILED", 1)
    }
}

/// Serialize a success [`JsonEnvelope`] as a single JSON line.
pub fn format_ok_envelope(
    command: &str,
    duration_ms: u64,
    data: serde_json::Value,
) -> Result<String> {
    let envelope = JsonEnvelope::ok(command, duration_ms, data);
    Ok(serde_json::to_string(&envelope)?)
}

/// Serialize an error [`JsonEnvelope`] as a single JSON line.
pub fn format_err_envelope(
    command: &str,
    duration_ms: u64,
    code: &str,
    message: &str,
    exit_code: i32,
) -> String {
    let envelope = JsonEnvelope::err(command, duration_ms, code, message, exit_code);
    serde_json::to_string(&envelope).unwrap_or_else(|_| {
        format!(
            r#"{{"status":"error","command":"{}","duration_ms":{},"error":{{"code":"{}","message":"serialization failed","exit_code":{}}}}}"#,
            command, duration_ms, code, exit_code
        )
    })
}

/// Print a success [`JsonEnvelope`] to stdout.
pub fn print_ok_envelope(command: &str, started: Instant, data: serde_json::Value) -> Result<()> {
    println!(
        "{}",
        format_ok_envelope(command, elapsed_ms(started), data)?
    );
    Ok(())
}

/// Print an error [`JsonEnvelope`] to stdout.
pub fn print_err_envelope(
    command: &str,
    started: Instant,
    code: &str,
    message: &str,
    exit_code: i32,
) {
    println!(
        "{}",
        format_err_envelope(command, elapsed_ms(started), code, message, exit_code)
    );
}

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

    #[test]
    fn json_envelope_ok_and_error_serialize_expected_fields() {
        let ok_str =
            format_ok_envelope("search", 12, serde_json::json!({"count": 1, "results": []}))
                .expect("ok envelope should serialize");
        let ok: serde_json::Value = serde_json::from_str(&ok_str).expect("valid JSON");
        assert_eq!(ok["status"], "ok");
        assert_eq!(ok["command"], "search");
        assert_eq!(ok["duration_ms"], 12);
        assert_eq!(ok["data"]["count"], 1);
        assert!(ok.get("error").is_none());

        let err_str = format_err_envelope("stats", 5, "AUTH_FAILED", "token rejected", 3);
        let err: serde_json::Value = serde_json::from_str(&err_str).expect("valid JSON");
        assert_eq!(err["status"], "error");
        assert_eq!(err["command"], "stats");
        assert_eq!(err["duration_ms"], 5);
        assert!(err.get("data").is_none());
        assert_eq!(err["error"]["code"], "AUTH_FAILED");
        assert_eq!(err["error"]["message"], "token rejected");
        assert_eq!(err["error"]["exit_code"], 3);
    }

    #[test]
    fn classify_cli_error_maps_standard_exit_codes() {
        assert_eq!(
            classify_cli_error(&anyhow!("AUTH_FAILED (HTTP 401): bad token")),
            ("AUTH_FAILED", 3)
        );
        assert_eq!(
            classify_cli_error(&anyhow!("CONNECTION_REFUSED: dial tcp failed")),
            ("CONNECTION_FAILED", 4)
        );
        assert_eq!(
            classify_cli_error(&anyhow!("Invalid argument 'path': cannot be empty")),
            ("INVALID_ARGUMENT", 2)
        );
        assert_eq!(
            classify_cli_error(&anyhow!(
                "adopt without --dry-run is not available in this version"
            )),
            ("UNSUPPORTED", 5)
        );
        assert_eq!(
            classify_cli_error(&anyhow!("unexpected database error")),
            ("COMMAND_FAILED", 1)
        );
    }
}
