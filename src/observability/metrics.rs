//! Prometheus counters/gauge for security, memory and ingestion (#4150).
//!
//! Process-local, lock-light counters rendered in the Prometheus text
//! exposition format. The existing `/metrics` endpoint (owned outside this
//! module) serves `autometrics` output; call [`render_prometheus_text`] from
//! that handler and append the result — see `docs/observability/METRICS.md`.
//!
//! Label values must stay bounded-cardinality (auth scheme, route surface,
//! deletion kind/path bucket, ingestion source): never put raw user input,
//! memory ids or tokens in a label.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use parking_lot::RwLock;

type LabelledCounters = RwLock<BTreeMap<String, u64>>;

/// Prometheus metric names exposed by this module.
pub const PANICS_TOTAL: &str = "xavier_panics_total";
/// Prometheus metric name for auth failures.
pub const AUTH_FAILURES_TOTAL: &str = "xavier_auth_failures_total";
/// Prometheus metric name for rate-limited requests.
pub const RATE_LIMITED_REQUESTS_TOTAL: &str = "xavier_rate_limited_requests_total";
/// Prometheus metric name for memory deletions.
pub const MEMORY_DELETIONS_TOTAL: &str = "xavier_memory_deletions_total";
/// Prometheus metric name for the current memory count gauge.
pub const MEMORY_COUNT: &str = "xavier_memory_count";
/// Prometheus metric name for ingested records.
pub const INGESTED_RECORDS_TOTAL: &str = "xavier_ingested_records_total";

/// Trims a label value; empty values collapse to `"unknown"` so renders stay valid.
fn normalize_label(label: &str) -> String {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        "unknown".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Escapes a label value for the Prometheus text format (`\`, `"`, newline).
fn escape_label_value(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn inc_labelled(counters: &LabelledCounters, label: &str) {
    let mut guard = counters.write();
    let entry = guard.entry(normalize_label(label)).or_default();
    *entry = entry.saturating_add(1);
}

fn add_labelled(counters: &LabelledCounters, label: &str, n: u64) {
    let mut guard = counters.write();
    let entry = guard.entry(normalize_label(label)).or_default();
    *entry = entry.saturating_add(n);
}

fn labelled_count(counters: &LabelledCounters, label: &str) -> u64 {
    let key = normalize_label(label);
    let guard = counters.read();
    guard.get(&key).copied().unwrap_or(0)
}

fn render_labelled(
    out: &mut String,
    name: &str,
    help: &str,
    label_name: &str,
    counters: &LabelledCounters,
) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} counter");
    let guard = counters.read();
    for (label, value) in guard.iter() {
        let _ = writeln!(
            out,
            "{name}{{{label_name}=\"{}\"}} {value}",
            escape_label_value(label)
        );
    }
}

/// Thread-safe security / memory / ingestion counters.
///
/// Everything is process-local and in-memory (lost on restart), matching the
/// existing `UsageCounters` / `TelecomMetrics` pattern in this codebase.
#[derive(Debug, Default)]
pub struct SecurityCounters {
    panics: AtomicU64,
    auth_failures: LabelledCounters,
    rate_limited: LabelledCounters,
    memory_deletions: LabelledCounters,
    memory_count: AtomicU64,
    ingested: LabelledCounters,
}

impl SecurityCounters {
    /// Creates counters initialised to zero.
    pub fn new() -> Self {
        Self::default()
    }

    /// Records one panic and returns the new total.
    pub fn record_panic(&self) -> u64 {
        self.panics
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1)
    }

    /// Current panic total.
    pub fn panics_total(&self) -> u64 {
        self.panics.load(Ordering::Relaxed)
    }

    /// Records one authentication failure under `scheme` (e.g. `"bearer"`).
    pub fn record_auth_failure(&self, scheme: &str) {
        inc_labelled(&self.auth_failures, scheme);
    }

    /// Authentication failures recorded under `scheme`.
    pub fn auth_failure_count(&self, scheme: &str) -> u64 {
        labelled_count(&self.auth_failures, scheme)
    }

    /// Records one rate-limited request under `surface` (e.g. `"http"`).
    pub fn record_rate_limited(&self, surface: &str) {
        inc_labelled(&self.rate_limited, surface);
    }

    /// Rate-limited requests recorded under `surface`.
    pub fn rate_limited_count(&self, surface: &str) -> u64 {
        labelled_count(&self.rate_limited, surface)
    }

    /// Records one memory deletion under `path` (bounded path/kind bucket).
    pub fn record_memory_deletion(&self, path: &str) {
        inc_labelled(&self.memory_deletions, path);
    }

    /// Memory deletions recorded under `path`.
    pub fn memory_deletion_count(&self, path: &str) -> u64 {
        labelled_count(&self.memory_deletions, path)
    }

    /// Sets the memory-count gauge.
    pub fn set_memory_count(&self, count: u64) {
        self.memory_count.store(count, Ordering::Relaxed);
    }

    /// Increments the memory-count gauge by one.
    pub fn inc_memory_count(&self) {
        self.memory_count.fetch_add(1, Ordering::Relaxed);
    }

    /// Decrements the memory-count gauge by one, saturating at zero.
    pub fn dec_memory_count(&self) {
        let mut current = self.memory_count.load(Ordering::Relaxed);
        while current > 0 {
            match self.memory_count.compare_exchange_weak(
                current,
                current - 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
    }

    /// Current memory-count gauge value.
    pub fn memory_count(&self) -> u64 {
        self.memory_count.load(Ordering::Relaxed)
    }

    /// Records one ingested record under `source` (e.g. `"http"`, `"mcp"`).
    pub fn record_ingested(&self, source: &str) {
        inc_labelled(&self.ingested, source);
    }

    /// Records `n` ingested records under `source`.
    pub fn record_ingested_records(&self, source: &str, n: u64) {
        add_labelled(&self.ingested, source, n);
    }

    /// Ingested records recorded under `source`.
    pub fn ingested_count(&self, source: &str) -> u64 {
        labelled_count(&self.ingested, source)
    }

    /// Renders every counter/gauge in Prometheus text exposition format.
    pub fn render_prometheus_text(&self) -> String {
        let mut out = String::with_capacity(1024);
        let _ = writeln!(
            out,
            "# HELP {PANICS_TOTAL} Total number of panics observed in this process"
        );
        let _ = writeln!(out, "# TYPE {PANICS_TOTAL} counter");
        let _ = writeln!(out, "{PANICS_TOTAL} {}", self.panics_total());
        render_labelled(
            &mut out,
            AUTH_FAILURES_TOTAL,
            "Total authentication failures by scheme",
            "scheme",
            &self.auth_failures,
        );
        render_labelled(
            &mut out,
            RATE_LIMITED_REQUESTS_TOTAL,
            "Total rate-limited requests by surface",
            "surface",
            &self.rate_limited,
        );
        render_labelled(
            &mut out,
            MEMORY_DELETIONS_TOTAL,
            "Total memory deletions by path",
            "path",
            &self.memory_deletions,
        );
        let _ = writeln!(
            out,
            "# HELP {MEMORY_COUNT} Current number of memories in the store"
        );
        let _ = writeln!(out, "# TYPE {MEMORY_COUNT} gauge");
        let _ = writeln!(out, "{MEMORY_COUNT} {}", self.memory_count());
        render_labelled(
            &mut out,
            INGESTED_RECORDS_TOTAL,
            "Total ingested records by source",
            "source",
            &self.ingested,
        );
        out
    }
}

static GLOBAL_COUNTERS: OnceLock<Arc<SecurityCounters>> = OnceLock::new();

/// Process-global counters shared by the panic hook and the `/metrics` render.
pub fn global_counters() -> Arc<SecurityCounters> {
    GLOBAL_COUNTERS
        .get_or_init(|| Arc::new(SecurityCounters::new()))
        .clone()
}

/// Records one panic on the global counters; returns the new total.
pub fn record_panic() -> u64 {
    global_counters().record_panic()
}

/// Current global panic total.
pub fn panics_total() -> u64 {
    global_counters().panics_total()
}

/// Records one authentication failure on the global counters.
pub fn record_auth_failure(scheme: &str) {
    global_counters().record_auth_failure(scheme);
}

/// Records one rate-limited request on the global counters.
pub fn record_rate_limited(surface: &str) {
    global_counters().record_rate_limited(surface);
}

/// Records one memory deletion on the global counters.
pub fn record_memory_deletion(path: &str) {
    global_counters().record_memory_deletion(path);
}

/// Sets the global memory-count gauge.
pub fn set_memory_count(count: u64) {
    global_counters().set_memory_count(count);
}

/// Records one ingested record on the global counters.
pub fn record_ingested(source: &str) {
    global_counters().record_ingested(source);
}

/// Renders the global counters in Prometheus text exposition format.
///
/// Intended to be appended to the existing `/metrics` endpoint output.
pub fn render_prometheus_text() -> String {
    global_counters().render_prometheus_text()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panics_counter_increments_and_renders() {
        let counters = SecurityCounters::new();
        assert_eq!(counters.panics_total(), 0);
        assert_eq!(counters.record_panic(), 1);
        assert_eq!(counters.record_panic(), 2);
        let text = counters.render_prometheus_text();
        assert!(
            text.contains("# TYPE xavier_panics_total counter"),
            "{text}"
        );
        assert!(text.contains("xavier_panics_total 2"), "{text}");
    }

    #[test]
    fn auth_failures_by_scheme_render() {
        let counters = SecurityCounters::new();
        counters.record_auth_failure("bearer");
        counters.record_auth_failure("bearer");
        counters.record_auth_failure("api_key");
        assert_eq!(counters.auth_failure_count("bearer"), 2);
        assert_eq!(counters.auth_failure_count("api_key"), 1);
        assert_eq!(counters.auth_failure_count("missing"), 0);
        let text = counters.render_prometheus_text();
        assert!(
            text.contains("xavier_auth_failures_total{scheme=\"bearer\"} 2"),
            "{text}"
        );
        assert!(
            text.contains("xavier_auth_failures_total{scheme=\"api_key\"} 1"),
            "{text}"
        );
    }

    #[test]
    fn rate_limited_by_surface_render() {
        let counters = SecurityCounters::new();
        counters.record_rate_limited("http");
        counters.record_rate_limited("http");
        counters.record_rate_limited("mcp");
        assert_eq!(counters.rate_limited_count("http"), 2);
        assert_eq!(counters.rate_limited_count("mcp"), 1);
        let text = counters.render_prometheus_text();
        assert!(
            text.contains("xavier_rate_limited_requests_total{surface=\"http\"} 2"),
            "{text}"
        );
        assert!(
            text.contains("xavier_rate_limited_requests_total{surface=\"mcp\"} 1"),
            "{text}"
        );
    }

    #[test]
    fn memory_deletions_by_path_and_memory_count_gauge_render() {
        let counters = SecurityCounters::new();
        counters.record_memory_deletion("memory/delete");
        counters.record_memory_deletion("memory/delete");
        counters.record_memory_deletion("memory/prune");
        assert_eq!(counters.memory_deletion_count("memory/delete"), 2);
        assert_eq!(counters.memory_deletion_count("memory/prune"), 1);

        counters.set_memory_count(10);
        counters.inc_memory_count();
        assert_eq!(counters.memory_count(), 11);
        counters.dec_memory_count();
        counters.dec_memory_count();
        assert_eq!(counters.memory_count(), 9);
        counters.set_memory_count(0);
        counters.dec_memory_count();
        assert_eq!(counters.memory_count(), 0, "gauge saturates at zero");

        let text = counters.render_prometheus_text();
        assert!(
            text.contains("xavier_memory_deletions_total{path=\"memory/delete\"} 2"),
            "{text}"
        );
        assert!(text.contains("# TYPE xavier_memory_count gauge"), "{text}");
        assert!(text.contains("xavier_memory_count 0"), "{text}");
    }

    #[test]
    fn ingested_records_by_source_render() {
        let counters = SecurityCounters::new();
        counters.record_ingested("http");
        counters.record_ingested_records("http", 4);
        counters.record_ingested("mcp");
        assert_eq!(counters.ingested_count("http"), 5);
        assert_eq!(counters.ingested_count("mcp"), 1);
        let text = counters.render_prometheus_text();
        assert!(
            text.contains("xavier_ingested_records_total{source=\"http\"} 5"),
            "{text}"
        );
        assert!(
            text.contains("xavier_ingested_records_total{source=\"mcp\"} 1"),
            "{text}"
        );
    }

    #[test]
    fn empty_counters_still_render_help_and_type() {
        let counters = SecurityCounters::new();
        let text = counters.render_prometheus_text();
        for name in [
            PANICS_TOTAL,
            AUTH_FAILURES_TOTAL,
            RATE_LIMITED_REQUESTS_TOTAL,
            MEMORY_DELETIONS_TOTAL,
            MEMORY_COUNT,
            INGESTED_RECORDS_TOTAL,
        ] {
            assert!(text.contains(&format!("# HELP {name}")), "{text}");
            assert!(text.contains("counter") || text.contains("gauge"), "{text}");
        }
        assert!(text.contains("xavier_panics_total 0"), "{text}");
        assert!(text.contains("xavier_memory_count 0"), "{text}");
    }

    #[test]
    fn label_values_are_escaped_and_normalized() {
        let counters = SecurityCounters::new();
        counters.record_auth_failure("we\"ird\\sch\neme");
        counters.record_auth_failure("  ");
        assert_eq!(counters.auth_failure_count("unknown"), 1);
        let text = counters.render_prometheus_text();
        assert!(
            text.contains("xavier_auth_failures_total{scheme=\"we\\\"ird\\\\sch\\neme\"} 1"),
            "{text}"
        );
        assert!(
            text.contains("xavier_auth_failures_total{scheme=\"unknown\"} 1"),
            "{text}"
        );
    }

    #[test]
    fn global_helpers_increment_and_render() {
        let scheme = "test4150_global_scheme";
        let before = global_counters().auth_failure_count(scheme);
        record_auth_failure(scheme);
        record_panic();
        record_rate_limited("test4150_global_surface");
        record_memory_deletion("test4150/global/path");
        set_memory_count(7);
        record_ingested("test4150_global_source");

        assert_eq!(global_counters().auth_failure_count(scheme), before + 1);
        assert!(panics_total() >= 1);
        let text = render_prometheus_text();
        assert!(
            text.contains(&format!(
                "xavier_auth_failures_total{{scheme=\"{scheme}\"}}"
            )),
            "{text}"
        );
        assert!(
            text.contains("xavier_ingested_records_total{source=\"test4150_global_source\"}"),
            "{text}"
        );
        assert!(text.contains("xavier_memory_count 7"), "{text}");
    }
}
