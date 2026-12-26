//! Blue-Green Binary Slots & Atomic Symlink/Rename Swap
//!
//! Provides ETXTBSY-safe binary replacement, dual-slot layout,
//! and pre-flight canary sandbox validation.

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// Binary slots for Blue-Green execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BinarySlot {
    SlotA,
    SlotB,
}

impl BinarySlot {
    pub fn other(&self) -> Self {
        match self {
            BinarySlot::SlotA => BinarySlot::SlotB,
            BinarySlot::SlotB => BinarySlot::SlotA,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            BinarySlot::SlotA => "slot_a",
            BinarySlot::SlotB => "slot_b",
        }
    }
}

/// Swapping strategy for the active binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SwapMode {
    /// Active binary is a symlink pointing to Slot A or Slot B.
    /// Swap updates the symlink atomically via `symlink_tmp + rename`.
    Symlink,
    /// Active binary is replaced directly via atomic POSIX `rename(2)`.
    /// The running inode remains intact for active process, preventing ETXTBSY.
    AtomicRename,
}

/// Canary test execution report from pre-flight sandbox.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanaryReport {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
}

/// Slot layout and filesystem paths.
#[derive(Debug, Clone)]
pub struct SlotConfig {
    pub base_dir: PathBuf,
    pub active_bin: PathBuf,
    pub slot_a_dir: PathBuf,
    pub slot_b_dir: PathBuf,
    pub staging_dir: PathBuf,
    pub backup_file: PathBuf,
    pub binary_name: String,
    pub swap_mode: SwapMode,
}

/// Manages Blue-Green binary slots, staging downloads, and atomic swaps.
#[derive(Debug, Clone)]
pub struct SlotManager {
    config: SlotConfig,
}

impl SlotManager {
    /// Initialize SlotManager in a given root directory with binary name.
    pub fn new(base_dir: impl AsRef<Path>, binary_name: impl Into<String>) -> Result<Self> {
        let base_dir = base_dir.as_ref().to_path_buf();
        let binary_name = binary_name.into();

        let active_bin = base_dir.join(&binary_name);
        let slot_a_dir = base_dir.join("slots").join("slot_a");
        let slot_b_dir = base_dir.join("slots").join("slot_b");
        let staging_dir = base_dir.join("staging");
        let backup_file = base_dir.join(format!("{}.bak", binary_name));

        let config = SlotConfig {
            base_dir,
            active_bin,
            slot_a_dir,
            slot_b_dir,
            staging_dir,
            backup_file,
            binary_name,
            swap_mode: SwapMode::Symlink,
        };

        let mgr = Self { config };
        mgr.ensure_dirs()?;
        Ok(mgr)
    }

    /// Set swap mode (Symlink or AtomicRename).
    pub fn with_swap_mode(mut self, mode: SwapMode) -> Self {
        self.config.swap_mode = mode;
        self
    }

    /// Use the installed executable as the active binary, wherever it lives.
    /// Slots and staging stay under the base directory.
    pub fn with_active_bin(mut self, active_bin: PathBuf) -> Self {
        let mut backup = active_bin.clone().into_os_string();
        backup.push(".bak");
        self.config.backup_file = PathBuf::from(backup);
        self.config.active_bin = active_bin;
        self
    }

    /// Access underlying configuration.
    pub fn config(&self) -> &SlotConfig {
        &self.config
    }

    /// Ensure required directory structure exists.
    pub fn ensure_dirs(&self) -> Result<()> {
        fs::create_dir_all(&self.config.slot_a_dir)?;
        fs::create_dir_all(&self.config.slot_b_dir)?;
        fs::create_dir_all(&self.config.staging_dir)?;
        Ok(())
    }

    /// Path to a specific slot's binary.
    pub fn slot_binary_path(&self, slot: BinarySlot) -> PathBuf {
        match slot {
            BinarySlot::SlotA => self.config.slot_a_dir.join(&self.config.binary_name),
            BinarySlot::SlotB => self.config.slot_b_dir.join(&self.config.binary_name),
        }
    }

    /// Path to the active binary or symlink.
    pub fn active_binary_path(&self) -> &Path {
        &self.config.active_bin
    }

    /// Path to backup binary.
    pub fn backup_binary_path(&self) -> &Path {
        &self.config.backup_file
    }

    /// Path to the persistent active slot marker file (`base_dir/active_slot`).
    pub fn active_slot_marker(&self) -> PathBuf {
        self.config.base_dir.join("active_slot")
    }

    fn read_active_slot_marker(&self) -> Option<BinarySlot> {
        let content = fs::read_to_string(self.active_slot_marker()).ok()?;
        match content.trim() {
            "slot_a" => Some(BinarySlot::SlotA),
            "slot_b" => Some(BinarySlot::SlotB),
            _ => None,
        }
    }

    fn write_active_slot_marker(&self, slot: BinarySlot) -> Result<()> {
        fs::create_dir_all(&self.config.base_dir)?;
        let tmp = self.active_slot_marker().with_extension("tmp");
        fs::write(&tmp, slot.as_str())?;
        fs::rename(&tmp, self.active_slot_marker())?;
        Ok(())
    }

    /// Seed Slot A from the active binary before the first swap to Slot B.
    ///
    /// When `detect_active_slot()` returns `SlotA` (or the `active_slot` marker is absent)
    /// and `slot_binary_path(SlotA)` does not exist yet, copies the running binary from:
    /// 1. `source_override` (if `Some` and a regular file),
    /// 2. `self.config.active_bin` (if a regular file), or
    /// 3. `std::env::current_exe()` (if a regular file and `cfg!(not(test))`).
    pub fn seed_active_slot_if_missing(
        &self,
        source_override: Option<&Path>,
    ) -> Result<BinarySlot> {
        self.ensure_dirs()?;
        let active = self.detect_active_slot()?;
        let marker_exists = self.active_slot_marker().exists();
        let slot_a_bin = self.slot_binary_path(BinarySlot::SlotA);

        if (active == BinarySlot::SlotA || !marker_exists) && !slot_a_bin.exists() {
            let current_exe_opt = if cfg!(not(test)) {
                std::env::current_exe().ok().filter(|p| is_regular_file(p))
            } else {
                None
            };

            let source: Option<PathBuf> = source_override
                .filter(|p| is_regular_file(p))
                .map(Path::to_path_buf)
                .or_else(|| {
                    is_regular_file(&self.config.active_bin).then(|| self.config.active_bin.clone())
                })
                .or(current_exe_opt);

            if let Some(src) = source {
                fs::copy(&src, &slot_a_bin).with_context(|| {
                    format!(
                        "Failed to seed Slot A binary from {:?} to {:?}",
                        src, slot_a_bin
                    )
                })?;

                #[cfg(unix)]
                {
                    let mut perms = fs::metadata(&slot_a_bin)?.permissions();
                    perms.set_mode(0o755);
                    fs::set_permissions(&slot_a_bin, perms)?;
                }

                info!("Seeded Slot A binary at {:?} from {:?}", slot_a_bin, src);
            } else {
                debug!(
                    "No regular source binary available to seed Slot A at {:?}",
                    slot_a_bin
                );
            }
        }

        if !marker_exists {
            self.write_active_slot_marker(active)?;
        }

        Ok(active)
    }

    /// Detect which slot is currently active.
    /// Checks symlink target first, then the persistent `active_slot` marker, defaulting to Slot A.
    pub fn detect_active_slot(&self) -> Result<BinarySlot> {
        if let Ok(target) = fs::read_link(&self.config.active_bin) {
            if let Some(slot) = slot_from_path(&target) {
                return Ok(slot);
            }
        }

        if let Some(marker_slot) = self.read_active_slot_marker() {
            return Ok(marker_slot);
        }

        Ok(BinarySlot::SlotA)
    }

    /// The inactive slot to receive the candidate binary.
    pub fn candidate_slot(&self) -> Result<BinarySlot> {
        Ok(self.detect_active_slot()?.other())
    }

    /// Stage a new binary into the staging directory.
    /// Verifies SHA-256 hash if provided and applies executable permissions (0755).
    pub fn stage_binary(&self, bytes: &[u8], expected_sha256: Option<&str>) -> Result<PathBuf> {
        if bytes.is_empty() {
            return Err(anyhow!("Cannot stage empty binary payload"));
        }

        // Verify SHA-256 checksum
        if let Some(expected) = expected_sha256 {
            let mut hasher = Sha256::new();
            hasher.update(bytes);
            let calculated: String = hasher
                .finalize()
                .into_iter()
                .map(|b| format!("{:02x}", b))
                .collect();
            if !calculated.eq_ignore_ascii_case(expected.trim()) {
                return Err(anyhow!(
                    "Binary SHA-256 mismatch: calculated {}, expected {}",
                    calculated,
                    expected
                ));
            }
        }

        let stage_filename = format!(
            "{}.staging.{}",
            self.config.binary_name,
            jiff::Timestamp::now().as_nanosecond() as i64
        );
        let stage_path = self.config.staging_dir.join(stage_filename);

        // #4264 M2 leftovers: any post-create failure must clean up the
        // partial staged file here, since callers only learn the path on
        // success and could not remove it themselves.
        if let Err(err) = fs::write(&stage_path, bytes) {
            if let Err(unlink_err) = fs::remove_file(&stage_path) {
                if unlink_err.kind() != std::io::ErrorKind::NotFound {
                    warn!(
                        "SlotManager: staged write failed ({err}) and cleanup of {:?} also failed: {unlink_err}",
                        stage_path
                    );
                }
            }
            return Err(err).context(format!("Failed to write staged binary to {:?}", stage_path));
        }

        #[cfg(unix)]
        {
            let chmod_result = (|| -> Result<()> {
                let mut perms = fs::metadata(&stage_path)?.permissions();
                perms.set_mode(0o755);
                fs::set_permissions(&stage_path, perms)?;
                Ok(())
            })();
            if let Err(err) = chmod_result {
                if let Err(unlink_err) = fs::remove_file(&stage_path) {
                    if unlink_err.kind() != std::io::ErrorKind::NotFound {
                        warn!(
                            "SlotManager: staged chmod failed ({err:#}) and cleanup of {:?} also failed: {unlink_err}",
                            stage_path
                        );
                    }
                }
                return Err(err).context(format!(
                    "Failed to set executable permissions on staged binary {:?}",
                    stage_path
                ));
            }
        }

        debug!("Staged candidate binary at {:?}", stage_path);
        Ok(stage_path)
    }

    /// Pre-flight canary sandbox check:
    /// Executes the staged binary in a subprocess with canary arguments (e.g. `--version`).
    /// Ensures that:
    /// 1. File exists and is executable.
    /// 2. Subprocess boots without crashing, segfaulting, or missing libraries.
    /// 3. Returns exit code 0 within timeout.
    pub fn verify_binary_preflight(
        &self,
        binary_path: &Path,
        test_args: &[&str],
        timeout: Duration,
    ) -> Result<CanaryReport> {
        if !binary_path.exists() {
            return Err(anyhow!(
                "Candidate binary does not exist at {:?}",
                binary_path
            ));
        }

        #[cfg(unix)]
        {
            let meta = fs::metadata(binary_path)?;
            let mode = meta.permissions().mode();
            if mode & 0o111 == 0 {
                return Err(anyhow!(
                    "Candidate binary at {:?} lacks executable permissions (mode {:o})",
                    binary_path,
                    mode
                ));
            }
        }

        let start = Instant::now();

        // Spawn canary child process
        let mut cmd = std::process::Command::new(binary_path);
        cmd.args(test_args)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        let mut child = cmd.spawn().with_context(|| {
            format!(
                "Failed to spawn canary process for candidate {:?}",
                binary_path
            )
        })?;

        // Poll child with timeout to prevent hanging canaries
        let poll_interval = Duration::from_millis(50);
        let mut finished = false;

        while start.elapsed() < timeout {
            if child.try_wait()?.is_some() {
                finished = true;
                break;
            }
            std::thread::sleep(poll_interval);
        }

        if !finished {
            let _ = child.kill();
            return Err(anyhow!(
                "Canary execution timed out after {:?} for {:?}",
                timeout,
                binary_path
            ));
        }

        let output = child.wait_with_output()?;
        let duration_ms = start.elapsed().as_millis() as u64;
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        let code = output.status.code();

        let report = CanaryReport {
            success: output.status.success(),
            exit_code: code,
            stdout,
            stderr,
            duration_ms,
        };

        if !report.success {
            return Err(anyhow!(
                "Canary pre-flight check failed (code {:?}): stdout: '{}', stderr: '{}'",
                code,
                report.stdout.trim(),
                report.stderr.trim()
            ));
        }

        info!(
            "Canary pre-flight verification PASSED in {}ms for {:?}",
            duration_ms, binary_path
        );

        Ok(report)
    }

    /// Atomic swap to candidate slot.
    ///
    /// Protection against Linux `ETXTBSY`:
    /// Under UNIX/Linux, opening an actively running binary for writing (`O_WRONLY`)
    /// fails with error 26 (ETXTBSY: Text file busy).
    /// This method replaces the binary inode entry via atomic directory operations:
    /// - Symlink mode: `symlink(target, tmp_link)` + `rename(tmp_link, active_link)`
    /// - AtomicRename mode: `rename(staged, active_bin)`
    ///
    /// In both cases, POSIX semantics ensure the running process retains its open file
    /// descriptor/inode undisturbed, while any new executions invoke the new binary.
    pub fn atomic_swap(&self, staged_binary: &Path, candidate_slot: BinarySlot) -> Result<PathBuf> {
        let dest_slot_path = self.slot_binary_path(candidate_slot);

        // 1. Move/copy staged binary to candidate slot
        if dest_slot_path.exists() {
            let _ = fs::remove_file(&dest_slot_path);
        }
        fs::copy(staged_binary, &dest_slot_path).with_context(|| {
            format!(
                "Failed to copy staged binary to candidate slot {:?}",
                dest_slot_path
            )
        })?;

        #[cfg(unix)]
        {
            let mut perms = fs::metadata(&dest_slot_path)?.permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&dest_slot_path, perms)?;
        }

        // Clean up staged binary (log unlink failures instead of hiding them)
        if let Err(e) = fs::remove_file(staged_binary) {
            if e.kind() != std::io::ErrorKind::NotFound {
                warn!(
                    "SlotManager: failed to remove staged binary {:?} after swap into {:?}: {e}",
                    staged_binary, candidate_slot
                );
            }
        }

        match self.config.swap_mode {
            SwapMode::Symlink => {
                // Prepare .bak pointing to previous active target if exists
                if self.config.active_bin.exists() {
                    let _ = fs::remove_file(&self.config.backup_file);
                    if let Ok(prev_target) = fs::read_link(&self.config.active_bin) {
                        #[cfg(unix)]
                        let _ = std::os::unix::fs::symlink(&prev_target, &self.config.backup_file);
                        #[cfg(not(unix))]
                        {
                            let _ = prev_target;
                            fs::copy(&self.config.active_bin, &self.config.backup_file)
                                .with_context(|| {
                                    format!(
                                        "Failed to copy active binary to backup {:?}",
                                        self.config.backup_file
                                    )
                                })?;
                        }
                    } else {
                        #[cfg(unix)]
                        {
                            let prev_slot =
                                self.read_active_slot_marker().unwrap_or(BinarySlot::SlotA);
                            let prev_slot_bin = self.slot_binary_path(prev_slot);
                            if prev_slot_bin.exists() {
                                let _ = std::os::unix::fs::symlink(
                                    &prev_slot_bin,
                                    &self.config.backup_file,
                                );
                            } else {
                                let _ = fs::copy(&self.config.active_bin, &self.config.backup_file);
                            }
                        }
                        #[cfg(not(unix))]
                        {
                            fs::copy(&self.config.active_bin, &self.config.backup_file)
                                .with_context(|| {
                                    format!(
                                        "Failed to copy active binary to backup {:?}",
                                        self.config.backup_file
                                    )
                                })?;
                        }
                    }
                }

                #[cfg(unix)]
                {
                    // Create temporary symlink pointing to new slot
                    let tmp_link = self.config.base_dir.join(format!(
                        "{}.tmp.{}",
                        self.config.binary_name,
                        jiff::Timestamp::now().as_nanosecond() as i64
                    ));
                    std::os::unix::fs::symlink(&dest_slot_path, &tmp_link)
                        .with_context(|| format!("Failed to create symlink at {:?}", tmp_link))?;
                    // Atomic rename of symlink over active pointer. On
                    // failure remove the temp link so it cannot linger or
                    // be mistaken for the active pointer (#4264 M2).
                    if let Err(err) = fs::rename(&tmp_link, &self.config.active_bin) {
                        if let Err(unlink_err) = fs::remove_file(&tmp_link) {
                            if unlink_err.kind() != std::io::ErrorKind::NotFound {
                                warn!(
                                    "SlotManager: swap rename failed ({err}) and temp link cleanup of {:?} also failed: {unlink_err}",
                                    tmp_link
                                );
                            }
                        }
                        return Err(err).context(format!(
                            "Failed to atomically swap symlink from {:?} to {:?}",
                            tmp_link, self.config.active_bin
                        ));
                    }
                }

                #[cfg(not(unix))]
                {
                    replace_file(&dest_slot_path, &self.config.active_bin).with_context(|| {
                        format!(
                            "Failed to copy candidate slot binary {:?} to {:?}",
                            dest_slot_path, self.config.active_bin
                        )
                    })?;
                }
            }
            SwapMode::AtomicRename => {
                // If active binary exists, backup to .bak (read-only copy, no ETXTBSY)
                if self.config.active_bin.exists() {
                    let _ = fs::remove_file(&self.config.backup_file);
                    fs::copy(&self.config.active_bin, &self.config.backup_file)?;
                }

                // Atomically rename candidate binary over active binary
                // POSIX rename replaces dentry atomically without writing to active inode
                fs::rename(&dest_slot_path, &self.config.active_bin).with_context(|| {
                    format!(
                        "Failed to atomically rename candidate {:?} to {:?}",
                        dest_slot_path, self.config.active_bin
                    )
                })?;
            }
        }

        self.write_active_slot_marker(candidate_slot)?;

        info!(
            "Atomic swap completed: active pointer now targets {:?} ({:?})",
            dest_slot_path, candidate_slot
        );

        Ok(dest_slot_path)
    }

    /// Revert active binary to backup slot or .bak file atomically.
    pub fn atomic_rollback(&self, target_slot: Option<BinarySlot>) -> Result<()> {
        let reverted_slot = match self.config.swap_mode {
            SwapMode::Symlink => {
                let target_path = if let Some(slot) = target_slot {
                    self.slot_binary_path(slot)
                } else if self.config.backup_file.exists() {
                    if let Ok(target) = fs::read_link(&self.config.backup_file) {
                        target
                    } else {
                        self.config.backup_file.clone()
                    }
                } else {
                    return Err(anyhow!("No valid rollback target or backup file available"));
                };

                #[cfg(unix)]
                {
                    let tmp_link = self.config.base_dir.join(format!(
                        "{}.rollback.tmp.{}",
                        self.config.binary_name,
                        jiff::Timestamp::now().as_nanosecond() as i64
                    ));
                    std::os::unix::fs::symlink(&target_path, &tmp_link)?;
                    if let Err(err) = fs::rename(&tmp_link, &self.config.active_bin) {
                        if let Err(unlink_err) = fs::remove_file(&tmp_link) {
                            if unlink_err.kind() != std::io::ErrorKind::NotFound {
                                warn!(
                                    "SlotManager: rollback rename failed ({err}) and temp link cleanup of {:?} also failed: {unlink_err}",
                                    tmp_link
                                );
                            }
                        }
                        return Err(err).context("rename rollback symlink over active binary");
                    }
                }

                #[cfg(not(unix))]
                {
                    replace_file(&target_path, &self.config.active_bin).with_context(|| {
                        format!(
                            "Failed to copy rollback target {:?} to {:?}",
                            target_path, self.config.active_bin
                        )
                    })?;
                }

                target_slot.unwrap_or_else(|| {
                    slot_from_path(&target_path).unwrap_or_else(|| {
                        self.read_active_slot_marker()
                            .map(|s| s.other())
                            .unwrap_or(BinarySlot::SlotA)
                    })
                })
            }
            SwapMode::AtomicRename => {
                if !self.config.backup_file.exists() {
                    return Err(anyhow!(
                        "Backup file {:?} does not exist for rollback",
                        self.config.backup_file
                    ));
                }
                // #4264 H1c: do NOT consume the backup with a bare rename
                // before success is durable. Copy backup to a temp file in
                // the same directory, atomically rename it over the active
                // binary (ETXTBSY-safe: the running inode is untouched),
                // and only remove the backup after the marker write below
                // succeeds — any earlier error leaves the backup retryable.
                let tmp_bin = self.config.base_dir.join(format!(
                    "{}.rollback.tmp.{}",
                    self.config.binary_name,
                    jiff::Timestamp::now().as_nanosecond() as i64
                ));
                if let Err(err) = fs::copy(&self.config.backup_file, &tmp_bin) {
                    if let Err(unlink_err) = fs::remove_file(&tmp_bin) {
                        if unlink_err.kind() != std::io::ErrorKind::NotFound {
                            warn!(
                                "SlotManager: rollback temp copy failed ({err}) and cleanup of {:?} also failed: {unlink_err}",
                                tmp_bin
                            );
                        }
                    }
                    return Err(err).context(format!(
                        "Failed to copy backup {:?} to rollback temp {:?}",
                        self.config.backup_file, tmp_bin
                    ));
                }
                if let Err(err) = fs::rename(&tmp_bin, &self.config.active_bin) {
                    let _ = fs::remove_file(&tmp_bin);
                    return Err(err).context("Failed to rename rollback temp over active binary");
                }

                target_slot.unwrap_or_else(|| {
                    self.read_active_slot_marker()
                        .map(|s| s.other())
                        .unwrap_or(BinarySlot::SlotA)
                })
            }
        };

        // In Symlink mode a marker failure here is tolerable: the link was
        // already flipped atomically and detect_active_slot reads the link
        // before the marker. In AtomicRename mode the backup is consumed
        // only now, after the marker is durable (#4264 H1c).
        self.write_active_slot_marker(reverted_slot)?;
        if self.config.swap_mode == SwapMode::AtomicRename {
            if let Err(e) = fs::remove_file(&self.config.backup_file) {
                warn!(
                    "Atomic rollback: backup cleanup failed (left for next swap to overwrite): {e}"
                );
            }
        }
        warn!("Atomic rollback executed: reverted to previous binary/slot.");
        Ok(())
    }
}

/// Exact slot identification from a slot binary path: the parent directory
/// name must be exactly `slot_a` or `slot_b` (no substring matching, so a
/// workspace path containing "slot_a" elsewhere cannot mislead detection).
fn slot_from_path(path: &Path) -> Option<BinarySlot> {
    match path.parent().and_then(|p| p.file_name()) {
        Some(name) if name == "slot_a" => Some(BinarySlot::SlotA),
        Some(name) if name == "slot_b" => Some(BinarySlot::SlotB),
        _ => None,
    }
}

/// Replace `dst` with a copy of `src`, also while `dst` is a running executable:
/// Windows refuses to overwrite one but allows renaming it. `dst` keeps its old
/// content when any step fails.
#[cfg(any(not(unix), test))]
fn replace_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    let sibling = |tag: &str| {
        let mut name = dst.as_os_str().to_os_string();
        name.push(format!(".{tag}"));
        PathBuf::from(name)
    };
    let stamp = jiff::Timestamp::now().as_nanosecond();
    let incoming = sibling(&format!("new-{stamp}"));
    let previous = sibling(&format!("old-{stamp}"));

    if let Err(e) = fs::copy(src, &incoming) {
        let _ = fs::remove_file(&incoming);
        return Err(e);
    }
    let had_previous = dst.exists();
    if had_previous {
        if let Err(e) = fs::rename(dst, &previous) {
            let _ = fs::remove_file(&incoming);
            return Err(e);
        }
    }
    if let Err(e) = fs::rename(&incoming, dst) {
        if had_previous {
            fs::rename(&previous, dst)?;
        }
        let _ = fs::remove_file(&incoming);
        return Err(e);
    }

    // A copy that is still running cannot be deleted; a later update removes it.
    let prefix = dst
        .file_name()
        .map(|n| format!("{}.old-", n.to_string_lossy()));
    if let (Some(prefix), Some(dir)) = (prefix, dst.parent()) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    Ok(())
}

fn is_regular_file(path: &Path) -> bool {
    fs::metadata(path).map(|m| m.is_file()).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fresh_install_seeds_slot_a_swaps_to_b_and_rolls_back() {
        let temp_dir = tempfile::tempdir().unwrap();
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();

        // Fresh install: active binary exists as a regular file, no slots or marker yet.
        let v1_bytes = b"#!/bin/sh\necho 'xavier v0.2.24'\n";
        fs::write(slot_mgr.active_binary_path(), v1_bytes).unwrap();
        #[cfg(unix)]
        fs::set_permissions(
            slot_mgr.active_binary_path(),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();

        assert!(!slot_mgr.slot_binary_path(BinarySlot::SlotA).exists());
        assert!(!slot_mgr.active_slot_marker().exists());

        // Seed Slot A before first swap.
        let active = slot_mgr.seed_active_slot_if_missing(None).unwrap();
        assert_eq!(active, BinarySlot::SlotA);
        assert_eq!(
            fs::read(slot_mgr.slot_binary_path(BinarySlot::SlotA)).unwrap(),
            v1_bytes
        );
        assert_eq!(
            fs::read_to_string(slot_mgr.active_slot_marker()).unwrap(),
            "slot_a"
        );
        assert_eq!(slot_mgr.candidate_slot().unwrap(), BinarySlot::SlotB);

        // Stage v2 and swap to Slot B.
        let v2_bytes = b"#!/bin/sh\necho 'xavier v0.2.25'\n";
        let staged = slot_mgr.stage_binary(v2_bytes, None).unwrap();
        let cand_slot = slot_mgr.candidate_slot().unwrap();
        slot_mgr.atomic_swap(&staged, cand_slot).unwrap();

        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotB);
        assert_eq!(
            fs::read_to_string(slot_mgr.active_slot_marker()).unwrap(),
            "slot_b"
        );
        assert_eq!(fs::read(slot_mgr.active_binary_path()).unwrap(), v2_bytes);

        // Roll back cleanly to Slot A (both explicit Some(SlotA) and backup fallback).
        slot_mgr.atomic_rollback(Some(BinarySlot::SlotA)).unwrap();
        assert_eq!(slot_mgr.detect_active_slot().unwrap(), BinarySlot::SlotA);
        assert_eq!(
            fs::read_to_string(slot_mgr.active_slot_marker()).unwrap(),
            "slot_a"
        );
        assert_eq!(fs::read(slot_mgr.active_binary_path()).unwrap(), v1_bytes);
    }

    #[test]
    fn test_seed_active_slot_from_source_override() {
        let temp_dir = tempfile::tempdir().unwrap();
        let slot_mgr = SlotManager::new(temp_dir.path(), "xavier").unwrap();

        let source_bin = temp_dir.path().join("external-xavier");
        let source_bytes = b"#!/bin/sh\necho 'seeded from override'\n";
        fs::write(&source_bin, source_bytes).unwrap();

        let active = slot_mgr
            .seed_active_slot_if_missing(Some(&source_bin))
            .unwrap();
        assert_eq!(active, BinarySlot::SlotA);
        assert_eq!(
            fs::read(slot_mgr.slot_binary_path(BinarySlot::SlotA)).unwrap(),
            source_bytes
        );
        #[cfg(unix)]
        {
            let mode = fs::metadata(slot_mgr.slot_binary_path(BinarySlot::SlotA))
                .unwrap()
                .permissions()
                .mode();
            assert_ne!(mode & 0o111, 0, "Seeded Slot A binary must be executable");
        }
    }

    #[test]
    fn replace_file_swaps_a_running_executable_and_leaves_no_temporaries() {
        let dir = tempfile::tempdir().unwrap();
        let dst = dir.path().join("app.exe");
        let src = dir.path().join("candidate");
        fs::write(&src, b"new").unwrap();

        #[cfg(windows)]
        let mut running = {
            let ping = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
                .join("System32")
                .join("ping.exe");
            fs::copy(ping, &dst).unwrap();
            std::process::Command::new(&dst)
                .args(["-n", "30", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        #[cfg(not(windows))]
        fs::write(&dst, b"old").unwrap();

        replace_file(&src, &dst).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"new");

        #[cfg(windows)]
        {
            running.kill().unwrap();
            running.wait().unwrap();
        }
        replace_file(&src, &dst).unwrap();
        let mut names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["app.exe", "candidate"]);
    }

    #[test]
    fn replace_file_keeps_the_installed_binary_when_the_source_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let dst = dir.path().join("app.exe");
        fs::write(&dst, b"old").unwrap();
        assert!(replace_file(&dir.path().join("missing"), &dst).is_err());
        assert_eq!(fs::read(&dst).unwrap(), b"old");
    }
}
