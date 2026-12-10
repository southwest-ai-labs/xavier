//! Provider rate limiting and token bucket implementation.
//!
//! Implements per-provider rate limiting with configurable RPM/TPM
//! limits, token bucket throttling, and back-pressure for API calls.

use anyhow::Result;
use jiff::{Span, Timestamp};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use tracing::warn;

use crate::codebase::connection_manager::ConnectionManager;
use crate::domain::proxy::types::{ApiTier, ProviderKind, ProviderQuota};
use crate::ports::outbound::schema_init::SchemaInitializer;

/// Env var for the `rate_limit_usage` retention window, in days (#4148).
/// Unset, empty or unparsable falls back to [`DEFAULT_RETENTION_DAYS`];
/// `0` disables pruning.
pub const RATE_LIMIT_RETENTION_DAYS_ENV: &str = "XAVIER_RATE_LIMIT_RETENTION_DAYS";
/// Default retention for aggregated usage rows (#4148): 7 days.
pub const DEFAULT_RETENTION_DAYS: u64 = 7;

/// Retention window from the environment; see [`RATE_LIMIT_RETENTION_DAYS_ENV`].
pub fn retention_days_from_env() -> u64 {
    let Ok(value) = std::env::var(RATE_LIMIT_RETENTION_DAYS_ENV) else {
        return DEFAULT_RETENTION_DAYS;
    };
    let value = value.trim();
    if value.is_empty() {
        return DEFAULT_RETENTION_DAYS;
    }
    match value.parse::<u64>() {
        Ok(days) => days,
        Err(_) => {
            warn!(
                "invalid {RATE_LIMIT_RETENTION_DAYS_ENV}={value:?}; falling back to {DEFAULT_RETENTION_DAYS} days"
            );
            DEFAULT_RETENTION_DAYS
        }
    }
}

/// Minute bucket key for an aggregated usage row: one row per provider per
/// minute, keyed by the minute-truncated timestamp (#4148).
fn minute_bucket(ts: Timestamp) -> String {
    ts.strftime("%Y-%m-%d %H:%M:00").to_string()
}

/// In-memory sliding-window counters (#4148), shared by every
/// `RateLimitManager` instance for the same project so the HTTP middleware
/// (`check_rpm_limit` + `track_request`) counts from memory instead of
/// recounting persisted rows on each request. Keyed by `(project_id,
/// provider)`; entries older than the window are pruned on access and the
/// map/queues are capped so spoofed identifiers cannot grow it without bound.
type SlidingWindows = HashMap<(String, String), VecDeque<Instant>>;

static SLIDING_WINDOWS: LazyLock<Mutex<SlidingWindows>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Serializes [`RateLimitManager::reserve_rpm_limit`] across the persisted
/// read and the in-memory recording (#4148 review B4): without it, two
/// concurrent reservations on a cold process (empty in-memory window) could
/// both read the same persisted count and both take the last slot. Held
/// across an await, so this is a Tokio mutex, not the sliding-window lock.
static RPM_RESERVE_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));

const SLIDING_WINDOW: Duration = Duration::from_secs(60);
const SLIDING_MAX_KEYS: usize = 10_000;
const SLIDING_MAX_EVENTS_PER_KEY: usize = 100_000;

fn sliding_lock() -> std::sync::MutexGuard<'static, SlidingWindows> {
    SLIDING_WINDOWS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn prune_window(queue: &mut VecDeque<Instant>, now: Instant) {
    while queue
        .front()
        .is_some_and(|t| now.duration_since(*t) >= SLIDING_WINDOW)
    {
        queue.pop_front();
    }
}

/// Push one event into the sliding window under an already-held lock.
/// Returns `false` only when the key cap is full of live windows and this
/// project/provider cannot be tracked yet.
fn sliding_push(
    windows: &mut SlidingWindows,
    project_id: &str,
    provider: &str,
    now: Instant,
) -> bool {
    let key = (project_id.to_string(), provider.to_string());
    if !windows.contains_key(&key) && windows.len() >= SLIDING_MAX_KEYS {
        windows.retain(|_, q| {
            prune_window(q, now);
            !q.is_empty()
        });
        if windows.len() >= SLIDING_MAX_KEYS {
            return false;
        }
    }
    let queue = windows.entry(key).or_default();
    prune_window(queue, now);
    while queue.len() >= SLIDING_MAX_EVENTS_PER_KEY {
        queue.pop_front();
    }
    queue.push_back(now);
    true
}

fn record_in_memory(project_id: &str, provider: &str) {
    let now = Instant::now();
    let mut windows = sliding_lock();
    sliding_push(&mut windows, project_id, provider, now);
}

/// Reserve one in-memory slot when `max(persisted, in_memory) < limit`.
/// The count check and the push happen under the same lock acquisition, so
/// concurrent pre-flight reservations cannot both take the last slot (#4148
/// review B4). Returns whether the slot was reserved.
fn try_reserve_in_memory(project_id: &str, provider: &str, persisted: i64, limit: usize) -> bool {
    let now = Instant::now();
    let mut windows = sliding_lock();
    let key = (project_id.to_string(), provider.to_string());
    let in_memory = match windows.get_mut(&key) {
        Some(queue) => {
            prune_window(queue, now);
            queue.len() as i64
        }
        None => 0,
    };
    if persisted.max(in_memory) >= limit as i64 {
        return false;
    }
    sliding_push(&mut windows, project_id, provider, now)
}

/// Drop the sliding-window queue for an identifier (used by `reset`).
fn clear_in_memory(project_id: &str, provider: &str) {
    let mut windows = sliding_lock();
    windows.remove(&(project_id.to_string(), provider.to_string()));
}

/// Requests recorded in memory for `provider` inside the sliding window.
/// Returns 0 when this process has tracked nothing for the identifier, in
/// which case callers fall back to the persisted aggregate.
fn sliding_count(project_id: &str, provider: &str) -> usize {
    let now = Instant::now();
    let mut windows = sliding_lock();
    let key = (project_id.to_string(), provider.to_string());
    match windows.get_mut(&key) {
        Some(queue) => {
            prune_window(queue, now);
            queue.len()
        }
        None => 0,
    }
}

/// Merge legacy duplicate `(provider, timestamp)` usage rows into one row
/// per group, inside a single transaction (#4148 review): sums
/// `tokens_used`/`cost_usd`/`cache_hits`/`request_count` (legacy rows
/// without the column count as 1), `is_error` is the max, and `status_code`
/// keeps the latest row's status. Without this merge the unique index
/// cannot be created on a production table that already has duplicates,
/// `INSERT OR IGNORE` would always insert, and aggregation would silently
/// stop working while the table keeps growing.
fn merge_duplicate_usage_rows(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    let merged = conn.execute_batch(
        "BEGIN IMMEDIATE;
         CREATE TEMP TABLE rate_limit_usage_merged AS
         SELECT u.provider AS provider,
                u.timestamp AS timestamp,
                COALESCE(SUM(COALESCE(u.tokens_used, 0)), 0) AS tokens_used,
                COALESCE(SUM(COALESCE(u.cost_usd, 0.0)), 0.0) AS cost_usd,
                (SELECT u2.status_code FROM rate_limit_usage u2
                  WHERE u2.provider = u.provider AND u2.timestamp = u.timestamp
                  ORDER BY u2.id DESC LIMIT 1) AS status_code,
                COALESCE(MAX(COALESCE(u.is_error, 0)), 0) AS is_error,
                COALESCE(SUM(COALESCE(u.cache_hits, 0)), 0) AS cache_hits,
                COALESCE(SUM(COALESCE(u.request_count, 1)), 0) AS request_count
         FROM rate_limit_usage u
         GROUP BY u.provider, u.timestamp;
         DELETE FROM rate_limit_usage;
         INSERT INTO rate_limit_usage
             (provider, timestamp, tokens_used, cost_usd, status_code, is_error, cache_hits, request_count)
         SELECT provider, timestamp, tokens_used, cost_usd, status_code, is_error, cache_hits, request_count
         FROM rate_limit_usage_merged;
         DROP TABLE rate_limit_usage_merged;
         COMMIT;",
    );
    match merged {
        Ok(()) => Ok(()),
        Err(e) => {
            // Best effort: leave no half-applied merge transaction behind.
            let _ = conn.execute_batch("ROLLBACK;");
            Err(e)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaStatus {
    pub provider: String,
    pub used_hourly: usize,
    pub used_today: usize,
    pub used_weekly: usize,
    pub used_monthly: usize,
    pub weekly_quota: usize,
    pub cache_hits: usize,
    pub rate_limited_until: Option<Timestamp>,
    pub last_update: Timestamp,
}

pub struct RateLimitManager {
    project_id: String,
}

impl Default for RateLimitManager {
    fn default() -> Self {
        Self::new_with_project("metrics")
    }
}

impl RateLimitManager {
    /// Creates a new RateLimitManager, connecting to the metrics database.
    /// Logs a warning if the connection fails (non-fatal for rate limiting).
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a new RateLimitManager with a specific project ID for testing or isolation.
    pub fn new_with_project(project_id: &str) -> Self {
        if let Err(e) = ConnectionManager::global().connect(project_id, ".") {
            warn!(
                "RateLimitManager failed to connect to {} DB: {}",
                project_id, e
            );
        }
        Self {
            project_id: project_id.to_string(),
        }
    }

    /// Checks if a provider is currently rate limited.
    ///
    /// The read error is returned, never flattened to `false`: `false` means
    /// "not limited", which downstream callers read as permission to proceed.
    /// Swallowing the error here is what made `QuotaTracker::check` answer
    /// "allowed" when the metrics DB was unreachable.
    pub async fn check(&self, provider: &str) -> Result<bool> {
        let status = self.get_status(provider).await?;
        Ok(status
            .rate_limited_until
            .is_some_and(|until| until > Timestamp::now()))
    }

    /// Checks if a lease token has exceeded the rate limit (default 100 req/min).
    pub async fn check_lease_rate_limit(
        &self,
        lease_token: &str,
        limit_per_min: usize,
    ) -> Result<bool> {
        self.check_rpm_limit(&format!("lease:{}", lease_token), limit_per_min)
            .await
    }

    /// Checks if a generic identifier has exceeded its requests-per-minute (RPM) limit.
    ///
    /// The persisted side sums `request_count` over the aggregated
    /// per-minute rows (#4148); the in-memory sliding window tracked by
    /// [`Self::track_request`] is merged in with `max` so a request counted
    /// in this process is never double-counted with its persisted row, and a
    /// fresh process (empty window) still sees rows persisted earlier. The
    /// database is always probed first: a failed read propagates as an
    /// error instead of becoming "0 used" (fail-closed, as before).
    pub async fn check_rpm_limit(&self, identifier: &str, limit: usize) -> Result<bool> {
        self.check_rpm_limit_at(identifier, limit, Timestamp::now())
            .await
    }

    /// Persisted requests in the RPM window for `now`. The lower bound is
    /// bucket-granular (#4148 review B2): `timestamp >= minute_bucket(now -
    /// 60s)`, never `timestamp > now - 60s`. Rows are stored per minute
    /// bucket, so a strict `> now-60s` cut discards most of the previous
    /// minute's bucket for up to ~60 s after each rollover — exactly when a
    /// restarted process has an empty in-memory window and relies on the
    /// persisted side. The bucket cut is conservative (it can count a bucket
    /// up to a minute longer than the strict window), never an undercount.
    async fn persisted_rpm_count(&self, identifier: &str, now: Timestamp) -> Result<i64> {
        let window_start = minute_bucket(now - Span::new().minutes(1));
        let db_identifier = identifier.to_string();
        ConnectionManager::global()
            .with_conn(&self.project_id, move |conn| {
                // `request_count` is added by schema init only (never on the
                // request hot path); a missing column fails here and the
                // error propagates instead of becoming an implicit allow.
                // A failed read must not become "0 requests used": that is the
                // same fail-open the lease call site now refuses to make.
                // Propagate the error and let the caller decide.
                let count: i64 = conn.query_row(
                    "SELECT COALESCE(SUM(COALESCE(request_count, 1)), 0) FROM rate_limit_usage
                 WHERE provider = ?1 AND timestamp >= ?2",
                    params![db_identifier, window_start],
                    |row| row.get(0),
                )?;

                Ok(count)
            })
            .await
    }

    /// [`Self::check_rpm_limit`] against an explicit `now` (persisted side
    /// only; the in-memory side always uses the real clock). Exists so the
    /// minute-rollover regression can be driven deterministically (#4148
    /// review B2), without waiting for a wall-clock boundary.
    async fn check_rpm_limit_at(
        &self,
        identifier: &str,
        limit: usize,
        now: Timestamp,
    ) -> Result<bool> {
        let persisted = self.persisted_rpm_count(identifier, now).await?;
        let in_memory = sliding_count(&self.project_id, identifier) as i64;
        let count = persisted.max(in_memory);
        Ok(count < limit as i64)
    }

    /// Reserve one RPM slot in memory if `max(persisted, in_memory) < limit`
    /// (#4148 review B4). The capacity check and the in-memory recording are
    /// one locked section, so concurrent pre-flight checks cannot both take
    /// the last slot. A successful reservation is counted in memory exactly
    /// once (by this call); the matching post-flight persist is
    /// [`Self::track_reserved_request`], which must not record again.
    /// `Ok(false)` records nothing. A failed persisted read propagates.
    pub async fn reserve_rpm_limit(&self, identifier: &str, limit: usize) -> Result<bool> {
        let _reservation_guard = RPM_RESERVE_LOCK.lock().await;
        let persisted = self
            .persisted_rpm_count(identifier, Timestamp::now())
            .await?;
        Ok(try_reserve_in_memory(
            &self.project_id,
            identifier,
            persisted,
            limit,
        ))
    }

    /// Resets the rate limit for a provider (clears cooldown and the
    /// in-memory sliding window for the identifier).
    pub async fn reset(&self, provider: &str) -> Result<()> {
        let provider = provider.to_string();
        let conn_provider = provider.clone();
        ConnectionManager::global()
            .with_conn(&self.project_id, move |conn| {
                conn.execute(
                    "UPDATE provider_quotas SET rate_limited_until = NULL WHERE provider = ?1",
                    params![conn_provider],
                )?;
                Ok(())
            })
            .await?;
        clear_in_memory(&self.project_id, &provider);
        Ok(())
    }

    /// Track request.
    ///
    /// Persists into the single aggregated row for (`provider`, current
    /// minute) instead of appending one row per request (#4148): the row is
    /// created with `INSERT OR IGNORE` and then accumulated in place
    /// (`tokens_used`, `cost_usd`, `cache_hits`, `request_count`), so at
    /// most one row per provider per minute is written. The request is also
    /// recorded in the in-memory sliding window (only after the persisted
    /// write succeeds, so a failed write records nothing and lease callers
    /// keep denying instead of counting a phantom request). `status_code`
    /// keeps the latest status seen in the bucket.
    pub async fn track_request(
        &self,
        provider: &str,
        tokens: usize,
        status: u16,
        cost_usd: f64,
        is_cache_hit: bool,
    ) -> Result<()> {
        self.persist_request(provider, tokens, status, cost_usd, is_cache_hit)
            .await?;
        record_in_memory(&self.project_id, provider);
        Ok(())
    }

    /// Persist a request that was already counted in memory by a successful
    /// [`Self::reserve_rpm_limit`] (#4148 review B4): writes the aggregated
    /// row exactly once and does **not** record in memory again, so one
    /// proxied request increments the persisted count and the in-memory
    /// count by exactly 1 each. If the persist fails, the reservation stays
    /// counted in memory until it ages out of the 60 s window (conservative:
    /// it can only throttle, never undercount), and the error is returned
    /// for the caller to log — the pre-B4 middleware logged pre-track and
    /// post-track failures at warn level, and post-flight failures keep
    /// that visibility.
    pub async fn track_reserved_request(
        &self,
        provider: &str,
        tokens: usize,
        status: u16,
        cost_usd: f64,
        is_cache_hit: bool,
    ) -> Result<()> {
        self.persist_request(provider, tokens, status, cost_usd, is_cache_hit)
            .await
    }

    /// The persisted half of [`Self::track_request`]: accumulate into the
    /// single aggregated row for (`provider`, current minute). The
    /// `COALESCE` guards keep a legacy row with NULL accumulators from
    /// poisoning the bucket forever (`NULL + n` stays NULL, #4148 review
    /// B3); `status_code` keeps the latest status seen in the bucket.
    async fn persist_request(
        &self,
        provider: &str,
        tokens: usize,
        status: u16,
        cost_usd: f64,
        is_cache_hit: bool,
    ) -> Result<()> {
        let provider = provider.to_string();
        let bucket = minute_bucket(Timestamp::now());

        ConnectionManager::global()
            .with_conn(&self.project_id, {
                let provider = provider.clone();
                move |conn| {
                    conn.execute(
                        "INSERT OR IGNORE INTO rate_limit_usage
                         (provider, timestamp, tokens_used, cost_usd, status_code, is_error, cache_hits, request_count)
                         VALUES (?1, ?2, 0, 0.0, ?3, ?4, 0, 0)",
                        params![
                            provider,
                            bucket,
                            status as i64,
                            (status >= 400) as i64,
                        ],
                    )?;
                    conn.execute(
                        "UPDATE rate_limit_usage
                         SET tokens_used = COALESCE(tokens_used, 0) + ?1,
                             cost_usd = COALESCE(cost_usd, 0.0) + ?2,
                             status_code = ?3,
                             is_error = MAX(is_error, ?4),
                             cache_hits = COALESCE(cache_hits, 0) + ?5,
                             request_count = COALESCE(request_count, 0) + 1
                         WHERE provider = ?6 AND timestamp = ?7",
                        params![
                            tokens as i64,
                            cost_usd,
                            status as i64,
                            (status >= 400) as i64,
                            is_cache_hit as i64,
                            provider,
                            bucket,
                        ],
                    )?;

                    if status == 429 {
                        // Default cooldown of 5 minutes if not specified
                        let until = Timestamp::now() + Span::new().minutes(5);
                        conn.execute(
                            "INSERT INTO provider_quotas (provider, rate_limited_until)
                             VALUES (?1, ?2)
                             ON CONFLICT(provider) DO UPDATE SET rate_limited_until = ?2",
                            params![provider, until.to_string()],
                        )?;
                    }

                    Ok(())
                }
            })
            .await
    }

    /// Get status.
    pub async fn get_status(&self, provider: &str) -> Result<QuotaStatus> {
        let now = Timestamp::now();
        let hour_ago = now - Span::new().hours(1);
        let day_ago = now - Span::new().hours(24);
        let week_ago = now - Span::new().hours(7 * 24);
        let month_ago = now - Span::new().hours(30 * 24);
        let provider = provider.to_string();

        ConnectionManager::global().with_conn(&self.project_id, move |conn| {
            let (used_hourly, used_today, used_weekly, used_monthly, cache_hits) = conn.query_row(
                "SELECT
                    COALESCE(SUM(CASE WHEN timestamp > ?1 THEN tokens_used ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN timestamp > ?2 THEN tokens_used ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN timestamp > ?3 THEN tokens_used ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN timestamp > ?4 THEN tokens_used ELSE 0 END), 0),
                    COALESCE(SUM(cache_hits), 0)
                 FROM rate_limit_usage
                 WHERE provider = ?5",
                params![
                    hour_ago.strftime("%Y-%m-%d %H:%M:%S%.f").to_string(),
                    day_ago.strftime("%Y-%m-%d %H:%M:%S%.f").to_string(),
                    week_ago.strftime("%Y-%m-%d %H:%M:%S%.f").to_string(),
                    month_ago.strftime("%Y-%m-%d %H:%M:%S%.f").to_string(),
                    provider,
                ],
                |row| Ok((
                    row.get::<_, i64>(0).unwrap_or(0),
                    row.get::<_, i64>(1).unwrap_or(0),
                    row.get::<_, i64>(2).unwrap_or(0),
                    row.get::<_, i64>(3).unwrap_or(0),
                    row.get::<_, i64>(4).unwrap_or(0),
                ))
            ).unwrap_or((0, 0, 0, 0, 0));

            let (rate_limited_until, weekly_quota) = conn.query_row(
                "SELECT rate_limited_until, COALESCE(weekly_quota, 1000000) FROM provider_quotas WHERE provider = ?1",
                params![provider],
                |row| {
                    let until_str: Option<String> = row.get(0).ok();
                    let until = until_str.and_then(|s| s.parse::<Timestamp>().ok());
                    let quota = row.get::<_, i64>(1).unwrap_or(1000000) as usize;
                    Ok((until, quota))
                }
            ).unwrap_or((None, 1000000));

            Ok(QuotaStatus {
                provider,
                used_hourly: used_hourly as usize,
                used_today: used_today as usize,
                used_weekly: used_weekly as usize,
                used_monthly: used_monthly as usize,
                weekly_quota,
                cache_hits: cache_hits as usize,
                rate_limited_until,
                last_update: now,
            })
        }).await
    }

    /// Get daily summary.
    pub async fn get_daily_summary(&self, provider: &str) -> Result<serde_json::Value> {
        let now = Timestamp::now();
        let day_ago = now - Span::new().hours(24);
        let provider_id = provider.to_string();

        let requests = ConnectionManager::global()
            .with_conn(&self.project_id, move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT timestamp, tokens_used, status_code,
                            COALESCE(request_count, 1), COALESCE(cache_hits, 0)
                     FROM rate_limit_usage
                 WHERE provider = ?1 AND timestamp > ?2
                 ORDER BY timestamp ASC",
                )?;

                let mut rows = stmt.query(params![
                    provider_id,
                    day_ago.strftime("%Y-%m-%d %H:%M:%S%.f").to_string()
                ])?;
                let mut internal_requests = Vec::new();

                while let Some(row) = rows.next()? {
                    let ts_str: String = row.get(0)?;
                    let ts = ts_str
                        .parse::<Timestamp>()
                        .unwrap_or_else(|_| Timestamp::now());

                    let tokens: i64 = row.get(1)?;
                    let status: i64 = row.get(2)?;
                    let request_count: i64 = row.get(3)?;
                    let cache_hits: i64 = row.get(4)?;

                    // Rows are aggregated per minute (#4148): each entry is
                    // one minute bucket carrying its `requests` count.
                    internal_requests.push(serde_json::json!({
                        "ts": ts,
                        "tokens": tokens,
                        "status": status as u16,
                        "requests": request_count,
                        "cache_hits": cache_hits,
                    }));
                }
                Ok(internal_requests)
            })
            .await?;

        let total: i64 = requests
            .iter()
            .map(|r| r["requests"].as_i64().unwrap_or(1))
            .sum();
        let tokens: i64 = requests
            .iter()
            .map(|r| r["tokens"].as_i64().unwrap_or(0))
            .sum();

        let status = self.get_status(provider).await?;

        Ok(serde_json::json!({
            "requests": requests,
            "daily_total": total,
            "daily_tokens": tokens,
            "rate_limited": status.rate_limited_until.is_some_and(|until| until > now),
            "cooldown_until": status.rate_limited_until,
        }))
    }

    /// Is quota low.
    pub async fn is_quota_low(&self, provider: &str) -> Result<bool> {
        let status = self.get_status(provider).await?;
        if status.weekly_quota == 0 {
            return Ok(false);
        }

        let used_ratio = status.used_weekly as f32 / status.weekly_quota as f32;
        Ok(used_ratio > 0.9)
    }

    /// Report 429.
    pub async fn report_429(&self, provider: &str, cooldown_minutes: i64) -> Result<()> {
        let until = Timestamp::now() + Span::new().minutes(cooldown_minutes);
        let provider = provider.to_string();
        ConnectionManager::global()
            .with_conn(&self.project_id, move |conn| {
                conn.execute(
                    "INSERT INTO provider_quotas (provider, rate_limited_until)
                 VALUES (?1, ?2)
                 ON CONFLICT(provider) DO UPDATE SET rate_limited_until = ?2",
                    params![provider, until.to_string()],
                )?;
                Ok(())
            })
            .await
    }

    /// Get all providers.
    pub async fn get_all_providers(&self) -> Result<Vec<String>> {
        ConnectionManager::global()
            .with_conn(&self.project_id, move |conn| {
                let mut stmt = conn.prepare("SELECT DISTINCT provider FROM rate_limit_usage")?;
                let mut rows = stmt.query(())?;
                let mut providers = Vec::new();
                while let Some(row) = rows.next()? {
                    if let Ok(p) = row.get::<_, String>(0) {
                        providers.push(p);
                    }
                }
                Ok(providers)
            })
            .await
    }

    /// Delete aggregated usage rows older than the configured retention
    /// window ([#4148](https://github.com/southwest-ai-labs/xavier/issues/4148)).
    ///
    /// The window comes from [`retention_days_from_env`]
    /// (`XAVIER_RATE_LIMIT_RETENTION_DAYS`, default 7 days, `0` disables).
    /// Returns the number of rows deleted. Failures are logged at error
    /// level and propagated, never swallowed: a retention loop that cannot
    /// prune must be observable instead of letting the table grow silently.
    pub async fn prune_expired_usage(&self) -> Result<usize> {
        let result = self
            .prune_usage_older_than(retention_days_from_env(), Timestamp::now())
            .await;
        if let Err(e) = &result {
            tracing::error!("rate-limit usage retention prune failed: {e}");
        }
        result
    }

    /// Delete usage rows whose minute bucket is older than
    /// `now - retention_days`. `0` disables pruning (deletes nothing).
    /// The `timestamp` index created in `init_schema_async` supports the
    /// cutoff scan (#4148).
    pub async fn prune_usage_older_than(
        &self,
        retention_days: u64,
        now: Timestamp,
    ) -> Result<usize> {
        if retention_days == 0 {
            return Ok(0);
        }
        let hours = i64::try_from(retention_days)
            .ok()
            .and_then(|d| d.checked_mul(24))
            .ok_or_else(|| {
                anyhow::anyhow!("retention window out of range: {retention_days} days")
            })?;
        let cutoff = now - Span::new().hours(hours);
        let cutoff_str = cutoff.strftime("%Y-%m-%d %H:%M:%S%.f").to_string();

        ConnectionManager::global()
            .with_conn(&self.project_id, move |conn| {
                let deleted = conn.execute(
                    "DELETE FROM rate_limit_usage WHERE timestamp < ?1",
                    params![cutoff_str],
                )?;
                Ok(deleted)
            })
            .await
    }

    /// Update manual limit.
    pub async fn update_manual_limit(&self, provider: &str, percentage: f32) -> Result<()> {
        let provider = provider.to_string();
        ConnectionManager::global().with_conn(&self.project_id, move |conn| {
            conn.execute(
                "INSERT INTO provider_quotas (provider, manual_limit_percentage, last_manual_update)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(provider) DO UPDATE SET manual_limit_percentage = ?2, last_manual_update = ?3",
                params![provider, percentage as f64, Timestamp::now().to_string()],
            )?;
            Ok(())
        }).await
    }

    /// Update quota.
    pub async fn update_quota(&self, quota: ProviderQuota) -> Result<()> {
        let provider_name = quota.provider.as_str().to_string();
        let api_tier =
            serde_json::to_string(&quota.api_tier).unwrap_or_else(|_| "Unknown".to_string());
        let resets_at = quota.resets_at.map(|dt| dt.to_string());
        let last_checked = quota.last_checked.to_string();

        // Warning logic for 80%+ usage
        if let Some(limit) = quota.requests_limit {
            if let Some(rem) = quota.requests_remaining {
                if limit > 0 && (limit - rem) as f32 / limit as f32 >= 0.8 {
                    warn!(
                        "Provider {} is reaching request limit: {}/{} remaining",
                        provider_name, rem, limit
                    );
                }
            }
        }
        if let Some(limit) = quota.tokens_limit {
            if let Some(rem) = quota.tokens_remaining {
                if limit > 0 && (limit - rem) as f32 / limit as f32 >= 0.8 {
                    warn!(
                        "Provider {} is reaching token limit: {}/{} remaining",
                        provider_name, rem, limit
                    );
                }
            }
        }

        ConnectionManager::global()
            .with_conn(&self.project_id, move |conn| {
                conn.execute(
                    "INSERT INTO provider_quotas (
                        provider, api_tier, requests_remaining, tokens_remaining,
                        requests_limit, tokens_limit, resets_at, last_checked
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                    ON CONFLICT(provider) DO UPDATE SET
                        api_tier = ?2,
                        requests_remaining = ?3,
                        tokens_remaining = ?4,
                        requests_limit = ?5,
                        tokens_limit = ?6,
                        resets_at = ?7,
                        last_checked = ?8",
                    params![
                        provider_name,
                        api_tier,
                        quota.requests_remaining,
                        quota.tokens_remaining,
                        quota.requests_limit,
                        quota.tokens_limit,
                        resets_at,
                        last_checked,
                    ],
                )?;
                Ok(())
            })
            .await
    }

    /// Get all quotas.
    pub async fn get_all_quotas(&self) -> Result<Vec<ProviderQuota>> {
        ConnectionManager::global()
            .with_conn(&self.project_id, move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT provider, api_tier, requests_remaining, tokens_remaining,
                            requests_limit, tokens_limit, resets_at, last_checked
                     FROM provider_quotas",
                )?;
                let mut rows = stmt.query([])?;
                let mut quotas = Vec::new();

                while let Some(row) = rows.next()? {
                    let provider_str: String = row.get(0)?;
                    let tier_str: String = row.get(1).unwrap_or_else(|_| "\"Unknown\"".to_string());
                    let resets_at_str: Option<String> = row.get(6).ok();
                    let last_checked_str: String =
                        row.get(7).unwrap_or_else(|_| Timestamp::now().to_string());

                    let provider = ProviderKind::from_str(&provider_str);
                    let api_tier: ApiTier =
                        serde_json::from_str(&tier_str).unwrap_or(ApiTier::Unknown);
                    let resets_at = resets_at_str.and_then(|s| s.parse::<Timestamp>().ok());
                    let last_checked = last_checked_str
                        .parse::<Timestamp>()
                        .unwrap_or_else(|_| Timestamp::now());

                    quotas.push(ProviderQuota {
                        provider,
                        api_tier,
                        requests_remaining: row.get(2).ok(),
                        tokens_remaining: row.get(3).ok(),
                        requests_limit: row.get(4).ok(),
                        tokens_limit: row.get(5).ok(),
                        resets_at,
                        last_checked,
                    });
                }
                Ok(quotas)
            })
            .await
    }

    /// Init schema async.
    pub async fn init_schema_async(&self) -> Result<()> {
        ConnectionManager::global()
            .with_conn(&self.project_id, move |conn| {
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS rate_limit_usage (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    provider TEXT NOT NULL,
                    timestamp DATETIME DEFAULT (strftime('%Y-%m-%d %H:%M:%f', 'now')),
                    tokens_used INTEGER DEFAULT 0,
                    cost_usd REAL DEFAULT 0.0,
                    status_code INTEGER,
                    is_error BOOLEAN DEFAULT 0,
                    cache_hits INTEGER DEFAULT 0,
                    request_count INTEGER DEFAULT 1
                );
                CREATE TABLE IF NOT EXISTS provider_quotas (
                    provider TEXT PRIMARY KEY,
                    rate_limited_until DATETIME,
                    manual_limit_percentage REAL DEFAULT 0.0,
                    last_manual_update DATETIME,
                    weekly_quota INTEGER DEFAULT 1000000,
                    api_tier TEXT,
                    requests_remaining INTEGER,
                    tokens_remaining INTEGER,
                    requests_limit INTEGER,
                    tokens_limit INTEGER,
                    resets_at DATETIME,
                    last_checked DATETIME
                );",
                )?;

                // Defensive column migrations
                let _ = conn.execute(
                    "ALTER TABLE rate_limit_usage ADD COLUMN cache_hits INTEGER DEFAULT 0",
                    (),
                );
                let _ = conn.execute(
                    "ALTER TABLE rate_limit_usage ADD COLUMN cost_usd REAL DEFAULT 0.0",
                    (),
                );
                let _ = conn.execute(
                    "ALTER TABLE rate_limit_usage ADD COLUMN request_count INTEGER DEFAULT 1",
                    (),
                );
                // One aggregated row per provider per minute (#4148): the
                // unique index enforces it and the timestamp index supports
                // the retention cutoff scan. A legacy production table can
                // already hold duplicate (provider, timestamp) rows, which
                // refuse the index; merge those duplicates inside one
                // transaction (sums preserved) and retry, instead of
                // logging the failure and letting INSERT OR IGNORE silently
                // degrade to one row per request forever.
                const UNIQUE_SQL: &str = "CREATE UNIQUE INDEX IF NOT EXISTS \
                    idx_rate_limit_usage_provider_timestamp \
                    ON rate_limit_usage(provider, timestamp)";
                if let Err(e) = conn.execute(UNIQUE_SQL, ()) {
                    tracing::warn!(
                        "rate_limit_usage unique index refused ({e}); merging duplicate \
                         (provider, timestamp) rows and retrying"
                    );
                    // Fail closed (#4148 review B3): without the unique index
                    // `INSERT OR IGNORE` in `persist_request` always inserts,
                    // so aggregation silently degrades to one row per request
                    // and the table grows again. Boot must fail instead of
                    // running in that state, so a failed merge or a failed
                    // retry is an error, never Ok-plus-a-log-line.
                    merge_duplicate_usage_rows(conn).map_err(|merge_err| {
                        anyhow::anyhow!(
                            "rate_limit_usage duplicate merge failed ({merge_err}); \
                             unique index refused ({e})"
                        )
                    })?;
                    conn.execute(UNIQUE_SQL, ()).map_err(|retry_err| {
                        anyhow::anyhow!(
                            "rate_limit_usage unique index still not created after \
                             duplicate merge: {retry_err}"
                        )
                    })?;
                }
                if let Err(e) = conn.execute(
                    "CREATE INDEX IF NOT EXISTS idx_rate_limit_usage_timestamp
                     ON rate_limit_usage(timestamp)",
                    (),
                ) {
                    tracing::error!("rate_limit_usage timestamp index not created: {e}");
                }
                let _ = conn.execute(
                    "ALTER TABLE provider_quotas ADD COLUMN weekly_quota INTEGER DEFAULT 1000000",
                    (),
                );
                let _ = conn.execute("ALTER TABLE provider_quotas ADD COLUMN api_tier TEXT", ());
                let _ = conn.execute(
                    "ALTER TABLE provider_quotas ADD COLUMN requests_remaining INTEGER",
                    (),
                );
                let _ = conn.execute(
                    "ALTER TABLE provider_quotas ADD COLUMN tokens_remaining INTEGER",
                    (),
                );
                let _ = conn.execute(
                    "ALTER TABLE provider_quotas ADD COLUMN requests_limit INTEGER",
                    (),
                );
                let _ = conn.execute(
                    "ALTER TABLE provider_quotas ADD COLUMN tokens_limit INTEGER",
                    (),
                );
                let _ = conn.execute(
                    "ALTER TABLE provider_quotas ADD COLUMN resets_at DATETIME",
                    (),
                );
                let _ = conn.execute(
                    "ALTER TABLE provider_quotas ADD COLUMN last_checked DATETIME",
                    (),
                );

                Ok(())
            })
            .await
    }
}

/// Compatibility wrapper for token-based quota tracking.
pub struct TokenQuotaTracker {
    manager: RateLimitManager,
}

impl TokenQuotaTracker {
    /// New.
    pub fn new(manager: RateLimitManager) -> Self {
        Self { manager }
    }

    /// Increment.
    pub async fn increment(&self, provider: &str, tokens: usize) -> Result<()> {
        self.manager
            .track_request(provider, tokens, 200, 0.0, false)
            .await
    }
}

/// Compatibility wrapper for general quota checking.
pub struct QuotaTracker {
    manager: RateLimitManager,
}

impl QuotaTracker {
    /// New.
    pub fn new(manager: RateLimitManager) -> Self {
        Self { manager }
    }

    /// Check.
    ///
    /// `Ok(true)` means the provider may be used. A failed read is propagated
    /// as an error; it is never converted into permission.
    pub async fn check(&self, provider: &str) -> Result<bool> {
        Ok(!self.manager.check(provider).await?)
    }
}

impl SchemaInitializer for RateLimitManager {
    fn init_schema(&self) -> Result<()> {
        match tokio::runtime::Handle::try_current() {
            Ok(_) => tokio::task::block_in_place(|| {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .build()
                    .map_err(|e| anyhow::anyhow!("failed to create temporary runtime: {}", e))?;
                rt.block_on(self.init_schema_async())
            }),
            Err(_) => {
                let runtime = tokio::runtime::Runtime::new()
                    .map_err(|e| anyhow::anyhow!("failed to create tokio runtime: {}", e))?;
                runtime.block_on(self.init_schema_async())
            }
        }
    }
}

/// `check` used to answer `false` ("not limited") when `get_status` failed, and
/// `QuotaTracker` turned that into "allowed". These tests drive a real failing
/// read: the project's SQLite path is a directory, so the pool cannot open it.
#[cfg(test)]
mod fail_closed_tests {
    use super::{QuotaTracker, RateLimitManager};
    use crate::codebase::connection_manager::ConnectionManager;

    fn manager_with_unreadable_db() -> (RateLimitManager, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let not_a_db = dir.path().join("not_a_db");
        std::fs::create_dir(&not_a_db).expect("create directory");
        let project_id = format!("ratelimit_fail_closed_{}", ulid::Ulid::new());
        ConnectionManager::global()
            .connect_with_path(&project_id, not_a_db)
            .expect_err("a directory cannot be opened as a SQLite database");
        (RateLimitManager { project_id }, dir)
    }

    #[tokio::test]
    async fn check_propagates_the_read_error_instead_of_answering_not_limited() {
        let (manager, _dir) = manager_with_unreadable_db();
        let err = manager
            .check("openai")
            .await
            .expect_err("an unreadable limiter must be an error, not `false`");
        assert!(!err.to_string().is_empty());
    }

    #[tokio::test]
    async fn quota_tracker_never_answers_allowed_on_error() {
        let (manager, _dir) = manager_with_unreadable_db();
        let tracker = QuotaTracker::new(manager);
        let decision = tracker.check("openai").await;
        assert!(
            decision.is_err(),
            "a broken limiter must not answer `Ok(true)` (allowed), got {decision:?}"
        );
    }
}

/// #4148: aggregated per-minute rows, retention pruning and env parsing.
/// These tests run against isolated project databases (unique project ids),
/// never the production metrics DB.
#[cfg(test)]
mod retention_aggregation_tests {
    use super::{
        minute_bucket, retention_days_from_env, sliding_count, RateLimitManager,
        DEFAULT_RETENTION_DAYS, RATE_LIMIT_RETENTION_DAYS_ENV,
    };
    use crate::codebase::connection_manager::ConnectionManager;
    use jiff::{Span, Timestamp};
    use rusqlite::params;

    async fn setup_manager() -> (RateLimitManager, String) {
        // `test_` prefix: routed to an isolated per-run DB file (see
        // `is_test_only_id`); any other prefix would share codebase.db.
        let project_id = format!("test_ratelimit_retention_{}", ulid::Ulid::new());
        let manager = RateLimitManager::new_with_project(&project_id);
        manager.init_schema_async().await.unwrap();
        (manager, project_id)
    }

    #[tokio::test]
    async fn rate_limit_1000_requests_produce_at_most_two_rows_per_provider_per_minute() {
        let (manager, project_id) = setup_manager().await;
        let provider = "agg-provider";

        for _ in 0..1_000 {
            manager
                .track_request(provider, 1, 200, 0.0, false)
                .await
                .unwrap();
        }

        let provider_owned = provider.to_string();
        let (rows, requests, tokens): (i64, i64, i64) = ConnectionManager::global()
            .with_conn(&project_id, move |conn| {
                let row = conn.query_row(
                    "SELECT COUNT(*), COALESCE(SUM(COALESCE(request_count, 1)), 0),
                            COALESCE(SUM(tokens_used), 0)
                     FROM rate_limit_usage WHERE provider = ?1",
                    params![provider_owned],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
                Ok(row)
            })
            .await
            .unwrap();

        assert!(
            (1..=2).contains(&rows),
            "1000 requests in one minute must persist at most two aggregated rows, got {rows}"
        );
        assert_eq!(requests, 1_000, "aggregated request_count must total 1000");
        assert_eq!(tokens, 1_000, "aggregated tokens_used must total 1000");

        // The in-memory sliding window sees the same 1000 requests.
        assert!(
            !manager.check_rpm_limit(provider, 1_000).await.unwrap(),
            "1000 requests in the window must exhaust a limit of 1000"
        );
        assert!(
            manager.check_rpm_limit(provider, 1_001).await.unwrap(),
            "1000 requests in the window must fit a limit of 1001"
        );

        let status = manager.get_status(provider).await.unwrap();
        assert_eq!(status.used_hourly, 1_000);
    }

    #[tokio::test]
    async fn rate_limit_retention_deletes_rows_older_than_the_window() {
        let (manager, project_id) = setup_manager().await;
        let provider = "ret-provider";
        let now = Timestamp::now();
        let old_bucket = minute_bucket(now - Span::new().hours(10 * 24));
        let recent_bucket = minute_bucket(now);

        {
            let provider_owned = provider.to_string();
            ConnectionManager::global()
                .with_conn(&project_id, move |conn| {
                    for (bucket, tokens) in [(&old_bucket, 5i64), (&recent_bucket, 7i64)] {
                        conn.execute(
                            "INSERT INTO rate_limit_usage
                             (provider, timestamp, tokens_used, request_count)
                             VALUES (?1, ?2, ?3, 1)",
                            params![provider_owned, bucket, tokens],
                        )?;
                    }
                    Ok(())
                })
                .await
                .unwrap();
        }

        // The retention query is backed by timestamp indexes (#4148).
        let indexes: i64 = ConnectionManager::global()
            .with_conn(&project_id, |conn| {
                let count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name IN
                     ('idx_rate_limit_usage_timestamp', 'idx_rate_limit_usage_provider_timestamp')",
                    (),
                    |r| r.get(0),
                )?;
                Ok(count)
            })
            .await
            .unwrap();
        assert_eq!(
            indexes, 2,
            "timestamp and provider/timestamp indexes must exist"
        );

        let deleted = manager.prune_usage_older_than(7, now).await.unwrap();
        assert_eq!(
            deleted, 1,
            "only the 10-day-old row is outside the 7-day window"
        );

        let remaining: i64 = ConnectionManager::global()
            .with_conn(&project_id, |conn| {
                let count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM rate_limit_usage WHERE provider = 'ret-provider'",
                    (),
                    |r| r.get(0),
                )?;
                Ok(count)
            })
            .await
            .unwrap();
        assert_eq!(remaining, 1, "the recent row must survive retention");

        // A zero window disables pruning entirely.
        assert_eq!(manager.prune_usage_older_than(0, now).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn rate_limit_init_merges_legacy_duplicates_and_creates_unique_index() {
        let (manager, project_id) = setup_manager().await;
        let provider = "dup-provider";
        let ts = "2026-01-01 00:00:00";

        // Simulate a legacy production table: duplicates exist and the
        // unique index does not (it could never have been created yet).
        {
            let provider_owned = provider.to_string();
            ConnectionManager::global()
                .with_conn(&project_id, move |conn| {
                    conn.execute(
                        "DROP INDEX IF EXISTS idx_rate_limit_usage_provider_timestamp",
                        (),
                    )?;
                    for (tokens, cost, status, is_error, cache, req) in [
                        (10_i64, 0.1_f64, 200_i64, 0_i64, 1_i64, 1_i64),
                        (20_i64, 0.2_f64, 429_i64, 1_i64, 2_i64, 2_i64),
                    ] {
                        conn.execute(
                            "INSERT INTO rate_limit_usage
                             (provider, timestamp, tokens_used, cost_usd, status_code, is_error, cache_hits, request_count)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                            params![provider_owned, ts, tokens, cost, status, is_error, cache, req],
                        )?;
                    }
                    Ok(())
                })
                .await
                .unwrap();
        }

        manager.init_schema_async().await.unwrap();

        let provider_owned = provider.to_string();
        let (index_count, row_count, tokens, cost, status, is_error, cache, requests): (
            i64,
            i64,
            i64,
            f64,
            i64,
            i64,
            i64,
            i64,
        ) = ConnectionManager::global()
            .with_conn(&project_id, move |conn| {
                let indexes: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND \
                     name = 'idx_rate_limit_usage_provider_timestamp'",
                    (),
                    |r| r.get(0),
                )?;
                let row = conn.query_row(
                    "SELECT COUNT(*), COALESCE(SUM(tokens_used), 0), COALESCE(SUM(cost_usd), 0.0), \
                            MAX(status_code), MAX(is_error), COALESCE(SUM(cache_hits), 0), \
                            COALESCE(SUM(request_count), 0) \
                     FROM rate_limit_usage WHERE provider = ?1 AND timestamp = ?2",
                    params![provider_owned, ts],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                        ))
                    },
                )?;
                Ok((indexes, row.0, row.1, row.2, row.3, row.4, row.5, row.6))
            })
            .await
            .unwrap();

        assert_eq!(
            index_count, 1,
            "unique index must exist after merging legacy duplicates"
        );
        assert_eq!(row_count, 1, "duplicates must merge into a single row");
        assert_eq!(tokens, 30);
        assert!(
            (cost - 0.3).abs() < 1e-9,
            "cost_usd sums preserved, got {cost}"
        );
        assert_eq!(status, 429, "status_code keeps the latest row's status");
        assert_eq!(is_error, 1);
        assert_eq!(cache, 3);
        assert_eq!(requests, 3, "request_count sums preserved");
    }

    #[test]
    #[serial_test::serial]
    fn rate_limit_retention_env_defaults_to_seven_days_and_zero_disables() {
        let previous = std::env::var_os(RATE_LIMIT_RETENTION_DAYS_ENV);
        let restore = |previous: &Option<std::ffi::OsString>| match previous {
            Some(v) => std::env::set_var(RATE_LIMIT_RETENTION_DAYS_ENV, v),
            None => std::env::remove_var(RATE_LIMIT_RETENTION_DAYS_ENV),
        };

        std::env::remove_var(RATE_LIMIT_RETENTION_DAYS_ENV);
        assert_eq!(retention_days_from_env(), DEFAULT_RETENTION_DAYS);
        assert_eq!(DEFAULT_RETENTION_DAYS, 7);

        std::env::set_var(RATE_LIMIT_RETENTION_DAYS_ENV, "3");
        assert_eq!(retention_days_from_env(), 3);

        std::env::set_var(RATE_LIMIT_RETENTION_DAYS_ENV, "0");
        assert_eq!(
            retention_days_from_env(),
            0,
            "zero disables retention pruning"
        );

        std::env::set_var(RATE_LIMIT_RETENTION_DAYS_ENV, "not-a-number");
        assert_eq!(retention_days_from_env(), DEFAULT_RETENTION_DAYS);

        std::env::set_var(RATE_LIMIT_RETENTION_DAYS_ENV, "");
        assert_eq!(retention_days_from_env(), DEFAULT_RETENTION_DAYS);

        restore(&previous);
    }

    /// #4148 review B2: the persisted RPM window is bucket-granular
    /// (`timestamp >= minute_bucket(now - 60s)`), so the previous minute's
    /// bucket still counts in full just after rollover — when a fresh
    /// process has an empty in-memory window — and stops counting once the
    /// bucket exits the widened window.
    #[tokio::test]
    async fn rate_limit_previous_minute_bucket_counts_until_it_exits_the_window() {
        let (manager, project_id) = setup_manager().await;
        let provider = "rollover-provider";
        let bucket = "2026-01-01 12:00:00";

        {
            let provider_owned = provider.to_string();
            ConnectionManager::global()
                .with_conn(&project_id, move |conn| {
                    conn.execute(
                        "INSERT INTO rate_limit_usage
                         (provider, timestamp, tokens_used, request_count)
                         VALUES (?1, ?2, 0, 5)",
                        params![provider_owned, bucket],
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
        }

        // 12:01:05: widened lower bound is bucket(12:00:05) = 12:00:00, so
        // the seeded previous-minute bucket (5 requests) still counts. The
        // old strict `timestamp > now-60s` cut (12:00:05) excluded it.
        let just_after_rollover: Timestamp = "2026-01-01T12:01:05Z".parse().unwrap();
        assert!(
            !manager
                .check_rpm_limit_at(provider, 5, just_after_rollover)
                .await
                .unwrap(),
            "5 requests in the previous-minute bucket must exhaust a limit of 5 just after rollover"
        );
        assert!(
            manager
                .check_rpm_limit_at(provider, 6, just_after_rollover)
                .await
                .unwrap(),
            "5 requests in the previous-minute bucket must fit a limit of 6"
        );

        // 12:02:00: lower bound is bucket(12:01:00) = 12:01:00, so the
        // 12:00 bucket has exited the widened window.
        let after_exit: Timestamp = "2026-01-01T12:02:00Z".parse().unwrap();
        assert!(
            manager
                .check_rpm_limit_at(provider, 5, after_exit)
                .await
                .unwrap(),
            "the 12:00 bucket must no longer count once it exits the widened window"
        );
    }

    /// #4148 review B3: when duplicates exist and the merge cannot run, the
    /// unique index still cannot be created and init must fail closed
    /// instead of returning Ok and silently multiplying rows. The legacy
    /// table here is missing the `status_code` column the merge reads, so
    /// the merge transaction itself fails.
    #[tokio::test]
    async fn rate_limit_init_without_unique_index_fails_closed_instead_of_multiplying_rows() {
        let (manager, project_id) = setup_manager().await;
        let provider = "broken-index-provider";
        let ts = "2026-02-02 00:00:00";

        {
            let provider_owned = provider.to_string();
            ConnectionManager::global()
                .with_conn(&project_id, move |conn| {
                    conn.execute(
                        "DROP INDEX IF EXISTS idx_rate_limit_usage_provider_timestamp",
                        (),
                    )?;
                    conn.execute(
                        "ALTER TABLE rate_limit_usage DROP COLUMN status_code",
                        (),
                    )?;
                    for req in [1_i64, 2_i64] {
                        conn.execute(
                            "INSERT INTO rate_limit_usage
                             (provider, timestamp, tokens_used, cost_usd, is_error, cache_hits, request_count)
                             VALUES (?1, ?2, 3, 0.1, 0, 0, ?3)",
                            params![provider_owned, ts, req],
                        )?;
                    }
                    Ok(())
                })
                .await
                .unwrap();
        }

        let err = manager
            .init_schema_async()
            .await
            .expect_err("init must fail closed when the unique index cannot be created");
        assert!(
            err.to_string().contains("rate_limit_usage"),
            "init error must name the broken index/merge, got: {err}"
        );

        let track_err = manager
            .track_request(provider, 1, 200, 0.0, false)
            .await
            .expect_err("track must error against a table without its schema");
        assert!(!track_err.to_string().is_empty());

        // The duplicates were neither merged away nor multiplied: still the
        // same two rows carrying the same total request_count.
        let provider_owned = provider.to_string();
        let (rows, requests): (i64, i64) = ConnectionManager::global()
            .with_conn(&project_id, move |conn| {
                let row = conn.query_row(
                    "SELECT COUNT(*), COALESCE(SUM(request_count), 0)
                     FROM rate_limit_usage WHERE provider = ?1",
                    params![provider_owned],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                Ok(row)
            })
            .await
            .unwrap();
        assert_eq!(rows, 2, "failed init must not merge or multiply rows");
        assert_eq!(
            requests, 3,
            "failed init must preserve request_count totals"
        );
    }

    /// #4148 review B3: a legacy aggregated row with NULL accumulators must
    /// absorb the next increment instead of staying NULL forever.
    #[tokio::test]
    async fn rate_limit_track_accumulates_onto_null_legacy_accumulators() {
        let (manager, project_id) = setup_manager().await;
        let provider = "null-acc-provider";
        let bucket = minute_bucket(Timestamp::now());

        {
            let provider_owned = provider.to_string();
            ConnectionManager::global()
                .with_conn(&project_id, move |conn| {
                    conn.execute(
                        "INSERT INTO rate_limit_usage
                         (provider, timestamp, tokens_used, cost_usd, status_code, is_error, cache_hits, request_count)
                         VALUES (?1, ?2, NULL, NULL, 200, 0, NULL, NULL)",
                        params![provider_owned, bucket],
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
        }

        manager
            .track_request(provider, 5, 200, 0.5, true)
            .await
            .unwrap();

        let provider_owned = provider.to_string();
        let (tokens, cost, cache, requests): (i64, f64, i64, i64) = ConnectionManager::global()
            .with_conn(&project_id, move |conn| {
                let row = conn.query_row(
                    "SELECT COALESCE(SUM(COALESCE(tokens_used, 0)), 0),
                            COALESCE(SUM(COALESCE(cost_usd, 0.0)), 0.0),
                            COALESCE(SUM(COALESCE(cache_hits, 0)), 0),
                            COALESCE(SUM(COALESCE(request_count, 0)), 0)
                     FROM rate_limit_usage WHERE provider = ?1",
                    params![provider_owned],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )?;
                Ok(row)
            })
            .await
            .unwrap();
        assert_eq!(tokens, 5, "NULL tokens_used must accumulate from 0");
        assert!(
            (cost - 0.5).abs() < 1e-9,
            "NULL cost_usd must accumulate from 0, got {cost}"
        );
        assert_eq!(cache, 1, "NULL cache_hits must accumulate from 0");
        assert_eq!(requests, 1, "NULL request_count must accumulate from 0");
    }

    /// #4148 review B4: one reservation plus its reserved post-flight persist
    /// counts exactly once in memory and exactly once persisted, and a
    /// concurrent second reservation cannot take the same last slot.
    #[tokio::test]
    async fn rate_limit_reserve_then_track_reserved_counts_exactly_once() {
        let (manager, project_id) = setup_manager().await;
        let provider = "reserve-provider";

        assert!(
            manager.reserve_rpm_limit(provider, 1).await.unwrap(),
            "the first reservation must take the only slot"
        );
        assert!(
            !manager.reserve_rpm_limit(provider, 1).await.unwrap(),
            "a concurrent second reservation must be refused the same slot"
        );

        manager
            .track_reserved_request(provider, 7, 201, 0.25, false)
            .await
            .unwrap();

        let provider_owned = provider.to_string();
        let (rows, requests, tokens, status): (i64, i64, i64, i64) = ConnectionManager::global()
            .with_conn(&project_id, move |conn| {
                let row = conn.query_row(
                    "SELECT COUNT(*), COALESCE(SUM(COALESCE(request_count, 0)), 0),
                            COALESCE(SUM(COALESCE(tokens_used, 0)), 0),
                            COALESCE(MAX(status_code), 0)
                     FROM rate_limit_usage WHERE provider = ?1",
                    params![provider_owned],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )?;
                Ok(row)
            })
            .await
            .unwrap();
        assert_eq!(
            rows, 1,
            "one reserved request must persist one aggregated row"
        );
        assert_eq!(requests, 1, "persisted request_count must be exactly 1");
        assert_eq!(tokens, 7);
        assert_eq!(
            status, 201,
            "persisted status must be the real post-flight status"
        );

        assert_eq!(
            sliding_count(&project_id, provider),
            1,
            "in-memory count must be exactly 1 after reserve + reserved persist"
        );
        assert!(
            !manager.check_rpm_limit(provider, 1).await.unwrap(),
            "1 counted request must exhaust a limit of 1"
        );
        assert!(
            manager.check_rpm_limit(provider, 2).await.unwrap(),
            "1 counted request must fit a limit of 2"
        );
    }

    /// #4148 review B4: concurrent reservations serialize, so exactly one
    /// of many simultaneous pre-flights takes the only slot.
    #[tokio::test]
    async fn rate_limit_concurrent_reservations_take_only_one_last_slot() {
        let (manager, _project_id) = setup_manager().await;
        let manager = std::sync::Arc::new(manager);
        let provider = "concurrent-reserve-provider";

        let mut handles = Vec::new();
        for _ in 0..8 {
            let manager = manager.clone();
            handles.push(tokio::spawn(async move {
                manager.reserve_rpm_limit(provider, 1).await.unwrap()
            }));
        }
        let mut successes = 0_usize;
        for handle in handles {
            if handle.await.unwrap() {
                successes += 1;
            }
        }
        assert_eq!(
            successes, 1,
            "exactly one concurrent reservation must take the only slot"
        );
    }

    /// `reset` also drops the identifier from the in-memory sliding window.
    #[tokio::test]
    async fn rate_limit_reset_clears_the_sliding_window() {
        let (manager, project_id) = setup_manager().await;
        let provider = "reset-provider";

        manager
            .track_request(provider, 1, 200, 0.0, false)
            .await
            .unwrap();
        assert_eq!(sliding_count(&project_id, provider), 1);

        manager.reset(provider).await.unwrap();
        assert_eq!(
            sliding_count(&project_id, provider),
            0,
            "reset must clear the sliding-window queue"
        );
    }
}
