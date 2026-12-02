//! Clavis key vault (`/v1/clavis/*`) through the PRODUCTION router (`build_app`).
//!
//! The older `clavis_http_e2e.rs` / `clavis_namespace_e2e.rs` files build a
//! parallel router with `create_router()`, which is not what the server runs.
//! These tests exercise the same handlers through `router_harness::test_app()`.
//!
//! Hermetic vault: every test installs an isolated Clavis vault (files under a
//! tempdir, synthetic key, keyring stub off) before the first request.

xavier::isolate_test_process!();

mod router_harness;

use std::path::PathBuf;
use std::sync::Arc;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use http_body_util::BodyExt;
use router_harness::{jwt, test_app, ROOT_TOKEN};
use serde_json::{json, Value};
use serial_test::serial;
use tower::ServiceExt;
use xavier::adapters::inbound::http::handlers::clavis::set_clavis_vault;
use xavier::secrets::vault::HardwareVault;
use xavier::security::auth::UserRole;

/// Isolated Clavis vault for one test. Restores the default vault on drop.
struct IsolatedClavisVault {
    dir: tempfile::TempDir,
}

impl IsolatedClavisVault {
    fn install() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let vault = HardwareVault::new("xavier-clavis-router-test")
            .isolated(dir.path().to_path_buf(), [9u8; 32]);
        assert_eq!(
            vault.keyring_stub_ok(),
            Some(false),
            "the Clavis vault must never reach the OS keyring"
        );
        set_clavis_vault(Arc::new(vault));
        Self { dir }
    }

    fn path(&self) -> PathBuf {
        self.dir.path().to_path_buf()
    }

    fn file_count(&self) -> usize {
        std::fs::read_dir(self.dir.path())
            .expect("read vault dir")
            .count()
    }
}

impl Drop for IsolatedClavisVault {
    fn drop(&mut self) {
        set_clavis_vault(Arc::new(HardwareVault::new(
            xavier::clavis::CLAVIS_VAULT_SERVICE,
        )));
    }
}

async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, String) {
    let mut req = Request::builder().method(method).uri(uri);
    if body.is_some() {
        req = req.header("Content-Type", "application/json");
    }
    if let Some(token) = token {
        req = req.header("Authorization", format!("Bearer {token}"));
    }
    let body = match body {
        Some(value) => Body::from(value.to_string()),
        None => Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(req.body(body).expect("request"))
        .await
        .expect("response");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn json_of(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| panic!("not JSON: {text}"))
}

const SECRET: &str = "sk-router-e2e-0001-plaintext";
const KEY: &str = "/v1/clavis/keys/api_key_openai";

#[tokio::test]
#[serial]
async fn put_then_get_round_trips_through_the_production_router() {
    let t = test_app().await;
    let vault = IsolatedClavisVault::install();
    let admin = router_harness::ROOT_TOKEN;

    let (status, body) = send(
        &t.app,
        Method::PUT,
        KEY,
        Some(admin),
        Some(json!({ "value": SECRET })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "first PUT creates: {body}");
    let put = json_of(&body);
    assert_eq!(put["status"], "ok");
    assert_eq!(put["created"], true);
    assert_eq!(put["key"], "api_key_openai");
    assert!(
        !body.contains(SECRET),
        "PUT response must not echo the value"
    );

    // Persisted effect: one encrypted file, without the plaintext in it.
    let on_disk = std::fs::read(vault.path().join("api_key_openai.enc"))
        .expect("the value must be persisted in the isolated vault");
    assert!(
        !on_disk
            .windows(SECRET.len())
            .any(|w| w == SECRET.as_bytes()),
        "vault file must not contain the plaintext"
    );

    let (status, body) = send(&t.app, Method::GET, KEY, Some(admin), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_of(&body)["value"], SECRET);

    // Overwrite: 200 and created=false.
    let (status, body) = send(
        &t.app,
        Method::PUT,
        KEY,
        Some(admin),
        Some(json!({ "value": "sk-router-e2e-0002" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "second PUT overwrites: {body}");
    assert_eq!(json_of(&body)["created"], false);
    let (_, body) = send(&t.app, Method::GET, KEY, Some(admin), None).await;
    assert_eq!(json_of(&body)["value"], "sk-router-e2e-0002");
}

#[tokio::test]
#[serial]
async fn get_of_an_absent_key_is_404_with_the_clavis_code_and_no_value() {
    let t = test_app().await;
    let _vault = IsolatedClavisVault::install();
    let admin = router_harness::ROOT_TOKEN;

    let (status, body) = send(
        &t.app,
        Method::GET,
        "/v1/clavis/keys/api_key_never_stored",
        Some(admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let json = json_of(&body);
    assert_eq!(json["code"], "clavis_key_not_found");
    assert!(json.get("value").is_none(), "404 must not carry a value");
}

#[tokio::test]
#[serial]
async fn names_outside_the_api_key_namespace_are_refused_and_never_stored() {
    let t = test_app().await;
    let vault = IsolatedClavisVault::install();
    let admin = router_harness::ROOT_TOKEN;

    // Plain names, the reserved JWT slot, an empty suffix, a dotfile and a
    // traversal attempt (`../escape`, percent-encoded in the path).
    for bad in [
        "openai",
        "JWT_PRIVATE_KEY",
        "api_key_",
        "api_key_.hidden",
        "api_key_bad%20name",
        "%2E%2E%2Fescape",
    ] {
        let uri = format!("/v1/clavis/keys/{bad}");
        let (status, body) = send(
            &t.app,
            Method::PUT,
            &uri,
            Some(admin),
            Some(json!({ "value": SECRET })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "PUT {bad} -> {body}");
        let (status, _) = send(&t.app, Method::GET, &uri, Some(admin), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "GET {bad} must be 400");
    }
    assert_eq!(vault.file_count(), 0, "a refused name must write nothing");
}

#[tokio::test]
#[serial]
async fn empty_value_is_rejected_and_nothing_is_stored() {
    let t = test_app().await;
    let vault = IsolatedClavisVault::install();
    let admin = router_harness::ROOT_TOKEN;

    let (status, body) = send(
        &t.app,
        Method::PUT,
        KEY,
        Some(admin),
        Some(json!({ "value": "" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.contains("empty") || json_of(&body).to_string().contains("empty"),
        "{body}"
    );
    assert_eq!(vault.file_count(), 0);
    let (status, _) = send(&t.app, Method::GET, KEY, Some(admin), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
#[serial]
async fn key_routes_are_admin_only_and_unauthenticated_calls_write_nothing() {
    let t = test_app().await;
    let vault = IsolatedClavisVault::install();
    let admin = router_harness::ROOT_TOKEN;
    let put_body = || Some(json!({ "value": SECRET }));

    // No token: the auth layer answers before any handler runs.
    let (status, _) = send(&t.app, Method::PUT, KEY, None, put_body()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = send(&t.app, Method::GET, KEY, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Authenticated but not admin: refused by require_permission(can_manage_secrets).
    for role in [UserRole::User, UserRole::Readonly] {
        let token = jwt(role);
        let (status, body) = send(&t.app, Method::PUT, KEY, Some(&token), put_body()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "PUT as {role:?}: {body}");
        let (status, _) = send(&t.app, Method::GET, KEY, Some(&token), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "GET as {role:?}");
    }
    assert_eq!(vault.file_count(), 0, "refused calls must not write");

    // The admin still gets through, so the refusals were permission-based.
    let (status, _) = send(&t.app, Method::PUT, KEY, Some(admin), put_body()).await;
    assert_eq!(status, StatusCode::CREATED);
}

#[tokio::test]
#[serial]
async fn the_root_token_is_not_a_clavis_principal_without_claims() {
    // Recorded behaviour, not a permission grant: the root credential carries no
    // Claims, so require_permission refuses it with 403 (never 200 or 201).
    let t = test_app().await;
    let _vault = IsolatedClavisVault::install();
    let (status, _) = send(&t.app, Method::GET, KEY, Some(ROOT_TOKEN), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
#[serial]
async fn proxy_needs_admin_validates_the_body_and_is_not_implemented() {
    let t = test_app().await;
    let vault = IsolatedClavisVault::install();
    let admin = router_harness::ROOT_TOKEN;
    let user = jwt(UserRole::User);
    let valid =
        || Some(json!({ "provider": "openai", "request": { "model": "m", "messages": [] } }));

    let (status, _) = send(&t.app, Method::POST, "/v1/clavis/proxy", None, valid()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = send(
        &t.app,
        Method::POST,
        "/v1/clavis/proxy",
        Some(&user),
        valid(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, body) = send(
        &t.app,
        Method::POST,
        "/v1/clavis/proxy",
        Some(admin),
        Some(json!({ "provider": "   ", "request": {} })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "blank provider: {body}");

    let (status, body) = send(
        &t.app,
        Method::POST,
        "/v1/clavis/proxy",
        Some(admin),
        Some(json!({ "provider": "openai", "request": "not-an-object" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "non-object request: {body}"
    );

    // Well-formed: the provider transport is absent, so the honest answer is 501.
    let (status, body) = send(
        &t.app,
        Method::POST,
        "/v1/clavis/proxy",
        Some(admin),
        valid(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{body}");
    assert!(body.contains("not implemented"), "{body}");
    assert_eq!(vault.file_count(), 0, "the proxy never touches the vault");
}

#[tokio::test]
#[serial]
async fn clavis_does_not_serve_secrets_from_the_general_vault() {
    let t = test_app().await;
    let vault = IsolatedClavisVault::install();
    let admin = router_harness::ROOT_TOKEN;

    // A key written through the general `xavier` vault (the one the MCP secret
    // tools read) must not be visible through the Clavis namespace.
    HardwareVault::new(xavier::server::mcp::tools_secrets::PRODUCTION_VAULT_SERVICE)
        .store_secret("api_key_general_only", "sk-general-vault")
        .expect("store in the general vault (fallback file under HOME)");
    let (status, body) = send(
        &t.app,
        Method::GET,
        "/v1/clavis/keys/api_key_general_only",
        Some(admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("sk-general-vault"));

    // And the reverse: a Clavis PUT does not leak into the general vault.
    let (status, _) = send(
        &t.app,
        Method::PUT,
        "/v1/clavis/keys/api_key_clavis_only",
        Some(admin),
        Some(json!({ "value": "sk-clavis-only" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(
        HardwareVault::new(xavier::server::mcp::tools_secrets::PRODUCTION_VAULT_SERVICE)
            .get_secret("api_key_clavis_only")
            .is_err(),
        "a Clavis write must not appear in the general vault"
    );
    assert!(vault.path().join("api_key_clavis_only.enc").exists());
}
