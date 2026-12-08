//! In-process LLM proxy usage counters (Ola 3 / issue #578).
//!
//! Complements `RateLimitManager` persistence with a cheap, process-local
//! snapshot for `/v1/account/usage` and `/v1/usage`.
//!
//! ## Aggregated usage rows (issue #4148)
//!
//! Request counters live in memory ([`MinuteUsageAggregator`]) and are persisted
//! as **at most one row per provider per minute** in `rate_limit_usage_minute`,
//! so a thousand requests inside a minute cost one row instead of a thousand.
//! [`purge_usage_rows`] deletes rows older than a configurable window
//! (`XAVIER_RATE_LIMIT_RETENTION_DAYS`, default 7 days, `0` keeps them forever)
//! and `idx_rate_limit_usage_minute_retention` supports that query. Persistence
//! failures are counted in [`usage_persist_stats`] and logged, never swallowed.

use parking_lot::{Mutex, RwLock};
use rusqlite::{params, Connection};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Per-provider aggregated usage.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct ProviderUsage {
    pub requests: u64,
    pub tokens: u64,
    pub errors: u64,
    pub cost_usd: f64,
}

/// Point-in-time snapshot of proxy usage (cheap clone).
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct UsageSnapshot {
    pub by_provider: HashMap<String, ProviderUsage>,
    pub memory_fallback_hits: u64,
    pub fallback_chain_hops: u64,
    pub total_requests: u64,
    pub total_tokens: u64,
    pub total_errors: u64,
    pub total_cost_usd: f64,
}

/// Thread-safe shared counters for the proxy path.
#[derive(Debug, Default)]
pub struct UsageCounters {
    inner: RwLock<UsageSnapshot>,
}

impl UsageCounters {
    /// New.
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(UsageSnapshot::default()),
        }
    }

    /// Shared.
    pub fn shared() -> Arc<Self> {
        Arc::new(Self::new())
    }

    /// Record success.
    pub fn record_success(&self, provider: &str, tokens: u64, cost_usd: f64) {
        let mut snap = self.inner.write();
        {
            let entry = snap.by_provider.entry(provider.to_string()).or_default();
            entry.requests = entry.requests.saturating_add(1);
            entry.tokens = entry.tokens.saturating_add(tokens);
            entry.cost_usd += cost_usd;
        }
        snap.total_requests = snap.total_requests.saturating_add(1);
        snap.total_tokens = snap.total_tokens.saturating_add(tokens);
        snap.total_cost_usd += cost_usd;
        drop(snap);
        // Same request, aggregated per minute for the persisted usage rows.
        record_request_usage(provider, tokens, false);
    }

    /// Record error.
    pub fn record_error(&self, provider: &str) {
        let mut snap = self.inner.write();
        {
            let entry = snap.by_provider.entry(provider.to_string()).or_default();
            entry.errors = entry.errors.saturating_add(1);
            // Count failed attempts as requests for visibility.
            entry.requests = entry.requests.saturating_add(1);
        }
        snap.total_errors = snap.total_errors.saturating_add(1);
        snap.total_requests = snap.total_requests.saturating_add(1);
        drop(snap);
        record_request_usage(provider, 0, true);
    }

    /// Record fallback hop.
    pub fn record_fallback_hop(&self) {
        let mut snap = self.inner.write();
        snap.fallback_chain_hops = snap.fallback_chain_hops.saturating_add(1);
    }

    /// Record memory fallback.
    pub fn record_memory_fallback(&self) {
        let mut snap = self.inner.write();
        snap.memory_fallback_hits = snap.memory_fallback_hits.saturating_add(1);
    }

    /// Snapshot.
    pub fn snapshot(&self) -> UsageSnapshot {
        self.inner.read().clone()
    }
}

// ---------------------------------------------------------------------------
// Aggregated usage rows (issue #4148)
// ---------------------------------------------------------------------------

/// Environment variable holding the retention window, in days, for aggregated
/// usage rows. Empty or unparsable values fall back to
/// [`DEFAULT_USAGE_RETENTION_DAYS`]; `0` keeps rows forever.
pub const USAGE_RETENTION_DAYS_ENV: &str = "XAVIER_RATE_LIMIT_RETENTION_DAYS";

/// Retention window applied when [`USAGE_RETENTION_DAYS_ENV`] is unset.
pub const DEFAULT_USAGE_RETENTION_DAYS: u64 = 7;

/// Project id of the database that owns `rate_limit_usage_minute`.
const METRICS_PROJECT: &str = "metrics";

/// Provider name the HTTP middleware uses for non-auth routes.
pub const HTTP_API_USAGE_PROVIDER: &str = "http:api";

/// Provider name the HTTP middleware uses for `/auth/*`.
pub const HTTP_AUTH_USAGE_PROVIDER: &str = "http:auth";

const SECS_PER_MINUTE: u64 = 60;
const MINUTES_PER_DAY: i64 = 24 * 60;

/// Minimum gap between two persistence attempts.
const FLUSH_INTERVAL_SECS: u64 = 30;

/// Minimum gap between two retention passes. The pass also runs on the first
/// flush of the process, so a restarted node does not keep old rows for an hour.
const RETENTION_INTERVAL_SECS: u64 = 3600;

/// Completed minutes held in memory before the oldest is dropped. A healthy
/// process flushes every [`FLUSH_INTERVAL_SECS`], so this only bounds the damage
/// of a long database outage.
const MAX_PENDING_MINUTES: usize = 120;

/// Create the aggregated usage table and its retention index when missing.
///
/// Replays the aggregated-usage DDL
/// ([`crate::storage::migrations::RATE_LIMIT_USAGE_MINUTE_DDL`], also applied by
/// migration v7) on the metrics database, which is opened outside the
/// struct-based migration path.
pub fn ensure_usage_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(crate::storage::migrations::RATE_LIMIT_USAGE_MINUTE_DDL)
}

/// One aggregated (provider, minute) bucket.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MinuteUsage {
    pub requests: u64,
    pub errors: u64,
    pub tokens: u64,
}

impl MinuteUsage {
    /// Saturating accumulation, so a counter can never wrap.
    fn add(&mut self, other: Self) {
        self.requests = self.requests.saturating_add(other.requests);
        self.errors = self.errors.saturating_add(other.errors);
        self.tokens = self.tokens.saturating_add(other.tokens);
    }
}

/// A row handed to [`write_usage_rows`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AggregatedUsageRow {
    pub provider: String,
    pub minute: i64,
    pub usage: MinuteUsage,
}

/// What one persistence pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FlushReport {
    pub rows_written: usize,
    pub rows_purged: usize,
}

/// Process-wide accumulation of per-provider, per-minute usage.
///
/// Nothing here touches the database: the request path only takes one mutex and
/// bumps counters, and a single flush (at most one every [`FLUSH_INTERVAL_SECS`])
/// turns completed minutes into rows.
#[derive(Debug, Default)]
pub struct MinuteUsageAggregator {
    inner: Mutex<HashMap<String, ProviderMinutes>>,
}

#[derive(Debug, Default)]
struct ProviderMinutes {
    /// The minute currently being counted.
    open: Option<(i64, MinuteUsage)>,
    /// Minutes that are over but not persisted yet.
    completed: VecDeque<(i64, MinuteUsage)>,
    /// Monotonic count, never reset by a flush. Used for observability and so
    /// tests can measure a delta without depending on the wall clock.
    total: MinuteUsage,
}

impl MinuteUsageAggregator {
    /// New.
    pub fn new() -> Self {
        Self::default()
    }

    /// Shared.
    pub fn shared() -> Arc<Self> {
        Arc::new(Self::new())
    }

    /// Count one bucket. Out-of-order minutes (a backward clock step) fold into
    /// the open minute instead of creating a future-dated row.
    pub fn record(&self, provider: &str, minute: i64, usage: MinuteUsage) {
        if usage == MinuteUsage::default() {
            return;
        }
        let mut inner = self.inner.lock();
        let entry = inner.entry(provider.to_string()).or_default();
        entry.total.add(usage);
        match &mut entry.open {
            Some((open_minute, open)) if minute <= *open_minute => open.add(usage),
            _ => {
                if let Some(open) = entry.open.take() {
                    entry.completed.push_back(open);
                    while entry.completed.len() > MAX_PENDING_MINUTES {
                        entry.completed.pop_front();
                        DROPPED_MINUTES.fetch_add(1, Ordering::Relaxed);
                    }
                }
                entry.open = Some((minute, usage));
            }
        }
    }

    /// Remove every minute that ended before `now_minute` and return it as rows.
    pub fn drain_completed(&self, now_minute: i64) -> Vec<AggregatedUsageRow> {
        let mut inner = self.inner.lock();
        let mut rows = Vec::new();
        for (provider, entry) in inner.iter_mut() {
            if entry
                .open
                .as_ref()
                .is_some_and(|(minute, _)| *minute < now_minute)
            {
                if let Some(open) = entry.open.take() {
                    entry.completed.push_back(open);
                }
            }
            let mut keep = VecDeque::with_capacity(entry.completed.len());
            for (minute, usage) in entry.completed.drain(..) {
                if minute < now_minute {
                    rows.push(AggregatedUsageRow {
                        provider: provider.clone(),
                        minute,
                        usage,
                    });
                } else {
                    keep.push_back((minute, usage));
                }
            }
            entry.completed = keep;
        }
        rows.sort_by(|a, b| {
            a.provider
                .cmp(&b.provider)
                .then_with(|| a.minute.cmp(&b.minute))
        });
        rows
    }

    /// Minute currently being counted for `provider`, if any.
    pub fn open_minute(&self, provider: &str) -> Option<i64> {
        self.inner
            .lock()
            .get(provider)
            .and_then(|entry| entry.open.as_ref().map(|(minute, _)| *minute))
    }

    /// Buckets held in memory for `provider`: the open minute plus completed ones.
    pub fn pending_minutes(&self, provider: &str) -> usize {
        self.inner
            .lock()
            .get(provider)
            .map(|entry| entry.completed.len() + usize::from(entry.open.is_some()))
            .unwrap_or(0)
    }

    /// Monotonic count for `provider` since process start.
    pub fn total(&self, provider: &str) -> MinuteUsage {
        self.inner
            .lock()
            .get(provider)
            .map(|entry| entry.total)
            .unwrap_or_default()
    }

    /// True when some provider still holds a bucket that was never persisted.
    pub fn has_pending(&self) -> bool {
        self.inner
            .lock()
            .values()
            .any(|entry| entry.open.is_some() || !entry.completed.is_empty())
    }
}

static MINUTE_USAGE: LazyLock<Arc<MinuteUsageAggregator>> =
    LazyLock::new(MinuteUsageAggregator::shared);

/// The process-wide aggregator shared by the HTTP middleware and the proxy path.
pub fn minute_usage() -> Arc<MinuteUsageAggregator> {
    Arc::clone(&MINUTE_USAGE)
}

/// Epoch minute (UTC) of an instant.
pub fn epoch_minute(at: SystemTime) -> i64 {
    unix_secs(at)
        .checked_div(SECS_PER_MINUTE)
        .and_then(|minutes| i64::try_from(minutes).ok())
        .unwrap_or(i64::MAX)
}

/// Interval in epoch seconds between the start of the epoch and `at`.
fn unix_secs(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// Record one request against the process-wide aggregator.
pub fn record_request_usage(provider: &str, tokens: u64, is_error: bool) {
    record_request_usage_at(provider, epoch_minute(SystemTime::now()), tokens, is_error);
}

/// [`record_request_usage`] with an explicit minute, for tests and for callers
/// that already placed the request on the clock.
pub fn record_request_usage_at(provider: &str, minute: i64, tokens: u64, is_error: bool) {
    let usage = MinuteUsage {
        requests: 1,
        errors: if is_error { 1 } else { 0 },
        tokens,
    };
    minute_usage().record(provider, minute, usage);
    // Any recorded usage arms the flush/retention loop, so it runs whichever
    // rate-limit middleware the deployment mounts. Cheap after the first call.
    arm_usage_flush_loop();
}

/// Retention window read from [`USAGE_RETENTION_DAYS_ENV`].
pub fn usage_retention_days() -> u64 {
    parse_retention_days(std::env::var(USAGE_RETENTION_DAYS_ENV).ok().as_deref())
}

/// Parse a retention value. Unset, empty, and unparsable mean the default.
pub fn parse_retention_days(raw: Option<&str>) -> u64 {
    match raw {
        None => DEFAULT_USAGE_RETENTION_DAYS,
        Some(value) => {
            let value = value.trim();
            if value.is_empty() {
                DEFAULT_USAGE_RETENTION_DAYS
            } else {
                value.parse::<u64>().unwrap_or(DEFAULT_USAGE_RETENTION_DAYS)
            }
        }
    }
}

/// First minute that survives retention, or `None` when retention is off.
pub fn usage_retention_cutoff_minute(now_minute: i64, retention_days: u64) -> Option<i64> {
    if retention_days == 0 {
        return None;
    }
    let span = i64::try_from(retention_days)
        .unwrap_or(i64::MAX)
        .saturating_mul(MINUTES_PER_DAY);
    Some(now_minute.saturating_sub(span))
}

/// Persist aggregated rows.
///
/// The `(provider, minute_epoch)` primary key plus the upsert make the row
/// identity unique: two flushes of the same minute add up in a single row
/// instead of writing a second one.
pub fn write_usage_rows(conn: &Connection, rows: &[AggregatedUsageRow]) -> rusqlite::Result<usize> {
    if rows.is_empty() {
        return Ok(0);
    }
    let mut stmt = conn.prepare(
        "INSERT INTO rate_limit_usage_minute (provider, minute_epoch, requests, errors, tokens_used)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(provider, minute_epoch) DO UPDATE SET
             requests = requests + excluded.requests,
             errors = errors + excluded.errors,
             tokens_used = tokens_used + excluded.tokens_used",
    )?;
    let mut written = 0;
    for row in rows {
        written += stmt.execute(params![
            row.provider,
            row.minute,
            i64::try_from(row.usage.requests).unwrap_or(i64::MAX),
            i64::try_from(row.usage.errors).unwrap_or(i64::MAX),
            i64::try_from(row.usage.tokens).unwrap_or(i64::MAX),
        ])?;
    }
    Ok(written)
}

/// Delete aggregated rows older than the retention window.
///
/// `retention_days == 0` disables retention and deletes nothing. The
/// `minute_epoch` index (`idx_rate_limit_usage_minute_retention`) serves this
/// statement; the primary key cannot, because `provider` leads it.
pub fn purge_usage_rows(
    conn: &Connection,
    now_minute: i64,
    retention_days: u64,
) -> rusqlite::Result<usize> {
    match usage_retention_cutoff_minute(now_minute, retention_days) {
        None => Ok(0),
        Some(cutoff) => conn.execute(
            "DELETE FROM rate_limit_usage_minute WHERE minute_epoch < ?1",
            params![cutoff],
        ),
    }
}

/// One persistence pass against an already-open connection: write the completed
/// minutes and, when `purge` is set, apply the retention window.
pub fn flush_usage(
    conn: &Connection,
    aggregator: &MinuteUsageAggregator,
    now: SystemTime,
    retention_days: u64,
    purge: bool,
) -> rusqlite::Result<FlushReport> {
    ensure_usage_schema(conn)?;
    let now_minute = epoch_minute(now);
    let rows = aggregator.drain_completed(now_minute);
    let rows_written = write_usage_rows(conn, &rows)?;
    let rows_purged = if purge {
        purge_usage_rows(conn, now_minute, retention_days)?
    } else {
        0
    };
    Ok(FlushReport {
        rows_written,
        rows_purged,
    })
}

static LAST_FLUSH_SECS: AtomicU64 = AtomicU64::new(0);
static LAST_RETENTION_SECS: AtomicU64 = AtomicU64::new(0);
static LAST_ARM_ATTEMPT_SECS: AtomicU64 = AtomicU64::new(0);
static FLUSH_LOOP_STARTED: AtomicBool = AtomicBool::new(false);
static ROWS_WRITTEN: AtomicU64 = AtomicU64::new(0);
static ROWS_PURGED: AtomicU64 = AtomicU64::new(0);
static PERSIST_FAILURES: AtomicU64 = AtomicU64::new(0);
static DROPPED_MINUTES: AtomicU64 = AtomicU64::new(0);

/// Counters for the persistence side, so a broken write path is visible instead
/// of silent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsagePersistStats {
    pub rows_written: u64,
    pub rows_purged: u64,
    pub failures: u64,
    /// Completed minutes dropped because the database was unreachable for
    /// longer than [`MAX_PENDING_MINUTES`] minutes.
    pub minutes_dropped: u64,
}

/// Snapshot of [`UsagePersistStats`].
pub fn usage_persist_stats() -> UsagePersistStats {
    UsagePersistStats {
        rows_written: ROWS_WRITTEN.load(Ordering::Relaxed),
        rows_purged: ROWS_PURGED.load(Ordering::Relaxed),
        failures: PERSIST_FAILURES.load(Ordering::Relaxed),
        minutes_dropped: DROPPED_MINUTES.load(Ordering::Relaxed),
    }
}

/// Claim `slot` when at least `interval` seconds passed since the last claim.
fn claim_slot(slot: &AtomicU64, now_secs: u64, interval: u64) -> bool {
    let previous = slot.load(Ordering::Relaxed);
    if now_secs.saturating_sub(previous) < interval {
        return false;
    }
    slot.compare_exchange(previous, now_secs, Ordering::AcqRel, Ordering::Relaxed)
        .is_ok()
}

/// True when the server has already opened the metrics pool. Persistence stays
/// off otherwise, so a library user (or a test) never gets a stray database
/// created in the working directory.
fn metrics_store_ready() -> bool {
    crate::codebase::connection_manager::ConnectionManager::global()
        .snapshot()
        .pools
        .iter()
        .any(|pool| pool.id == METRICS_PROJECT)
}

/// Persist completed minutes into the metrics database.
///
/// At most one caller every [`FLUSH_INTERVAL_SECS`] reaches the database, and the
/// hourly retention pass rides on the same call. Returns `None` when this call
/// did not touch the database (slot taken, metrics store not open, or nothing to
/// write).
pub async fn flush_usage_if_due(now: SystemTime) -> Option<FlushReport> {
    let now_secs = unix_secs(now);
    if !claim_slot(&LAST_FLUSH_SECS, now_secs, FLUSH_INTERVAL_SECS) {
        return None;
    }
    let aggregator = minute_usage();
    let purge = claim_slot(&LAST_RETENTION_SECS, now_secs, RETENTION_INTERVAL_SECS);
    if !aggregator.has_pending() && !purge {
        return None;
    }
    if !metrics_store_ready() {
        return None;
    }
    let retention_days = usage_retention_days();
    let result = crate::codebase::connection_manager::ConnectionManager::global()
        .with_conn(METRICS_PROJECT, move |conn| {
            flush_usage(conn, &aggregator, now, retention_days, purge)
                .map_err(|e| anyhow::anyhow!("aggregated usage persistence failed: {e}"))
        })
        .await;
    match result {
        Ok(report) => {
            ROWS_WRITTEN.fetch_add(report.rows_written as u64, Ordering::Relaxed);
            ROWS_PURGED.fetch_add(report.rows_purged as u64, Ordering::Relaxed);
            Some(report)
        }
        Err(error) => {
            PERSIST_FAILURES.fetch_add(1, Ordering::Relaxed);
            if purge {
                // Retry retention on the next flush instead of skipping an hour.
                LAST_RETENTION_SECS.store(0, Ordering::Relaxed);
            }
            tracing::warn!(error = %error, "rate-limit usage persistence failed");
            None
        }
    }
}

/// Start the flush/retention loop once the metrics store exists.
///
/// The HTTP middleware calls this on every request; the guards make it a couple
/// of atomic loads. The loop is what applies the retention window over time.
pub fn arm_usage_flush_loop() {
    if FLUSH_LOOP_STARTED.load(Ordering::Relaxed) {
        return;
    }
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let now_secs = unix_secs(SystemTime::now());
    if !claim_slot(&LAST_ARM_ATTEMPT_SECS, now_secs, FLUSH_INTERVAL_SECS) {
        return;
    }
    if !metrics_store_ready() || FLUSH_LOOP_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    handle.spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(FLUSH_INTERVAL_SECS)).await;
            let _ = flush_usage_if_due(SystemTime::now()).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_usage_counters_success_error_fallback() {
        let counters = UsageCounters::new();

        counters.record_success("local", 100, 0.0);
        counters.record_success("local", 50, 0.0);
        counters.record_success("openai", 200, 0.01);
        counters.record_error("local");
        counters.record_error("groq");
        counters.record_fallback_hop();
        counters.record_memory_fallback();

        let snap = counters.snapshot();

        assert_eq!(snap.total_requests, 5); // 3 success + 2 error
        assert_eq!(snap.total_tokens, 350);
        assert_eq!(snap.total_errors, 2);
        assert!((snap.total_cost_usd - 0.01).abs() < f64::EPSILON);
        assert_eq!(snap.fallback_chain_hops, 1);
        assert_eq!(snap.memory_fallback_hits, 1);

        let local = snap.by_provider.get("local").expect("local stats");
        assert_eq!(local.requests, 3); // 2 success + 1 error
        assert_eq!(local.tokens, 150);
        assert_eq!(local.errors, 1);

        let openai = snap.by_provider.get("openai").expect("openai stats");
        assert_eq!(openai.requests, 1);
        assert_eq!(openai.tokens, 200);
        assert_eq!(openai.errors, 0);

        let groq = snap.by_provider.get("groq").expect("groq stats");
        assert_eq!(groq.requests, 1);
        assert_eq!(groq.errors, 1);
    }

    #[test]
    fn test_usage_counters_snapshot_is_clone() {
        let counters = UsageCounters::new();
        counters.record_success("local", 10, 0.0);
        let a = counters.snapshot();
        counters.record_success("local", 5, 0.0);
        let b = counters.snapshot();
        assert_eq!(a.total_tokens, 10);
        assert_eq!(b.total_tokens, 15);
    }

    // -- aggregated usage rows (issue #4148) --------------------------------

    /// `SystemTime` at the start of an epoch minute.
    fn at_minute(minute: i64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(u64::try_from(minute).expect("non-negative minute") * 60)
    }

    /// Temporary database file for a test.
    fn temp_db(dir: &tempfile::TempDir) -> Connection {
        Connection::open(dir.path().join("rate-limit-usage.db")).expect("temporary database")
    }

    #[test]
    fn test_one_thousand_requests_write_at_most_two_rows_per_provider_per_minute() {
        let dir = tempfile::tempdir().expect("tempdir");
        let conn = temp_db(&dir);
        let aggregator = MinuteUsageAggregator::new();
        let start = epoch_minute(SystemTime::now());

        // 1000 requests: most inside one minute, some spilling into the next.
        for i in 0..1_000u64 {
            let minute = start + i64::try_from(i / 900).unwrap_or(0);
            aggregator.record(
                "provider.a",
                minute,
                MinuteUsage {
                    requests: 1,
                    errors: u64::from(i % 10 == 0),
                    tokens: 10,
                },
            );
        }
        assert_eq!(aggregator.total("provider.a").requests, 1_000);
        assert!(
            aggregator.pending_minutes("provider.a") <= 2,
            "1000 requests must fit in at most two in-memory minute buckets, got {}",
            aggregator.pending_minutes("provider.a")
        );

        let report = flush_usage(
            &conn,
            &aggregator,
            at_minute(start + 2),
            DEFAULT_USAGE_RETENTION_DAYS,
            true,
        )
        .expect("flush must persist");
        assert!((1..=2).contains(&report.rows_written));

        let rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM rate_limit_usage_minute WHERE provider = 'provider.a'",
                [],
                |row| row.get(0),
            )
            .expect("count rows");
        assert!((1..=2).contains(&rows), "at most two rows, got {rows}");

        let per_minute: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(rows), 0) FROM (
                     SELECT COUNT(*) AS rows FROM rate_limit_usage_minute
                     WHERE provider = 'provider.a' GROUP BY minute_epoch
                 )",
                [],
                |row| row.get(0),
            )
            .expect("count rows per minute");
        assert_eq!(per_minute, 1, "one row per provider per minute");

        let requests: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(requests), 0) FROM rate_limit_usage_minute
                 WHERE provider = 'provider.a'",
                [],
                |row| row.get(0),
            )
            .expect("sum requests");
        assert_eq!(requests, 1_000, "no request may be lost in aggregation");

        // A second flush with nothing new must not add rows either.
        let again = flush_usage(
            &conn,
            &aggregator,
            at_minute(start + 3),
            DEFAULT_USAGE_RETENTION_DAYS,
            false,
        )
        .expect("empty flush must succeed");
        assert_eq!(again.rows_written, 0, "an empty flush writes no row");
        let rows_after: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM rate_limit_usage_minute WHERE provider = 'provider.a'",
                [],
                |row| row.get(0),
            )
            .expect("count rows");
        assert_eq!(rows_after, rows, "flush must not duplicate a minute");
    }

    #[test]
    fn test_usage_retention_removes_rows_older_than_the_window() {
        let dir = tempfile::tempdir().expect("tempdir");
        let conn = temp_db(&dir);
        ensure_usage_schema(&conn).expect("schema");
        let now = 30_000_000; // arbitrary epoch minute
        let old = now - (DEFAULT_USAGE_RETENTION_DAYS as i64 * MINUTES_PER_DAY) - 1;
        let recent = now - 60;

        write_usage_rows(
            &conn,
            &[
                AggregatedUsageRow {
                    provider: "old".to_string(),
                    minute: old,
                    usage: MinuteUsage {
                        requests: 5,
                        ..MinuteUsage::default()
                    },
                },
                AggregatedUsageRow {
                    provider: "recent".to_string(),
                    minute: recent,
                    usage: MinuteUsage {
                        requests: 7,
                        ..MinuteUsage::default()
                    },
                },
            ],
        )
        .expect("seed rows");

        let purged = purge_usage_rows(&conn, now, DEFAULT_USAGE_RETENTION_DAYS).expect("purge");
        assert_eq!(purged, 1, "only the row outside the window is deleted");

        let providers: Vec<String> = conn
            .prepare("SELECT provider FROM rate_limit_usage_minute ORDER BY provider")
            .expect("prepare")
            .query_map([], |row| row.get::<_, String>(0))
            .expect("query")
            .map(|row| row.expect("row"))
            .collect();
        assert_eq!(providers, vec!["recent".to_string()]);
    }

    #[test]
    fn test_usage_retention_cutoff_honours_the_configured_window() {
        let now = 10_000;
        assert_eq!(
            usage_retention_cutoff_minute(now, DEFAULT_USAGE_RETENTION_DAYS),
            Some(now - DEFAULT_USAGE_RETENTION_DAYS as i64 * MINUTES_PER_DAY)
        );
        assert_eq!(
            usage_retention_cutoff_minute(now, 1),
            Some(now - MINUTES_PER_DAY)
        );
        assert_eq!(usage_retention_cutoff_minute(now, 0), None);
    }

    #[test]
    fn test_usage_retention_disabled_keeps_rows() {
        let dir = tempfile::tempdir().expect("tempdir");
        let conn = temp_db(&dir);
        ensure_usage_schema(&conn).expect("schema");
        write_usage_rows(
            &conn,
            &[AggregatedUsageRow {
                provider: "ancient".to_string(),
                minute: 1,
                usage: MinuteUsage {
                    requests: 1,
                    ..MinuteUsage::default()
                },
            }],
        )
        .expect("seed row");

        let purged = purge_usage_rows(&conn, 30_000_000, 0).expect("retention disabled");
        assert_eq!(purged, 0, "0 keeps rows forever");
        let remaining: i64 = conn
            .query_row("SELECT COUNT(*) FROM rate_limit_usage_minute", [], |row| {
                row.get(0)
            })
            .expect("count");
        assert_eq!(remaining, 1);
    }

    #[test]
    fn test_usage_retention_query_uses_the_index() {
        let dir = tempfile::tempdir().expect("tempdir");
        let conn = temp_db(&dir);
        ensure_usage_schema(&conn).expect("schema");
        // Seed enough rows for the planner to prefer the index over a scan.
        let rows: Vec<AggregatedUsageRow> = (0..64)
            .map(|i| AggregatedUsageRow {
                provider: format!("p{}", i % 4),
                minute: 1_000 + i,
                usage: MinuteUsage {
                    requests: 1,
                    ..MinuteUsage::default()
                },
            })
            .collect();
        write_usage_rows(&conn, &rows).expect("seed rows");

        let plan: String = conn
            .query_row(
                "EXPLAIN QUERY PLAN DELETE FROM rate_limit_usage_minute WHERE minute_epoch < 1",
                [],
                |row| row.get::<_, String>(3),
            )
            .expect("query plan");
        assert!(
            plan.contains("idx_rate_limit_usage_minute_retention"),
            "retention query must use its index, plan was: {plan}"
        );
    }

    #[test]
    fn test_parse_retention_days_defaults() {
        assert_eq!(parse_retention_days(None), DEFAULT_USAGE_RETENTION_DAYS);
        assert_eq!(parse_retention_days(Some("")), DEFAULT_USAGE_RETENTION_DAYS);
        assert_eq!(
            parse_retention_days(Some("   ")),
            DEFAULT_USAGE_RETENTION_DAYS
        );
        assert_eq!(
            parse_retention_days(Some("nope")),
            DEFAULT_USAGE_RETENTION_DAYS
        );
        assert_eq!(
            parse_retention_days(Some("-3")),
            DEFAULT_USAGE_RETENTION_DAYS
        );
        assert_eq!(parse_retention_days(Some("3")), 3);
        assert_eq!(parse_retention_days(Some("0")), 0);
    }

    #[test]
    #[serial_test::serial]
    fn test_usage_retention_days_reads_the_environment() {
        crate::isolate_test_process!();
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(value) => std::env::set_var(USAGE_RETENTION_DAYS_ENV, value),
                    None => std::env::remove_var(USAGE_RETENTION_DAYS_ENV),
                }
            }
        }
        let _restore = Restore(std::env::var_os(USAGE_RETENTION_DAYS_ENV));

        std::env::remove_var(USAGE_RETENTION_DAYS_ENV);
        assert_eq!(usage_retention_days(), DEFAULT_USAGE_RETENTION_DAYS);
        std::env::set_var(USAGE_RETENTION_DAYS_ENV, "2");
        assert_eq!(usage_retention_days(), 2);
        std::env::set_var(USAGE_RETENTION_DAYS_ENV, "0");
        assert_eq!(usage_retention_days(), 0);
    }

    #[test]
    fn test_minute_usage_keeps_one_bucket_per_minute() {
        let aggregator = MinuteUsageAggregator::new();
        let minute = 100;
        for _ in 0..500 {
            aggregator.record(
                "p",
                minute,
                MinuteUsage {
                    requests: 1,
                    ..MinuteUsage::default()
                },
            );
        }
        assert_eq!(aggregator.pending_minutes("p"), 1);
        assert_eq!(aggregator.open_minute("p"), Some(minute));
        assert_eq!(aggregator.total("p").requests, 500);

        let rows = aggregator.drain_completed(minute);
        assert!(rows.is_empty(), "the open minute is not flushed yet");

        let rows = aggregator.drain_completed(minute + 1);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].usage.requests, 500);
        assert_eq!(aggregator.pending_minutes("p"), 0);
    }

    #[test]
    fn test_minute_usage_backward_clock_folds_into_the_open_minute() {
        let aggregator = MinuteUsageAggregator::new();
        let usage = MinuteUsage {
            requests: 1,
            ..MinuteUsage::default()
        };
        aggregator.record("p", 200, usage);
        aggregator.record("p", 199, usage);
        assert_eq!(aggregator.pending_minutes("p"), 1);
        assert_eq!(aggregator.open_minute("p"), Some(200));
        let rows = aggregator.drain_completed(201);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].usage.requests, 2);
    }
}
