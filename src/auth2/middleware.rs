use crate::auth2::jwt::JwtManager;
use axum::{
    extract::Request,
    http::{header, StatusCode},
    middleware::Next,
    response::Response,
};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
// use crate::cli::server::CliState;

/// Upper bound on distinct client keys tracked in memory to prevent OOM under
/// spoofed `X-Forwarded-For` floods.
const MAX_TRACKED_KEYS: usize = 10_000;

pub struct RateLimiter {
    requests: RwLock<HashMap<String, Vec<Instant>>>,
    max_requests: usize,
    window: Duration,
}

impl RateLimiter {
    /// New.
    pub fn new(max_requests: usize, window_seconds: u64) -> Self {
        Self {
            requests: RwLock::new(HashMap::new()),
            max_requests,
            window: Duration::from_secs(window_seconds),
        }
    }

    /// Check.
    pub async fn check(&self, ip: String) -> bool {
        let mut requests = self.requests.write().await;
        let now = Instant::now();
        let window_start = now.checked_sub(self.window);

        if requests.len() >= MAX_TRACKED_KEYS && !requests.contains_key(&ip) {
            if let Some(cutoff) = window_start {
                requests.retain(|_, times| {
                    times.retain(|&time| time > cutoff);
                    !times.is_empty()
                });
            }
            if requests.len() >= MAX_TRACKED_KEYS {
                return false;
            }
        }

        let ip_requests = requests.entry(ip).or_default();
        if let Some(cutoff) = window_start {
            ip_requests.retain(|&time| time > cutoff);
        }

        if ip_requests.len() >= self.max_requests {
            false
        } else {
            ip_requests.push(now);
            true
        }
    }
}

/// Auth middleware.
pub async fn auth_middleware(mut req: Request, next: Next) -> Result<Response, StatusCode> {
    // 1. Rate Limiting (100 req/min)
    // In a real app we'd get the real IP, here we'll use a placeholder or header
    let client_ip = req
        .headers()
        .get("x-forwarded-for")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("unknown")
        .to_string();

    // Note: We need a global rate limiter. For now I'll use one in state or create a static one.
    // Given CliState doesn't have it yet, and I shouldn't modify it too much yet,
    // let's assume we'll add it to CliState or use a global lazy one.
    // For this implementation, I'll use a static one for simplicity in this step.
    static RATE_LIMITER: std::sync::LazyLock<RateLimiter> =
        std::sync::LazyLock::new(|| RateLimiter::new(100, 60));

    if !RATE_LIMITER.check(client_ip).await {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }

    // 2. JWT Validation
    let auth_header = req.headers().get(header::AUTHORIZATION);
    let token = auth_header
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .ok_or(StatusCode::UNAUTHORIZED)?;

    let jwt_manager = JwtManager::new().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let claims = jwt_manager
        .validate_token(token)
        .map_err(|_| StatusCode::UNAUTHORIZED)?;

    // Add claims to request extensions so handlers can use them
    req.extensions_mut().insert(claims);

    Ok(next.run(req).await)
}
