//! Registration gate and one-time invitation codes (#4144).
//!
//! Policy for `POST /auth/register`:
//! * the first account (empty user table) may always be created without an
//!   invitation, so a fresh node is never locked out of its own setup;
//! * afterwards, public self-registration is closed by default (fail
//!   closed): a new account requires either
//!   `XAVIER_AUTH_ALLOW_REGISTRATION=true` (`1`/`yes` also work) or a valid
//!   one-time invitation code sent as `invite_code`;
//! * an invitation is spent atomically at account-creation time, so the
//!   same code can never register a second account.
//!
//! Only the SHA-256 hex digest of an invitation code is persisted (see
//! `AuthDb::insert_registration_invite`); codes are 256 bits of OS CSPRNG
//! entropy, so a fast hash is safe here (unlike passwords).

use crate::auth2::db::AuthDb;
use anyhow::Result;
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

/// Env var that opens public self-registration after the first account.
/// Exact string literal on purpose: `scripts/check-env-vars.py` scans for it.
pub const ALLOW_REGISTRATION_ENV: &str = "XAVIER_AUTH_ALLOW_REGISTRATION";

/// Parses an `ALLOW_REGISTRATION_ENV` value. Fail closed: only `true`, `1`
/// or `yes` (case-insensitive, surrounding whitespace ignored) open
/// registration; unset, empty or anything else keeps it closed.
pub fn open_registration_allowed_from(value: Option<&str>) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()) {
        Some(v) => matches!(v.as_str(), "true" | "1" | "yes"),
        None => false,
    }
}

/// Whether public self-registration is currently open (see module docs).
/// A non-UTF-8 value fails closed instead of panicking.
pub fn open_registration_allowed() -> bool {
    match std::env::var(ALLOW_REGISTRATION_ENV) {
        Ok(value) => open_registration_allowed_from(Some(&value)),
        Err(_) => false,
    }
}

/// The registration gate, without the invite lookup itself: the first
/// account is always allowed, an open registry always allows, and anything
/// else depends on a valid (peeked or just-consumed) invitation.
pub fn registration_permitted(
    existing_user_count: i64,
    open_registration: bool,
    invite_valid: bool,
) -> bool {
    existing_user_count <= 0 || open_registration || invite_valid
}

/// SHA-256 hex digest of an invitation code (trimmed), as stored in
/// `registration_invites.code_hash`.
pub fn hash_invite_code(code: &str) -> String {
    crate::crypto::hex_encode(Sha256::digest(code.trim().as_bytes()))
}

/// Mints a new one-time invitation for `db` and returns the plaintext code
/// (64 hex chars = 256 bits from the OS CSPRNG). The plaintext is shown to
/// the operator exactly once; only its digest is stored. There is
/// deliberately no HTTP endpoint that mints invites: handing one out is an
/// operator action (local DB access), not a public one.
pub fn issue_registration_invite(db: &AuthDb) -> Result<String> {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let code = crate::crypto::hex_encode(bytes);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    db.insert_registration_invite(&hash_invite_code(&code), now)?;
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_registration_parsing_is_fail_closed() {
        for open in ["true", "True", "TRUE", "1", "yes", "YES", "  true  "] {
            assert!(
                open_registration_allowed_from(Some(open)),
                "{open:?} should open registration"
            );
        }
        for closed in ["false", "0", "no", "", "  ", "enabled", "tru", "2"] {
            assert!(
                !open_registration_allowed_from(Some(closed)),
                "{closed:?} must fail closed"
            );
        }
        assert!(!open_registration_allowed_from(None));
    }

    #[test]
    fn gate_matrix_first_account_open_or_invite() {
        // First account: always allowed, no invite needed.
        assert!(registration_permitted(0, false, false));
        // Later accounts: closed by default...
        assert!(!registration_permitted(1, false, false));
        assert!(!registration_permitted(7, false, false));
        // ...unless registration is open...
        assert!(registration_permitted(1, true, false));
        // ...or a valid invite is presented.
        assert!(registration_permitted(1, false, true));
    }

    #[test]
    fn invite_code_is_hashed_not_stored_in_plaintext() {
        let dir = tempfile::tempdir().unwrap();
        let db = AuthDb::new(&dir.path().join("auth.db")).unwrap();
        let code = issue_registration_invite(&db).unwrap();
        assert_eq!(code.len(), 64);
        assert_ne!(code, hash_invite_code(&code));
        assert!(db
            .has_unused_registration_invite(&hash_invite_code(&code))
            .unwrap());
        // Surrounding whitespace in the submitted code does not break it.
        let padded = format!("  {code}  ");
        assert!(db
            .has_unused_registration_invite(&hash_invite_code(&padded))
            .unwrap());
        // A different code is not valid.
        assert!(!db
            .has_unused_registration_invite(&hash_invite_code("nope"))
            .unwrap());
    }

    // ── HTTP-level gate tests through the real auth router ────────────────
    use crate::auth2::{auth_routes, HasAuthDb};
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use std::sync::Arc;
    use tower::ServiceExt;

    const PASSWORD: &str = "ContrasenaLarga2026!";

    /// Serializes tests that mutate `XAVIER_AUTH_ALLOW_REGISTRATION`.
    /// Async mutex on purpose: the guard is held across awaits.
    static ENV_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[derive(Clone)]
    struct TestState(Arc<parking_lot::Mutex<AuthDb>>);

    impl HasAuthDb for TestState {
        fn auth_db(&self) -> Option<Arc<parking_lot::Mutex<AuthDb>>> {
            Some(self.0.clone())
        }
    }

    fn setup() -> (
        tempfile::TempDir,
        Arc<parking_lot::Mutex<AuthDb>>,
        axum::Router,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let db = AuthDb::new(&dir.path().join("auth.db")).unwrap();
        let shared = Arc::new(parking_lot::Mutex::new(db));
        let app = auth_routes::<TestState>("/unused").with_state(TestState(shared.clone()));
        (dir, shared, app)
    }

    async fn send(
        app: &axum::Router,
        method: Method,
        uri: &str,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, serde_json::Value) {
        let mut req = Request::builder().method(method).uri(uri);
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let body = body.map(|v| v.to_string()).unwrap_or_default();
        let resp = app
            .clone()
            .oneshot(req.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
        )
    }

    async fn post_register(
        app: &axum::Router,
        email: &str,
        invite_code: Option<&str>,
    ) -> (StatusCode, serde_json::Value) {
        let mut body = serde_json::json!({
            "email": email,
            "name": "Gate Test",
            "password": PASSWORD,
        });
        if let Some(code) = invite_code {
            body["invite_code"] = serde_json::Value::String(code.to_string());
        }
        send(app, Method::POST, "/register", Some(body)).await
    }

    #[tokio::test]
    async fn first_account_free_then_invite_required_and_single_use() {
        let _serial = ENV_SERIAL.lock().await;
        std::env::remove_var(ALLOW_REGISTRATION_ENV);
        let (_dir, shared, app) = setup();

        // Existence endpoint: minimal boolean only, never a user count.
        let (status, body) = send(&app, Method::GET, "/check-users", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["has_users"], false);
        assert!(body.get("count").is_none(), "count leaked: {body}");

        // 1) First account: no invitation needed.
        let (status, body) = post_register(&app, "ana@example.com", None).await;
        assert_eq!(status, StatusCode::OK, "first account: {body}");

        // 2) Second account by default (no open registration, no invite): 403.
        let (status, body) = post_register(&app, "bruno@example.com", None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "second account: {body}");
        assert_eq!(body["error"], "registration_closed");

        // A bogus invitation is worth nothing.
        let (status, body) = post_register(&app, "bruno@example.com", Some("deadbeef")).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "bogus invite: {body}");
        assert_eq!(body["error"], "registration_closed");

        // 3) A valid one-time invitation admits the second account...
        let invite = {
            let db = shared.lock();
            issue_registration_invite(&db).unwrap()
        };
        let (status, body) = post_register(&app, "bruno@example.com", Some(&invite)).await;
        assert_eq!(status, StatusCode::OK, "invited account: {body}");

        // ...but reusing the same invitation fails.
        let (status, body) = post_register(&app, "carla@example.com", Some(&invite)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "reused invite: {body}");
        assert_eq!(body["error"], "registration_closed");

        let (status, body) = send(&app, Method::GET, "/check-users", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["has_users"], true);
        assert!(body.get("count").is_none(), "count leaked: {body}");
    }

    #[tokio::test]
    async fn open_registration_env_allows_later_accounts_until_unset() {
        let _serial = ENV_SERIAL.lock().await;
        let (_dir, _shared, app) = setup();

        std::env::set_var(ALLOW_REGISTRATION_ENV, "true");
        let (status, body) = post_register(&app, "ana@example.com", None).await;
        assert_eq!(status, StatusCode::OK, "first account: {body}");
        let (status, body) = post_register(&app, "bruno@example.com", None).await;
        assert_eq!(status, StatusCode::OK, "open registration: {body}");

        // Unsetting fails closed again on the very next request.
        std::env::remove_var(ALLOW_REGISTRATION_ENV);
        let (status, body) = post_register(&app, "carla@example.com", None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "closed again: {body}");
        assert_eq!(body["error"], "registration_closed");
    }

    /// Two registrations racing for the empty-DB "first account" slot:
    /// exactly one wins. The loser re-checks the gate under the final lock
    /// (after its out-of-lock hashing) and gets 403 instead of slipping in.
    #[tokio::test]
    async fn concurrent_first_registrations_exactly_one_wins() {
        let _serial = ENV_SERIAL.lock().await;
        std::env::remove_var(ALLOW_REGISTRATION_ENV);
        let (_dir, _shared, app) = setup();

        let first = tokio::spawn({
            let app = app.clone();
            async move { post_register(&app, "ana@example.com", None).await }
        });
        let second = tokio::spawn({
            let app = app.clone();
            async move { post_register(&app, "bruno@example.com", None).await }
        });
        let mut statuses = vec![first.await.unwrap().0, second.await.unwrap().0];
        statuses.sort_by_key(|s| s.as_u16());
        assert_eq!(
            statuses,
            vec![StatusCode::OK, StatusCode::FORBIDDEN],
            "exactly one racing first account may be created"
        );
    }
}
