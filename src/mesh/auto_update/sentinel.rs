//! Rollback Sentinel & Failure Cycle Watchdog
//!
//! Enforces a 30-second Health Gate after any binary swap, executes autonomous
//! atomic rollback to .bak or the previous slot if /health fails, and trips
//! a quarantine circuit breaker to prevent endless crash loops.

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::future::Future;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tracing::{debug, error, info, warn};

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

/// RAII guard for the cross-process apply lock (#4264 H2b, #4298).
///
/// Holds the lockfile's open fd, on which `flock(2)` was taken
/// (`LOCK_EX | LOCK_NB`). Dropping the guard closes the fd, which
/// releases the flock in the kernel — including when the holder
/// process dies, so crash-while-holding needs no stale-lock recovery.
///
/// The lockfile is deliberately NOT unlinked on drop (and never
/// unlinked by-path anywhere in this module): every contender must
/// flock the same persistent inode. Unlinking by path would let a
/// successor create a second inode, flock it successfully, and run
/// concurrently with a still-live holder — exactly the dual-holder
/// residual the previous create_new+steal scheme left behind (#4298).
pub struct ApplyLock {
    _file: fs::File,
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
                    if let Err(e) = self.save_state(&state) {
                        warn!(
                            "Sentinel: quarantine expired but resetting state to Idle failed: {e:#}; on-disk state remains expired-Quarantined (recoverable via interrupted-candidate fingerprint)"
                        );
                    }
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

    /// Parse a persisted slot name ("slot_a"/"slot_b") back into a BinarySlot
    /// (exact match only, #4264 round 5).
    fn slot_from_name(name: &str) -> Option<BinarySlot> {
        match name.trim() {
            "slot_a" => Some(BinarySlot::SlotA),
            "slot_b" => Some(BinarySlot::SlotB),
            _ => None,
        }
    }

    /// Disarm an interrupted cancel (#4264 M-3): `Idle` intent was persisted
    /// but the process died before the slot pointer was restored, leaving
    /// the candidate slot active with no gate armed. Fingerprint: status
    /// Eligible status (Idle / RolledBack / expired Quarantined, #4264
    /// Medium A) + candidate_sha non-empty + candidate slot (persisted
    /// `active_slot`) still the detected active slot + a distinct backup
    /// slot whose binary exists. On match: roll the pointer back to the
    /// backup slot and clear candidate fields (no failure charge — a
    /// completed cancel leaves the pointer at backup, and a successful
    /// commit uses Committed status, so neither false-fires). Returns
    /// true when a disarm happened.
    /// Interrupted-candidate fingerprint (#4264 M-3/L-2, generalized in
    /// Medium A): eligible status persisted with candidate fields
    /// retained and the detected active slot still the candidate (or slot
    /// fields malformed such that the pointer cannot be proven to be on
    /// the backup). Pure check (no backup-existence requirement): guards
    /// must suppress fail-closed when this matches but the disarm itself
    /// cannot run (e.g. backup binary missing), instead of proceeding.
    /// Statuses in which a candidate-active pointer is an interrupted
    /// recovery (#4264 Medium A): Idle (intent persisted), RolledBack
    /// (accounting persisted but pointer restore failed pre-flip and the
    /// snapshot restore also failed/was killed), and Quarantined whose
    /// cooldown has expired. Committed and InProbation are excluded —
    /// probation has its own guard arm and supervision path.
    fn interrupted_candidate_status_eligible(state: &SentinelState) -> bool {
        match state.status {
            SentinelStatus::Idle | SentinelStatus::RolledBack => true,
            SentinelStatus::Quarantined => state
                .quarantine_until_secs
                .map(|until| until <= Self::current_epoch_secs())
                .unwrap_or(false),
            _ => false,
        }
    }

    /// Generalized interrupted-candidate fingerprint (#4264 Medium A):
    /// candidate_sha non-empty, eligible status (above), exact slot
    /// parsing, and the detected active slot is the candidate — or the
    /// slot fields are malformed such that the pointer cannot be proven
    /// to be on the backup (conservative: suppress). A pointer provably
    /// on the backup slot is the only no-fingerprint outcome besides
    /// ineligible status / empty candidate.
    pub fn interrupted_cancel_fingerprint(&self, slot_mgr: &SlotManager) -> bool {
        let state = self.load_state();
        if state.candidate_sha.is_empty() || !Self::interrupted_candidate_status_eligible(&state) {
            return false;
        }
        let candidate = Self::slot_from_name(&state.active_slot);
        let backup = Self::slot_from_name(&state.backup_slot);
        let detected = slot_mgr.detect_active_slot().ok();
        match (candidate, backup) {
            (Some(c), Some(b)) => c != b && detected == Some(c),
            (Some(c), None) => detected == Some(c),
            (None, Some(b)) => detected != Some(b),
            (None, None) => true,
        }
    }

    pub fn disarm_interrupted_cancel(&self, slot_mgr: &SlotManager) -> Result<bool> {
        let mut state = self.load_state();
        if state.candidate_sha.is_empty() || !Self::interrupted_candidate_status_eligible(&state) {
            return Ok(false);
        }
        let (Some(candidate), Some(backup)) = (
            Self::slot_from_name(&state.active_slot),
            Self::slot_from_name(&state.backup_slot),
        ) else {
            return Ok(false);
        };
        if candidate == backup {
            return Ok(false);
        }
        if slot_mgr.detect_active_slot().ok() != Some(candidate) {
            return Ok(false);
        }
        if !slot_mgr.slot_binary_path(backup).exists() {
            return Ok(false);
        }
        warn!(
            "Sentinel: Interrupted cancel detected for candidate {} (Idle intent, candidate slot still active); restoring backup slot {} without failure charge",
            state.candidate_sha,
            backup.as_str()
        );
        slot_mgr.atomic_rollback(Some(backup)).context(
            "SlotManager failed to restore backup slot while disarming interrupted cancel",
        )?;
        state.status = SentinelStatus::Idle;
        state.quarantine_until_secs = None;
        state.candidate_sha.clear();
        state.previous_sha.clear();
        state.active_slot = backup.as_str().to_string();
        state.backup_slot.clear();
        state.last_error = Some(
            "interrupted-cancel-disarmed: Idle intent found with candidate slot active; pointer restored to backup"
                .to_string(),
        );
        self.save_state(&state)?;
        Ok(true)
    }

    /// Try to acquire the cross-process apply lock (#4264 H2b TOCTOU,
    /// #4298).
    ///
    /// The lockfile lives beside the sentinel state file and is never
    /// unlinked. It is opened (created if absent) and flocked with
    /// `LOCK_EX | LOCK_NB` on the open fd; the returned guard retains
    /// that fd for the caller's whole critical section, and dropping
    /// it releases the flock when the fd closes. A holder that dies
    /// (crash, SIGKILL) releases the flock in the kernel, so the next
    /// acquirer recovers immediately — there is no mtime/pid steal
    /// rule to race. Contention (`EWOULDBLOCK`/`EAGAIN`) is
    /// non-blocking and has no side effects: it returns `Ok(None)`,
    /// the same outcome callers already map to an `update_in_progress`
    /// suppression report.
    ///
    /// On non-Unix targets there is no flock(2); [`Self::try_flock`]
    /// is a documented no-op fallback there (the fd is still held by
    /// the guard, but no mutual exclusion is provided). Unix is the
    /// supported platform for the apply lock.
    pub fn try_acquire_apply_lock(&self) -> Result<Option<ApplyLock>> {
        use std::io::{Seek as _, SeekFrom, Write as _};
        let dir = self
            .config
            .state_file
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        fs::create_dir_all(&dir).with_context(|| format!("create sentinel state dir {:?}", dir))?;
        let path = dir.join("update_apply.lock");
        let mut file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("open apply lock {:?}", path))?;
        if !Self::try_flock(&file)? {
            // Contended: our fd closes unused; no state was touched.
            return Ok(None);
        }
        // Forensic holder token ("pid:epoch:token"), same shape the
        // create_new scheme wrote, so the lockfile still says who
        // holds it. Best-effort only: the flock, not the content,
        // is the lock — a write failure must not fail acquisition.
        static LOCK_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let counter = LOCK_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let token = format!(
            "{}-{}-{}-{}",
            std::process::id(),
            now.as_nanos(),
            counter,
            now.as_secs() % 1_000_003
        );
        let _ = file.set_len(0);
        let _ = file.seek(SeekFrom::Start(0));
        let _ = writeln!(file, "{}:{}:{}", std::process::id(), now.as_secs(), token);
        Ok(Some(ApplyLock { _file: file }))
    }

    /// Non-blocking exclusive flock on an already-open lockfile fd.
    /// `Ok(true)` = acquired, `Ok(false)` = contended
    /// (`EWOULDBLOCK`/`EAGAIN`), `Err` = any other syscall failure.
    #[cfg(unix)]
    #[allow(unsafe_code)] // single flock(2) call; std has no flock wrapper
    fn try_flock(file: &fs::File) -> Result<bool> {
        use std::os::unix::io::AsRawFd as _;
        let fd = file.as_raw_fd();
        loop {
            // SAFETY: `fd` is a valid, open descriptor owned by `file`,
            // which stays alive for the whole call. flock(2) takes the
            // operation by value and dereferences no pointers, so there
            // are no memory-safety preconditions beyond a live fd;
            // LOCK_EX|LOCK_NB never blocks.
            let rc = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                return Ok(true);
            }
            let err = std::io::Error::last_os_error();
            match err.raw_os_error() {
                Some(code) if code == libc::EINTR => continue,
                Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN => {
                    return Ok(false);
                }
                _ => return Err(err).context("flock apply lock"),
            }
        }
    }

    #[cfg(not(unix))]
    fn try_flock(_file: &fs::File) -> Result<bool> {
        // No flock(2) on this platform: documented fallback, always
        // reports acquired (see `try_acquire_apply_lock`).
        Ok(true)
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

        // #4264 M-2: failure accounting persists FIRST, regardless of the
        // pointer restore outcome. A marker-write failure inside
        // atomic_rollback must never strands the state in InProbation in
        // this process (the next supervise entry would re-charge the same
        // candidate); the durable RolledBack/Quarantined state fails
        // updates closed via the guard/quarantine until manual repair.
        // #4264 M-R5-2: a PRE-flip failure (pointer still on the candidate)
        // is the exception handled below — there the InProbation snapshot
        // is restored with the incremented accounting and Err returned.
        let snapshot = state.clone();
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

        // Execute atomic rollback via slot manager.
        if let Err(err) = slot_mgr.atomic_rollback(target_slot) {
            // Distinguish post-flip failures (pointer already reverted,
            // e.g. marker write after the link flip: accounting durable,
            // decision stands) from pre-flip failures (pointer still on
            // the candidate: a durable RolledBack would let the guard
            // pass while the unverified candidate is active, and the next
            // apply could overwrite the last-good slot).
            let pointer_reverted =
                target_slot.is_some() && slot_mgr.detect_active_slot().ok() == target_slot;
            // Quarantine branch keeps the durable behaviour even pre-flip:
            // persisted Quarantined suppresses all updates via the guard,
            // and on expiry is_quarantined resets to Idle with candidate
            // fields retained, where the interrupted-cancel disarm then
            // repairs the pointer. Non-quarantine pre-flip failures below
            // restore InProbation + Err instead.
            let quarantined = state.status == SentinelStatus::Quarantined;
            if !pointer_reverted && !quarantined {
                let mut restore = snapshot;
                restore.status = SentinelStatus::InProbation;
                restore.consecutive_failures = state.consecutive_failures;
                restore.last_error = state.last_error.clone();
                // Honest outcome reporting (#4264 Medium A): claim the
                // snapshot restored ONLY when the save actually succeeded.
                // On save failure the persisted RolledBack(+candidate
                // pointer) state is recoverable at the next guard entry via
                // the generalized interrupted-candidate disarm.
                let restore_note = match self.save_state(&restore) {
                    Ok(()) => format!(
                        "InProbation snapshot restored with failure count {}",
                        state.consecutive_failures
                    ),
                    Err(save_err) => {
                        error!(
                            "Sentinel: FAILED to restore InProbation snapshot after pre-flip rollback failure ({err:#}): {save_err:#}; persisted state remains RolledBack with candidate pointer (recoverable via interrupted-candidate disarm at next guard entry)"
                        );
                        "InProbation snapshot restore FAILED (persisted RolledBack; recovery via interrupted-candidate disarm at next guard entry)"
                            .to_string()
                    }
                };
                return Err(err).context(format!(
                    "atomic rollback failed before pointer flip for candidate {}; {restore_note}",
                    state.candidate_sha
                ));
            }
            error!(
                "Sentinel: FAILED to fully restore previous slot pointer for candidate {} ({err:#}); state persisted as {:?} with failure count {}, pointer may need manual repair",
                state.candidate_sha, state.status, state.consecutive_failures
            );
        }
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
        // Interrupted-candidate fingerprint (generalized statuses above):
        // startup only enters supervision on InProbation, so RolledBack /
        // expired-Quarantined recovery reaches disarm via the cycle/apply
        // guard fall-through — this call covers the same fingerprint when
        // the gate is entered with an eligible persisted state.
        // disarm to the backup slot before anything else (#4264 M-3).
        if self.disarm_interrupted_cancel(slot_mgr)? {
            return Ok(HealthGateDecision::Skipped);
        }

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn sentinel_for(state_file: &Path) -> RollbackSentinel {
        RollbackSentinel::with_config(SentinelConfig {
            state_file: state_file.to_path_buf(),
            ..SentinelConfig::default()
        })
    }

    #[test]
    fn apply_lock_second_acquire_contended_while_first_guard_alive() {
        // #4298 test 1: a second acquire while the first guard is alive
        // reports contention (Ok(None), which callers map to
        // update_in_progress) and does not steal the lock.
        let temp_dir = tempfile::tempdir().unwrap();
        let state_file = temp_dir.path().join("sentinel.json");
        let first_sentinel = sentinel_for(&state_file);
        let second_sentinel = sentinel_for(&state_file);

        let first = first_sentinel
            .try_acquire_apply_lock()
            .unwrap()
            .expect("first acquire succeeds");
        assert!(
            second_sentinel.try_acquire_apply_lock().unwrap().is_none(),
            "second acquire must be contended while the first guard is alive"
        );
        assert!(
            second_sentinel.try_acquire_apply_lock().unwrap().is_none(),
            "contention must persist (no steal) while the first guard is alive"
        );
        drop(first);
    }

    #[test]
    fn apply_lock_released_on_drop_and_lockfile_persists() {
        // #4298 test 2: dropping the guard releases the flock (fd
        // close), so a later acquire succeeds. The lockfile itself
        // must persist: unlinking it on drop would let a successor
        // flock a fresh inode concurrently with a live holder.
        let temp_dir = tempfile::tempdir().unwrap();
        let state_file = temp_dir.path().join("sentinel.json");
        let lock_path = temp_dir.path().join("update_apply.lock");
        let sentinel = sentinel_for(&state_file);

        let first = sentinel
            .try_acquire_apply_lock()
            .unwrap()
            .expect("first acquire succeeds");
        assert!(lock_path.exists(), "lockfile exists while held");

        drop(first);
        assert!(
            lock_path.exists(),
            "drop must not unlink the lockfile (#4298: same inode for every contender)"
        );
        assert!(
            sentinel.try_acquire_apply_lock().unwrap().is_some(),
            "acquire succeeds again after the first guard dropped"
        );
    }

    #[cfg(unix)]
    #[test]
    #[allow(unsafe_code)] // direct flock(2) on an independent fd, test-only
    fn apply_lock_contended_by_independent_fd_flock() {
        // #4298 test 3: an independent open file description flocked
        // directly (the multi-handle/cross-process shape: a separate
        // open+flock, no lockfile unlink involved) contends the
        // sentinel acquire; releasing it lets the acquire through.
        use std::os::unix::io::AsRawFd as _;

        let temp_dir = tempfile::tempdir().unwrap();
        let state_file = temp_dir.path().join("sentinel.json");
        let lock_path = temp_dir.path().join("update_apply.lock");
        let sentinel = sentinel_for(&state_file);

        let manual = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        // SAFETY: `manual` is a live open fd for this call, and flock
        // dereferences no pointers; LOCK_EX|LOCK_NB is non-blocking.
        let rc = unsafe { libc::flock(manual.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        assert_eq!(rc, 0, "manual flock must succeed on a free lockfile");

        assert!(
            sentinel.try_acquire_apply_lock().unwrap().is_none(),
            "independent flock holder must contend the sentinel acquire"
        );
        assert!(
            lock_path.exists(),
            "contention paths must not unlink the lockfile"
        );

        // SAFETY: same live fd as above; LOCK_UN drops the manual lock.
        let rc = unsafe { libc::flock(manual.as_raw_fd(), libc::LOCK_UN) };
        assert_eq!(rc, 0, "manual unlock must succeed");
        drop(manual);

        assert!(
            sentinel.try_acquire_apply_lock().unwrap().is_some(),
            "acquire succeeds once the independent holder releases"
        );
    }
}
