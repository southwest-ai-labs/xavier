//! Account auth (`/auth/*`: register, login, TOTP 2FA, refresh, logout,
//! recovery, OAuth entry points) and the encryption-at-rest recovery routes
//! (`/auth/recovery/*`) through the PRODUCTION router (`build_app`).
//!
//! Hermetic: `isolate_test_process!` puts the process on a dead D-Bus, so the
//! auth keyring falls back to encrypted files under the harness HOME tempdir.
//! The account database lives under the harness state dir (`XAVIER_DATA_DIR`).

xavier::isolate_test_process!();

mod router_harness;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use http_body_util::BodyExt;
use router_harness::{test_app, RestoreEnv, TestApp};
use serde_json::{json, Value};
use tower::ServiceExt;

const PASSWORD: &str = "ContrasenaLarga2026!";
const NEW_PASSWORD: &str = "NuevaContrasena2026!";

/// `AuthDb::new` does not create parent directories, and the harness state dir
/// is `XAVIER_DATA_DIR`, so the auth database directory is created here.
fn prepare_account_db() {
    let root = std::env::var("XAVIER_DATA_DIR").expect("harness sets XAVIER_DATA_DIR");
    std::fs::create_dir_all(std::path::Path::new(&root).join(".xavier")).expect("auth dir");
}

/// The auth limiters are process-wide; keep them out of the way of the flows.
fn relaxed_rate_limits() -> RestoreEnv {
    RestoreEnv::set_str(&[("XAVIER_AUTH_RATE_LIMIT", "10000")])
}

async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if body.is_some() {
        req = req.header("Content-Type", "application/json");
    }
    if let Some(token) = token {
        req = req.header("Authorization", format!("Bearer {token}"));
    }
    let body = match body {
        Some(v) => Body::from(v.to_string()),
        None => Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(req.body(body).expect("request"))
        .await
        .expect("response");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

async fn register(t: &TestApp, email: &str) -> Value {
    let (status, body) = send(
        &t.app,
        Method::POST,
        "/auth/register",
        None,
        Some(json!({ "email": email, "name": "Router Test", "password": PASSWORD })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "register {email}: {body}");
    body
}

async fn login(
    t: &TestApp,
    email: &str,
    password: &str,
    totp: Option<&str>,
) -> (StatusCode, Value) {
    send(
        &t.app,
        Method::POST,
        "/auth/login",
        None,
        Some(json!({ "email": email, "password": password, "totp_code": totp })),
    )
    .await
}

async fn login_token(t: &TestApp, email: &str) -> String {
    let (status, body) = login(t, email, PASSWORD, None).await;
    assert_eq!(status, StatusCode::OK, "login {email}: {body}");
    body["access_token"]
        .as_str()
        .expect("access_token")
        .to_string()
}

/// Enrolls 2FA for `email` through the HTTP flow and returns the secret and
/// backup codes. Leaves 2FA enabled.
async fn enable_2fa(t: &TestApp, email: &str) -> (String, Vec<String>) {
    let token = login_token(t, email).await;
    let (status, body) = send(&t.app, Method::POST, "/auth/2fa/setup", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "2fa setup: {body}");
    let secret = body["secret"].as_str().expect("secret").to_string();
    let backup: Vec<String> = body["backup_codes"]
        .as_array()
        .expect("backup_codes")
        .iter()
        .map(|c| c.as_str().expect("code").to_string())
        .collect();
    let code = current_code(&secret, email);
    let (status, body) = send(
        &t.app,
        Method::POST,
        "/auth/2fa/verify",
        Some(&token),
        Some(json!({ "code": code })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "2fa verify: {body}");
    assert_eq!(body["status"], "2fa_enabled");
    (secret, backup)
}

fn current_code(secret: &str, email: &str) -> String {
    xavier::auth2::build_totp(secret, email)
        .expect("valid base32 TOTP secret")
        .generate_current()
        .to_string()
}

/// A code that is guaranteed to differ from the current one.
fn wrong_code(secret: &str, email: &str) -> String {
    let good = current_code(secret, email);
    if good == "000000" {
        "000001".to_string()
    } else {
        "000000".to_string()
    }
}

#[tokio::test]
async fn register_check_users_and_login_through_the_production_router() {
    let _rate = relaxed_rate_limits();
    let t = test_app().await;
    prepare_account_db();

    let (status, body) = send(&t.app, Method::GET, "/auth/check-users", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["has_users"], false);
    assert!(body.get("count").is_none());

    let created = register(&t, "ana@example.com").await;
    assert!(!created["seed_phrase"]
        .as_str()
        .unwrap_or_default()
        .is_empty());
    assert_eq!(created["user"]["email"], "ana@example.com");
    assert!(
        !created.to_string().contains(PASSWORD),
        "no password in the response"
    );

    let (status, body) = send(&t.app, Method::GET, "/auth/check-users", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["has_users"], true);
    assert!(body.get("count").is_none());

    // Emails are normalised: the same address in capitals is the same account.
    let (status, body) = send(
        &t.app,
        Method::POST,
        "/auth/register",
        None,
        Some(json!({ "email": "ANA@example.com", "name": "Again", "password": PASSWORD })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "email_taken");

    let (status, body) = send(
        &t.app,
        Method::POST,
        "/auth/register",
        None,
        Some(json!({ "email": "no-es-correo", "name": "X", "password": PASSWORD })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid_email");

    let (status, body) = login(&t, "ana@example.com", "clave-equivocada-2026", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "invalid_credentials");
    let (unknown_status, unknown_body) = login(&t, "nadie@example.com", PASSWORD, None).await;
    assert_eq!(unknown_status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        unknown_body, body,
        "unknown email and wrong password look the same"
    );

    let (status, body) = login(&t, "ana@example.com", PASSWORD, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body["access_token"].as_str().unwrap_or_default().is_empty());
    assert!(!body["refresh_token"]
        .as_str()
        .unwrap_or_default()
        .is_empty());
    assert_eq!(body["requires_2fa"], false);
}

#[tokio::test]
async fn totp_enrollment_and_verification_gate_the_login() {
    let _rate = relaxed_rate_limits();
    let t = test_app().await;
    prepare_account_db();
    let email = "ben@example.com";
    register(&t, email).await;
    let token = login_token(&t, email).await;

    // Protected enrollment routes refuse anonymous calls.
    let (status, _) = send(&t.app, Method::POST, "/auth/2fa/setup", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = send(
        &t.app,
        Method::POST,
        "/auth/2fa/verify",
        None,
        Some(json!({"code": "123456"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = send(&t.app, Method::POST, "/auth/2fa/setup", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let secret = body["secret"].as_str().expect("secret").to_string();
    assert!(
        xavier::auth2::build_totp(&secret, email).is_ok(),
        "the enrolled secret is a valid TOTP secret"
    );
    assert_eq!(body["backup_codes"].as_array().map(Vec::len), Some(10));
    assert!(!body["qr_code"].as_str().unwrap_or_default().is_empty());

    // Enrollment does not gate login until a code has been verified.
    let (status, body) = login(&t, email, PASSWORD, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["requires_2fa"], false);

    let wrong = wrong_code(&secret, email);
    let (status, body) = send(
        &t.app,
        Method::POST,
        "/auth/2fa/verify",
        Some(&token),
        Some(json!({ "code": wrong })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "a wrong code must not enable 2FA: {body}"
    );

    let code = current_code(&secret, email);
    let (status, body) = send(
        &t.app,
        Method::POST,
        "/auth/2fa/verify",
        Some(&token),
        Some(json!({ "code": code })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "2fa_enabled");

    let (status, body) = login(&t, email, PASSWORD, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "mfa_required");

    let (status, body) = login(&t, email, PASSWORD, Some(&wrong_code(&secret, email))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "mfa_invalid");

    let (status, body) = login(&t, email, PASSWORD, Some(&current_code(&secret, email))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["requires_2fa"], true);
}

#[tokio::test]
async fn a_backup_code_passes_the_login_once() {
    let _rate = relaxed_rate_limits();
    let t = test_app().await;
    prepare_account_db();
    let email = "carla@example.com";
    register(&t, email).await;
    let (_secret, backup) = enable_2fa(&t, email).await;

    let (status, body) = login(&t, email, PASSWORD, Some(&backup[0])).await;
    assert_eq!(status, StatusCode::OK, "first backup code: {body}");

    let (status, body) = login(&t, email, PASSWORD, Some(&backup[0])).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "a spent backup code is refused"
    );
    assert_eq!(body["error"], "mfa_invalid");

    let (status, _) = login(&t, email, PASSWORD, Some(&backup[1])).await;
    assert_eq!(status, StatusCode::OK, "the other codes stay valid");
}

#[tokio::test]
async fn refresh_and_logout_revoke_the_refresh_token() {
    let _rate = relaxed_rate_limits();
    let t = test_app().await;
    prepare_account_db();
    let email = "dani@example.com";
    register(&t, email).await;

    let (_, body) = login(&t, email, PASSWORD, None).await;
    let refresh = body["refresh_token"].as_str().expect("refresh").to_string();

    let (status, body) = send(
        &t.app,
        Method::POST,
        "/auth/logout",
        None,
        Some(json!({ "refresh_token": refresh })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "logout: {body}");

    let (status, _) = send(
        &t.app,
        Method::POST,
        "/auth/refresh",
        None,
        Some(json!({ "refresh_token": refresh })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a logged-out refresh token is dead"
    );

    let (_, body) = login(&t, email, PASSWORD, None).await;
    let fresh = body["refresh_token"].as_str().expect("refresh").to_string();
    let (status, body) = send(
        &t.app,
        Method::POST,
        "/auth/refresh",
        None,
        Some(json!({ "refresh_token": fresh })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "refresh: {body}");
    assert!(!body["access_token"].as_str().unwrap_or_default().is_empty());

    let (status, _) = send(
        &t.app,
        Method::POST,
        "/auth/refresh",
        None,
        Some(json!({ "refresh_token": "not-a-real-token" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn seed_phrase_recovery_resets_the_password_and_turns_2fa_off() {
    let _rate = relaxed_rate_limits();
    let t = test_app().await;
    prepare_account_db();
    let email = "eva@example.com";
    let created = register(&t, email).await;
    let seed = created["seed_phrase"].as_str().expect("seed").to_string();
    enable_2fa(&t, email).await;

    let (status, body) = send(
        &t.app,
        Method::POST,
        "/auth/recovery",
        None,
        Some(json!({ "email": email, "seed_phrase": "palabra incorrecta", "new_password": NEW_PASSWORD })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "wrong seed: {body}");

    let (status, body) = send(
        &t.app,
        Method::POST,
        "/auth/recovery",
        None,
        Some(json!({ "email": email, "seed_phrase": seed, "new_password": NEW_PASSWORD })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "recovery_completed");

    let (status, _) = login(&t, email, PASSWORD, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "the old password is gone");

    let (status, body) = login(&t, email, NEW_PASSWORD, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["requires_2fa"], false, "recovery disables 2FA");
}

#[tokio::test]
async fn oauth_entry_points_fail_closed_without_provider_configuration() {
    let _rate = relaxed_rate_limits();
    let _oauth = RestoreEnv::clear(&[
        "XAVIER_OAUTH_GOOGLE_CLIENT_ID",
        "XAVIER_OAUTH_GOOGLE_CLIENT_SECRET",
        "XAVIER_OAUTH_GITHUB_CLIENT_ID",
        "XAVIER_OAUTH_GITHUB_CLIENT_SECRET",
    ]);
    let t = test_app().await;
    prepare_account_db();

    let (status, body) = send(&t.app, Method::GET, "/auth/oauth/nope", None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "unknown provider: {body}");

    let (status, body) = send(&t.app, Method::GET, "/auth/oauth/google", None, None).await;
    assert_eq!(
        status,
        StatusCode::NOT_IMPLEMENTED,
        "unconfigured provider: {body}"
    );
    assert_eq!(body["error"], "proveedor no configurado");

    let (status, body) = send(
        &t.app,
        Method::GET,
        "/auth/oauth/google/callback?code=forged&state=forged",
        None,
        None,
    )
    .await;
    assert!(
        status.is_client_error() || status.is_server_error(),
        "a forged callback must never succeed: {status} {body}"
    );
    assert!(body.get("access_token").is_none());

    let (status, _) = send(
        &t.app,
        Method::POST,
        "/auth/oauth/link",
        None,
        Some(json!({ "provider": "google", "code": "forged", "state": "forged" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "linking needs an open session"
    );
}

#[tokio::test]
async fn protected_account_routes_refuse_anonymous_calls() {
    let _rate = relaxed_rate_limits();
    let t = test_app().await;
    prepare_account_db();
    for (method, uri) in [
        (Method::GET, "/auth/status"),
        (Method::POST, "/auth/2fa/setup"),
        (Method::POST, "/auth/2fa/verify"),
        (Method::POST, "/auth/oauth/link"),
    ] {
        let (status, _) = send(&t.app, method.clone(), uri, None, None).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{method} {uri} must require a session"
        );
    }
}

#[tokio::test]
async fn encryption_recovery_routes_require_a_session() {
    let t = test_app().await;
    for uri in [
        "/auth/recovery/seed/show",
        "/auth/recovery/seed/verify",
        "/auth/recovery/backup-codes",
        "/auth/recovery/reset",
        "/auth/recovery/master-key",
    ] {
        let (status, _) = send(&t.app, Method::POST, uri, None, Some(json!({}))).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "POST {uri} without a token"
        );
    }
}

#[tokio::test]
async fn master_key_export_is_refused_as_not_implemented_for_an_admin() {
    // The route is reachable and honest: export/import is not built, so it says so.
    let t = test_app().await;
    let admin = router_harness::ROOT_TOKEN;
    let (status, body) = send(
        &t.app,
        Method::POST,
        "/auth/recovery/master-key",
        Some(admin),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{body}");
    assert!(body["message"]
        .as_str()
        .unwrap_or_default()
        .contains("not yet implemented"));
}
