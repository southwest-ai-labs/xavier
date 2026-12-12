//! Panic hook: logs `file:line:col` + payload and increments
//! `xavier_panics_total` without ever panicking again (#4150).
//!
//! Install once at startup via [`install_panic_hook`] (called from
//! `src/main.rs`). The hook chains the previously installed hook (usually the
//! std default, which prints the standard panic line) after recording.

use std::any::Any;
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::observability::metrics::{global_counters, SecurityCounters};

static PANIC_HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);

/// Extracts a human-readable message from a panic payload.
///
/// Handles `&str` and `String` payloads (the usual `panic!` shapes); anything
/// else degrades to a fixed placeholder instead of panicking.
pub fn panic_payload_message(payload: &dyn Any) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        message.to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

/// A panic reduced to the fields worth logging/counting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanicRecord {
    /// Panic message extracted from the payload.
    pub message: String,
    /// `file:line:column` of the panic site, when known.
    pub location: Option<String>,
    /// Name of the panicking thread (`"<unnamed>"` when unnamed).
    pub thread_name: String,
}

impl PanicRecord {
    /// Creates a record from its parts (used by tests and the hook below).
    pub fn new(
        message: impl Into<String>,
        location: Option<String>,
        thread_name: impl Into<String>,
    ) -> Self {
        Self {
            message: message.into(),
            location,
            thread_name: thread_name.into(),
        }
    }

    /// Builds a record from a live panic hook invocation.
    pub fn from_hook_info(info: &std::panic::PanicHookInfo<'_>) -> Self {
        let location = info
            .location()
            .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()));
        Self {
            message: panic_payload_message(info.payload()),
            location,
            thread_name: std::thread::current()
                .name()
                .unwrap_or("<unnamed>")
                .to_string(),
        }
    }

    /// Location string for logs (`"unknown location"` when unavailable).
    pub fn location_str(&self) -> &str {
        self.location.as_deref().unwrap_or("unknown location")
    }

    /// One-line rendering: `panic at <location> in thread <name>: <message>`.
    pub fn format(&self) -> String {
        format!(
            "panic at {} in thread {}: {}",
            self.location_str(),
            self.thread_name,
            self.message
        )
    }
}

/// Records a panic: increments `counters` (`xavier_panics_total`), logs the
/// location + payload via `tracing` and stderr, and returns the new total.
///
/// Never panics: stderr writes ignore errors and the tracing call is guarded
/// by the caller when invoked from inside the panic hook.
pub fn record_panic_record(counters: &SecurityCounters, record: &PanicRecord) -> u64 {
    let total = counters.record_panic();
    tracing::error!(
        panic_message = %record.message,
        panic_location = %record.location_str(),
        thread_name = %record.thread_name,
        panics_total = total,
        "xavier_panic"
    );
    let _ = writeln!(
        std::io::stderr(),
        "xavier_panic at {} in thread {}: {} (xavier_panics_total={})",
        record.location_str(),
        record.thread_name,
        record.message,
        total
    );
    total
}

/// Records a panic captured from a live hook invocation on `counters`.
pub fn record_panic_from_info(
    counters: &SecurityCounters,
    info: &std::panic::PanicHookInfo<'_>,
) -> u64 {
    record_panic_record(counters, &PanicRecord::from_hook_info(info))
}

/// Whether [`install_panic_hook`] has already run in this process.
pub fn panic_hook_installed() -> bool {
    PANIC_HOOK_INSTALLED.load(Ordering::Relaxed)
}

/// Installs the Xavier panic hook (idempotent).
///
/// The hook increments the global `xavier_panics_total` counter and logs the
/// panic location + payload, then chains the previously installed hook. The
/// recording body runs under `catch_unwind` so a failure while logging can
/// never turn one panic into a double-panic/abort.
pub fn install_panic_hook() {
    if PANIC_HOOK_INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let record = PanicRecord::from_hook_info(info);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            record_panic_record(&global_counters(), &record);
        }));
        default_hook(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_message_handles_str_string_and_other() {
        assert_eq!(panic_payload_message(&"boom"), "boom");
        assert_eq!(
            panic_payload_message(&String::from("owned boom")),
            "owned boom"
        );
        assert_eq!(panic_payload_message(&42_i32), "unknown panic payload");
    }

    #[test]
    fn panic_record_format_includes_location_and_message() {
        let record = PanicRecord::new(
            "index out of bounds",
            Some("src/foo.rs:12:5".to_string()),
            "test-thread",
        );
        assert_eq!(record.location_str(), "src/foo.rs:12:5");
        assert_eq!(
            record.format(),
            "panic at src/foo.rs:12:5 in thread test-thread: index out of bounds"
        );

        let no_location = PanicRecord::new("boom", None, "<unnamed>");
        assert_eq!(no_location.location_str(), "unknown location");
        assert!(
            no_location.format().contains("unknown location"),
            "{}",
            no_location.format()
        );
    }

    #[test]
    fn record_panic_record_increments_counter_and_renders() {
        let counters = SecurityCounters::new();
        let record = PanicRecord::new(
            "test panic 4150",
            Some("src/observability/panic_hook.rs:1:1".to_string()),
            "main",
        );
        assert_eq!(record_panic_record(&counters, &record), 1);
        assert_eq!(record_panic_record(&counters, &record), 2);
        assert_eq!(counters.panics_total(), 2);
        let text = counters.render_prometheus_text();
        assert!(text.contains("xavier_panics_total 2"), "{text}");
    }

    #[test]
    fn installed_hook_counts_thread_panic() {
        install_panic_hook();
        assert!(panic_hook_installed());
        // Idempotent: a second install must not replace/duplicate the hook.
        install_panic_hook();

        let before = crate::observability::metrics::panics_total();
        let handle = std::thread::Builder::new()
            .name("xavier-panic-hook-test".to_string())
            .spawn(|| panic!("deliberate panic for #4150 hook test"))
            .expect("spawn panic test thread");
        assert!(handle.join().is_err(), "spawned thread must have panicked");

        let after = crate::observability::metrics::panics_total();
        assert!(
            after > before,
            "panic hook must increment xavier_panics_total ({before} -> {after})"
        );
        let text = crate::observability::metrics::render_prometheus_text();
        assert!(text.contains("xavier_panics_total"), "{text}");
    }
}
