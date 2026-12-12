//! Authentication and authorization module.
//!
//! Provides JWT-based authentication, password hashing/verification,
//! refresh token rotation, and RBAC middleware for securing API endpoints.
//! Includes database-backed session and user stores.

pub mod db;
pub mod google_oauth;
pub mod jwt;
pub mod login_code;
pub mod middleware;
pub mod oauth;
pub mod password;
pub mod refresh;
pub mod registration;

pub use google_oauth::*;

use axum::{
    extract::{Request, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use qrcode::render::unicode; // usar unicode QR para evitar dependencia render svg
use qrcode::QrCode;
use serde::{Deserialize, Serialize};
use sha2::Digest; // trait for the refresh-token hasher below (fully-qualified sha2::Sha256)
use std::time::{SystemTime, UNIX_EPOCH};
use totp_rs::{Algorithm as TOTPAlgorithm, Builder, Secret, Totp};
// use crate::cli::server::CliState;
use crate::auth2::db::{AuditLog, AuthDb, User};
use crate::auth2::jwt::JwtManager;
use crate::auth2::password::{hash_password, verify_password_async};
use crate::auth2::refresh::RefreshTokenManager;
use crate::auth2::registration::{
    hash_invite_code, open_registration_allowed, registration_permitted,
};
use crate::security::recovery::RecoverySystem;
use anyhow::Result;

/// `HardwareVault` service name backing the auth2 JWT keypair + DB master key
/// (`auth2::db::AuthDb::get_or_create_master_key`, `auth2::jwt::JwtManager`).
/// Defaults to the historical hardcoded `"xavier-auth"` — unchanged for normal
/// operation — but can be overridden so an isolated test/dev instance (e.g. a
/// disposable e2e run on an alternate port/data dir) never reads from or writes
/// to the machine's real `xavier-auth` keyring/`~/.xavier/secrets` entries,
/// which are NOT scoped by `XAVIER_STATE_DIR`/`XAVIER_DATA_DIR`.
pub(crate) fn auth_vault_service_name() -> String {
    std::env::var("XAVIER_AUTH_VAULT_SERVICE").unwrap_or_else(|_| "xavier-auth".to_string())
}

#[derive(Deserialize)]
pub struct RegisterRequest {
    pub email: String,
    pub password: String,
    pub name: String,
    /// One-time invitation code (#4144). Only needed for accounts after the
    /// first one, and only when `XAVIER_AUTH_ALLOW_REGISTRATION` is not
    /// `true`. Absent/empty means "no invitation presented".
    #[serde(default)]
    pub invite_code: Option<String>,
}

#[derive(Deserialize)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
    pub totp_code: Option<String>,
    /// Cloudflare Turnstile token. Required only when `XAVIER_TURNSTILE_SECRET` is set.
    pub turnstile_token: Option<String>,
}

/// Default Cloudflare siteverify endpoint; override with `XAVIER_TURNSTILE_VERIFY_URL`.
const TURNSTILE_DEFAULT_VERIFY_URL: &str =
    "https://challenges.cloudflare.com/turnstile/v0/siteverify";

/// Upper bound for one siteverify call. The shared client allows 300 s, too long for a login.
const TURNSTILE_VERIFY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Deserialize)]
struct TurnstileSiteverifyResponse {
    success: bool,
}

/// CAPTCHA gate for `POST /auth/login`. Returns `true` when the login may proceed.
///
/// `XAVIER_TURNSTILE_SECRET` unset: gate disabled, behaviour unchanged.
/// Set: a token is required and must pass siteverify. A missing token, a `success: false`
/// verdict, a network or parse error, or an empty secret all return `false` (fail closed).
async fn turnstile_allows_login(token: Option<&str>) -> bool {
    let secret = match std::env::var("XAVIER_TURNSTILE_SECRET") {
        Ok(secret) => secret,
        Err(std::env::VarError::NotPresent) => return true,
        Err(_) => {
            tracing::error!("XAVIER_TURNSTILE_SECRET is not valid unicode; failing closed");
            return false;
        }
    };
    if secret.trim().is_empty() {
        tracing::error!("XAVIER_TURNSTILE_SECRET is set but empty; failing closed");
        return false;
    }
    let Some(token) = token.map(str::trim).filter(|t| !t.is_empty()) else {
        return false;
    };
    let url = std::env::var("XAVIER_TURNSTILE_VERIFY_URL")
        .ok()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| TURNSTILE_DEFAULT_VERIFY_URL.to_string());

    let response = match crate::utils::http::DEFAULT_HTTP_CLIENT
        .post(&url)
        .timeout(TURNSTILE_VERIFY_TIMEOUT)
        .json(&serde_json::json!({ "secret": secret, "response": token }))
        .send()
        .await
    {
        Ok(response) => response,
        Err(e) => {
            tracing::warn!(error = %e, "turnstile siteverify unreachable; failing closed");
            return false;
        }
    };
    match response.json::<TurnstileSiteverifyResponse>().await {
        Ok(verdict) => verdict.success,
        Err(e) => {
            tracing::warn!(error = %e, "turnstile siteverify returned an unreadable body; failing closed");
            false
        }
    }
}

#[derive(Serialize)]
pub struct AuthResponse {
    pub access_token: String,
    pub refresh_token: String,
}

#[derive(Deserialize)]
pub struct RefreshRequest {
    pub refresh_token: String,
}

#[derive(Deserialize)]
pub struct TwoFactorSetupRequest {} // Empty body, user_id from JWT claims

#[derive(Serialize)]
pub struct TwoFactorSetupResponse {
    pub qr_code: String,
    pub secret: String,
    pub backup_codes: Vec<String>,
}

#[derive(Deserialize)]
pub struct TwoFactorVerifyRequest {
    pub code: String,
}

#[derive(Deserialize)]
pub struct RecoveryRequest {
    pub email: String,
    pub seed_phrase: String,
    pub new_password: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct UserResponse {
    pub id: String,
    pub email: String,
    pub name: String,
    pub role: String,
    pub totp_enabled: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<User> for UserResponse {
    fn from(user: User) -> Self {
        UserResponse {
            id: user.id,
            email: user.email,
            name: user.name,
            role: user.role,
            totp_enabled: user.totp_enabled,
            created_at: user.created_at,
            updated_at: user.updated_at,
        }
    }
}

#[derive(Serialize)]
pub struct RegisterResponse {
    pub user: UserResponse,
    pub seed_phrase: String,
}

#[derive(Serialize)]
pub struct LoginResponse {
    pub access_token: String,
    pub refresh_token: String,
    pub user: UserResponse,
    pub requires_2fa: bool,
}

pub trait HasAuthDb {
    fn auth_db(&self) -> Option<std::sync::Arc<parking_lot::Mutex<crate::auth2::db::AuthDb>>>;
}

pub fn auth_routes<S>(base_path: &str) -> Router<S>
where
    S: HasAuthDb + Clone + Send + Sync + 'static,
{
    use crate::auth2::middleware::auth_middleware;
    use axum::middleware::from_fn;
    use tower::ServiceBuilder;

    // Protected routes (require JWT via middleware)
    let protected = Router::new()
        .route("/2fa/setup", post(setup_2fa_handler::<S>))
        .route("/2fa/verify", post(verify_2fa_handler::<S>))
        // Vincular un proveedor a la cuenta AUTENTICADA (requiere sesion abierta).
        .route("/oauth/link", post(oauth_link_handler::<S>))
        .route("/status", get(status_handler));
    let protected = protected.layer(ServiceBuilder::new().layer(from_fn(auth_middleware)));

    // Public + protected merged
    Router::new()
        .route("/register", post(register_handler::<S>))
        .route("/login", post(login_handler::<S>))
        .route("/exchange", post(exchange_handler::<S>))
        .route("/refresh", post(refresh_handler::<S>))
        .route("/logout", post(logout_handler::<S>))
        .route("/check-users", get(check_users_handler::<S>))
        .route("/recovery", post(recovery_handler::<S>))
        // OAuth: inicio del flujo y callback. Se montan bajo /auth (igual que register/login).
        .route("/oauth/{provider}", get(oauth_start_handler))
        .route(
            "/oauth/{provider}/callback",
            get(oauth_callback_handler::<S>),
        )
        .merge(protected)
        .layer(axum::Extension(std::sync::Arc::new(base_path.to_string())))
}

/// Valida un alta antes de tocar la base de datos.
///
/// `/auth/register` es publico: sin validacion acepta cualquier cadena como correo o contrasena, y
/// basta un cliente roto (o malintencionado) para llenar el servicio de cuentas basura. Se valida
/// aqui, antes de crear nada, y se responde 400 con el motivo en vez de un error opaco.
///
/// `pub` a proposito: la CLI (`xavier users create`) reutiliza esta misma funcion en vez de
/// duplicar la politica de validacion.
pub fn validate_registration(
    email: &str,
    password: &str,
    name: &str,
) -> Result<(), (&'static str, String)> {
    let email = email.trim();
    if email.len() < 6 || email.len() > 254 {
        return Err((
            "invalid_email",
            "el correo debe tener entre 6 y 254 caracteres".to_string(),
        ));
    }
    let partes: Vec<&str> = email.split('@').collect();
    if partes.len() != 2 || partes[0].is_empty() || partes[1].is_empty() {
        return Err((
            "invalid_email",
            "el correo debe tener la forma usuario@dominio".to_string(),
        ));
    }
    let dominio = partes[1];
    if !dominio.contains('.') || dominio.starts_with('.') || dominio.ends_with('.') {
        return Err((
            "invalid_email",
            "el dominio del correo no es valido".to_string(),
        ));
    }
    if email.chars().any(|c| c.is_whitespace()) {
        return Err((
            "invalid_email",
            "el correo no puede tener espacios".to_string(),
        ));
    }
    if password.chars().count() < 12 {
        return Err((
            "weak_password",
            "la contrasena debe tener al menos 12 caracteres".to_string(),
        ));
    }
    if password.chars().count() > 200 {
        return Err((
            "weak_password",
            "la contrasena es demasiado larga (maximo 200)".to_string(),
        ));
    }
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 120 {
        return Err((
            "invalid_name",
            "el nombre debe tener entre 1 y 120 caracteres".to_string(),
        ));
    }
    Ok(())
}

/// Cuenta nueva ya lista para persistir, junto con la frase de recuperacion en claro
/// (se muestra al llamante UNA sola vez; nunca se guarda sin hashear).
#[derive(Debug)]
pub struct NewAccount {
    pub user: User,
    pub seed_phrase: String,
}

/// Construye una cuenta local nueva: valida politica de alta, hashea la contrasena con
/// Argon2id y genera + hashea la semilla de recuperacion BIP39 de 24 palabras en espanol —
/// exactamente la misma logica que usaba `register_handler` inline.
///
/// No toca la base de datos: el llamante decide el chequeo de unicidad de correo y hace
/// `AuthDb::create_user`. Compartida por `POST /auth/register` y `xavier users create` para
/// que ambos caminos produzcan cuentas identicas (mismo hashing, misma politica).
pub fn new_account(
    email: &str,
    password: &str,
    name: &str,
    role: &str,
) -> Result<NewAccount, (&'static str, String)> {
    validate_registration(email, password, name)?;

    // El correo se normaliza (sin espacios y en minusculas): si no, "Ana@x.com" y "ana@x.com"
    // conviven como dos cuentas distintas.
    let email = email.trim().to_ascii_lowercase();

    let password_hash = hash_password(password).map_err(|_| {
        (
            "hash_error",
            "no se pudo procesar la contrasena".to_string(),
        )
    })?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    // Semilla de recuperacion (24 palabras en espanol)
    let seed_phrase_str = bip39::Mnemonic::generate_in(bip39::Language::Spanish, 24)
        .map(|m| m.to_string())
        .map_err(|_| {
            (
                "recovery_error",
                "no se pudo generar la recuperacion".to_string(),
            )
        })?;

    // Recovery seed stored as salted Argon2id hash (never the raw phrase).
    let seed_hash = RecoverySystem::hash_seed_phrase(&seed_phrase_str);

    let user = User {
        id: ulid::Ulid::new().to_string(),
        email,
        password_hash,
        name: name.trim().to_string(),
        role: role.to_string(),
        totp_secret: None,
        totp_enabled: false,
        recovery_seed_hash: Some(seed_hash),
        backup_codes: None,
        created_at: now,
        updated_at: now,
    };

    Ok(NewAccount {
        user,
        seed_phrase: seed_phrase_str,
    })
}

/// Async twin of [`new_account`] for HTTP handlers: the whole computation —
/// Argon2id password hash plus Argon2id recovery-seed hash — runs in
/// `tokio::task::spawn_blocking`, so it neither stalls the runtime thread
/// nor keeps any caller-held lock busy (#4144). The synchronous
/// [`new_account`] stays for the CLI, which has no runtime to protect.
pub async fn new_account_async(
    email: String,
    password: String,
    name: String,
    role: String,
) -> std::result::Result<NewAccount, (&'static str, String)> {
    tokio::task::spawn_blocking(move || new_account(&email, &password, &name, &role))
        .await
        .map_err(|_| {
            (
                "hash_error",
                "no se pudo procesar la contrasena".to_string(),
            )
        })?
}

async fn register_handler<S>(
    State(state): State<S>,
    axum::Extension(base_path): axum::Extension<std::sync::Arc<String>>,
    Json(payload): Json<RegisterRequest>,
) -> axum::response::Response
where
    S: HasAuthDb + Clone + Send + Sync + 'static,
{
    if let Err((codigo, motivo)) =
        validate_registration(&payload.email, &payload.password, &payload.name)
    {
        return json_err(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": codigo, "message": motivo }),
        );
    }
    // El correo se normaliza (sin espacios y en minusculas): si no, "Ana@x.com" y "ana@x.com"
    // conviven como dos cuentas distintas.
    let email = payload.email.trim().to_ascii_lowercase();

    let invite_code = payload
        .invite_code
        .as_deref()
        .map(str::trim)
        .filter(|code| !code.is_empty())
        .map(str::to_string);
    let open_registration = open_registration_allowed();
    let registration_closed = || {
        json_err(
            StatusCode::FORBIDDEN,
            serde_json::json!({
                "error": "registration_closed",
                "message": "el registro esta cerrado; se requiere una invitacion valida o XAVIER_AUTH_ALLOW_REGISTRATION=true",
            }),
        )
    };

    let auth_db_lock = match state.auth_db() {
        Some(db) => db,
        None => {
            let path = format!("{}/.xavier/auth.db", base_path);
            match AuthDb::new(std::path::Path::new(&path)) {
                Ok(db) => std::sync::Arc::new(parking_lot::Mutex::new(db)),
                Err(_) => {
                    return json_err(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        serde_json::json!({ "error": "auth db no disponible" }),
                    )
                }
            }
        }
    };
    // Fase 1 (lock breve): unicidad de correo y gate de registro (#4144).
    // La invitacion aqui solo se mira (peek), no se gasta: el consumo es
    // atomico en la fase 3. El guard muere al salir del bloque, ANTES del
    // hashing Argon2 de la fase 2.
    {
        let auth_db = auth_db_lock.lock();

        // Correo ya registrado
        match auth_db.get_user_by_email(&email) {
            Ok(Some(_)) => {
                return json_err(
                    StatusCode::CONFLICT,
                    serde_json::json!({
                        "error": "email_taken",
                        "message": "ese correo ya tiene cuenta; inicia sesion",
                    }),
                )
            }
            Ok(None) => {}
            Err(_) => {
                return json_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({ "error": "auth db error" }),
                )
            }
        }

        let existing_count = match auth_db.count_users() {
            Ok(count) => count,
            Err(_) => {
                return json_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({ "error": "auth db error" }),
                )
            }
        };
        if existing_count > 0 && !open_registration {
            let invite_valid = match &invite_code {
                Some(code) => {
                    match auth_db.has_unused_registration_invite(&hash_invite_code(code)) {
                        Ok(valid) => valid,
                        Err(_) => {
                            return json_err(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                serde_json::json!({ "error": "auth db error" }),
                            )
                        }
                    }
                }
                None => false,
            };
            if !registration_permitted(existing_count, open_registration, invite_valid) {
                return registration_closed();
            }
        }
    }

    // Fase 2 (sin lock): Argon2id de contrasena y de semilla en spawn_blocking.
    let account = match new_account_async(
        payload.email.clone(),
        payload.password.clone(),
        payload.name.clone(),
        "user".to_string(),
    )
    .await
    {
        Ok(a) => a,
        Err((codigo, motivo)) => {
            return json_err(
                StatusCode::BAD_REQUEST,
                serde_json::json!({ "error": codigo, "message": motivo }),
            )
        }
    };
    let user = account.user;
    let seed_phrase_str = account.seed_phrase;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    // Fase 3 (lock breve, autoritativa): se re-verifica correo y gate ya con
    // el hash hecho. Dos altas simultaneas que pasaron la fase 1 como
    // "primera cuenta" no pueden colarse las dos: la que pierde ve el
    // conteo actualizado y sale 403. La invitacion se gasta aqui, a
    // proposito justo antes de crear la cuenta y bajo el mismo lock; el
    // UPDATE condicional de consume_registration_invite es ademas atomico
    // en SQLite frente a instancias AuthDb separadas.
    let auth_db = auth_db_lock.lock();
    match auth_db.get_user_by_email(&email) {
        Ok(Some(_)) => {
            return json_err(
                StatusCode::CONFLICT,
                serde_json::json!({
                    "error": "email_taken",
                    "message": "ese correo ya tiene cuenta; inicia sesion",
                }),
            )
        }
        Ok(None) => {}
        Err(_) => {
            return json_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "auth db error" }),
            )
        }
    }
    let existing_count = match auth_db.count_users() {
        Ok(count) => count,
        Err(_) => {
            return json_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "auth db error" }),
            )
        }
    };
    if existing_count > 0 && !open_registration {
        let consumed = match &invite_code {
            Some(code) => match auth_db.consume_registration_invite(&hash_invite_code(code), now) {
                Ok(consumed) => consumed,
                Err(_) => {
                    return json_err(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        serde_json::json!({ "error": "auth db error" }),
                    )
                }
            },
            None => false,
        };
        if !registration_permitted(existing_count, open_registration, consumed) {
            return registration_closed();
        }
    }

    if auth_db.create_user(&user).is_err() {
        return json_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({ "error": "no se pudo crear la cuenta" }),
        );
    }

    auth_db
        .log_audit(&AuditLog {
            id: ulid::Ulid::new().to_string(),
            user_id: Some(user.id.clone()),
            action: "register".to_string(),
            ip_address: None,
            details: None,
            created_at: now,
        })
        .ok();

    Json(RegisterResponse {
        seed_phrase: seed_phrase_str,
        user: UserResponse::from(user),
    })
    .into_response()
}

#[cfg(test)]
mod register_validation_tests {
    use super::validate_registration;

    const OK_PASS: &str = "ContrasenaLarga2026!";

    #[test]
    fn acepta_un_alta_valida() {
        assert!(validate_registration("ana@ejemplo.com", OK_PASS, "Ana").is_ok());
    }

    #[test]
    fn rechaza_correos_mal_formados() {
        for malo in [
            "",
            "ana",
            "ana@",
            "@ejemplo.com",
            "ana@ejemplo",
            "a b@ejemplo.com",
            "ana@@x.com",
        ] {
            assert!(
                validate_registration(malo, OK_PASS, "Ana").is_err(),
                "deberia rechazar {malo:?}"
            );
        }
    }

    #[test]
    fn rechaza_contrasenas_cortas() {
        let err = validate_registration("ana@ejemplo.com", "corta1", "Ana").unwrap_err();
        assert_eq!(err.0, "weak_password");
        // 12 caracteres exactos ya valen
        assert!(validate_registration("ana@ejemplo.com", "docecaracter", "Ana").is_ok());
    }

    #[test]
    fn rechaza_nombres_vacios_o_larguisimos() {
        assert!(validate_registration("ana@ejemplo.com", OK_PASS, "   ").is_err());
        let largo = "x".repeat(121);
        assert!(validate_registration("ana@ejemplo.com", OK_PASS, &largo).is_err());
    }

    #[test]
    fn acepta_correos_con_subdominio_y_mas() {
        assert!(validate_registration("a.b+tag@sub.ejemplo.co", OK_PASS, "A B").is_ok());
    }
}

async fn login_handler<S>(
    State(state): State<S>,
    axum::Extension(base_path): axum::Extension<std::sync::Arc<String>>,
    Json(payload): Json<LoginRequest>,
) -> axum::response::Response
where
    S: HasAuthDb + Clone + Send + Sync + 'static,
{
    // CAPTCHA runs before the credential check and before the DB lock is taken, so a bot
    // without a valid token never reaches password verification.
    if !turnstile_allows_login(payload.turnstile_token.as_deref()).await {
        return json_err(
            StatusCode::FORBIDDEN,
            serde_json::json!({
                "error": "captcha_failed",
                "message": "CAPTCHA verification failed. Security challenge invalid."
            }),
        );
    }

    let auth_db_lock = match state.auth_db() {
        Some(db) => db,
        None => match AuthDb::new(std::path::Path::new(&format!(
            "{}/.xavier/auth.db",
            base_path
        ))) {
            Ok(db) => std::sync::Arc::new(parking_lot::Mutex::new(db)),
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
    };
    // Fase 1 (lock breve): leer la cuenta y soltar el lock ANTES de verificar
    // la contrasena. Argon2id es trabajo CPU de decenas de ms; retener el
    // lock de la DB durante la verificacion bloqueaba al resto del trafico
    // auth (#4144).
    let user = {
        let auth_db = auth_db_lock.lock();
        match auth_db.get_user_by_email(&payload.email) {
            Ok(Some(u)) => u,
            Ok(None) => {
                return json_err(
                    StatusCode::UNAUTHORIZED,
                    serde_json::json!({ "error": "invalid_credentials" }),
                )
            }
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    };

    // Fase 2 (sin lock): verificacion Argon2id en spawn_blocking.
    match verify_password_async(payload.password.clone(), user.password_hash.clone()).await {
        Ok(true) => {}
        Ok(false) => {
            return json_err(
                StatusCode::UNAUTHORIZED,
                serde_json::json!({ "error": "invalid_credentials" }),
            )
        }
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }

    // TOTP check if enabled (shared with /auth/2fa/verify and the CLI: see `verify_totp_code`).
    // Still sin lock de DB: verificar un codigo de respaldo tambien es Argon2id
    // (`consume_backup_code`, puro), asi que el JSON restante se calcula aqui y
    // solo se persiste en la fase 3 (#4144).
    let requires_2fa = user.totp_enabled;
    let mut remaining_backup_codes: Option<String> = None;
    if user.totp_enabled {
        let code = match payload.totp_code.as_deref() {
            Some(c) if !c.trim().is_empty() => c.to_string(),
            _ => {
                // Password was correct but no TOTP/backup code was sent yet. A bare 401 here is
                // indistinguishable from "wrong password" on the client (see authClient.ts /
                // AuthProvider.tsx), so this tells it explicitly to re-submit with a code.
                return json_err(
                    StatusCode::UNAUTHORIZED,
                    serde_json::json!({
                        "error": "mfa_required",
                        "message": "se requiere el codigo 2FA"
                    }),
                );
            }
        };
        let mut ok = false;
        if let Some(ref secret) = user.totp_secret {
            ok = match verify_totp_code(secret, &user.email, &code) {
                Ok(v) => v,
                Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            };
        }
        if !ok {
            // Not a valid live TOTP code — try a one-shot backup code instead (`consume_backup_code`,
            // shared with the CLI). This is the only way to sign in via /auth/login without the
            // authenticator device; the matched code is removed from the stored set on success.
            if let Some(ref backup_codes_json) = user.backup_codes {
                if let Some(remaining) = consume_backup_code(backup_codes_json, &code) {
                    remaining_backup_codes = Some(remaining);
                    ok = true;
                }
            }
        }
        if !ok {
            return json_err(
                StatusCode::UNAUTHORIZED,
                serde_json::json!({ "error": "mfa_invalid", "message": "codigo 2FA invalido" }),
            );
        }
    }

    let jwt_manager = match JwtManager::new() {
        Ok(m) => m,
        Err(e) => {
            tracing::error!(error = %e, "login_handler: JwtManager::new() failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let access_token = match jwt_manager.create_token(&user.id, &user.email, &user.role) {
        Ok(t) => t,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };

    // Fase 3 (lock breve): persistir el codigo de respaldo consumido, emitir
    // el refresh token y auditar. Todo el trabajo Argon2 ya quedo atras.
    let auth_db = auth_db_lock.lock();
    if let Some(ref remaining) = remaining_backup_codes {
        if auth_db.update_backup_codes(&user.id, remaining).is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    }

    let refresh_manager = RefreshTokenManager::new(&auth_db);
    let refresh_token = match refresh_manager.generate_token(&user.id, None) {
        Ok(t) => t,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    auth_db
        .log_audit(&AuditLog {
            id: ulid::Ulid::new().to_string(),
            user_id: Some(user.id.clone()),
            action: "login".to_string(),
            ip_address: None,
            details: None,
            created_at: now,
        })
        .ok();

    Json(LoginResponse {
        access_token,
        refresh_token,
        user: UserResponse::from(user),
        requires_2fa,
    })
    .into_response()
}

#[derive(Deserialize)]
pub struct ExchangeRequest {
    pub email: String,
    pub code: String,
}

/// `POST /auth/exchange` — redeem a one-time login code for a session.
///
/// Deliberately skips TOTP: a code can only be minted by someone with local node
/// access (CLI) or an allow-listed Telegram admin, which is already a stronger
/// factor than the authenticator. Every failure returns the same 401 body so
/// callers cannot tell unknown email, wrong, expired or burned codes apart.
async fn exchange_handler<S>(
    State(state): State<S>,
    axum::Extension(base_path): axum::Extension<std::sync::Arc<String>>,
    headers: axum::http::HeaderMap,
    Json(payload): Json<ExchangeRequest>,
) -> axum::response::Response
where
    S: HasAuthDb + Clone + Send + Sync + 'static,
{
    use crate::auth2::middleware::RateLimiter;
    // Max 10 attempts/min per client key.
    static EXCHANGE_LIMITER: std::sync::LazyLock<RateLimiter> =
        std::sync::LazyLock::new(|| RateLimiter::new(10, 60));
    let client_key = headers
        .get("x-forwarded-for")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("unknown")
        .to_string();
    if !EXCHANGE_LIMITER.check(client_key).await {
        return json_err(
            StatusCode::TOO_MANY_REQUESTS,
            serde_json::json!({ "error": "rate_limited" }),
        );
    }

    let auth_db_lock = match state.auth_db() {
        Some(db) => db,
        None => match AuthDb::new(std::path::Path::new(&format!(
            "{}/.xavier/auth.db",
            base_path
        ))) {
            Ok(db) => std::sync::Arc::new(parking_lot::Mutex::new(db)),
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
    };
    let auth_db = auth_db_lock.lock();

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let user = match crate::auth2::login_code::redeem_login_code(
        &auth_db,
        &payload.email,
        &payload.code,
        now,
    ) {
        Ok(Some(u)) => u,
        Ok(None) => {
            return json_err(
                StatusCode::UNAUTHORIZED,
                serde_json::json!({ "error": "invalid_code" }),
            )
        }
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };

    let jwt_manager = match JwtManager::new() {
        Ok(m) => m,
        Err(e) => {
            tracing::error!(error = %e, "exchange_handler: JwtManager::new() failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let access_token = match jwt_manager.create_token(&user.id, &user.email, &user.role) {
        Ok(t) => t,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let refresh_manager = RefreshTokenManager::new(&auth_db);
    let refresh_token = match refresh_manager.generate_token(&user.id, None) {
        Ok(t) => t,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };

    auth_db
        .log_audit(&AuditLog {
            id: ulid::Ulid::new().to_string(),
            user_id: Some(user.id.clone()),
            action: "login_code_exchange".to_string(),
            ip_address: None,
            details: None,
            created_at: now,
        })
        .ok();

    Json(LoginResponse {
        access_token,
        refresh_token,
        user: UserResponse::from(user),
        requires_2fa: false,
    })
    .into_response()
}

async fn refresh_handler<S>(
    State(state): State<S>,
    axum::Extension(base_path): axum::Extension<std::sync::Arc<String>>,
    Json(payload): Json<RefreshRequest>,
) -> Result<impl IntoResponse, StatusCode>
where
    S: HasAuthDb + Clone + Send + Sync + 'static,
{
    let auth_db_lock = match state.auth_db() {
        Some(db) => db,
        None => std::sync::Arc::new(parking_lot::Mutex::new(
            AuthDb::new(std::path::Path::new(&format!(
                "{}/.xavier/auth.db",
                base_path
            )))
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
        )),
    };
    let auth_db = auth_db_lock.lock();
    let refresh_manager = RefreshTokenManager::new(&auth_db);

    let (new_refresh_token, user_id) = refresh_manager
        .rotate_token(&payload.refresh_token, None)
        .map_err(|e| {
        if e.to_string().contains("Potential theft detected") {
            StatusCode::FORBIDDEN
        } else {
            StatusCode::UNAUTHORIZED
        }
    })?;

    let user = auth_db
        .get_user_by_id(&user_id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::UNAUTHORIZED)?;

    let jwt_manager = JwtManager::new().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let access_token = jwt_manager
        .create_token(&user.id, &user.email, &user.role)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    Ok(Json(AuthResponse {
        access_token,
        refresh_token: new_refresh_token,
    }))
}

async fn logout_handler<S>(
    State(state): State<S>,
    axum::Extension(base_path): axum::Extension<std::sync::Arc<String>>,
    Json(payload): Json<RefreshRequest>,
) -> Result<impl IntoResponse, StatusCode>
where
    S: HasAuthDb + Clone + Send + Sync + 'static,
{
    let auth_db_lock = match state.auth_db() {
        Some(db) => db,
        None => std::sync::Arc::new(parking_lot::Mutex::new(
            AuthDb::new(std::path::Path::new(&format!(
                "{}/.xavier/auth.db",
                base_path
            )))
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
        )),
    };
    let auth_db = auth_db_lock.lock();

    let hash = {
        let mut hasher = sha2::Sha256::new();
        hasher.update(payload.refresh_token.as_bytes());
        crate::crypto::hex_encode(hasher.finalize())
    };

    if let Some(token) = auth_db
        .get_refresh_token_by_hash(&hash)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    {
        auth_db
            .revoke_refresh_token(&token.id)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        auth_db
            .log_audit(&AuditLog {
                id: ulid::Ulid::new().to_string(),
                user_id: Some(token.user_id),
                action: "logout".to_string(),
                ip_address: None,
                details: None,
                created_at: now,
            })
            .ok();
    }

    Ok(StatusCode::OK)
}

/// Construye el validador TOTP de una cuenta: SHA1, 6 digitos, paso de 30s, ventana ±1 (skew),
/// emisor "Xavier" — compatible con Google Authenticator y Microsoft Authenticator.
///
/// `pub` a proposito: es el UNICO lugar donde se arma el `Totp`; lo comparten
/// `/auth/2fa/setup`, `/auth/2fa/verify`, `/auth/login` y la CLI (`xavier users
/// totp-enroll|totp-disable`) para que los tres verifiquen codigos identicamente.
pub fn build_totp(secret_base32: &str, email: &str) -> Result<Totp> {
    let secret = Secret::try_from_base32(secret_base32)
        .map_err(|e| anyhow::anyhow!("secreto TOTP invalido: {e}"))?;
    Builder::new()
        .with_algorithm(TOTPAlgorithm::SHA1)
        .with_digits(6)
        .with_skew(1)
        .with_step_duration(30)
        .with_secret(secret)
        .with_account_name(email.to_string())
        .with_issuer(Some("Xavier".to_string()))
        .build()
        .map_err(|e| anyhow::anyhow!("no se pudo construir el validador TOTP: {e}"))
}

/// Un enrolamiento TOTP recien generado, aun NO persistido ni confirmado.
#[derive(Debug)]
pub struct TotpEnrollment {
    pub secret_base32: String,
    pub otpauth_url: String,
    /// Arte QR renderizado en Unicode (imprimible tal cual en terminal), NO un PNG/SVG.
    pub qr_unicode: String,
}

/// Genera un secreto TOTP nuevo + su URL `otpauth://` + QR Unicode, SIN tocar la base de
/// datos — comparte la misma logica que usaba `setup_2fa_handler` inline. El llamante decide
/// cuando (y si) persistir el secreto: la CLI solo lo hace despues de confirmar un codigo.
pub fn generate_totp_enrollment(email: &str) -> Result<TotpEnrollment> {
    // Generate TOTP secret (gen_secret auto-generates inside build)
    let totp = Builder::new()
        .with_algorithm(TOTPAlgorithm::SHA1)
        .with_digits(6)
        .with_skew(1)
        .with_step_duration(30)
        .with_account_name(email.to_string())
        .with_issuer(Some("Xavier".to_string()))
        .build()
        .map_err(|e| anyhow::anyhow!("no se pudo generar el secreto TOTP: {e}"))?;
    let secret_base32 = totp.secret().to_base32();
    let otpauth_url = totp
        .to_url()
        .map_err(|e| anyhow::anyhow!("no se pudo generar la URL otpauth: {e}"))?;

    // Generate QR code as Unicode (no need for SVG render feature)
    let qr = QrCode::new(otpauth_url.as_bytes())
        .map_err(|e| anyhow::anyhow!("no se pudo generar el QR: {e}"))?;
    let qr_unicode = qr
        .render::<unicode::Dense1x2>()
        .dark_color(unicode::Dense1x2::Light)
        .light_color(unicode::Dense1x2::Dark)
        .build();

    Ok(TotpEnrollment {
        secret_base32,
        otpauth_url,
        qr_unicode,
    })
}

/// Genera 10 codigos de respaldo (8 digitos) junto con su hash Argon2id — comparte la misma
/// logica que usaba `setup_2fa_handler` inline. Devuelve `(codigos_en_claro, codigos_hasheados)`;
/// el llamante muestra los primeros UNA vez y persiste solo los segundos.
pub fn generate_backup_codes_with_hashes() -> (Vec<String>, Vec<String>) {
    let mut backup_codes = Vec::with_capacity(10);
    let mut hashed_codes = Vec::with_capacity(10);
    for _ in 0..10 {
        use rand::Rng;
        let code: u32 = rand::thread_rng().gen_range(10000000..99999999);
        let code_str = code.to_string();
        // Salted Argon2id: 8-digit codes (~27 bits) must not use fast hashes.
        let hash = RecoverySystem::hash_backup_code(&code_str);
        backup_codes.push(code_str);
        hashed_codes.push(hash);
    }
    (backup_codes, hashed_codes)
}

/// Verifica un codigo TOTP de 6 digitos contra el secreto de una cuenta, en un instante
/// arbitrario (segundos UNIX crudos, SIN dividir por el paso: `Totp::check` ya lo hace).
/// Separada de [`verify_totp_code`] para que los tests puedan fijar el reloj.
pub fn verify_totp_code_at(
    secret_base32: &str,
    email: &str,
    code: &str,
    unix_time_secs: u64,
) -> Result<bool> {
    let totp = build_totp(secret_base32, email)?;
    Ok(totp.check(code, unix_time_secs).is_some())
}

/// Verifica un codigo TOTP de 6 digitos contra el secreto de una cuenta, al instante actual.
/// Compartida por `/auth/2fa/verify`, `/auth/login` y `xavier users totp-enroll|totp-disable`.
pub fn verify_totp_code(secret_base32: &str, email: &str, code: &str) -> Result<bool> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    verify_totp_code_at(secret_base32, email, code, now)
}

/// Verifica un codigo de respaldo contra el conjunto (hasheado, JSON) almacenado de una
/// cuenta y, si coincide, lo CONSUME (uso unico): devuelve el JSON restante a persistir.
/// `None` si el codigo no coincide con ninguno — el llamante no debe persistir nada.
pub fn consume_backup_code(backup_codes_json: &str, code: &str) -> Option<String> {
    let mut hashes: Vec<String> = serde_json::from_str(backup_codes_json).ok()?;
    let pos = hashes
        .iter()
        .position(|h| RecoverySystem::verify_backup_code(code, h))?;
    hashes.remove(pos);
    serde_json::to_string(&hashes).ok()
}

async fn setup_2fa_handler<S>(
    State(state): State<S>,
    axum::Extension(base_path): axum::Extension<std::sync::Arc<String>>,
    axum::Extension(claims): axum::Extension<crate::auth2::jwt::Claims>,
) -> Result<impl IntoResponse, StatusCode>
where
    S: HasAuthDb + Clone + Send + Sync + 'static,
{
    let auth_db_lock = match state.auth_db() {
        Some(db) => db,
        None => std::sync::Arc::new(parking_lot::Mutex::new(
            AuthDb::new(std::path::Path::new(&format!(
                "{}/.xavier/auth.db",
                base_path
            )))
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
        )),
    };
    // The account this setup applies to is the one from the validated JWT (claims.sub),
    // NEVER `list_users().next()` — that took whichever account happened to be first in
    // the DB (typically the admin), so any authenticated user could re-enroll/overwrite
    // someone else's TOTP secret and backup codes. See verify_2fa_handler below for the
    // matching fix and `two_factor_scoped_to_jwt_user_not_first_user` for the regression test.
    //
    // Fase 1 (lock breve): leer la cuenta del JWT y soltar el lock. Generar el
    // enrolamiento + los 10 hashes Argon2id de codigos de respaldo es trabajo
    // CPU puro y va en spawn_blocking, sin el lock retenido (#4144).
    let user = {
        let auth_db = auth_db_lock.lock();
        auth_db
            .get_user_by_id(&claims.sub)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .ok_or(StatusCode::UNAUTHORIZED)?
    };

    let email = user.email.clone();
    let (enrollment, backup_codes, hashed_codes) =
        tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            // Generate TOTP secret + otpauth URL + Unicode QR (shared with the CLI: see
            // `generate_totp_enrollment`), plus the 10 backup codes and their Argon2id
            // hashes (shared with the CLI: see `generate_backup_codes_with_hashes`).
            let enrollment = generate_totp_enrollment(&email)?;
            let (backup_codes, hashed_codes) = generate_backup_codes_with_hashes();
            Ok((enrollment, backup_codes, hashed_codes))
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let secret_encoded = enrollment.secret_base32;
    let qr_unicode = enrollment.qr_unicode;

    // Fase 3 (lock breve): persistir secreto + codigos de respaldo.
    let auth_db = auth_db_lock.lock();
    auth_db
        .update_totp_secret(&user.id, &secret_encoded)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    auth_db
        .update_backup_codes(
            &user.id,
            &serde_json::to_string(&hashed_codes).unwrap_or_default(),
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    auth_db
        .log_audit(&AuditLog {
            id: ulid::Ulid::new().to_string(),
            user_id: Some(user.id),
            action: "2fa_setup_initiated".to_string(),
            ip_address: None,
            details: None,
            created_at: now,
        })
        .ok();

    Ok(Json(TwoFactorSetupResponse {
        qr_code: qr_unicode,
        secret: secret_encoded,
        backup_codes,
    }))
}

async fn verify_2fa_handler<S>(
    State(state): State<S>,
    axum::Extension(base_path): axum::Extension<std::sync::Arc<String>>,
    axum::Extension(claims): axum::Extension<crate::auth2::jwt::Claims>,
    Json(payload): Json<TwoFactorVerifyRequest>,
) -> Result<impl IntoResponse, StatusCode>
where
    S: HasAuthDb + Clone + Send + Sync + 'static,
{
    let auth_db_lock = match state.auth_db() {
        Some(db) => db,
        None => std::sync::Arc::new(parking_lot::Mutex::new(
            AuthDb::new(std::path::Path::new(&format!(
                "{}/.xavier/auth.db",
                base_path
            )))
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
        )),
    };
    let auth_db = auth_db_lock.lock();

    // Same fix as setup_2fa_handler above: scope to the JWT's own account (claims.sub),
    // never the first row in the DB.
    let user = auth_db
        .get_user_by_id(&claims.sub)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::UNAUTHORIZED)?;

    let secret_b32 = user.totp_secret.as_ref().ok_or(StatusCode::BAD_REQUEST)?;
    let ok = verify_totp_code(secret_b32, &user.email, &payload.code)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if !ok {
        return Err(StatusCode::UNAUTHORIZED);
    }

    auth_db
        .enable_totp(&user.id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    auth_db
        .log_audit(&AuditLog {
            id: ulid::Ulid::new().to_string(),
            user_id: Some(user.id),
            action: "2fa_enabled".to_string(),
            ip_address: None,
            details: None,
            created_at: now,
        })
        .ok();

    Ok(Json(serde_json::json!({"status": "2fa_enabled"})))
}

async fn recovery_handler<S>(
    State(state): State<S>,
    axum::Extension(base_path): axum::Extension<std::sync::Arc<String>>,
    Json(payload): Json<RecoveryRequest>,
) -> Result<impl IntoResponse, StatusCode>
where
    S: HasAuthDb + Clone + Send + Sync + 'static,
{
    let auth_db_lock = match state.auth_db() {
        Some(db) => db,
        None => std::sync::Arc::new(parking_lot::Mutex::new(
            AuthDb::new(std::path::Path::new(&format!(
                "{}/.xavier/auth.db",
                base_path
            )))
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
        )),
    };
    // Fase 1 (lock breve): leer id + hash de la semilla y soltar el lock antes
    // del trabajo Argon2 (#4144).
    let (user_id, seed_hash) = {
        let auth_db = auth_db_lock.lock();
        let user = auth_db
            .get_user_by_email(&payload.email)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .ok_or(StatusCode::UNAUTHORIZED)?;
        (user.id, user.recovery_seed_hash)
    };

    // Verify seed phrase (Argon2id; legacy SHA-256 hashes still accepted).
    let seed_hash = seed_hash.ok_or(StatusCode::BAD_REQUEST)?;

    // Fase 2 (sin lock): verify + hash de la nueva contrasena en spawn_blocking.
    let seed_phrase = payload.seed_phrase.clone();
    let new_password = payload.new_password.clone();
    let new_hash = tokio::task::spawn_blocking(move || -> anyhow::Result<Option<String>> {
        if !RecoverySystem::verify_seed_phrase(&seed_phrase, &seed_hash) {
            return Ok(None);
        }
        Ok(Some(hash_password(&new_password)?))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .ok_or(StatusCode::UNAUTHORIZED)?;

    // Fase 3 (lock breve): resetear contrasena y desactivar 2FA.
    let auth_db = auth_db_lock.lock();
    auth_db
        .update_password(&user_id, &new_hash)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    // Disable 2FA
    auth_db
        .disable_totp(&user_id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    auth_db
        .log_audit(&AuditLog {
            id: ulid::Ulid::new().to_string(),
            user_id: Some(user_id),
            action: "recovery_completed".to_string(),
            ip_address: None,
            details: None,
            created_at: now,
        })
        .ok();

    Ok(Json(serde_json::json!({"status": "recovery_completed"})))
}

async fn check_users_handler<S>(
    State(state): State<S>,
    axum::Extension(base_path): axum::Extension<std::sync::Arc<String>>,
) -> Result<impl IntoResponse, StatusCode>
where
    S: HasAuthDb + Clone + Send + Sync + 'static,
{
    let auth_db_lock = match state.auth_db() {
        Some(db) => db,
        None => std::sync::Arc::new(parking_lot::Mutex::new(
            AuthDb::new(std::path::Path::new(&format!(
                "{}/.xavier/auth.db",
                base_path
            )))
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
        )),
    };
    let auth_db = auth_db_lock.lock();
    let has_users = auth_db
        .count_users()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        > 0;
    // Existence endpoint minimo (#4144): solo el booleano. El conteo exacto
    // de cuentas no se expone a llamantes anonimos.
    Ok(Json(serde_json::json!({ "has_users": has_users })))
}

async fn status_handler(req: Request) -> Result<impl IntoResponse, StatusCode> {
    // This route should be protected by middleware
    let claims = req
        .extensions()
        .get::<crate::auth2::jwt::Claims>()
        .ok_or(StatusCode::UNAUTHORIZED)?;

    Ok(Json(serde_json::json!({
        "status": "authenticated",
        "user_id": claims.sub,
        "email": claims.email,
        "role": claims.role,
    })))
}

// ── OAuth 2.0 (Google, GitHub) ──────────────────────────────────────────────────
//
// Modelo de seguridad (ver `auth2::oauth` para el detalle):
//   * el vinculo con el proveedor es por `subject`, nunca por email;
//   * un email que ya existe NO se fusiona automaticamente: exige vincular con sesion abierta;
//   * `state` firmado con caducidad y PKCE S256;
//   * el email debe venir verificado por el proveedor para dar de alta una cuenta nueva.

/// Parametros que devuelve el proveedor al callback.
#[derive(Debug, Deserialize)]
pub struct OAuthCallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
    pub error_description: Option<String>,
}

fn json_err(status: StatusCode, body: serde_json::Value) -> axum::response::Response {
    (status, Json(body)).into_response()
}

/// `GET /auth/oauth/{provider}` — inicia el flujo y redirige al proveedor.
///
/// Si el proveedor no esta configurado responde **501 con las variables exactas que faltan**:
/// es preferible un error explicito a un flujo que falla a mitad del navegador.
async fn oauth_start_handler(
    axum::extract::Path(provider_slug): axum::extract::Path<String>,
) -> axum::response::Response {
    use axum::response::Redirect;

    let Some(provider) = oauth::Provider::from_slug(&provider_slug) else {
        return json_err(
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": "proveedor no soportado", "soportados": ["google", "github"] }),
        );
    };

    let cfg = oauth::OAuthConfig::from_env();
    if cfg.provider(provider).is_none() {
        let pref = format!("XAVIER_OAUTH_{}_", provider.slug().to_ascii_uppercase());
        return json_err(
            StatusCode::NOT_IMPLEMENTED,
            serde_json::json!({
                "error": "proveedor no configurado",
                "faltan": [format!("{pref}CLIENT_ID"), format!("{pref}CLIENT_SECRET")],
                "redirect_uri_a_registrar": cfg.redirect_uri(provider),
            }),
        );
    }

    let verifier = oauth::new_code_verifier();
    let challenge = oauth::code_challenge_s256(&verifier);
    let state = oauth::new_state(&cfg.state_secret, provider, &verifier, 600);

    match oauth::authorize_url(&cfg, provider, &state, &challenge) {
        Some(url) => Redirect::temporary(&url).into_response(),
        None => json_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({ "error": "no se pudo construir la URL de autorizacion" }),
        ),
    }
}

/// `GET /auth/oauth/{provider}/callback` — canjea el codigo, resuelve la identidad y emite sesion.
async fn oauth_callback_handler<S>(
    State(state): State<S>,
    axum::extract::Path(provider_slug): axum::extract::Path<String>,
    axum::Extension(base_path): axum::Extension<std::sync::Arc<String>>,
    axum::extract::Query(q): axum::extract::Query<OAuthCallbackQuery>,
) -> axum::response::Response
where
    S: HasAuthDb + Clone + Send + Sync + 'static,
{
    // 0. Error devuelto por el proveedor (usuario cancelo, etc.)
    if let Some(err) = q.error {
        return json_err(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": err, "detalle": q.error_description }),
        );
    }

    let Some(provider) = oauth::Provider::from_slug(&provider_slug) else {
        return json_err(
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": "proveedor no soportado" }),
        );
    };

    let cfg = oauth::OAuthConfig::from_env();
    if cfg.provider(provider).is_none() {
        return json_err(
            StatusCode::NOT_IMPLEMENTED,
            serde_json::json!({ "error": "proveedor no configurado" }),
        );
    }

    // 1. `state`: firma, caducidad y coherencia con el proveedor de la ruta
    let Some(state_param) = q.state else {
        return json_err(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "falta state" }),
        );
    };
    let Some((state_provider, verifier)) = oauth::verify_state(&cfg.state_secret, &state_param)
    else {
        return json_err(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "state invalido o caducado" }),
        );
    };
    if state_provider != provider {
        return json_err(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "state de otro proveedor" }),
        );
    }

    // 2. Codigo -> identidad
    let Some(code) = q.code else {
        return json_err(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "falta code" }),
        );
    };
    let identidad = match oauth::exchange_code(&cfg, provider, &code, &verifier).await {
        Ok(i) => i,
        Err(e) => {
            // El detalle se registra, no se devuelve: puede contener el cuerpo del proveedor.
            tracing::warn!(error = %e, provider = provider.slug(), "oauth: fallo el canje del codigo");
            return json_err(
                StatusCode::BAD_GATEWAY,
                serde_json::json!({ "error": "no se pudo validar el codigo con el proveedor" }),
            );
        }
    };

    let auth_db_lock = match state.auth_db() {
        Some(db) => db,
        None => {
            let path = format!("{}/.xavier/auth.db", base_path);
            match AuthDb::new(std::path::Path::new(&path)) {
                Ok(db) => std::sync::Arc::new(parking_lot::Mutex::new(db)),
                Err(_) => {
                    return json_err(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        serde_json::json!({ "error": "auth db no disponible" }),
                    )
                }
            }
        }
    };
    let auth_db = auth_db_lock.lock();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    // 3. Ya vinculada -> login
    let vinculado = match auth_db.get_user_by_oauth(provider.slug(), &identidad.subject) {
        Ok(v) => v,
        Err(_) => {
            return json_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "no se pudo consultar la vinculacion" }),
            )
        }
    };

    let user = match vinculado {
        Some(u) => u,
        None => {
            // 4. Alta nueva: exige email VERIFICADO por el proveedor
            let Some(email) = identidad.email.clone() else {
                return json_err(
                    StatusCode::FORBIDDEN,
                    serde_json::json!({
                        "error": "el proveedor no entrego un correo",
                        "hint": "autoriza el permiso de email en el proveedor y reintenta"
                    }),
                );
            };
            if !identidad.email_verified {
                return json_err(
                    StatusCode::FORBIDDEN,
                    serde_json::json!({
                        "error": "el proveedor no marca ese correo como verificado",
                        "hint": "verifica tu correo en el proveedor y reintenta"
                    }),
                );
            }

            // 5. El email ya existe: NO se fusiona solo (evita apropiarse de una cuenta ajena)
            let ya_existe = auth_db
                .get_user_by_email(&email)
                .map(|u| u.is_some())
                .unwrap_or(false);
            if ya_existe {
                return json_err(
                    StatusCode::CONFLICT,
                    serde_json::json!({
                        "error": "cuenta_existente",
                        "hint": "inicia sesion con tu contrasena y vincula el proveedor desde /auth/oauth/link"
                    }),
                );
            }

            let nuevo = User {
                id: ulid::Ulid::new().to_string(),
                email: email.clone(),
                // Cuenta sin contrasena: marca inutilizable (nunca coincide con un hash argon2).
                password_hash: "!oauth-no-password".to_string(),
                name: email.clone(),
                role: "user".to_string(),
                totp_secret: None,
                totp_enabled: false,
                recovery_seed_hash: None,
                backup_codes: None,
                created_at: now,
                updated_at: now,
            };
            if auth_db.create_user(&nuevo).is_err() {
                return json_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({ "error": "no se pudo crear la cuenta" }),
                );
            }
            let _ = auth_db.mark_email_verified(&nuevo.id, now);
            let _ = auth_db.link_oauth_identity(
                provider.slug(),
                &identidad.subject,
                &nuevo.id,
                Some(&email),
            );
            let _ = auth_db.log_audit(&AuditLog {
                id: ulid::Ulid::new().to_string(),
                user_id: Some(nuevo.id.clone()),
                action: format!("register_oauth:{}", provider.slug()),
                ip_address: None,
                details: None,
                created_at: now,
            });
            nuevo
        }
    };

    // 6. Sesion (mismo contrato que el login local)
    let jwt_manager = match JwtManager::new() {
        Ok(j) => j,
        Err(_) => {
            return json_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "no se pudo emitir el token" }),
            )
        }
    };
    let access_token = match jwt_manager.create_token(&user.id, &user.email, &user.role) {
        Ok(t) => t,
        Err(_) => {
            return json_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "no se pudo emitir el token" }),
            )
        }
    };
    let refresh_token = RefreshTokenManager::new(&auth_db)
        .generate_token(&user.id, Some(format!("oauth:{}", provider.slug())))
        .unwrap_or_default();

    Json(serde_json::json!({
        "access_token": access_token,
        "refresh_token": refresh_token,
        "requires_2fa": false,
        "user": UserResponse::from(user),
        "provider": provider.slug(),
    }))
    .into_response()
}

/// Cuerpo de `POST /auth/oauth/link`.
#[derive(Debug, Deserialize)]
pub struct OAuthLinkRequest {
    pub provider: String,
    pub code: String,
    pub state: String,
}

/// `POST /auth/oauth/link` — vincula un proveedor a la cuenta **autenticada**.
///
/// Existe porque un email que ya tiene cuenta **no** se fusiona automaticamente en el callback: el
/// usuario debe demostrar que controla la cuenta iniciando sesion y vinculando desde aqui.
///
/// El dueno de la vinculacion sale de `claims.sub` (el JWT que valido el middleware), NO de una
/// consulta a la base — mismo patron que `setup_2fa_handler`/`verify_2fa_handler` (antes usaban
/// `list_users().next()`, el primer usuario de la base en vez del dueno del JWT; corregido).
async fn oauth_link_handler<S>(
    State(state): State<S>,
    axum::Extension(base_path): axum::Extension<std::sync::Arc<String>>,
    axum::Extension(claims): axum::Extension<crate::auth2::jwt::Claims>,
    Json(payload): Json<OAuthLinkRequest>,
) -> axum::response::Response
where
    S: HasAuthDb + Clone + Send + Sync + 'static,
{
    let Some(provider) = oauth::Provider::from_slug(&payload.provider) else {
        return json_err(
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": "proveedor no soportado", "soportados": ["google", "github"] }),
        );
    };

    let cfg = oauth::OAuthConfig::from_env();
    if cfg.provider(provider).is_none() {
        return json_err(
            StatusCode::NOT_IMPLEMENTED,
            serde_json::json!({ "error": "proveedor no configurado" }),
        );
    }

    let Some((state_provider, verifier)) = oauth::verify_state(&cfg.state_secret, &payload.state)
    else {
        return json_err(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "state invalido o caducado" }),
        );
    };
    if state_provider != provider {
        return json_err(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "state de otro proveedor" }),
        );
    }

    let identidad = match oauth::exchange_code(&cfg, provider, &payload.code, &verifier).await {
        Ok(i) => i,
        Err(e) => {
            tracing::warn!(error = %e, provider = provider.slug(), "oauth link: fallo el canje del codigo");
            return json_err(
                StatusCode::BAD_GATEWAY,
                serde_json::json!({ "error": "no se pudo validar el codigo con el proveedor" }),
            );
        }
    };

    let auth_db_lock = match state.auth_db() {
        Some(db) => db,
        None => {
            let path = format!("{}/.xavier/auth.db", base_path);
            match AuthDb::new(std::path::Path::new(&path)) {
                Ok(db) => std::sync::Arc::new(parking_lot::Mutex::new(db)),
                Err(_) => {
                    return json_err(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        serde_json::json!({ "error": "auth db no disponible" }),
                    )
                }
            }
        }
    };
    let auth_db = auth_db_lock.lock();

    // La identidad no puede pertenecer ya a OTRA cuenta.
    match auth_db.get_user_by_oauth(provider.slug(), &identidad.subject) {
        Ok(Some(otro)) if otro.id != claims.sub => {
            return json_err(
                StatusCode::CONFLICT,
                serde_json::json!({
                    "error": "esa identidad ya esta vinculada a otra cuenta",
                }),
            )
        }
        Ok(_) => {}
        Err(_) => {
            return json_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "no se pudo consultar la vinculacion" }),
            )
        }
    }

    if auth_db
        .link_oauth_identity(
            provider.slug(),
            &identidad.subject,
            &claims.sub,
            identidad.email.as_deref(),
        )
        .is_err()
    {
        return json_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({ "error": "no se pudo guardar la vinculacion" }),
        );
    }

    // Si el proveedor confirma el correo, la cuenta queda con el email verificado.
    if identidad.email_verified {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let _ = auth_db.mark_email_verified(&claims.sub, ts);
    }

    let _ = auth_db.log_audit(&AuditLog {
        id: ulid::Ulid::new().to_string(),
        user_id: Some(claims.sub.clone()),
        action: format!("link_oauth:{}", provider.slug()),
        ip_address: None,
        details: None,
        created_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
    });

    Json(serde_json::json!({
        "linked": true,
        "provider": provider.slug(),
        "email_verified": identidad.email_verified,
    }))
    .into_response()
}
