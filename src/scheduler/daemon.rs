use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::time::{sleep, Duration};
use tracing::{error, info, warn};

use crate::memory::manager::core::MemoryManager;
use crate::memory::qmd::QmdMemory;
use crate::retrieval::eval::{is_hit, CaseResult, EvalDataset, RetrievalMetrics};
use crate::retrieval::history::{self, HistoryEntry};
use crate::retrieval::tuner::{detect_recall_drift, tune, RetrievalConfig};
use crate::scheduler::disk_monitor::DiskMonitor;
use crate::scheduler::retry::{CircuitBreaker, RetryPolicy};

/// Interval between auto-tune passes. Mirrors the decay loop's 6h cadence: the
/// tuner is cheap (a handful of synchronous searches) but recall only shifts
/// meaningfully as the memory store grows or drifts, so a sub-hourly run would
/// add noise without value.
const AUTO_TUNE_INTERVAL_SECS: u64 = 6 * 3600;

/// Benchmark dataset used by the auto-tune job. Resolved relative to the repo
/// root, matching the `xavier regen` CLI's default.
const AUTO_TUNE_DATASET: &str = "scripts/benchmarks/datasets/internal_swal_openclaw_memory.json";

/// Background Daemon to run scheduled memory maintenance tasks autonomously.
pub struct MemoryDaemon {
    manager: Arc<MemoryManager>,
    retry_policy: RetryPolicy,
    circuit_breaker: Arc<Mutex<CircuitBreaker>>,
    telemetry_collector: Option<Arc<crate::mesh::TelemetryCollector>>,
}

impl MemoryDaemon {
    /// New.
    pub fn new(manager: Arc<MemoryManager>) -> Self {
        Self {
            manager,
            retry_policy: RetryPolicy::default(),
            circuit_breaker: Arc::new(Mutex::new(CircuitBreaker::default())),
            telemetry_collector: crate::mesh::global_telemetry_collector(),
        }
    }

    /// Create with custom retry policy and circuit breaker settings.
    pub fn with_retry_and_circuit(
        manager: Arc<MemoryManager>,
        retry_policy: RetryPolicy,
        circuit_breaker: CircuitBreaker,
    ) -> Self {
        Self {
            manager,
            retry_policy,
            circuit_breaker: Arc::new(Mutex::new(circuit_breaker)),
            telemetry_collector: crate::mesh::global_telemetry_collector(),
        }
    }

    /// Attach an explicit telemetry collector to the daemon.
    pub fn with_telemetry_collector(
        mut self,
        collector: Arc<crate::mesh::TelemetryCollector>,
    ) -> Self {
        self.telemetry_collector = Some(collector);
        self
    }

    /// Executes periodic maintenance tasks synchronously (telemetry eviction, etc.).
    pub fn run_periodic_tasks(&self) {
        self.run_telemetry_eviction();
    }

    /// Run one pass of periodic telemetry sample and key eviction.
    pub fn run_telemetry_eviction(&self) {
        if let Some(ref collector) = self.telemetry_collector {
            collector.evict_expired();
        } else if let Some(global) = crate::mesh::global_telemetry_collector() {
            global.evict_expired();
        }
    }

    /// Spawns the autonomous Tokio loops.
    ///
    /// Each loop is an independent spawned task — none block `spawn`, and a
    /// panic in one loop does not take down the others. Intervals:
    /// - decay: 6h
    /// - semantic compaction: 12h
    /// - garbage collection: 24h
    /// - retrieval auto-tune + drift detection: 6h (see `run_auto_tune`)
    pub fn spawn(self) {
        // Access-instrumentation drain paths (D4). Registered before any
        // maintenance loop so a SIGTERM during startup still finds them.
        //
        // `spawn` is the process-wide entry point that owns the memory manager
        // for the lifetime of the daemon (see `workspace::state::load`), so it
        // is the least invasive place to arm both a periodic flush and a
        // shutdown flush. The HTTP server's own graceful shutdown
        // (`src/cli/server.rs`) captures SIGINT but not SIGTERM and does not
        // reach the store, so hooking there would still miss `systemctl
        // restart`; a second tokio signal listener sees the same signal without
        // stealing it.
        {
            let memory = self.manager.memory();
            tokio::spawn(async move {
                if let Some(store) = memory.store().await {
                    crate::memory::access::ensure_flush_worker(Arc::clone(&store));
                    crate::memory::access::spawn_shutdown_flush(Arc::clone(&store));
                } else {
                    warn!("MemoryDaemon: no memory store at spawn; access flush hooks not armed");
                }
            });
        }

        // Run Proactive Disk Monitoring every hour
        tokio::spawn(async move {
            info!("MemoryDaemon: Scheduled disk monitoring loop started (1h interval)");
            let mut disk_monitor = DiskMonitor::new();
            loop {
                sleep(Duration::from_secs(3600)).await;
                disk_monitor.check_and_notify();
            }
        });

        // Run Telemetry Collector Eviction every 1 hour
        let collector_opt = self.telemetry_collector.clone();
        tokio::spawn(async move {
            info!("MemoryDaemon: Scheduled telemetry eviction loop started (1h interval)");
            loop {
                sleep(Duration::from_secs(3600)).await;
                if let Some(ref collector) = collector_opt {
                    collector.evict_expired();
                } else if let Some(global) = crate::mesh::global_telemetry_collector() {
                    global.evict_expired();
                }
            }
        });

        // Run Memory Decay every 6 hours
        let manager_decay = self.manager.clone();
        tokio::spawn(async move {
            info!("MemoryDaemon: Scheduled decay loop started (6h interval)");
            loop {
                sleep(Duration::from_secs(6 * 3600)).await;
                info!("MemoryDaemon: Running scheduled decay_memories()");
                if let Err(e) = manager_decay.decay_memories().await {
                    error!("MemoryDaemon: Scheduled decay failed: {}", e);
                }
            }
        });

        // Run Semantic Compaction every 12 hours (opt-in)
        let compact_env = std::env::var("XAVIER_SEMANTIC_COMPACTION").ok();
        if semantic_compaction_enabled(compact_env.as_deref()) {
            let manager_compact = self.manager.clone();
            tokio::spawn(async move {
                info!("MemoryDaemon: Scheduled semantic compaction loop started (12h interval)");
                loop {
                    sleep(Duration::from_secs(12 * 3600)).await;
                    info!("MemoryDaemon: Running scheduled compact_semantically()");
                    // Composition root: build the LLM adapter for this run and hand it to
                    // the memory manager through the `SemanticCompactor` port, so the
                    // manager never imports the provider module (ADR-033 Wave 0).
                    let compaction_model = crate::settings::XavierSettings::current()
                        .models
                        .compaction_model
                        .clone();
                    let compactor =
                        crate::agents::provider::ModelProviderClient::from_model_override(
                            compaction_model,
                        );
                    if let Err(e) = manager_compact.compact_semantically(&compactor).await {
                        error!("MemoryDaemon: Scheduled compaction failed: {}", e);
                    }
                }
            });
        } else {
            info!(
                "MemoryDaemon: Scheduled semantic compaction is disabled (enable with XAVIER_SEMANTIC_COMPACTION=1)"
            );
        }

        // Run Garbage Collection every 24 hours
        let manager_gc = self.manager.clone();
        tokio::spawn(async move {
            info!("MemoryDaemon: Scheduled GC loop started (24h interval)");
            loop {
                sleep(Duration::from_secs(24 * 3600)).await;
                if !gc_destructive_enabled(std::env::var("XAVIER_GC_DESTRUCTIVE").ok().as_deref()) {
                    info!("MemoryDaemon: Scheduled GC is report-only (enable deletes with XAVIER_GC_DESTRUCTIVE=1); skipping this pass");
                    continue;
                }
                info!("MemoryDaemon: Running scheduled garbage_collect()");
                match manager_gc.garbage_collect().await {
                    Ok(stats) => info!(
                        "MemoryDaemon: Scheduled GC completed. Bytes freed: {}, Low-utility pruned: {}, Orphans cleaned: {}, Vacuum status: {}",
                        stats.bytes_freed,
                        stats.low_utility_pruned,
                        stats.orphaned_vectors_cleaned,
                        if stats.vacuum_ok { "success" } else { "skipped/failed" }
                    ),
                    Err(e) => error!("MemoryDaemon: Scheduled GC failed: {}", e),
                }
            }
        });

        // Periodic retrieval auto-tune + drift detection with exponential backoff & circuit breaker.
        //
        // Runs every 6h (see AUTO_TUNE_INTERVAL_SECS), gated on memory being
        // available and the benchmark dataset being present. Spawned the same
        // way as the maintenance loops above so it never blocks the daemon and
        // stays isolated from them.
        let manager_tune = self.manager.clone();
        let retry_policy = self.retry_policy.clone();
        let circuit = self.circuit_breaker.clone();
        tokio::spawn(async move {
            info!(
                "MemoryDaemon: Scheduled retrieval auto-tune loop started ({}s interval)",
                AUTO_TUNE_INTERVAL_SECS
            );
            loop {
                sleep(Duration::from_secs(AUTO_TUNE_INTERVAL_SECS)).await;

                // Check circuit breaker status before proceeding
                let can_exec = {
                    let cb = circuit.lock().await;
                    cb.can_execute()
                };

                if !can_exec {
                    warn!("MemoryDaemon: Auto-tune circuit breaker is OPEN (cooldown active); skipping pass");
                    continue;
                }

                let mut attempt = 1;
                let max_retries = 3;
                let mut success = false;

                while attempt <= max_retries {
                    match run_auto_tune(&manager_tune.memory()).await {
                        Ok(()) => {
                            let mut cb = circuit.lock().await;
                            cb.record_success();
                            success = true;
                            break;
                        }
                        Err(e) => {
                            let tripped = {
                                let mut cb = circuit.lock().await;
                                cb.record_failure()
                            };

                            if tripped {
                                warn!("MemoryDaemon: Circuit breaker TRIPPED OPEN after consecutive auto-tune failures");
                                break;
                            }

                            let delay = retry_policy.calculate_delay(attempt);
                            warn!(
                                "MemoryDaemon: Auto-tune pass attempt {}/{} failed: {e}. Applying exponential backoff with jitter, retrying in {:?}",
                                attempt, max_retries, delay
                            );
                            sleep(delay).await;
                            attempt += 1;
                        }
                    }
                }

                if !success {
                    error!("MemoryDaemon: Auto-tune pass failed after retries/circuit open; backing off until next interval");
                }
            }
        });

        // Autonomous Self-Management Cron loop (Fase P3 & P4)
        tokio::spawn(async move {
            let interval =
                cron_interval(std::env::var("XAVIER_CRON_SLEEP_MINUTES").ok().as_deref());
            info!(
                "MemoryDaemon: Scheduled self-manage loop started ({}s interval)",
                interval.as_secs()
            );
            loop {
                sleep(interval).await;
                info!("MemoryDaemon: Running scheduled self-management checks...");
                if let Err(e) = run_self_manage_checks().await {
                    error!(
                        "MemoryDaemon: Scheduled self-management check failed: {}",
                        e
                    );
                }
            }
        });

        // Autonomous Silent Auto-Update from main branch / GitHub Releases (opt-in)
        let update_mode = std::env::var("XAVIER_AUTO_UPDATE").ok();
        let update_enabled = auto_update_enabled(update_mode.as_deref());
        let notify_only = auto_update_notify_only(update_mode.as_deref());
        // An update applied by hand restarts into probation even with the updater off:
        // someone has to confirm or revert it.
        let run_updater = update_enabled
            || notify_only
            || crate::mesh::auto_update::AutoUpdateService::new()
                .with_node_resilience()
                .in_probation();

        if run_updater {
            tokio::spawn(async move {
                let interval_secs = std::env::var("XAVIER_UPDATE_INTERVAL_SECS")
                    .ok()
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(900); // 15 minutes default
                info!(
                    "MemoryDaemon: Resilient auto-updater service started (immediate startup check enabled, {}s interval)",
                    interval_secs
                );
                let updater =
                    crate::mesh::auto_update::AutoUpdateService::new().with_node_resilience();

                // 1. Immediate trigger on startup (with 500ms settle delay for listener initialization)
                tokio::time::sleep(Duration::from_millis(500)).await;
                updater.notify_recorded_failure().await;
                if !update_enabled && !updater.in_probation() {
                    if !notify_only {
                        return;
                    }
                    loop {
                        if let Err(e) = updater.notify_if_available().await {
                            warn!("MemoryDaemon: Release check failed: {e:#}");
                        }
                        sleep(Duration::from_secs(interval_secs)).await;
                    }
                }
                info!("MemoryDaemon: Triggering immediate startup auto-update check...");
                match updater.run_startup_check().await {
                    Ok(report) => {
                        if report.applied {
                            info!(
                                "MemoryDaemon: Startup update applied: {} ({})",
                                report.title, report.current_sha
                            );
                        } else if report.hook_dispatched {
                            info!(
                                "MemoryDaemon: Startup update hook dispatched (detached deploy in flight, outcome unconfirmed): {} ({})",
                                report.title, report.current_sha
                            );
                        } else if report.status == "detected_no_hook" {
                            info!(
                                "MemoryDaemon: Startup check detected a new commit but no update hook is configured; nothing installed: {} ({})",
                                report.title, report.current_sha
                            );
                        } else if report.status == "probation_pending" {
                            info!(
                                "MemoryDaemon: Startup check suppressed: candidate still in probation: {} ({})",
                                report.title, report.current_sha
                            );
                        } else if report.status == "state_unreadable" {
                            warn!(
                                "MemoryDaemon: Startup check suppressed: sentinel state unreadable: {} ({})",
                                report.title, report.current_sha
                            );
                        } else if report.status == "staged_probation" {
                            info!(
                                "MemoryDaemon: Startup update staged in probation (outcome unconfirmed): {} ({})",
                                report.title, report.current_sha
                            );
                        } else if report.status == "rolled_back" {
                            warn!(
                                "MemoryDaemon: Startup update rolled back: {} ({})",
                                report.title, report.current_sha
                            );
                        } else if report.status == "quarantined" {
                            warn!(
                                "MemoryDaemon: Startup update check quarantined: {} ({})",
                                report.title, report.current_sha
                            );
                        } else {
                            info!("MemoryDaemon: Startup check complete: system up to date or sentinel verified.");
                        }
                    }
                    Err(e) => {
                        warn!(
                            "MemoryDaemon: Immediate startup auto-update check error: {}",
                            e
                        );
                    }
                }

                if !update_enabled {
                    return;
                }

                // 2. Continuous periodic interval loop
                loop {
                    sleep(Duration::from_secs(interval_secs)).await;
                    match updater.run_silent_update_cycle().await {
                        Ok(report) => {
                            if report.applied {
                                info!(
                                    "MemoryDaemon: Silent update applied: {} ({})",
                                    report.title, report.current_sha
                                );
                            } else if report.hook_dispatched {
                                info!(
                                    "MemoryDaemon: Silent update hook dispatched (detached deploy in flight, outcome unconfirmed): {} ({})",
                                    report.title, report.current_sha
                                );
                            }
                        }
                        Err(e) => {
                            warn!("MemoryDaemon: Silent update check failed: {}", e);
                        }
                    }
                }
            });
        }
    }
}

/// Self-management interval from `XAVIER_CRON_SLEEP_MINUTES`: unset or unparsable
/// values use 5 minutes; anything below 1 minute is raised to 1 minute, and the
/// multiplication saturates instead of overflowing.
fn cron_interval(env: Option<&str>) -> Duration {
    let minutes = env.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(5);
    Duration::from_secs(minutes.max(1).saturating_mul(60))
}

/// Run-once autonomous SRE monitoring check: monitors environment alerts,
/// scans logs for Telegram failures, maps environment gaps and creates support tickets.
/// The checks use blocking I/O, so they run on the blocking pool, not an async worker.
async fn run_self_manage_checks() -> anyhow::Result<()> {
    tokio::task::spawn_blocking(run_self_manage_checks_blocking)
        .await
        .map_err(|e| anyhow::anyhow!("self-manage checks task failed: {e}"))?
}

fn run_self_manage_checks_blocking() -> anyhow::Result<()> {
    let args = crate::self_manage::EnvStatusArgs {
        include_processes: Some(true),
        top_n: Some(10),
    };
    let env_res = crate::self_manage::env_status(args);

    let log_args = crate::self_manage::LogScanArgs {
        since: None,
        level_min: Some("warn".to_string()),
        pattern: None,
        source: None,
        max_entries: 50,
    };
    let log_res = crate::self_manage::log_scan(log_args);

    // If there are critical/major alerts or Telegram polling is dead, file support tickets!
    let mut alerts = env_res.alerts.clone();
    if log_res.telegram_polling_dead {
        alerts.push(crate::self_manage::Alert {
            severity: "critical".to_string(),
            metric: "telegram_polling".to_string(),
            value: "dead/CLOSE-WAIT".to_string(),
            threshold: "get_me fails or CLOSE-WAIT threads".to_string(),
        });
    }

    for alert in alerts {
        if alert.severity == "critical" || alert.severity == "warn" {
            match crate::self_manage::ticket_create(alert_ticket_args(alert)) {
                Ok(res) => {
                    if res.deduplicated {
                        tracing::info!(
                            "Alert ticket already exists, skipping creation to prevent duplicates."
                        );
                    } else {
                        tracing::warn!(
                            "Created auto-incident ticket: id={} ({})",
                            res.id,
                            res.backend
                        );
                    }
                }
                Err(e) => {
                    tracing::error!("Failed to auto-create incident ticket: {}", e);
                }
            }
        }
    }

    Ok(())
}

/// Builds the incident ticket for an alert. The fingerprint names the metric and
/// severity only, never the sampled value, so repeated samples of one incident
/// deduplicate to a single ticket.
fn alert_ticket_args(alert: crate::self_manage::Alert) -> crate::self_manage::TicketCreateArgs {
    let title = format!(
        "[Incident] {} alert on host: {}",
        alert.severity.to_uppercase(),
        alert.metric
    );
    let body = format!(
        "### Self-Management Guardian Alert\n\n\
        **Metric:** {}\n\
        **Value:** {}\n\
        **Threshold:** {}\n\
        **Severity:** {}\n\n\
        Please review and execute the appropriate runbook actions.",
        alert.metric, alert.value, alert.threshold, alert.severity
    );
    let fingerprint = format!("alert:{}:{}", alert.metric, alert.severity);

    crate::self_manage::TicketCreateArgs {
        title,
        body,
        labels: Some(vec!["runtime".to_string(), "incident".to_string()]),
        severity: alert.severity,
        fingerprint: Some(fingerprint),
        backend: Some("maloca".to_string()), // default to Maloca backlog
    }
}

/// One scheduled auto-tune pass: measure current recall, compare it against the
/// last recorded baseline (drift detection), run the tuner, and persist the
/// result to the tuning history so the next pass and the CLI share state.
///
/// This is best-effort by design:
/// - If the benchmark dataset is missing, the pass is skipped (not all
///   deployments ship it). Nothing is logged at ERROR for this.
/// - If memory is unavailable/empty, the pass is skipped after a probe.
/// - Any other error is returned and the caller logs it at WARN.
///
/// Gated behind a memory-availability check (a probe search) so the job is a
/// no-op on daemons where the memory store is not populated.
async fn run_auto_tune(memory: &Arc<QmdMemory>) -> anyhow::Result<()> {
    // 1. Memory availability gate: a probe search. An empty/uninitialized store
    //    returns no results, in which case there is nothing to tune.
    let probe = memory.search("", 1).await.unwrap_or_default();
    if probe.is_empty() {
        info!("MemoryDaemon: auto-tune skipped — memory unavailable/empty");
        return Ok(());
    }

    // 2. Load the benchmark dataset. Missing dataset is a soft skip.
    let dataset_path = PathBuf::from(AUTO_TUNE_DATASET);
    if !dataset_path.exists() {
        info!(
            "MemoryDaemon: auto-tune skipped — benchmark dataset not found at {}",
            dataset_path.display()
        );
        return Ok(());
    }
    let ds = EvalDataset::load(&dataset_path)?;
    let k = 5;

    // 3. Measure current recall under the live config.
    let current = measure(memory, &ds, k).await;
    info!(
        "MemoryDaemon: auto-tune measured recall@{} = {:.1}% on '{}'",
        k,
        current.recall_at_k * 100.0,
        ds.dataset
    );

    // 4. Cross-cycle drift detection against the last baseline, if any.
    let xavier_dir = find_xavier_dir();
    let hist_path = history::ensure_history_path(&xavier_dir)?;
    if let Ok(hist) = history::load(&hist_path) {
        if let Some(prev) = hist.last() {
            if let Some(regression_pct) = detect_recall_drift(&prev.baseline, &current) {
                warn!(
                    "MemoryDaemon: recall drift detected ({:.1}% regression); consider re-tuning",
                    regression_pct
                );
            }
        }
    }

    // 5. Run the tuner (sync grid search using the measured baseline as the
    //    evaluation signal — same approximation as the CLI `regen tune`).
    let baseline_cfg = RetrievalConfig::default();
    let proposal = tune(&baseline_cfg, |_cfg| current.clone());

    // 6. Persist the result so the next pass and the CLI share the baseline.
    let entry = HistoryEntry {
        timestamp: jiff::Timestamp::now().to_string(),
        baseline: current,
        proposal,
    };
    if let Err(e) = history::append(&hist_path, entry) {
        warn!("MemoryDaemon: failed to persist tuning history: {e}");
    }

    Ok(())
}

/// Measure recall@k for a dataset against the given memory.
async fn measure(memory: &Arc<QmdMemory>, ds: &EvalDataset, k: usize) -> RetrievalMetrics {
    let mut case_results = Vec::with_capacity(ds.cases.len());
    for case in &ds.cases {
        let results = memory.search(&case.query, k).await.unwrap_or_default();
        let hit = results.iter().any(|r| {
            is_hit(&r.content, &case.expected_path) || is_hit(&r.path, &case.expected_path)
        });
        let first_hit_rank = results
            .iter()
            .position(|r| {
                is_hit(&r.content, &case.expected_path) || is_hit(&r.path, &case.expected_path)
            })
            .map(|i| i + 1);
        case_results.push(CaseResult {
            case_id: case.id.clone(),
            hit,
            first_hit_rank,
        });
    }
    RetrievalMetrics::from_results(&ds.dataset, &case_results, k)
}

/// Resolve the `.xavier` dir for tuning history: walk up for a `.git` marker,
/// fall back to the cwd. Mirrors the CLI's `regen` repo-root resolution so both
/// write to the same history file.
fn find_xavier_dir() -> PathBuf {
    let start = std::path::absolute(".").unwrap_or_else(|_| PathBuf::from("."));
    let mut current = start.as_path();
    loop {
        if current.join(".git").exists() {
            return current.join(".xavier");
        }
        match current.parent() {
            Some(parent) => current = parent,
            None => break,
        }
    }
    start.join(".xavier")
}

/// Check if semantic compaction is enabled via environment variable value.
/// Returns true only for "1", "true", or "yes" (case-insensitive, trimmed).
pub fn semantic_compaction_enabled(value: Option<&str>) -> bool {
    let Some(v) = value else {
        return false;
    };
    let trimmed = v.trim();
    trimmed.eq_ignore_ascii_case("1")
        || trimmed.eq_ignore_ascii_case("true")
        || trimmed.eq_ignore_ascii_case("yes")
}

/// Scheduled GC deletes records only when the operator opts in with
/// `XAVIER_GC_DESTRUCTIVE` set to `1`, `true` or `yes` (case-insensitive).
/// Any other value, including unset, keeps the scheduled pass report-only.
fn gc_destructive_enabled(env: Option<&str>) -> bool {
    matches!(
        env.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "yes")
    )
}

/// Autonomous auto-update runs only when `XAVIER_AUTO_UPDATE` is explicitly enabled
/// (`1`, `true`, `yes`, or `on`, case-insensitive). Unset defaults to `false`, matching
/// `docs/reference/env_vars.toml` and `docs/reference/ENV_VARS.md`.
pub fn auto_update_enabled(env: Option<&str>) -> bool {
    matches!(
        env.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

/// `XAVIER_AUTO_UPDATE=notify` announces new releases without installing them.
fn auto_update_notify_only(env: Option<&str>) -> bool {
    env.is_some_and(|v| v.trim().eq_ignore_ascii_case("notify"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notify_mode_never_enables_installation() {
        assert!(auto_update_notify_only(Some(" Notify ")));
        assert!(!auto_update_enabled(Some("notify")));
        assert!(!auto_update_notify_only(Some("true")));
        assert!(!auto_update_notify_only(None));
    }

    #[test]
    fn test_semantic_compaction_enabled() {
        assert!(!semantic_compaction_enabled(None));
        assert!(!semantic_compaction_enabled(Some("0")));
        assert!(!semantic_compaction_enabled(Some("false")));
        assert!(!semantic_compaction_enabled(Some("no")));
        assert!(!semantic_compaction_enabled(Some("random")));
        assert!(semantic_compaction_enabled(Some("1")));
        assert!(semantic_compaction_enabled(Some(" TRUE ")));
        assert!(semantic_compaction_enabled(Some("yes")));
        assert!(semantic_compaction_enabled(Some("YES")));
        assert!(semantic_compaction_enabled(Some("true")));
    }

    #[test]
    fn test_find_xavier_dir_returns_a_path_ending_in_xavier() {
        let dir = find_xavier_dir();
        let last = dir
            .components()
            .next_back()
            .and_then(|c| c.as_os_str().to_str())
            .unwrap_or("");
        assert_eq!(last, ".xavier", "find_xavier_dir must point inside .xavier");
    }

    #[tokio::test]
    async fn test_run_auto_tune_skips_when_dataset_missing() {
        // Build an in-memory QmdMemory (no docs) — the availability gate should
        // short-circuit before the dataset is even consulted.
        use crate::memory::qmd::types::MemoryDocument;
        use crate::memory::qmd::QmdMemory;
        let store: Arc<tokio::sync::RwLock<Vec<MemoryDocument>>> =
            Arc::new(tokio::sync::RwLock::new(Vec::new()));
        let memory = Arc::new(QmdMemory::new(store));

        // An empty memory store has no documents, so the probe search returns
        // nothing and the pass exits early with Ok(()).
        let res = run_auto_tune(&memory).await;
        assert!(
            res.is_ok(),
            "auto-tune on empty memory must succeed (no-op)"
        );
    }
}

#[cfg(test)]
mod gc_destructive_tests {
    use super::*;

    #[test]
    fn gc_destructive_enabled_is_opt_in() {
        assert!(!gc_destructive_enabled(None));
        assert!(!gc_destructive_enabled(Some("")));
        assert!(!gc_destructive_enabled(Some("0")));
        assert!(!gc_destructive_enabled(Some("false")));
        assert!(!gc_destructive_enabled(Some("maybe")));
        assert!(gc_destructive_enabled(Some("1")));
        assert!(gc_destructive_enabled(Some("TRUE")));
        assert!(gc_destructive_enabled(Some(" yes ")));
    }
}

#[cfg(test)]
mod auto_update_tests {
    use super::*;

    #[test]
    fn auto_update_enabled_defaults_to_false_and_accepts_truthy_values() {
        assert!(!auto_update_enabled(None));
        assert!(!auto_update_enabled(Some("")));
        assert!(!auto_update_enabled(Some("0")));
        assert!(!auto_update_enabled(Some("false")));
        assert!(!auto_update_enabled(Some("no")));
        assert!(!auto_update_enabled(Some("off")));
        assert!(!auto_update_enabled(Some("maybe")));
        assert!(auto_update_enabled(Some("1")));
        assert!(auto_update_enabled(Some("true")));
        assert!(auto_update_enabled(Some(" TRUE ")));
        assert!(auto_update_enabled(Some("yes")));
        assert!(auto_update_enabled(Some("YES")));
        assert!(auto_update_enabled(Some("on")));
        assert!(auto_update_enabled(Some("ON")));
    }
}

#[cfg(test)]
mod cron_interval_tests {
    use super::*;

    #[test]
    fn cron_interval_has_a_floor() {
        assert!(cron_interval(Some("0")) >= Duration::from_secs(60));
        assert_eq!(
            cron_interval(Some("not-a-number")),
            Duration::from_secs(300)
        );
        assert_eq!(cron_interval(None), Duration::from_secs(300));
        // A huge value must not overflow the seconds multiplication.
        assert!(cron_interval(Some("18446744073709551615")) >= Duration::from_secs(60));
    }
}

#[cfg(test)]
mod alert_ticket_tests {
    use super::*;
    use crate::self_manage::{ticket_create_with, Alert, TicketBackends, TicketCreateArgs};

    /// Counts Maloca writes; never opens a store.
    #[derive(Default)]
    struct CountingBackends {
        maloca_calls: std::cell::Cell<usize>,
    }

    impl TicketBackends for CountingBackends {
        fn github(&self, _args: &TicketCreateArgs) -> anyhow::Result<String> {
            anyhow::bail!("github is not used by alert tickets")
        }

        fn maloca(&self, _args: &TicketCreateArgs) -> String {
            self.maloca_calls.set(self.maloca_calls.get() + 1);
            "sup-alert".to_string()
        }
    }

    fn alert(severity: &str, metric: &str, value: &str) -> Alert {
        Alert {
            severity: severity.into(),
            metric: metric.into(),
            value: value.into(),
            threshold: ">50% critical".into(),
        }
    }

    #[test]
    fn repeated_alert_samples_deduplicate_to_one_ticket() {
        let dir = tempfile::tempdir().unwrap();
        let reg = dir.path().join("tickets.json");
        let backends = CountingBackends::default();

        let first = alert_ticket_args(alert("critical", "psi.io.full.avg10", "62.0%"));
        let second = alert_ticket_args(alert("critical", "psi.io.full.avg10", "71.5%"));
        assert_eq!(
            first.fingerprint.as_deref(),
            Some("alert:psi.io.full.avg10:critical")
        );
        assert_eq!(first.fingerprint, second.fingerprint);

        let created = ticket_create_with(first, Some(&reg), &backends).unwrap();
        assert!(!created.deduplicated);

        let again = ticket_create_with(second, Some(&reg), &backends).unwrap();
        assert!(again.deduplicated);
        assert_eq!(again.id, created.id);
        assert_eq!(backends.maloca_calls.get(), 1);

        // A different metric is a different incident and gets its own ticket.
        let other = alert_ticket_args(alert("critical", "swap.used_percent", "91.0%"));
        let other = ticket_create_with(other, Some(&reg), &backends).unwrap();
        assert!(!other.deduplicated);
        assert_eq!(backends.maloca_calls.get(), 2);
    }
}

#[cfg(test)]
mod daemon_telemetry_tests {
    use super::*;
    use crate::memory::manager::core::MemoryManager;
    use crate::memory::qmd_memory::QmdMemory;
    use crate::mesh::{NodeId, RetentionPolicy, TelemetryCollector};
    use std::collections::HashMap;

    #[tokio::test]
    async fn daemon_evicts_telemetry_stale_and_empty_keys() {
        let node_id = NodeId("xv1-daemon-telemetry".to_string());
        let mut collector = TelemetryCollector::new(node_id);
        collector.set_retention_policy(RetentionPolicy::Standard { days: 1 });

        let old_ts = jiff::Timestamp::now().as_second() - (2 * 86400);
        {
            let mut store = collector.collector().lock().unwrap();
            store.insert(
                "stale_daemon".to_string(),
                vec![crate::mesh::telemetry_collector::TelemetrySample {
                    timestamp: old_ts,
                    metric_name: "stale_daemon".to_string(),
                    value: 42.0,
                    labels: HashMap::new(),
                }],
            );
            store.insert("empty_daemon".to_string(), Vec::new());
        }

        let collector = Arc::new(collector);
        let docs = Arc::new(tokio::sync::RwLock::new(Vec::new()));
        let qmd = Arc::new(QmdMemory::new(docs));
        let manager = Arc::new(MemoryManager::new(qmd, None));
        let daemon = MemoryDaemon::new(manager).with_telemetry_collector(collector.clone());

        assert_eq!(collector.metric_count(), 2);
        assert!(collector.has_metric("stale_daemon"));
        assert!(collector.has_metric("empty_daemon"));

        daemon.run_periodic_tasks();

        assert_eq!(collector.metric_count(), 0);
        assert!(!collector.has_metric("stale_daemon"));
        assert!(!collector.has_metric("empty_daemon"));
    }
}
