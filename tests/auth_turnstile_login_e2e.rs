//! E2E tests for the Turnstile CAPTCHA gate on `POST /auth/login`, through the production
//! router (`router_harness::test_app` -> `build_app`). The siteverify endpoint is a local
//! TcpListener stub reached through `XAVIER_TURNSTILE_VERIFY_URL`; nothing leaves the machine.
//!
//! Env vars are process-wide, so every test here is `#[serial]`.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use router_harness::{test_app, RestoreEnv, TestApp};
use serde_json::{json, Value};
use serial_test::serial;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;

mod router_harness;

xavier::isolate_test_process!();

const SECRET: &str = "turnstile-test-secret";
const EMAIL: &str = "operator@turnstile.test";
const PASSWORD: &str = "correct-horse-battery";

/// Local siteverify stub: answers `{"success": <verdict>}` and records every request body.
struct Siteverify {
    url: String,
    bodies: Arc<Mutex<Vec<Value>>>,
}

impl Siteverify {
    fn hits(&self) -> usize {
        self.bodies.lock().unwrap().len()
    }

    fn last_body(&self) -> Value {
        self.bodies
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("stub was called")
    }
}

/// Reads one HTTP/1.1 request (headers + Content-Length body) so the stub never resets the
/// connection while reqwest is still writing.
async fn read_request_body(sock: &mut tokio::net::TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        let mut chunk = [0u8; 1024];
        let n = sock.read(&mut chunk).await.expect("read request");
        if n == 0 {
            return Vec::new();
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]).to_ascii_lowercase();
    let content_length = headers
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while buf.len() < header_end + content_length {
        let mut chunk = [0u8; 1024];
        let n = sock.read(&mut chunk).await.expect("read body");
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    buf[header_end..].to_vec()
}

async fn spawn_siteverify(success: bool) -> Siteverify {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind stub");
    let addr = listener.local_addr().expect("stub addr");
    let bodies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = bodies.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let raw = read_request_body(&mut sock).await;
            let parsed: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
            recorded.lock().unwrap().push(parsed);
            let payload = json!({ "success": success }).to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                payload.len(),
                payload
            );
            let _ = sock.write_all(response.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });
    Siteverify {
        url: format!("http://{addr}/siteverify"),
        bodies,
    }
}

/// A URL whose port refuses connections (bound, then released).
async fn refused_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    format!("http://{addr}/siteverify")
}

async fn post_json(app: &axum::Router, uri: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header("Content-Type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    let res = app.clone().oneshot(req).await.expect("response");
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 64 * 1024)
        .await
        .expect("body");
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

async fn register(t: &TestApp) {
    let (status, body) = post_json(
        &t.app,
        "/auth/register",
        json!({ "email": EMAIL, "password": PASSWORD, "name": "Turnstile Operator" }),
    )
    .await;
    assert!(
        status.is_success(),
        "register must succeed before login tests: {status} {body}"
    );
}

fn login_body(token: Option<&str>, password: &str) -> Value {
    let mut body = json!({ "email": EMAIL, "password": password });
    if let Some(token) = token {
        body["turnstile_token"] = json!(token);
    }
    body
}

#[tokio::test]
#[serial]
async fn login_without_turnstile_token_is_forbidden_when_secret_is_set() {
    let stub = spawn_siteverify(true).await;
    let _env = RestoreEnv::set_str(&[
        ("XAVIER_TURNSTILE_SECRET", SECRET),
        ("XAVIER_TURNSTILE_VERIFY_URL", stub.url.as_str()),
    ]);
    let t = test_app().await;
    register(&t).await;

    // Correct credentials, no token: the gate must reject before the password is checked.
    let (status, body) = post_json(&t.app, "/auth/login", login_body(None, PASSWORD)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");
    assert_eq!(body["error"], "captcha_failed");
    assert!(body.get("access_token").is_none());
    assert_eq!(stub.hits(), 0, "no token means no siteverify call");

    // A blank token is treated as missing.
    let (status, _) = post_json(&t.app, "/auth/login", login_body(Some("   "), PASSWORD)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(stub.hits(), 0);
}

#[tokio::test]
#[serial]
async fn login_with_turnstile_verdict_false_is_forbidden() {
    let stub = spawn_siteverify(false).await;
    let _env = RestoreEnv::set_str(&[
        ("XAVIER_TURNSTILE_SECRET", SECRET),
        ("XAVIER_TURNSTILE_VERIFY_URL", stub.url.as_str()),
    ]);
    let t = test_app().await;
    register(&t).await;

    let (status, body) = post_json(
        &t.app,
        "/auth/login",
        login_body(Some("forged-token"), PASSWORD),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");
    assert_eq!(body["error"], "captcha_failed");
    assert!(body.get("access_token").is_none());

    // The stub really received the configured secret and the submitted token.
    assert_eq!(stub.hits(), 1);
    assert_eq!(stub.last_body()["secret"], SECRET);
    assert_eq!(stub.last_body()["response"], "forged-token");
}

#[tokio::test]
#[serial]
async fn login_with_turnstile_verdict_true_and_valid_credentials_succeeds() {
    let stub = spawn_siteverify(true).await;
    let _env = RestoreEnv::set_str(&[
        ("XAVIER_TURNSTILE_SECRET", SECRET),
        ("XAVIER_TURNSTILE_VERIFY_URL", stub.url.as_str()),
    ]);
    let t = test_app().await;
    register(&t).await;

    let (status, body) = post_json(
        &t.app,
        "/auth/login",
        login_body(Some("good-token"), PASSWORD),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert!(
        body["access_token"].as_str().is_some_and(|t| !t.is_empty()),
        "login must return an access token: {body}"
    );
    assert_eq!(body["user"]["email"], EMAIL);
    assert_eq!(stub.hits(), 1);
    assert_eq!(stub.last_body()["response"], "good-token");

    // The CAPTCHA passes but the password is still checked.
    let (status, body) = post_json(
        &t.app,
        "/auth/login",
        login_body(Some("good-token"), "wrong-password-1"),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
    assert_eq!(body["error"], "invalid_credentials");
}

#[tokio::test]
#[serial]
async fn login_fails_closed_when_siteverify_is_unreachable() {
    let url = refused_url().await;
    let _env = RestoreEnv::set_str(&[
        ("XAVIER_TURNSTILE_SECRET", SECRET),
        ("XAVIER_TURNSTILE_VERIFY_URL", url.as_str()),
    ]);
    let t = test_app().await;
    register(&t).await;

    let (status, body) = post_json(
        &t.app,
        "/auth/login",
        login_body(Some("any-token"), PASSWORD),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");
    assert_eq!(body["error"], "captcha_failed");
    assert!(body.get("access_token").is_none());
}

#[tokio::test]
#[serial]
async fn login_is_unchanged_when_turnstile_secret_is_unset() {
    let _env = RestoreEnv::clear(&["XAVIER_TURNSTILE_SECRET", "XAVIER_TURNSTILE_VERIFY_URL"]);
    let t = test_app().await;
    register(&t).await;

    let (status, body) = post_json(&t.app, "/auth/login", login_body(None, PASSWORD)).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert!(body["access_token"].as_str().is_some_and(|t| !t.is_empty()));
}
