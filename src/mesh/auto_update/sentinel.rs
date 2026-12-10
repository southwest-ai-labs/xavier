//! Rollback Sentinel & Failure Cycle Watchdog
//!
//! Enforces a 30-second Health Gate after any binary swap, executes autonomous
//! atomic rollback to .bak or the previous slot if /health fails, and trips
//! a quarantine circuit breaker to prevent endless crash loops.

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tracing::{error, info, warn};

use super::slots::{BinarySlot, SlotManager};

/// Current lifecycle status of the Sentinel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SentinelStatus {
    /// Normal operating state; no update under verification.
    Idle,
    /// Update applied, candidate is inside the 30-second Health Gate window.
    InProbation,
    /// Successfully validated 200 OK on /health; update finalized.
    Committed,
    /// Health check failed or timed out; autonomously reverted to backup.
    RolledBack,
    /// Consecutive failures exceeded threshold; updates frozen in cooldown.
    Quarantined,
}

/// Persistent sentinel state on disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SentinelState {
    pub status: SentinelStatus,
    pub candidate_sha: String,
    pub previous_sha: String,
    pub active_slot: String,
    pub backup_slot: String,
    pub started_at_secs: u64,
    pub deadline_secs: u64,
    pub consecutive_failures: u32,
    pub quarantine_until_secs: Option<u64>,
    pub last_error: Option<String>,
}

impl Default for SentinelState {
    fn default() -> Self {
        Self {
            status: SentinelStatus::Idle,
            candidate_sha: String::new(),
            previous_sha: String::new(),
            active_slot: "slot_a".to_string(),
            backup_slot: "slot_b".to_string(),
            started_at_secs: 0,
            deadline_secs: 0,
            consecutive_failures: 0,
            quarantine_until_secs: None,
            last_error: None,
        }
    }
}

/// Configuration options for Rollback Sentinel.
#[derive(Debug, Clone)]
pub struct SentinelConfig {
    pub state_file: PathBuf,
    pub health_gate_duration: Duration,
    pub poll_interval: Duration,
    pub max_consecutive_failures: u32,
    pub quarantine_duration: Duration,
}

impl Default for SentinelConfig {
    fn default() -> Self {
        let state_dir = std::env::var("XAVIER_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(".xavier"));

        Self {
            state_file: state_dir.join("update_sentinel.json"),
            health_gate_duration: Duration::from_secs(30),
            poll_interval: Duration::from_secs(1),
            max_consecutive_failures: 3,
            quarantine_duration: Duration::from_secs(7200), // 2 hours cooldown
        }
    }
}

/// Result of evaluating the health gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthGateDecision {
    /// Passed health check; update committed.
    Committed { sha: String },
    /// Failed health check or timeout; rolled back autonomously.
    RolledBack {
        sha: String,
        target_slot: String,
        reason: String,
    },
    /// Circuit breaker tripped due to consecutive failure loop.
    Quarantined {
        consecutive_failures: u32,
        until_secs: u64,
        reason: String,
    },
    /// No probation active.
    Skipped,
}

/// Autonomous Sentinel supervising health gating and rollback.
#[derive(Debug, Clone)]
pub struct RollbackSentinel {
    config: SentinelConfig,
}

impl RollbackSentinel {
    /// Create new sentinel with default or environment-configured settings.
    pub fn new() -> Self {
        Self::with_config(SentinelConfig::default())
    }

    /// Construct sentinel with custom configuration.
    pub fn with_config(config: SentinelConfig) -> Self {
        Self { config }
    }

    /// Helper to get current epoch seconds.
    fn current_epoch_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }

    /// Load sentinel state from disk or return default.
    pub fn load_state(&self) -> SentinelState {
        if self.config.state_file.exists() {
            if let Ok(content) = fs::read_to_string(&self.config.state_file) {
                if let Ok(state) = serde_json::from_str::<SentinelState>(&content) {
                    return state;
                }
            }
        }
        SentinelState::default()
    }

    /// Load sentinel state, failing closed (#4264 H2b): `Ok(default)` only
    /// when the state file is absent; an existing but unreadable or
    /// unparseable file is an `Err`, never a silently-assumed Idle. Guard
    /// callers must suppress updates on `Err` instead of proceeding.
    /// `load_state()` keeps its lenient semantics for other callers.
    pub fn load_state_checked(&self) -> Result<SentinelState> {
        if !self.config.state_file.exists() {
            return Ok(SentinelState::default());
        }
        let content = fs::read_to_string(&self.config.state_file)
            .with_context(|| format!("read sentinel state {:?}", self.config.state_file))?;
        serde_json::from_str::<SentinelState>(&content)
            .with_context(|| format!("parse sentinel state {:?}", self.config.state_file))
    }

    /// Persist state to disk safely.
    pub fn save_state(&self, state: &SentinelState) -> Result<()> {
        if let Some(parent) = self.config.state_file.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(state)?;
        let tmp = self.config.state_file.with_extension("tmp");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, &self.config.state_file)?;
        Ok(())
    }

    /// Check if auto-update is currently in quarantine cooldown.
    pub fn is_quarantined(&self) -> bool {
        let mut state = self.load_state();
        if state.status == SentinelStatus::Quarantined {
            if let Some(until) = state.quarantine_until_secs {
                let now = Self::current_epoch_secs();
                if now < until {
                    return true;
                } else {
                    // Quarantine expired, reset status to Idle
                    state.status = SentinelStatus::Idle;
                    state.quarantine_until_secs = None;
                    let _ = self.save_state(&state);
                    return false;
                }
            }
        }
        false
    }

    /// Start 30-second probation gate for a swapped candidate binary.
    pub fn start_probation(
        &self,
        candidate_sha: &str,
        previous_sha: &str,
        active_slot: &str,
        backup_slot: &str,
    ) -> Result<()> {
        let now = Self::current_epoch_secs();
        let deadline = now + self.config.health_gate_duration.as_secs();

        let mut state = self.load_state();
        state.status = SentinelStatus::InProbation;
        state.candidate_sha = candidate_sha.to_string();
        state.previous_sha = previous_sha.to_string();
        state.active_slot = active_slot.to_string();
        state.backup_slot = backup_slot.to_string();
        state.started_at_secs = now;
        state.deadline_secs = deadline;
        state.last_error = None;

        self.save_state(&state)?;

        info!(
            "Sentinel: Armed 30s probation Health Gate for candidate {} (deadline in {}s)",
            candidate_sha,
            self.config.health_gate_duration.as_secs()
        );
        Ok(())
    }

    /// Commit the current update after health verification passes.
    pub fn commit_update(&self) -> Result<()> {
        let mut state = self.load_state();
        state.status = SentinelStatus::Committed;
        state.consecutive_failures = 0;
        state.last_error = None;
        self.save_state(&state)?;

        info!(
            "Sentinel: Health Gate PASSED. Update {} successfully committed.",
            state.candidate_sha
        );
        Ok(())
    }

    /// Parse a persisted slot name ("slot_a"/"slot_b") back into a BinarySlot.
    fn slot_from_name(name: &str) -> Option<BinarySlot> {
        if name.contains("slot_a") {
            Some(BinarySlot::SlotA)
        } else if name.contains("slot_b") {
            Some(BinarySlot::SlotB)
        } else {
            None
        }
    }

    /// Cancel an armed probation without quarantine punishment (#4264 H1/H1c).
    ///
    /// Used when the update hook failed to launch *after* the slot swap and
    /// probation were already armed: the candidate was never installed or
    /// started, so this is not a candidate failure — `consecutive_failures`
    /// is left unchanged.
    ///
    /// Ordering is intent-first to avoid split-brain (#4264 H1c): the Idle
    /// state (candidate fields retained for forensics, `last_error` = reason)
    /// is persisted BEFORE the slot pointer is restored. If that intent
    /// write fails, nothing has been mutated yet. If the pointer restore
    /// then fails, the InProbation snapshot is written back so (state,
    /// pointer) stay a consistent pair and the startup health gate retains
    /// authority over the candidate; the error is propagated to the caller.
    /// Residual window: a kill between the intent write and the pointer
    /// restore leaves the candidate slot active with no gate armed. The
    /// candidate is canary-verified before swap, so an unsupervised start
    /// of it is the accepted residual — preferred over the split-brain
    /// alternative (pointer restored, sentinel still InProbation), which
    /// would make the next startup roll back a healthy previous binary.
    pub fn cancel_probation(&self, slot_mgr: &SlotManager, reason: &str) -> Result<()> {
        let snapshot = self.load_state();
        if snapshot.status != SentinelStatus::InProbation {
            return Ok(());
        }
        warn!(
            "Sentinel: Cancelling probation for candidate {} without failure punishment. Reason: {}",
            snapshot.candidate_sha, reason
        );
        // 1. Record intent first.
        let mut intent = snapshot.clone();
        intent.status = SentinelStatus::Idle;
        intent.last_error = Some(reason.to_string());
        self.save_state(&intent)?;
        // 2. Restore the previous active slot.
        if let Err(err) = slot_mgr
            .atomic_rollback(Self::slot_from_name(&snapshot.backup_slot))
            .context("SlotManager failed to restore previous slot on probation cancel")
        {
            // #4264 H1c: re-arm the InProbation snapshot ONLY if the active
            // pointer is still on the candidate slot. If the pointer
            // already moved (e.g. link flipped before a marker failure),
            // re-saving InProbation would re-arm supervision over the
            // previous binary and charge the candidate for it; leave the
            // Idle intent in place instead. Either way the pair stays
            // consistent: (InProbation, candidate) or (Idle, previous).
            let pointer_on_candidate = slot_mgr
                .detect_active_slot()
                .ok()
                .zip(Self::slot_from_name(&snapshot.active_slot))
                .map(|(active, candidate)| active == candidate)
                .unwrap_or(false);
            if pointer_on_candidate {
                if let Err(restore_err) = self.save_state(&snapshot) {
                    error!(
                        "Sentinel: FAILED to restore InProbation snapshot after cancel rollback failure ({err:#}): {restore_err:#}"
                    );
                }
            } else {
                warn!(
                    "Sentinel: cancel rollback failed ({err:#}) but active pointer is no longer on candidate {}; keeping Idle intent",
                    snapshot.candidate_sha
                );
            }
            return Err(err);
        }
        Ok(())
    }

    /// Execute autonomous rollback when candidate fails health check.
    pub fn trigger_rollback(
        &self,
        slot_mgr: &SlotManager,
        reason: &str,
    ) -> Result<HealthGateDecision> {
        let mut state = self.load_state();
        warn!(
            "Sentinel: Triggering autonomous rollback for candidate {}! Reason: {}",
            state.candidate_sha, reason
        );

        // Determine backup slot enum if known
        let target_slot = Self::slot_from_name(&state.backup_slot);

        // Execute atomic rollback via slot manager
        slot_mgr
            .atomic_rollback(target_slot)
            .context("SlotManager failed to execute atomic rollback")?;

        state.consecutive_failures += 1;
        state.last_error = Some(reason.to_string());

        let decision = if state.consecutive_failures >= self.config.max_consecutive_failures {
            let now = Self::current_epoch_secs();
            let quarantine_until = now + self.config.quarantine_duration.as_secs();
            state.status = SentinelStatus::Quarantined;
            state.quarantine_until_secs = Some(quarantine_until);

            error!(
                "Sentinel: Consecutive failures ({}) reached threshold. Auto-update QUARANTINED until epoch {}.",
                state.consecutive_failures, quarantine_until
            );

            HealthGateDecision::Quarantined {
                consecutive_failures: state.consecutive_failures,
                until_secs: quarantine_until,
                reason: reason.to_string(),
            }
        } else {
            state.status = SentinelStatus::RolledBack;
            HealthGateDecision::RolledBack {
                sha: state.candidate_sha.clone(),
                target_slot: state.backup_slot.clone(),
                reason: reason.to_string(),
            }
        };

        self.save_state(&state)?;
        Ok(decision)
    }

    /// Supervise the 30-second Health Gate:
    /// Asynchronously polls `health_probe` until HTTP 200 OK is received or deadline expires.
    /// If probe fails or times out, executes autonomous rollback immediately without human intervention.
    ///
    /// HTTP 200 alone never commits (#4264 H2): a healthy response from the
    /// *previous* binary (e.g. the deploy hook died before installing) must
    /// not confirm the candidate. `identity_probe` must additionally confirm
    /// the running process actually is the candidate binary; on mismatch the
    /// gate rolls back through the normal failure path, because leaving the
    /// active pointer on an unverified candidate (misconfigured launch) is
    /// exactly what rollback exists to prevent.
    pub async fn supervise_health_gate<F, Fut, I>(
        &self,
        slot_mgr: &SlotManager,
        health_probe: F,
        identity_probe: I,
    ) -> Result<HealthGateDecision>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<bool>>,
        I: Fn() -> bool,
    {
        let mut state = self.load_state();
        if state.status != SentinelStatus::InProbation {
            return Ok(HealthGateDecision::Skipped);
        }

        // #4264 H1c self-heal: a previous partial restore can leave
        // InProbation recorded while the active pointer already points at
        // the previous (non-candidate) slot. Supervising that state would
        // charge/roll back the wrong binary. Disarm without punishment —
        // the running binary is already the non-candidate — and skip.
        // If detection itself fails, fall through to the normal gate.
        if let Ok(active_slot) = slot_mgr.detect_active_slot() {
            if let Some(candidate_slot) = Self::slot_from_name(&state.active_slot) {
                if active_slot != candidate_slot {
                    warn!(
                        "Sentinel: Stale probation for candidate {} disarmed at gate entry: persisted InProbation(CANDIDATE) while slot pointer already on {:?}; no commit, no rollback charge",
                        state.candidate_sha, active_slot
                    );
                    state.status = SentinelStatus::Idle;
                    state.last_error = Some(
                        "stale-probation-disarmed: pointer already off candidate at health gate entry"
                            .to_string(),
                    );
                    self.save_state(&state)?;
                    return Ok(HealthGateDecision::Skipped);
                }
            }
        }

        if !identity_probe() {
            let reason = format!(
                "identity confirmation failed: running process is not candidate {} (HTTP health alone must not commit)",
                state.candidate_sha
            );
            warn!("Sentinel: {reason}");
            return self.trigger_rollback(slot_mgr, &reason);
        }

        let deadline = tokio::time::Instant::now() + self.config.health_gate_duration;
        let poll_interval = self.config.poll_interval;

        info!(
            "Sentinel: Monitoring Health Gate (timeout {:?}) for candidate {}...",
            self.config.health_gate_duration, state.candidate_sha
        );

        loop {
            // Check if deadline expired
            if tokio::time::Instant::now() >= deadline {
                let reason = format!(
                    "Health Gate timed out after {:?}",
                    self.config.health_gate_duration
                );
                return self.trigger_rollback(slot_mgr, &reason);
            }

            // Probe /health
            match health_probe().await {
                Ok(true) => {
                    self.commit_update()?;
                    return Ok(HealthGateDecision::Committed {
                        sha: state.candidate_sha,
                    });
                }
                Ok(false) => {
                    warn!("Sentinel: /health responded non-200, retrying...");
                }
                Err(e) => {
                    warn!(
                        "Sentinel: Health probe connection error: {}, retrying...",
                        e
                    );
                }
            }

            tokio::time::sleep(poll_interval).await;
        }
    }
}
