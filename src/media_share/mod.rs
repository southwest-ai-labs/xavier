//! Share photos and videos that only open inside Xavier (ADR-056, "Solo en
//! Xavier"). Phase 1: one node, and devices that reach it over loopback, which
//! includes a phone connected by USB with `adb reverse`.
//!
//! Two surfaces:
//! - `/v2/media/*` belongs to the owner and sits behind the node's own login.
//! - `/media/*` belongs to a paired device. It never sees the owner's token:
//!   it holds its own cookie, and only reaches contracts made for it.
//!
//! A paired device with an active contract runs on someone's hardware, so a
//! modified client can still copy what it is shown. Nothing here claims
//! otherwise.

mod clean;
mod seal;
mod store;
#[cfg(test)]
mod tests;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Extension, Path, Request};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{from_fn, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::adapters::inbound::http::middleware::rbac::require_permission;
use store::{DeviceView, MediaError, MediaStore, State};

pub const ENABLED_ENV: &str = "XAVIER_MEDIA_SHARE";
const COOKIE: &str = "xavier_media";
const COOKIE_DAYS: u32 = 30;
/// Longest answer to one range request: keeps little video ahead of a cut.
const MAX_RANGE: u64 = 4 * seal::CHUNK;
const PAIR_ATTEMPTS_PER_MINUTE: u32 = 10;

type Shared = Extension<Arc<MediaStore>>;
type Reply<T> = Result<T, MediaError>;

impl IntoResponse for MediaError {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::Denied => StatusCode::FORBIDDEN,
            Self::Invalid(_) => StatusCode::UNPROCESSABLE_ENTITY,
            Self::CutNotSaved => StatusCode::INTERNAL_SERVER_ERROR,
            Self::Internal(err) => {
                tracing::error!(error = %err, "media share error");
                let body = json!({"status": "error", "message": "media storage error"});
                return (StatusCode::INTERNAL_SERVER_ERROR, Json(body)).into_response();
            }
        };
        let body = json!({"status": "error", "message": self.to_string()});
        (status, Json(body)).into_response()
    }
}

/// Opens the store when `XAVIER_MEDIA_SHARE=beta`. A store that fails to open
/// is logged and leaves both surfaces out.
pub fn open_from_env() -> Option<Arc<MediaStore>> {
    if std::env::var(ENABLED_ENV).ok()?.as_str() != "beta" {
        return None;
    }
    let opened = (|| {
        let mut root = seal::Key::default();
        crate::keystore::MasterKeyManager::load_or_init()?
            .derive_key(b"xavier-media-share-v1", root.as_mut())?;
        let dir = match std::env::var_os("XAVIER_DATA_DIR") {
            Some(dir) => PathBuf::from(dir),
            None => dirs::home_dir()
                .ok_or_else(|| anyhow::anyhow!("no home directory"))?
                .join(".xavier/data"),
        };
        MediaStore::open(&dir.join("media-share"), root, now_ms)
    })();
    match opened {
        Ok(store) => Some(Arc::new(store)),
        Err(err) => {
            tracing::error!(error = %err, "media share is enabled but its store did not open; routes not mounted");
            None
        }
    }
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// Disk and cipher work stays off the async threads.
async fn run<T: Send + 'static>(
    store: Arc<MediaStore>,
    work: impl FnOnce(&MediaStore) -> Reply<T> + Send + 'static,
) -> Reply<T> {
    tokio::task::spawn_blocking(move || work(&store))
        .await
        .map_err(|err| MediaError::Internal(err.into()))?
}

fn ok() -> Json<Value> {
    Json(json!({"status": "ok"}))
}

// ── Owner ──────────────────────────────────────────────────────────────────

/// Mount behind the node's authentication.
pub fn owner_routes<S>(store: Arc<MediaStore>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/v2/media", get(overview))
        .route("/v2/media/files", post(create_file))
        .route("/v2/media/files/{id}", delete(delete_file))
        .route("/v2/media/files/{id}/parts/{part}", put(put_part))
        .route("/v2/media/files/{id}/finish", post(finish_file))
        .route("/v2/media/devices/code", post(create_code))
        .route("/v2/media/devices/{id}", delete(remove_device))
        .route("/v2/media/contracts", post(share))
        .route("/v2/media/contracts/{id}/{action}", post(act))
        .layer(from_fn(require_permission(|role| {
            crate::security::auth::Permission::can_edit_config(role)
        })))
        .layer(Extension(store))
}

async fn overview(Extension(store): Shared) -> Reply<Json<Value>> {
    run(store, |s| {
        Ok(Json(json!({
            "files": s.files()?,
            "devices": s.devices()?,
            "contracts": s.contracts(None)?,
            "part_size": store::PART,
        })))
    })
    .await
}

#[derive(Deserialize)]
struct NewFile {
    name: String,
    size: u64,
}

async fn create_file(Extension(store): Shared, Json(body): Json<NewFile>) -> Reply<Json<Value>> {
    let id = run(store, move |s| s.create_file(&body.name, body.size)).await?;
    Ok(Json(json!({"id": id, "part_size": store::PART})))
}

async fn put_part(
    Extension(store): Shared,
    Path((id, part)): Path<(String, u64)>,
    bytes: Bytes,
) -> Reply<Json<Value>> {
    run(store, move |s| s.put_part(&id, part, &bytes)).await?;
    Ok(ok())
}

async fn finish_file(Extension(store): Shared, Path(id): Path<String>) -> Reply<Json<Value>> {
    run(store, move |s| s.finish_file(&id)).await?;
    Ok(ok())
}

async fn delete_file(Extension(store): Shared, Path(id): Path<String>) -> Reply<Json<Value>> {
    run(store, move |s| s.delete_file(&id)).await?;
    Ok(ok())
}

#[derive(Deserialize)]
struct NewCode {
    name: String,
}

async fn create_code(Extension(store): Shared, Json(body): Json<NewCode>) -> Reply<Json<Value>> {
    let code = run(store, move |s| s.create_code(&body.name)).await?;
    Ok(Json(json!({"code": code})))
}

async fn remove_device(Extension(store): Shared, Path(id): Path<String>) -> Reply<Json<Value>> {
    run(store, move |s| s.remove_device(&id)).await?;
    Ok(ok())
}

#[derive(Deserialize)]
struct NewContract {
    file_id: String,
    device_id: String,
    hours: u32,
}

async fn share(Extension(store): Shared, Json(body): Json<NewContract>) -> Reply<Json<Value>> {
    let id = run(store, move |s| {
        s.share(&body.file_id, &body.device_id, body.hours)
    })
    .await?;
    Ok(Json(json!({"id": id})))
}

#[derive(Deserialize)]
struct Hours {
    hours: u32,
}

async fn act(
    Extension(store): Shared,
    Path((id, action)): Path<(String, String)>,
    // Raw bytes: cutting must not depend on what the caller put in the body.
    body: Bytes,
) -> Reply<Json<Value>> {
    run(store, move |s| match action.as_str() {
        "cut" => s.cut(&id),
        "end" => s.end(&id),
        "renew" => {
            let body: Hours = serde_json::from_slice(&body)
                .map_err(|_| MediaError::Invalid("hours is required".into()))?;
            s.renew(&id, body.hours)
        }
        _ => Err(MediaError::NotFound),
    })
    .await?;
    Ok(ok())
}

// ── Device ─────────────────────────────────────────────────────────────────

/// Mount outside the node's authentication: this surface has its own.
pub fn device_routes<S>(store: Arc<MediaStore>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let paired = Router::new()
        .route("/media/items", get(items))
        .route("/media/items/{id}", get(item))
        .route("/media/items/{id}/stream", get(stream))
        .route("/media/items/{id}/request", post(request))
        .layer(from_fn(require_device));
    Router::new()
        .route("/media", get(|| asset("text/html; charset=utf-8", PAGE)))
        .route("/media/viewer.js", get(|| asset("text/javascript", SCRIPT)))
        .route("/media/viewer.css", get(|| asset("text/css", STYLE)))
        .route("/media/pair", post(pair))
        .merge(paired)
        .layer(DefaultBodyLimit::max(4 * 1024))
        .layer(from_fn(only_loopback))
        .layer(Extension(Arc::new(PairLimit::default())))
        .layer(Extension(store))
}

const PAGE: &str = include_str!("viewer.html");
const SCRIPT: &str = include_str!("viewer.js");
const STYLE: &str = include_str!("viewer.css");

async fn asset(kind: &'static str, body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, kind)], body).into_response()
}

/// The device surface speaks plain HTTP, so it only answers this machine and
/// phones forwarded over USB. The host check stops a web page that points its
/// own domain at loopback; the origin check stops cross-site posts.
async fn only_loopback(req: Request, next: Next) -> Response {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|info| info.0.ip().is_loopback());
    let headers = req.headers();
    let host = text(headers, header::HOST).unwrap_or_default();
    let known = matches!(
        host.rsplit_once(':').map_or(host, |(name, _)| name),
        "127.0.0.1" | "localhost"
    );
    let same_origin = headers.get(header::ORIGIN).is_none()
        || text(headers, header::ORIGIN) == Some(&format!("http://{host}"));
    if !(peer && known && same_origin) {
        return MediaError::Denied.into_response();
    }
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn text(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name)?.to_str().ok()
}

fn cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|pair| pair.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

async fn require_device(Extension(store): Shared, mut req: Request, next: Next) -> Response {
    let Some(token) = cookie(req.headers()).map(str::to_string) else {
        return MediaError::Denied.into_response();
    };
    match run(store, move |s| s.device(&token)).await {
        Ok(device) => {
            req.extensions_mut().insert(Arc::new(device));
            next.run(req).await
        }
        Err(err) => err.into_response(),
    }
}

#[derive(Default)]
struct PairLimit(Mutex<Option<(Instant, u32)>>);

impl PairLimit {
    fn allow(&self) -> bool {
        let mut slot = self.0.lock().unwrap_or_else(|err| err.into_inner());
        match slot.as_mut() {
            Some((since, count)) if since.elapsed() < Duration::from_secs(60) => {
                *count += 1;
                *count <= PAIR_ATTEMPTS_PER_MINUTE
            }
            _ => {
                *slot = Some((Instant::now(), 1));
                true
            }
        }
    }
}

#[derive(Deserialize)]
struct PairBody {
    code: String,
}

async fn pair(
    Extension(store): Shared,
    Extension(limit): Extension<Arc<PairLimit>>,
    Json(body): Json<PairBody>,
) -> Reply<Response> {
    if !limit.allow() {
        return Ok(StatusCode::TOO_MANY_REQUESTS.into_response());
    }
    let token = run(store, move |s| s.pair(&body.code)).await?;
    let max_age = COOKIE_DAYS * 24 * 60 * 60;
    let cookie =
        format!("{COOKIE}={token}; Path=/media; HttpOnly; SameSite=Strict; Max-Age={max_age}");
    Ok(([(header::SET_COOKIE, cookie)], ok()).into_response())
}

type Device = Extension<Arc<DeviceView>>;

async fn items(Extension(store): Shared, Extension(device): Device) -> Reply<Json<Value>> {
    let name = device.name.clone();
    let contracts = run(store, move |s| s.contracts(Some(&device.id))).await?;
    Ok(Json(json!({"device": name, "items": contracts})))
}

async fn item(
    Extension(store): Shared,
    Extension(device): Device,
    Path(id): Path<String>,
) -> Reply<Response> {
    let view = run(store, move |s| s.contract_for(&id, &device.id)).await?;
    Ok(Json(view).into_response())
}

async fn request(
    Extension(store): Shared,
    Extension(device): Device,
    Path(id): Path<String>,
) -> Reply<Json<Value>> {
    run(store, move |s| s.request(&id, &device.id)).await?;
    Ok(ok())
}

/// Parses `bytes=a-b`, `bytes=a-` and `bytes=-n` into `start..end`.
fn parse_range(value: &str, size: u64) -> Option<std::ops::Range<u64>> {
    let (from, to) = value.strip_prefix("bytes=")?.split_once('-')?;
    let (start, end) = match (from, to) {
        ("", n) => (size.checked_sub(n.parse::<u64>().ok()?.min(size))?, size),
        (a, "") => (a.parse().ok()?, size),
        (a, b) => (
            a.parse().ok()?,
            b.parse::<u64>().ok()?.checked_add(1)?.min(size),
        ),
    };
    (start < end).then_some(start..end)
}

async fn stream(
    Extension(store): Shared,
    Extension(device): Device,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Reply<Response> {
    // Opening the address as a page would show the browser's own player, with
    // its download button.
    let destination = headers.get("sec-fetch-dest").and_then(|v| v.to_str().ok());
    if matches!(
        destination,
        Some("document" | "iframe" | "embed" | "object")
    ) {
        return Err(MediaError::Denied);
    }
    let view = {
        let (id, device) = (id.clone(), device.clone());
        run(store.clone(), move |s| s.contract_for(&id, &device.id)).await?
    };
    if view.state != State::Active {
        return Err(MediaError::Denied);
    }
    let size = view.size;
    let (status, range) = match text(&headers, header::RANGE) {
        None => (StatusCode::OK, 0..size),
        Some(value) => match parse_range(value, size) {
            Some(range) => {
                let end = range.end.min(range.start + MAX_RANGE);
                (StatusCode::PARTIAL_CONTENT, range.start..end)
            }
            None => {
                let whole = [(header::CONTENT_RANGE, format!("bytes */{size}"))];
                return Ok((StatusCode::RANGE_NOT_SATISFIABLE, whole).into_response());
            }
        },
    };
    let mut response = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, view.mime)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, range.end - range.start)
        .header("cross-origin-resource-policy", "same-origin");
    if status == StatusCode::PARTIAL_CONTENT {
        let shown = format!("bytes {}-{}/{size}", range.start, range.end - 1);
        response = response.header(header::CONTENT_RANGE, shown);
    }
    // The permit is checked again for every chunk, so a cut also stops an
    // answer that is already on its way.
    let body = futures_util::stream::try_unfold(range.start, move |at| {
        let (store, id, device) = (store.clone(), id.clone(), device.clone());
        async move {
            if at >= range.end {
                return Ok::<_, MediaError>(None);
            }
            let mut bytes = run(store, move |s| s.read(&id, &device.id, at)).await?;
            bytes.truncate((range.end - at) as usize);
            let next = at + bytes.len() as u64;
            Ok(Some((Bytes::from(bytes), next)))
        }
    });
    response
        .body(Body::from_stream(body))
        .map_err(|err| MediaError::Internal(err.into()))
}
