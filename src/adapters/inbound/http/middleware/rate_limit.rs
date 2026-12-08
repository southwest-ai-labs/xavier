use parking_lot::Mutex;
use std::time::{Duration, Instant};

/// A simple Token Bucket rate limiter.
pub struct TokenBucket {
    capacity: f64,
    tokens: f64,
    fill_rate: f64, // tokens per second
    last_fill: Instant,
}

impl TokenBucket {
    /// Create a new Token Bucket.
    /// capacity: max tokens in bucket.
    /// fill_rate: tokens added per second.
    pub fn new(capacity: f64, fill_rate: f64) -> Self {
        Self {
            capacity,
            tokens: capacity,
            fill_rate,
            last_fill: Instant::now(),
        }
    }

    /// Try to consume tokens from the bucket.
    /// Returns true if successful, false if not enough tokens.
    pub fn try_consume(&mut self, amount: f64) -> bool {
        self.refill();
        if self.tokens >= amount {
            self.tokens -= amount;
            true
        } else {
            false
        }
    }

    /// Returns the number of tokens currently in the bucket.
    pub fn tokens(&mut self) -> f64 {
        self.refill();
        self.tokens
    }

    /// Returns the time until at least `amount` tokens will be available.
    pub fn retry_after(&mut self, amount: f64) -> Duration {
        self.refill();
        if self.tokens >= amount {
            Duration::from_secs(0)
        } else {
            let needed = amount - self.tokens;
            Duration::from_secs_f64(needed / self.fill_rate)
        }
    }

    fn refill(&mut self) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_fill).as_secs_f64();
        self.tokens = (self.tokens + elapsed * self.fill_rate).min(self.capacity);
        self.last_fill = now;
    }
}

/// Thread-safe wrapper for TokenBucket.
pub struct RateLimiter {
    bucket: Mutex<TokenBucket>,
}

impl RateLimiter {
    /// New.
    pub fn new(capacity: f64, fill_rate: f64) -> Self {
        Self {
            bucket: Mutex::new(TokenBucket::new(capacity, fill_rate)),
        }
    }

    /// Try consume sync.
    pub fn try_consume_sync(&self, amount: f64) -> bool {
        let mut bucket = self.bucket.lock();
        bucket.try_consume(amount)
    }

    /// Tokens sync.
    pub fn tokens_sync(&self) -> f64 {
        let mut bucket = self.bucket.lock();
        bucket.tokens()
    }

    /// Retry after sync.
    pub fn retry_after_sync(&self, amount: f64) -> Duration {
        let mut bucket = self.bucket.lock();
        bucket.retry_after(amount)
    }

    /// Try consume.
    pub async fn try_consume(&self, amount: f64) -> bool {
        self.try_consume_sync(amount)
    }

    /// Tokens.
    pub async fn tokens(&self) -> f64 {
        self.tokens_sync()
    }

    /// Retry after.
    pub async fn retry_after(&self, amount: f64) -> Duration {
        self.retry_after_sync(amount)
    }
}

/// Thread-safe per-IP sliding-window counter.
///
/// Unlike [`TokenBucket`], the allowance is a log of request timestamps: a client
/// may make at most `limit` requests in any `window` span, so a burst at the end
/// of one window plus a burst at the start of the next cannot hand out twice the
/// configured rate. The log is bounded: expired queues are pruned once the map
/// grows past `prune_at`, and past `max_keys` an unknown client evicts one
/// tracked key. Refusing the new client instead would let a single attacker with
/// an IPv6 /64 (or a spoofed `X-Forwarded-For` behind a trusted proxy) lock every
/// legitimate client out of the whole API by filling the table.
pub struct SlidingWindowLimiter {
    limit: u32,
    window: Duration,
    max_keys: usize,
    prune_at: usize,
    seen: Mutex<std::collections::HashMap<String, std::collections::VecDeque<Instant>>>,
}

/// Most clients tracked by one [`SlidingWindowLimiter`] at once.
const SLIDING_WINDOW_MAX_KEYS: usize = 100_000;
/// Above this size, expired windows are pruned on each new client.
const SLIDING_WINDOW_PRUNE_AT: usize = 10_000;

impl SlidingWindowLimiter {
    /// Create a limiter that allows `limit` requests per `window` per key.
    pub fn new(limit: u32, window: Duration) -> Self {
        Self {
            limit,
            window,
            max_keys: SLIDING_WINDOW_MAX_KEYS,
            prune_at: SLIDING_WINDOW_PRUNE_AT,
            seen: Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// [`SlidingWindowLimiter::new`] with explicit bounds, so the eviction path
    /// can be tested without a hundred thousand clients.
    #[cfg(test)]
    pub fn with_limits(limit: u32, window: Duration, max_keys: usize, prune_at: usize) -> Self {
        Self {
            limit,
            window,
            max_keys,
            prune_at,
            seen: Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// Drop timestamps that already left the window.
    fn expire(queue: &mut std::collections::VecDeque<Instant>, now: Instant, window: Duration) {
        while let Some(front) = queue.front() {
            if now.duration_since(*front) >= window {
                queue.pop_front();
            } else {
                break;
            }
        }
    }

    /// Try to consume one request for `key`.
    /// Returns `(true, Duration::ZERO)` if allowed, or `(false, retry_after)`.
    pub fn try_consume(&self, key: &str, now: Instant) -> (bool, Duration) {
        let mut seen = self.seen.lock();
        if !seen.contains_key(key) {
            if seen.len() >= self.prune_at {
                let window = self.window;
                seen.retain(|_, queue| {
                    Self::expire(queue, now, window);
                    !queue.is_empty()
                });
            }
            if seen.len() >= self.max_keys {
                // Bounded memory without a global lockout: drop one tracked key
                // (map iteration order is unspecified, so the victim is
                // unpredictable) and admit the new client.
                if let Some(victim) = seen.keys().next().cloned() {
                    seen.remove(&victim);
                }
            }
        }
        let window = self.window;
        let queue = seen.entry(key.to_string()).or_default();
        Self::expire(queue, now, window);
        let used = u32::try_from(queue.len()).unwrap_or(u32::MAX);
        if used < self.limit {
            queue.push_back(now);
            (true, Duration::ZERO)
        } else {
            let retry_after = queue
                .front()
                .map(|oldest| (*oldest + window).saturating_duration_since(now))
                .unwrap_or(window);
            (false, retry_after)
        }
    }

    /// Requests counted for `key` inside the current window.
    pub fn hits(&self, key: &str, now: Instant) -> usize {
        let mut seen = self.seen.lock();
        match seen.get_mut(key) {
            Some(queue) => {
                Self::expire(queue, now, self.window);
                queue.len()
            }
            None => 0,
        }
    }

    /// Clients currently tracked.
    pub fn tracked_keys(&self) -> usize {
        self.seen.lock().len()
    }
}

/// Thread-safe per-IP rate limiter using token bucket strategy.
pub struct IpRateLimiter {
    capacity: f64,
    fill_rate: f64,
    buckets: Mutex<std::collections::HashMap<String, TokenBucket>>,
}

impl IpRateLimiter {
    /// Create a new IpRateLimiter.
    /// capacity: max tokens per bucket.
    /// fill_rate: token refill rate per second.
    pub fn new(capacity: f64, fill_rate: f64) -> Self {
        Self {
            capacity,
            fill_rate,
            buckets: Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// Try to consume `amount` tokens for a specific IP.
    /// Returns `(true, Duration::ZERO)` if allowed, or `(false, retry_after)` if limited.
    pub fn try_consume(&self, ip: &str, amount: f64) -> (bool, Duration) {
        const MAX_BUCKETS: usize = 10_000;
        let mut buckets = self.buckets.lock();
        if !buckets.contains_key(ip) && buckets.len() >= MAX_BUCKETS {
            // Evict expired/refilled buckets first to prevent unbounded memory growth.
            let now = Instant::now();
            let cap = self.capacity;
            let rate = self.fill_rate;
            buckets.retain(|_, b| {
                let elapsed = now.duration_since(b.last_fill).as_secs_f64();
                (b.tokens + elapsed * rate) < cap
            });
            if buckets.len() >= MAX_BUCKETS {
                if let Some(oldest_key) = buckets
                    .iter()
                    .min_by_key(|(_, b)| b.last_fill)
                    .map(|(k, _)| k.clone())
                {
                    buckets.remove(&oldest_key);
                }
            }
        }
        let bucket = buckets
            .entry(ip.to_string())
            .or_insert_with(|| TokenBucket::new(self.capacity, self.fill_rate));
        if bucket.try_consume(amount) {
            (true, Duration::ZERO)
        } else {
            let retry_after = bucket.retry_after(amount);
            (false, retry_after)
        }
    }
}

/// Per-caller memory write budget shared by REST and MCP.
pub struct MemoryWriteRateLimiter {
    limiter: Option<IpRateLimiter>,
}

impl MemoryWriteRateLimiter {
    pub fn new(rpm: u32) -> Self {
        Self {
            limiter: (rpm != 0).then(|| IpRateLimiter::new(f64::from(rpm), f64::from(rpm) / 60.0)),
        }
    }

    pub fn check(&self, caller: &str) -> Result<(), Duration> {
        self.check_amount(caller, 1.0)
    }

    /// Consume `amount` units atomically: either the whole batch fits or none
    /// of it does, so a partially charged batch can never be applied.
    pub fn check_amount(&self, caller: &str, amount: f64) -> Result<(), Duration> {
        if let Some(limiter) = &self.limiter {
            let (allowed, retry_after) = limiter.try_consume(caller, amount);
            if !allowed {
                return Err(retry_after);
            }
        }
        Ok(())
    }
}

/// Missing, empty, and unparsable values fall back to 600. Zero disables the limit.
fn configured_memory_write_rpm() -> u32 {
    let Ok(value) = std::env::var("XAVIER_MEMORY_WRITE_RPM") else {
        return 600;
    };
    let value = value.trim();
    if value.is_empty() {
        return 600;
    }
    value.parse::<u32>().unwrap_or(600)
}

struct ActiveMemoryWriteLimiter {
    rpm: u32,
    limiter: MemoryWriteRateLimiter,
}

/// Rebuilt whenever the configured rate changes, so buckets from another rate do not carry over.
static MEMORY_WRITE_RATE_LIMITER: std::sync::Mutex<Option<ActiveMemoryWriteLimiter>> =
    std::sync::Mutex::new(None);

fn lock_memory_write_limiter() -> std::sync::MutexGuard<'static, Option<ActiveMemoryWriteLimiter>> {
    MEMORY_WRITE_RATE_LIMITER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn check_memory_write_rate(caller: &str) -> Result<(), Duration> {
    check_memory_write_rate_amount(caller, 1.0)
}

/// Same limiter, consuming `amount` units in one step (batch writes).
/// Either the whole batch is charged or the call is denied; a denial never
/// leaves a partial charge behind.
pub fn check_memory_write_rate_amount(caller: &str, amount: f64) -> Result<(), Duration> {
    let rpm = configured_memory_write_rpm();
    let mut slot = lock_memory_write_limiter();
    if slot.as_ref().map(|active| active.rpm) != Some(rpm) {
        *slot = Some(ActiveMemoryWriteLimiter {
            rpm,
            limiter: MemoryWriteRateLimiter::new(rpm),
        });
    }
    let active = slot
        .as_ref()
        .expect("memory write limiter is installed for this check");
    active.limiter.check_amount(caller, amount)
}

/// Install a fresh limiter for the current configuration. Tests call this so one
/// case cannot spend another case's budget.
#[cfg(test)]
pub fn reset_memory_write_limiter() {
    let rpm = configured_memory_write_rpm();
    let mut slot = lock_memory_write_limiter();
    *slot = Some(ActiveMemoryWriteLimiter {
        rpm,
        limiter: MemoryWriteRateLimiter::new(rpm),
    });
}

#[derive(Clone)]
pub struct MemoryWriteCallerKey(pub String);

/// Resolve a stable caller key using authenticated identity before transport address.
pub fn memory_write_caller_key(
    token_id: Option<&str>,
    agent_id: Option<&str>,
    subject: Option<&str>,
    ip: Option<std::net::SocketAddr>,
) -> String {
    if let Some(id) = token_id {
        format!("token:{id}")
    } else if let Some(id) = agent_id {
        format!("agent:{id}")
    } else if let Some(id) = subject {
        format!("subject:{id}")
    } else {
        format!(
            "ip:{}",
            ip.map(|addr| addr.ip())
                .unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
        )
    }
}

/// Sliding-window limiter for every route that is not `/auth/*`.
///
/// 100 requests per 60 s per client, the same budget the previous token bucket
/// advertised, but counted as a real sliding window so two bursts cannot add up.
static GLOBAL_HTTP_WINDOW: std::sync::LazyLock<SlidingWindowLimiter> =
    std::sync::LazyLock::new(|| SlidingWindowLimiter::new(100, Duration::from_secs(60)));

/// Sliding-window limiter ESPECIFICO de `/auth/*`, mas estricto que el general.
///
/// El general permite 100 por minuto: medido en vivo, 60 intentos de login seguidos no llegaban a
/// agotarlo y no aparecia ni un 429, con lo que la puerta de la fuerza bruta quedaba abierta. Aqui
/// se usa XAVIER_AUTH_RATE_LIMIT (defecto 20 por minuto): como mucho ese numero de intentos en
/// cualquier ventana de 60 s.
static AUTH_HTTP_WINDOW: std::sync::LazyLock<SlidingWindowLimiter> =
    std::sync::LazyLock::new(|| {
        let rpm = std::env::var("XAVIER_AUTH_RATE_LIMIT")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|v: &u32| *v > 0)
            .unwrap_or(20);
        SlidingWindowLimiter::new(rpm, Duration::from_secs(60))
    });

/// Whether `peer_ip` is listed in `XAVIER_TRUSTED_PROXIES`.
pub fn is_trusted_proxy(peer_ip: std::net::IpAddr) -> bool {
    let Ok(raw) = std::env::var("XAVIER_TRUSTED_PROXIES") else {
        return false;
    };
    raw.split(',')
        .filter_map(|s| s.trim().parse::<std::net::IpAddr>().ok())
        .any(|trusted| trusted == peer_ip)
}

/// Axum rate-limiting middleware mounted by default on API routes.
///
/// Throttles requests per IP with in-memory sliding-window counters: 100 requests
/// per 60 s for regular routes and `XAVIER_AUTH_RATE_LIMIT` (default 20) per 60 s
/// for `/auth/*`. Returns HTTP status 429 Too Many Requests with a Retry-After
/// header when exceeded.
///
/// Each decision is also counted in memory by
/// [`crate::observability::usage_counters`], which persists at most one
/// aggregated row per provider per minute instead of one row per request.
pub async fn rate_limit_middleware(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::http::{header, HeaderValue, StatusCode};
    use axum::response::IntoResponse;
    use axum::Json;

    let peer_ip = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| ci.0.ip());

    #[cfg(test)]
    let client_ip = if let Some(ip) = peer_ip {
        if is_trusted_proxy(ip) {
            req.headers()
                .get("x-forwarded-for")
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.split(',').next())
                .map(|s| s.trim().to_string())
                .or_else(|| {
                    req.headers()
                        .get("x-real-ip")
                        .and_then(|h| h.to_str().ok())
                        .map(|s| s.trim().to_string())
                })
                .unwrap_or_else(|| ip.to_string())
        } else {
            ip.to_string()
        }
    } else if let Some(forwarded) = req
        .headers()
        .get("x-forwarded-for")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(|s| s.trim().to_string())
        .or_else(|| {
            req.headers()
                .get("x-real-ip")
                .and_then(|h| h.to_str().ok())
                .map(|s| s.trim().to_string())
        })
    {
        forwarded
    } else {
        // In unit tests using `oneshot()` without ConnectInfo or explicit test IP headers,
        // avoid sharing a global bucket across unrelated tests.
        return next.run(req).await;
    };

    #[cfg(not(test))]
    let client_ip = if peer_ip.is_some_and(is_trusted_proxy) {
        req.headers()
            .get("x-forwarded-for")
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.split(',').next())
            .map(|s| s.trim().to_string())
            .or_else(|| {
                req.headers()
                    .get("x-real-ip")
                    .and_then(|h| h.to_str().ok())
                    .map(|s| s.trim().to_string())
            })
            .unwrap_or_else(|| {
                peer_ip
                    .map(|ip| ip.to_string())
                    .unwrap_or_else(|| "127.0.0.1".to_string())
            })
    } else {
        peer_ip
            .map(|ip| ip.to_string())
            .unwrap_or_else(|| "127.0.0.1".to_string())
    };

    // /auth/* va contra la ventana estricta; el resto contra la general.
    let (usage_provider, limiter) = if req.uri().path().starts_with("/auth/") {
        (
            crate::observability::usage_counters::HTTP_AUTH_USAGE_PROVIDER,
            &*AUTH_HTTP_WINDOW,
        )
    } else {
        (
            crate::observability::usage_counters::HTTP_API_USAGE_PROVIDER,
            &*GLOBAL_HTTP_WINDOW,
        )
    };
    let (allowed, retry_after) = limiter.try_consume(&client_ip, Instant::now());
    // Count the decision in memory (allowed and rejected alike) so the usage
    // table gets one aggregated row per minute instead of one row per request.
    // Recording also arms the flush/retention loop.
    crate::observability::usage_counters::record_request_usage(usage_provider, 0, !allowed);
    if !allowed {
        let retry_secs = retry_after.as_secs().max(1);
        let mut response = (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({
                "status": "error",
                "message": "Too Many Requests"
            })),
        )
            .into_response();

        response.headers_mut().insert(
            header::RETRY_AFTER,
            HeaderValue::from_str(&retry_secs.to_string())
                .unwrap_or_else(|_| HeaderValue::from_static("1")),
        );
        return response;
    }

    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
        routing::get,
        Router,
    };
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[test]
    fn test_memory_write_rate_per_caller() {
        let limiter = MemoryWriteRateLimiter::new(2);
        assert!(limiter.check("caller-a").is_ok());
        assert!(limiter.check("caller-a").is_ok());
        assert!(limiter.check("caller-a").unwrap_err() > Duration::ZERO);
        assert!(limiter.check("caller-b").is_ok());
        assert!(limiter.check("caller-b").is_ok());
        assert!(limiter.check("caller-b").is_err());
    }

    #[test]
    fn test_sliding_window_limiter_allows_limit_and_recovers_after_the_window() {
        let limiter = SlidingWindowLimiter::new(3, Duration::from_secs(60));
        let start = Instant::now();
        for _ in 0..3 {
            assert!(limiter.try_consume("client", start).0);
        }
        let (allowed, retry_after) = limiter.try_consume("client", start);
        assert!(!allowed, "the fourth request in the window is refused");
        assert!(retry_after > Duration::ZERO && retry_after <= Duration::from_secs(60));
        assert_eq!(limiter.hits("client", start), 3);

        // A different client has its own budget.
        assert!(limiter.try_consume("other", start).0);

        // Once the window passes, the same client is allowed again.
        assert!(
            limiter
                .try_consume("client", start + Duration::from_secs(61))
                .0
        );
        assert_eq!(limiter.hits("client", start + Duration::from_secs(61)), 1);
    }

    #[test]
    fn test_sliding_window_limiter_is_bounded() {
        // max_keys == 2: a third distinct client evicts one tracked key instead
        // of being refused; refusing would turn a full table into a global DoS.
        let limiter = SlidingWindowLimiter::with_limits(5, Duration::from_secs(60), 2, 2);
        let now = Instant::now();
        assert!(limiter.try_consume("a", now).0);
        assert!(limiter.try_consume("b", now).0);
        assert!(
            limiter.try_consume("c", now).0,
            "a new client must not be locked out when the table is full"
        );
        assert_eq!(limiter.tracked_keys(), 2, "the map stays bounded");

        // Once the tracked windows expire, a new client is admitted again.
        let later = now + Duration::from_secs(61);
        assert!(limiter.try_consume("c", later).0);
    }

    /// 1000 requests through the real middleware are counted in memory and the
    /// aggregated flush keeps at most one row per provider per minute.
    #[tokio::test]
    #[serial_test::serial]
    async fn test_middleware_1000_requests_aggregate_into_few_rows() {
        use crate::observability::usage_counters;

        let app = Router::new()
            .route("/v1/aggregate", get(|| async { "ok" }))
            .layer(axum::middleware::from_fn(rate_limit_middleware));

        let provider = usage_counters::HTTP_API_USAGE_PROVIDER;
        let before = usage_counters::minute_usage().total(provider).requests;
        let ip = format!("10.66.77.{}", ulid::Ulid::new());
        for _ in 0..1_000 {
            let req = Request::builder()
                .uri("/v1/aggregate")
                .header("x-forwarded-for", &ip)
                .body(Body::empty())
                .unwrap();
            let _ = app.clone().oneshot(req).await.unwrap();
        }
        let after = usage_counters::minute_usage().total(provider).requests;
        assert!(
            after - before >= 1_000,
            "every request must be counted in memory, allowed or not (delta {})",
            after - before
        );

        // Flush everything that is complete by two minutes from now into a
        // temporary database and check the row invariants.
        let dir = tempfile::tempdir().expect("tempdir");
        let conn =
            rusqlite::Connection::open(dir.path().join("rate-limit-usage.db")).expect("temp db");
        let minute = usage_counters::epoch_minute(std::time::SystemTime::now()) + 2;
        let flush_at = std::time::UNIX_EPOCH
            + Duration::from_secs(u64::try_from(minute).expect("non-negative minute") * 60);
        usage_counters::flush_usage(
            &conn,
            &usage_counters::minute_usage(),
            flush_at,
            usage_counters::DEFAULT_USAGE_RETENTION_DAYS,
            true,
        )
        .expect("aggregated flush");

        let duplicated_minutes: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM (
                     SELECT minute_epoch FROM rate_limit_usage_minute
                     WHERE provider = ?1 GROUP BY minute_epoch HAVING COUNT(*) > 1
                 )",
                [provider],
                |row| row.get(0),
            )
            .expect("duplicate check");
        assert_eq!(duplicated_minutes, 0, "one row per provider per minute");

        let requests: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(requests), 0) FROM rate_limit_usage_minute
                 WHERE provider = ?1",
                [provider],
                |row| row.get(0),
            )
            .expect("sum requests");
        assert!(
            requests >= 1_000,
            "the 1000 counted requests must reach the database, got {requests}"
        );
    }

    #[test]
    fn test_memory_write_rate_disabled() {
        let limiter = MemoryWriteRateLimiter::new(0);
        for _ in 0..1_000 {
            assert!(limiter.check("caller").is_ok());
        }
    }

    #[test]
    fn test_memory_write_caller_identity_precedence() {
        let ip = Some("192.0.2.1:1234".parse().unwrap());
        assert_eq!(
            memory_write_caller_key(Some("a"), Some("b"), Some("c"), ip),
            "token:a"
        );
        assert_eq!(
            memory_write_caller_key(None, Some("b"), Some("c"), ip),
            "agent:b"
        );
        assert_eq!(
            memory_write_caller_key(None, None, Some("c"), ip),
            "subject:c"
        );
        assert_eq!(
            memory_write_caller_key(None, None, None, ip),
            "ip:192.0.2.1"
        );
    }

    #[test]
    #[serial_test::serial]
    fn test_memory_write_rate_rereads_configuration() {
        crate::isolate_test_process!();
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(value) => std::env::set_var("XAVIER_MEMORY_WRITE_RPM", value),
                    None => std::env::remove_var("XAVIER_MEMORY_WRITE_RPM"),
                }
                reset_memory_write_limiter();
            }
        }
        let _restore = Restore(std::env::var_os("XAVIER_MEMORY_WRITE_RPM"));
        let caller = format!("cfg-{}", ulid::Ulid::new());
        std::env::set_var("XAVIER_MEMORY_WRITE_RPM", "1");
        reset_memory_write_limiter();
        assert!(check_memory_write_rate(&caller).is_ok());
        assert!(check_memory_write_rate(&caller).is_err());
        std::env::set_var("XAVIER_MEMORY_WRITE_RPM", "");
        assert!(
            check_memory_write_rate(&caller).is_ok(),
            "empty configuration falls back to the default and starts a new budget"
        );
        std::env::set_var("XAVIER_MEMORY_WRITE_RPM", "not-a-number");
        assert!(check_memory_write_rate(&caller).is_ok());
        std::env::set_var("XAVIER_MEMORY_WRITE_RPM", "0");
        for _ in 0..20 {
            assert!(check_memory_write_rate(&caller).is_ok());
        }
    }

    #[tokio::test]
    async fn test_rate_limiter_try_consume() {
        let limiter = RateLimiter::new(2.0, 1.0);
        assert!(limiter.try_consume(1.0).await);
        assert!(limiter.try_consume(1.0).await);
        assert!(!limiter.try_consume(1.0).await);
        assert!(limiter.retry_after(1.0).await > Duration::ZERO);
    }

    #[tokio::test]
    async fn test_rate_limit_middleware_429_retry_after() {
        let app = Router::new()
            .route("/test", get(|| async { "ok" }))
            .layer(axum::middleware::from_fn(rate_limit_middleware));

        let unique_ip = format!("10.99.88.{}", ulid::Ulid::new().to_string());

        let mut hit_429 = false;
        let mut retry_after_header = None;

        for _ in 0..105 {
            let req = Request::builder()
                .uri("/test")
                .header("x-forwarded-for", &unique_ip)
                .body(Body::empty())
                .unwrap();

            let response = app.clone().oneshot(req).await.unwrap();
            if response.status() == StatusCode::TOO_MANY_REQUESTS {
                hit_429 = true;
                if let Some(h) = response.headers().get("retry-after") {
                    retry_after_header = Some(h.to_str().unwrap().to_string());
                }
                break;
            }
        }

        assert!(hit_429, "Expected 429 status after 100 requests");
        assert!(retry_after_header.is_some(), "Expected Retry-After header");
    }

    /// El cubo de `/auth/*` debe cortar antes que el general.
    ///
    /// El general (capacidad 100) no corta 25 peticiones seguidas; el de /auth si, porque su tope
    /// por defecto es 20 por minuto. Es la diferencia entre tener puerta y no tenerla.
    #[tokio::test]
    async fn test_auth_tiene_cubo_mas_estricto_que_el_general() {
        use axum::http::StatusCode;

        let app = Router::new()
            .route("/auth/login", get(|| async { "ok" }))
            .route("/v1/otra", get(|| async { "ok" }))
            .layer(axum::middleware::from_fn(rate_limit_middleware));

        let ip = format!("10.77.66.{}", ulid::Ulid::new());
        let mut codigos = Vec::new();
        for _ in 0..25 {
            let req = Request::builder()
                .uri("/auth/login")
                .header("x-forwarded-for", &ip)
                .body(Body::empty())
                .unwrap();
            codigos.push(app.clone().oneshot(req).await.unwrap().status());
        }
        assert!(
            codigos.contains(&StatusCode::TOO_MANY_REQUESTS),
            "el cubo de /auth no corto en 25 intentos: {codigos:?}"
        );

        // El mismo numero de peticiones a una ruta normal NO se corta: el general permite 100.
        let ip2 = format!("10.77.55.{}", ulid::Ulid::new());
        let mut normales = Vec::new();
        for _ in 0..25 {
            let req = Request::builder()
                .uri("/v1/otra")
                .header("x-forwarded-for", &ip2)
                .body(Body::empty())
                .unwrap();
            normales.push(app.clone().oneshot(req).await.unwrap().status());
        }
        assert!(
            normales.iter().all(|c| *c == StatusCode::OK),
            "el cubo general no deberia cortar 25 peticiones: {normales:?}"
        );
    }
}
