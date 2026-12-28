//! Per-process home/XDG/Xavier directory isolation for test and bench binaries.
//!
//! Extracted into a zero-internal-dependency crate so workspace members and
//! excluded crates can install [`isolate_test_process!`] without depending on
//! `xavier`.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static SANDBOX: OnceLock<PathBuf> = OnceLock::new();

/// Env vars pointing at user/state directories, redirected into the sandbox.
const DIR_VARS: [(&str, &str); 10] = [
    ("HOME", ""),
    ("XDG_DATA_HOME", ".local/share"),
    ("XDG_CONFIG_HOME", ".config"),
    ("XDG_STATE_HOME", ".local/state"),
    ("XDG_CACHE_HOME", ".cache"),
    ("XAVIER_HOME", ".xavier"),
    ("XAVIER_DATA_DIR", "xavier-data"),
    ("XAVIER_STATE_DIR", "xavier-state"),
    ("XAVIER_CONFIG_DIR", "xavier-config"),
    ("XAVIER_WORKSPACE_DIR", "xavier-workspace"),
];

/// Returns the active sandbox root if [`isolate_user_dirs`] has already run.
pub fn sandbox_dir() -> Option<&'static Path> {
    SANDBOX.get().map(PathBuf::as_path)
}

/// Redirect every user/state directory into a per-process tempdir. Returns the
/// sandbox root. Call before anything resolves a path; safe to call repeatedly.
pub fn isolate_user_dirs() -> PathBuf {
    SANDBOX
        .get_or_init(|| {
            let root = sandbox_root();
            let _ = std::fs::create_dir_all(&root);
            #[cfg(unix)]
            register_cleanup(&root);
            if std::env::var("XAVIER_TEST_REAL_HOME").as_deref() == Ok("1") {
                return root;
            }
            for (var, sub) in DIR_VARS {
                if let Some(existing) = std::env::var_os(var) {
                    let p = PathBuf::from(&existing);
                    if is_test_owned(&absolutize(&p)) {
                        continue;
                    }
                }
                let dir = if sub.is_empty() {
                    root.clone()
                } else {
                    root.join(sub)
                };
                let _ = std::fs::create_dir_all(&dir);
                std::env::set_var(var, &dir);
            }

            #[cfg(windows)]
            {
                std::env::set_var("USERPROFILE", &root);
                let appdata = root.join("AppData").join("Roaming");
                let localappdata = root.join("AppData").join("Local");
                let _ = std::fs::create_dir_all(&appdata);
                let _ = std::fs::create_dir_all(&localappdata);
                std::env::set_var("APPDATA", &appdata);
                std::env::set_var("LOCALAPPDATA", &localappdata);
            }

            // The OS keyring/secret-service is user-global: force the file fallback
            // by setting dead D-Bus addresses so Secret Service fails immediately
            // without waiting for 360s autolaunch timeout on headless/CI systems.
            std::env::set_var(
                "DBUS_SESSION_BUS_ADDRESS",
                "unix:path=/nonexistent-xavier-test-secret-service",
            );
            std::env::set_var(
                "DBUS_SYSTEM_BUS_ADDRESS",
                "unix:path=/nonexistent-xavier-test-secret-service",
            );
            root
        })
        .clone()
}

/// Remove the sandbox when the test process exits.
#[cfg(unix)]
#[allow(unsafe_code)]
fn register_cleanup(root: &Path) {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    extern "C" fn cleanup() {
        if let Some(r) = ROOT.get() {
            let _ = std::fs::remove_dir_all(r);
        }
    }
    if ROOT.set(root.to_path_buf()).is_ok() {
        // SAFETY: registers a plain `extern "C" fn()` handler; no captured state.
        unsafe {
            libc::atexit(cleanup);
        }
    }
}

/// Lexically resolve `.` and `..` in `path` without touching the filesystem.
///
/// The guard compares paths, so a guard that only does `path.starts_with(home)`
/// is trivially bypassed by `../..`-style paths — the very shape that
/// `ConnectionManager::connect` produces, since it resolves
/// `project_root/.xavier/<id>.db` relative to the test's cwd.
pub fn lexical_normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// Absolute form of `path` for comparison purposes: relative paths are resolved
/// against the process cwd, which is what the filesystem would do anyway.
pub fn absolutize(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(path),
            // No cwd: we cannot prove the path is outside the home, so fall
            // back to the lexical form and let the home comparison decide.
            Err(_) => path.to_path_buf(),
        }
    };
    lexical_normalize(&joined)
}

/// True when `target` belongs to the test run rather than to the user's data.
///
/// Exempt, and only these:
/// 1. the sandbox this process installed (`isolate_user_dirs`);
/// 2. the repository checkout — it lives under `$HOME` on any normal
///    workstation, and its own `data/` is not user state;
/// 3. `/tmp` and `/var/tmp`;
/// 4. a `xavier-test-*` scratch dir the test created itself;
/// 5. a `tempfile::tempdir()` (`.tmpXXXXXX`) under `$TMPDIR`, which on this
///    machine is `~/.hermes/cache/scratch` — inside the home being guarded.
///
/// Deliberately NOT exempt: the user store. `~/.xavier`,
/// `~/.local/share/xavier` and `~/.config/xavier` match none of the above, which
/// is the point: those are what the tripwire in `scripts/check-test-writes.sh`
/// exists to catch, and they are the paths this guard exists to reject.
pub fn is_test_owned(target: &Path) -> bool {
    if let Some(root) = SANDBOX.get() {
        if target.starts_with(lexical_normalize(root)) {
            return true;
        }
    }
    if let Some(repo) = repo_root() {
        if target.starts_with(&repo) {
            return true;
        }
    }
    if ["/tmp", "/var/tmp"]
        .iter()
        .any(|base| target.starts_with(Path::new(base)))
    {
        return true;
    }
    if target.components().any(|c| {
        c.as_os_str()
            .to_str()
            .is_some_and(|n| n.starts_with("xavier-test-"))
    }) {
        return true;
    }
    target
        .strip_prefix(lexical_normalize(&std::env::temp_dir()))
        .ok()
        .and_then(|rel| rel.components().next())
        .and_then(|c| c.as_os_str().to_str())
        .is_some_and(is_tempfile_scratch)
}

/// `tempfile` scratch names: `.tmp` plus random alphanumerics.
fn is_tempfile_scratch(name: &str) -> bool {
    name.strip_prefix(".tmp")
        .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// The repository checkout root, resolved once. `CARGO_MANIFEST_DIR` is set by
/// cargo for every test binary, so this works whatever the cwd is.
fn repo_root() -> Option<PathBuf> {
    static REPO: OnceLock<Option<PathBuf>> = OnceLock::new();
    REPO.get_or_init(|| {
        std::env::var_os("CARGO_MANIFEST_DIR").map(|d| lexical_normalize(&PathBuf::from(d)))
    })
    .clone()
}

/// A scratch dir for the sandbox that is provably outside the real home.
///
/// `TMPDIR` may point inside the home (Hermes sets it to
/// `~/.hermes/cache/scratch`), and a sandbox nested in the home would make the
/// guard unable to tell test data from user data. Prefer `/tmp`.
fn sandbox_root() -> PathBuf {
    let name = format!(
        "xavier-test-home-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    if let Some(explicit) = std::env::var_os("XAVIER_SANDBOX_ROOT") {
        return PathBuf::from(explicit).join(name);
    }
    #[cfg(unix)]
    for base in ["/tmp", "/var/tmp"] {
        if Path::new(base).is_dir() {
            return PathBuf::from(base).join(name);
        }
    }
    std::env::temp_dir().join(name)
}

/// Sandbox a test/bench binary before `main`, so no lazy global can resolve
/// the real home first. Put `xavier_test_sandbox::isolate_test_process!();`
/// (or `xavier::isolate_test_process!();` in the root crate) once at the top
/// of every integration-test and bench crate root (checked by
/// `scripts/check-test-sandbox.sh`).
#[macro_export]
macro_rules! isolate_test_process {
    () => {
        #[allow(unsafe_code)]
        const _: () = {
            extern "C" fn __xavier_isolate_init() {
                $crate::isolate_user_dirs();
            }
            #[cfg(target_os = "linux")]
            #[used]
            #[link_section = ".init_array"]
            static __XAVIER_ISOLATE_INIT: extern "C" fn() = __xavier_isolate_init;

            #[cfg(target_os = "macos")]
            #[used]
            #[link_section = "__DATA,__mod_init_func"]
            static __XAVIER_ISOLATE_INIT: extern "C" fn() = __xavier_isolate_init;

            #[cfg(target_os = "windows")]
            #[used]
            #[link_section = ".CRT$XCU"]
            static __XAVIER_ISOLATE_INIT: extern "C" fn() = __xavier_isolate_init;
        };
    };
}

#[cfg(test)]
crate::isolate_test_process!();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolate_user_dirs_creates_sandbox_root() {
        let root = isolate_user_dirs();
        assert!(root.is_dir(), "sandbox root {root:?} must exist");
        assert_eq!(sandbox_dir(), Some(root.as_path()));
    }

    #[test]
    fn lexical_normalize_collapses_dot_segments() {
        assert_eq!(
            lexical_normalize(Path::new("/a/b/../c/./d")),
            PathBuf::from("/a/c/d")
        );
        assert_eq!(lexical_normalize(Path::new("")), PathBuf::from("."));
        assert_eq!(
            lexical_normalize(Path::new("/a/../..")),
            PathBuf::from("/..")
        );
    }
}
