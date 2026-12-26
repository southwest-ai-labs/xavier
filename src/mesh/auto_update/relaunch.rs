//! Restart into a staged candidate where no service manager does it (Windows).
//!
//! The running daemon starts the previous binary as a supervisor and exits. The
//! supervisor launches the candidate and waits for the Sentinel verdict; if the
//! candidate dies, hangs or is rolled back, it restores and starts the previous
//! version.

use super::{RollbackSentinel, SentinelConfig, SentinelStatus, SlotManager};
use anyhow::{Context, Result};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tracing::{info, warn};

/// First argument of the internal supervisor process.
pub const SUPERVISE_ARG: &str = "__supervise-update";

/// Longer than the daemon start plus the 30 s Health Gate.
const VERDICT_TIMEOUT: Duration = Duration::from_secs(180);
const POLL_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Kept,
    Restored,
}

fn background(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    cmd.stdout(Stdio::null()).stderr(Stdio::null())
}

/// Start the supervisor from `previous_bin`. The caller must exit afterwards:
/// the supervisor waits until its stdin closes, which happens when this process ends.
pub fn spawn_supervisor(previous_bin: &Path, active_bin: &Path) -> Result<()> {
    let mut cmd = Command::new(previous_bin);
    cmd.arg(SUPERVISE_ARG)
        .arg(active_bin)
        .args(std::env::args_os().skip(1))
        .stdin(Stdio::piped());
    let mut child = background(&mut cmd)
        .spawn()
        .with_context(|| format!("start update supervisor {previous_bin:?}"))?;
    std::mem::forget(child.stdin.take());
    Ok(())
}

/// Run as the supervisor when the process was started as one.
/// Returns the exit code, or `None` for a normal start.
pub fn run_supervisor_if_requested() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != SUPERVISE_ARG {
        return None;
    }
    let active_bin = PathBuf::from(args.next()?);
    let daemon_args: Vec<OsString> = args.collect();
    // Blocks until the daemon that started us has exited.
    let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());

    let slot_mgr = match super::node_slot_manager(Some(active_bin.clone())) {
        Ok(mgr) => mgr,
        Err(e) => {
            eprintln!("update supervisor: {e:#}");
            return Some(1);
        }
    };
    let sentinel = RollbackSentinel::with_config(SentinelConfig::default());
    let launch = || {
        let mut cmd = Command::new(&active_bin);
        cmd.args(&daemon_args).stdin(Stdio::null());
        background(&mut cmd).spawn()
    };
    match supervise(&slot_mgr, &sentinel, launch, VERDICT_TIMEOUT, POLL_INTERVAL) {
        Ok(_) => Some(0),
        Err(e) => {
            eprintln!("update supervisor: {e:#}");
            Some(1)
        }
    }
}

fn supervise(
    slot_mgr: &SlotManager,
    sentinel: &RollbackSentinel,
    mut launch: impl FnMut() -> std::io::Result<Child>,
    timeout: Duration,
    poll: Duration,
) -> Result<Outcome> {
    let deadline = Instant::now() + timeout;
    let mut child = launch();
    let failure = loop {
        match sentinel.load_state().status {
            SentinelStatus::InProbation => {}
            SentinelStatus::Committed | SentinelStatus::Idle => {
                info!("Update supervisor: candidate accepted");
                return Ok(Outcome::Kept);
            }
            // The candidate rejected itself: the previous binary is already in place.
            SentinelStatus::RolledBack | SentinelStatus::Quarantined => break None,
        }
        match &mut child {
            Err(e) => break Some(format!("candidate did not start: {e}")),
            Ok(process) => {
                if let Some(status) = process.try_wait()? {
                    break Some(format!("candidate exited before it was verified: {status}"));
                }
            }
        }
        if Instant::now() >= deadline {
            break Some(format!("candidate gave no verdict in {timeout:?}"));
        }
        std::thread::sleep(poll);
    };

    if let Ok(process) = &mut child {
        let _ = process.kill();
        let _ = process.wait();
    }
    if let Some(reason) = failure {
        // The candidate may have reached a verdict just before it stopped.
        if sentinel.load_state().status == SentinelStatus::InProbation {
            warn!("Update supervisor: {reason}");
            sentinel.trigger_rollback(slot_mgr, &reason)?;
        }
    }
    launch().context("start the previous version after a rollback")?;
    Ok(Outcome::Restored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::auto_update::BinarySlot;

    fn process(ok: bool) -> std::io::Result<Child> {
        // Long-lived when `ok`, exits at once otherwise.
        #[cfg(windows)]
        let (bin, args): (&str, &[&str]) = if ok {
            ("ping", &["-n", "30", "127.0.0.1"])
        } else {
            ("cmd", &["/C", "exit 3"])
        };
        #[cfg(not(windows))]
        let (bin, args): (&str, &[&str]) = if ok {
            ("sleep", &["30"])
        } else {
            ("false", &[])
        };
        Command::new(bin).args(args).stdout(Stdio::null()).spawn()
    }

    fn armed(dir: &Path) -> (SlotManager, RollbackSentinel) {
        let mgr = SlotManager::new(dir, "xavier-test").unwrap();
        std::fs::write(mgr.slot_binary_path(BinarySlot::SlotA), b"old").unwrap();
        std::fs::write(mgr.active_binary_path(), b"old").unwrap();
        let staged = mgr.stage_binary(b"new", None).unwrap();
        let sentinel = RollbackSentinel::with_config(SentinelConfig {
            state_file: dir.join("sentinel.json"),
            ..SentinelConfig::default()
        });
        sentinel
            .start_probation("v2.0.0", "1.0.0", "slot_b", "slot_a")
            .unwrap();
        mgr.atomic_swap(&staged, BinarySlot::SlotB).unwrap();
        assert_eq!(std::fs::read(mgr.active_binary_path()).unwrap(), b"new");
        (mgr, sentinel)
    }

    const POLL: Duration = Duration::from_millis(20);

    #[test]
    fn a_candidate_that_dies_is_replaced_by_the_previous_version() {
        let dir = tempfile::tempdir().unwrap();
        let (mgr, sentinel) = armed(dir.path());
        let mut launches = 0;
        let launch = || {
            launches += 1;
            process(false)
        };
        let out = supervise(&mgr, &sentinel, launch, Duration::from_secs(20), POLL).unwrap();
        assert_eq!((out, launches), (Outcome::Restored, 2));
        assert_eq!(std::fs::read(mgr.active_binary_path()).unwrap(), b"old");
        assert_eq!(sentinel.load_state().status, SentinelStatus::RolledBack);
    }

    #[test]
    fn a_candidate_that_hangs_is_replaced_by_the_previous_version() {
        let dir = tempfile::tempdir().unwrap();
        let (mgr, sentinel) = armed(dir.path());
        let mut first = true;
        let launch = || process(std::mem::take(&mut first));
        let out = supervise(&mgr, &sentinel, launch, Duration::from_millis(200), POLL).unwrap();
        assert_eq!(out, Outcome::Restored);
        assert_eq!(std::fs::read(mgr.active_binary_path()).unwrap(), b"old");
    }

    #[test]
    fn a_committed_candidate_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let (mgr, sentinel) = armed(dir.path());
        let mut launches = 0;
        let launch = || {
            launches += 1;
            sentinel.commit_update().unwrap();
            process(false)
        };
        let out = supervise(&mgr, &sentinel, launch, Duration::from_secs(20), POLL).unwrap();
        assert_eq!((out, launches), (Outcome::Kept, 1));
        assert_eq!(std::fs::read(mgr.active_binary_path()).unwrap(), b"new");
    }
}
