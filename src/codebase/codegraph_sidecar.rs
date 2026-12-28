use anyhow::{anyhow, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use xavier_lib::utils::crypto::sha256_hex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstallMode {
    No,
    Ask,
    Auto,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnsureOptions {
    pub reprompt: bool,
    pub install_mode: InstallMode,
}

impl Default for EnsureOptions {
    fn default() -> Self {
        Self {
            reprompt: false,
            install_mode: InstallMode::No,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnsureOutcome {
    pub message: String,
    pub available: bool,
    pub bin_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SidecarStatusReport {
    pub available: bool,
    pub path: Option<PathBuf>,
    pub version: Option<String>,
    pub executable: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InvalidSidecarCandidate {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SidecarResolution {
    pub bin_path: Option<PathBuf>,
    pub invalid_candidates: Vec<InvalidSidecarCandidate>,
}

fn validate_binary(path: &Path) -> Result<()> {
    let metadata = std::fs::metadata(path)?;
    ensure!(metadata.is_file(), "not a regular file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(metadata.permissions().mode() & 0o111 != 0, "not executable");
    }
    #[cfg(target_os = "linux")]
    {
        let mut magic = [0; 4];
        std::fs::File::open(path)?
            .read_exact(&mut magic)
            .context("not an ELF executable")?;
        ensure!(magic == *b"\x7fELF", "not an ELF executable");
    }
    Ok(())
}

fn candidate_names(base_names: &[&str]) -> Vec<String> {
    let mut names = Vec::new();
    let suffix = std::env::consts::EXE_SUFFIX;
    for &base in base_names {
        if !suffix.is_empty() {
            // On Windows (or platforms with EXE_SUFFIX), prioritize the .exe variant first,
            // while still retaining the bare name.
            if !base.ends_with(suffix) {
                names.push(format!("{base}{suffix}"));
            }
            names.push(base.to_string());
        } else {
            names.push(base.to_string());
        }
    }
    names
}

fn default_target_dir(cwd: &Path, temp_dir: &Path) -> PathBuf {
    let tmp = temp_dir.join("xavier-target");
    if tmp.exists() {
        tmp
    } else {
        cwd.join("target")
    }
}

fn sidecar_install_paths(local_bin_dir: &Path, exe_suffix: &str) -> (PathBuf, PathBuf) {
    (
        local_bin_dir.join(format!("codegraph{exe_suffix}")),
        local_bin_dir.join(format!("code-graph{exe_suffix}")),
    )
}

fn sidecar_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(path) = std::env::var_os("XAVIER_CODEGRAPH_BIN") {
        let s = path.to_string_lossy();
        let trimmed = s.trim().trim_matches(['"', '\'']).trim();
        if !trimmed.is_empty() {
            candidates.push(PathBuf::from(trimmed));
        }
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| default_target_dir(&cwd, &std::env::temp_dir()));
    for root in [target_dir, cwd.join("target")] {
        for profile in ["release", "debug"] {
            for name in candidate_names(&["code-graph"]) {
                candidates.push(root.join(profile).join(name));
            }
        }
    }
    if let Some(home) = dirs::home_dir() {
        for dir in [home.join(".local/bin"), home.join(".xavier/plugins")] {
            for name in candidate_names(&["codegraph", "code-graph"]) {
                candidates.push(dir.join(name));
            }
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        // Sanitize PATH components to avoid Win32 ERROR_INVALID_NAME (123) when paths are quoted.
        let sanitized_dirs: Vec<PathBuf> = std::env::split_paths(&path)
            .filter_map(|dir| {
                let s = dir.to_string_lossy();
                let trimmed = s.trim().trim_matches(['"', '\'']).trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(PathBuf::from(trimmed))
                }
            })
            .collect();
        // Preserve the existing preference for codegraph over code-graph on PATH.
        for name in candidate_names(&["codegraph", "code-graph"]) {
            candidates.extend(sanitized_dirs.iter().map(|dir| dir.join(&name)));
        }
    }
    candidates
}

fn warn_invalid_candidate(candidate: &InvalidSidecarCandidate) {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    static WARNED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    let mut warned = WARNED
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let first_warning = warned.insert(candidate.path.clone());
    drop(warned);
    if first_warning {
        tracing::warn!(path = %candidate.path.display(), reason = %candidate.reason,
            "Skipping invalid code-graph sidecar candidate");
    }
}

pub(crate) fn is_absent_candidate_error(error: &std::io::Error) -> bool {
    if error.kind() == std::io::ErrorKind::NotFound {
        return true;
    }
    if error.kind() == std::io::ErrorKind::InvalidFilename {
        return true;
    }
    // On Windows, ERROR_INVALID_NAME (123), ERROR_FILE_NOT_FOUND (2), ERROR_PATH_NOT_FOUND (3),
    // ERROR_BAD_NETPATH (53), ERROR_BAD_PATHNAME (161), etc. can be returned when encountering
    // malformed paths or bad volume identifiers.
    if let Some(code) = error.raw_os_error() {
        if matches!(code, 2 | 3 | 53 | 123 | 161) {
            return true;
        }
    }
    false
}

/// Inspects every candidate without executing it, reporting invalid files once per path.
pub fn inspect_codegraph_candidates() -> SidecarResolution {
    let mut report = SidecarResolution {
        bin_path: None,
        invalid_candidates: Vec::new(),
    };
    let mut seen = std::collections::HashSet::new();
    for path in sidecar_candidates() {
        let path = std::path::absolute(&path).unwrap_or(path);
        if !seen.insert(path.clone()) {
            continue;
        }
        if std::fs::symlink_metadata(&path).is_err_and(|error| is_absent_candidate_error(&error)) {
            continue;
        }
        match validate_binary(&path) {
            Ok(()) => {
                if report.bin_path.is_none() {
                    report.bin_path = Some(path);
                }
            }
            Err(error) => {
                let candidate = InvalidSidecarCandidate {
                    path,
                    reason: error.to_string(),
                };
                warn_invalid_candidate(&candidate);
                report.invalid_candidates.push(candidate);
            }
        }
    }
    report
}

/// Resolves the first regular executable sidecar, requiring ELF magic on Linux.
pub fn resolve_codegraph_binary() -> Option<PathBuf> {
    inspect_codegraph_candidates().bin_path
}

const VERSION_TIMEOUT: Duration = Duration::from_secs(3);

async fn probe_version(path: &Path, timeout: Duration) -> Result<String> {
    let mut command = tokio::process::Command::new(path);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(timeout, command.output())
        .await
        .context("code-graph --version timed out")??;
    ensure!(output.status.success(), "code-graph --version failed");
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string())
}

fn probe_version_sync(path: &Path) -> Result<String> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(probe_version(path, VERSION_TIMEOUT))
            })
            .join()
            .map_err(|_| anyhow!("code-graph version probe panicked"))?
    })
}

/// Inspects the sidecar status, version output, and execution capability.
pub fn get_sidecar_health_status() -> SidecarStatusReport {
    let bin_path = resolve_codegraph_binary();
    let Some(path) = bin_path else {
        return SidecarStatusReport {
            available: false,
            path: None,
            version: None,
            executable: false,
            message:
                "code-graph sidecar binary not found in PATH or standard installation directories"
                    .to_string(),
        };
    };

    match probe_version_sync(&path) {
        Ok(version) => SidecarStatusReport {
            available: true,
            path: Some(path),
            version: Some(version.clone()),
            executable: true,
            message: format!("code-graph sidecar operational ({version})"),
        },
        Err(error) => SidecarStatusReport {
            available: false,
            path: Some(path),
            version: None,
            executable: true,
            message: format!("code-graph binary failed version check: {error}"),
        },
    }
}

/// Installs the code-graph sidecar using dual-mode:
/// - `from_source: true` or local repository present (`code-graph/Cargo.toml`): invokes `cargo build --release -p code-graph --bin code-graph`
///   and installs/symlinks executable to `~/.local/bin/codegraph` and `~/.local/bin/code-graph`.
/// - Precompiled download fallback: fetches binary archive for host target with SHA-256 verification and atomic write into `~/.local/bin/codegraph` or `~/.xavier/plugins/codegraph`.
pub async fn install_codegraph_sidecar(from_source: bool) -> Result<PathBuf> {
    // 2026-09-15 (issue #2260): guard de reentrada duro.
    //
    // El guard anterior miraba `XAVIER_INSIDE_TEST` (que NADIE setea en el repo)
    // y `CARGO_PKG_NAME == "code-graph"` (que vale `xavier` cuando corre un test
    // o el servidor del crate xavier). Resultado: no aplicaba nunca al vector real
    // (`ensure_codegraph_sidecar` desde `tests/codegraph_installer_e2e.rs` y desde
    // `start_http_server`), y cada invocacion lanzaba un `cargo build --release -p
    // code-graph` completo. En cascada (el sidecar re-resuelve el sidecar) eso produjo
    // una fork bomb de 19 procesos `codegraph` y 59 `cargo` (load 27).
    //
    // Ahora: una variable de entorno HEREDABLE por los hijos marca "ya estamos dentro
    // de una instalacion/construccion del sidecar". Si el hijo la ve, NO vuelve a
    // construir; devuelve el binario existente o falla limpio con mensaje accionable.
    const GUARD_ENV: &str = "XAVIER_CODEGRAPH_INSTALL_ACTIVE";
    let already_installing = std::env::var(GUARD_ENV).is_ok();

    if already_installing {
        if let Some(existing) = resolve_codegraph_binary() {
            probe_version(&existing, VERSION_TIMEOUT).await?;
            return Ok(existing);
        }
        return Err(anyhow!(
            "recursive code-graph sidecar install blocked ({} is set) and no existing \
             binary found; refusing to spawn a nested `cargo build` (issue #2260)",
            GUARD_ENV
        ));
    }

    // Guard contra tests y cascadas de subprocesos: nunca construir desde un test.
    // `cfg!(test)` no aplica a integration tests, por eso ademas comprobamos las
    // banderas de entorno que usa la maquinaria de tests de Rust/Cargo.
    let inside_test = std::env::var("XAVIER_INSIDE_TEST").is_ok()
        || std::env::var("CARGO_PKG_NAME")
            .map(|p| p == "code-graph")
            .unwrap_or(false)
        || std::env::var("NEXTEST").is_ok()
        || std::env::var("CARGO_TARGET_TMPDIR").is_ok();
    if inside_test {
        if let Some(existing) = resolve_codegraph_binary() {
            probe_version(&existing, VERSION_TIMEOUT).await?;
            return Ok(existing);
        }
        return Err(anyhow!(
            "code-graph sidecar missing and install skipped inside a test \
             (issue #2260); pre-install the sidecar or provide it on PATH"
        ));
    }

    let home = dirs::home_dir().ok_or_else(|| anyhow!("Failed to locate home directory"))?;
    let local_bin_dir = home.join(".local").join("bin");

    let code_graph_manifest = Path::new("code-graph/Cargo.toml");
    let should_build_source = from_source || code_graph_manifest.exists();

    if should_build_source {
        tracing::info!("Building code-graph sidecar from local source...");
        let status = Command::new("cargo")
            .args([
                "build",
                "--release",
                "-p",
                "code-graph",
                "--bin",
                "code-graph",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::from(std::io::stderr()))
            .env("XAVIER_INSIDE_BUILD", "1")
            // Heredable por los hijos: cualquier proceso lanzado por este build
            // vera la bandera y no volvera a construir (issue #2260).
            .env(GUARD_ENV, "1")
            .status()?;

        ensure!(
            status.success(),
            "cargo build for code-graph failed with exit status: {}",
            status
        );

        let cwd = std::env::current_dir().unwrap_or_default();
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_target_dir(&cwd, &std::env::temp_dir()));

        let find_built_binary = |dir: &Path| -> Option<PathBuf> {
            for profile in ["release", "debug"] {
                for name in candidate_names(&["code-graph"]) {
                    let path = dir.join(profile).join(name);
                    if path.exists() {
                        return Some(path);
                    }
                }
            }
            None
        };

        let built_binary = find_built_binary(&target_dir)
            .or_else(|| find_built_binary(Path::new("target")))
            .unwrap_or_else(|| {
                let suffix = std::env::consts::EXE_SUFFIX;
                target_dir
                    .join("release")
                    .join(format!("code-graph{suffix}"))
            });

        ensure!(
            built_binary.exists(),
            "Built binary not found at target/release/code-graph or {}",
            target_dir.join("release").join("code-graph").display()
        );

        let (target_bin, alt_bin) =
            sidecar_install_paths(&local_bin_dir, std::env::consts::EXE_SUFFIX);

        validate_binary(&built_binary).context("Invalid built code-graph binary")?;
        let bytes = std::fs::read(&built_binary)?;
        install_bytes(&bytes, None, &target_bin, |path| async move {
            probe_version(&path, VERSION_TIMEOUT).await
        })
        .await?;

        // Symlink or copy to code-graph
        #[cfg(unix)]
        {
            let _ = tokio::fs::remove_file(&alt_bin).await;
            let _ = std::os::unix::fs::symlink(&target_bin, &alt_bin);
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::fs::copy(&target_bin, &alt_bin).await;
        }

        return Ok(target_bin);
    }

    // Precompiled download fallback
    tracing::info!("Downloading precompiled code-graph sidecar binary...");
    let target_triple = get_host_target_triple()?;
    let download_url = format!(
        "https://raw.githubusercontent.com/swal/xavier-plugins/main/binaries/code-graph-{}",
        target_triple
    );
    let (target_bin, _) = sidecar_install_paths(&local_bin_dir, std::env::consts::EXE_SUFFIX);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()?;
    download_sidecar(
        &download_url,
        &target_bin,
        |url| {
            let client = client.clone();
            async move {
                Ok(client
                    .get(url)
                    .send()
                    .await?
                    .error_for_status()?
                    .bytes()
                    .await?
                    .to_vec())
            }
        },
        |path| async move { probe_version(&path, VERSION_TIMEOUT).await },
    )
    .await
}

async fn download_sidecar<F, Fut, V, VFut>(
    url: &str,
    destination: &Path,
    mut fetch: F,
    version_check: V,
) -> Result<PathBuf>
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<u8>>>,
    V: FnOnce(PathBuf) -> VFut,
    VFut: std::future::Future<Output = Result<String>>,
{
    let bytes = fetch(url.to_string())
        .await
        .context("Sidecar download failed")?;
    let checksum = fetch(format!("{url}.sha256"))
        .await
        .context("Sidecar checksum download failed")?;
    install_bytes(&bytes, Some(&checksum), destination, version_check).await
}

async fn install_bytes<V, VFut>(
    bytes: &[u8],
    checksum: Option<&[u8]>,
    destination: &Path,
    version_check: V,
) -> Result<PathBuf>
where
    V: FnOnce(PathBuf) -> VFut,
    VFut: std::future::Future<Output = Result<String>>,
{
    install_bytes_with_suffix(
        bytes,
        checksum,
        destination,
        std::env::consts::EXE_SUFFIX,
        version_check,
    )
    .await
}

async fn install_bytes_with_suffix<V, VFut>(
    bytes: &[u8],
    checksum: Option<&[u8]>,
    destination: &Path,
    exe_suffix: &str,
    version_check: V,
) -> Result<PathBuf>
where
    V: FnOnce(PathBuf) -> VFut,
    VFut: std::future::Future<Output = Result<String>>,
{
    if let Some(checksum) = checksum {
        let text = std::str::from_utf8(checksum).context("Invalid SHA-256 checksum file")?;
        let digest = text.split_whitespace().next().unwrap_or_default();
        ensure!(
            digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid SHA-256 checksum file"
        );
        ensure!(
            sha256_hex(bytes).eq_ignore_ascii_case(digest),
            "SHA-256 checksum mismatch"
        );
    }
    let directory = destination
        .parent()
        .ok_or_else(|| anyhow!("Missing sidecar destination directory"))?;
    std::fs::create_dir_all(directory)?;
    let mut staged = tempfile::Builder::new()
        .prefix(".codegraph-")
        .suffix(exe_suffix)
        .tempfile_in(directory)?;
    staged.write_all(bytes)?;
    set_executable_permissions(staged.path())?;
    staged.as_file().sync_all()?;
    // Close the writable handle before executing the staged binary.
    let staged = staged.into_temp_path();
    validate_binary(&staged).context("Invalid code-graph binary")?;
    version_check(staged.to_path_buf()).await?;
    staged.persist(destination).map_err(|e| e.error)?;
    Ok(destination.to_path_buf())
}

fn set_executable_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path)?.permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms)?;
    }
    let _ = path;
    Ok(())
}

fn target_triple_for(os: &str, arch: &str) -> Result<&'static str> {
    match (os, arch) {
        ("macos", "aarch64") => Ok("macos-aarch64"),
        ("macos", "x86_64") => Ok("macos-x86_64"),
        ("linux", "aarch64") => Ok("linux-aarch64"),
        ("linux", "x86_64") => Ok("linux-x86_64"),
        ("windows", "x86_64") => Ok("windows-x86_64"),
        ("windows", "aarch64") => Ok("windows-aarch64"),
        _ => Err(anyhow!(
            "No precompiled code-graph sidecar binary is available for {os}-{arch}. \
             Build `code-graph` locally (`cargo build --release -p code-graph --bin code-graph`) \
             or set XAVIER_CODEGRAPH_BIN to an existing binary."
        )),
    }
}

fn get_host_target_triple() -> Result<&'static str> {
    target_triple_for(std::env::consts::OS, std::env::consts::ARCH)
}

pub fn ensure_codegraph_sidecar(_workspace: &Path, opts: EnsureOptions) -> EnsureOutcome {
    let report = get_sidecar_health_status();
    if report.available {
        return EnsureOutcome {
            message: report.message,
            available: true,
            bin_path: report.path,
        };
    }

    if opts.install_mode == InstallMode::Auto {
        let handle = tokio::runtime::Handle::try_current();
        let install_result = match handle {
            Ok(h) => h.block_on(install_codegraph_sidecar(false)),
            Err(_) => tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(install_codegraph_sidecar(false)),
        };

        match install_result {
            Ok(installed_path) => EnsureOutcome {
                message: format!(
                    "Successfully installed sidecar to {}",
                    installed_path.display()
                ),
                available: true,
                bin_path: Some(installed_path),
            },
            Err(e) => EnsureOutcome {
                message: format!("Sidecar missing; automatic installation failed: {}", e),
                available: false,
                bin_path: None,
            },
        }
    } else {
        EnsureOutcome {
            message: report.message,
            available: false,
            bin_path: None,
        }
    }
}

pub fn ensure_codegraph_sidecar_soft(workspace: &Path) -> EnsureOutcome {
    ensure_codegraph_sidecar(workspace, EnsureOptions::default())
}

pub fn maybe_sync_colby_project(_path: &Path, _bin: &Path) {
    // No-op stub
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SidecarInstallOutcome {
    pub success: bool,
    pub message: String,
    pub bin_path: Option<PathBuf>,
    pub version: String,
    pub verified: bool,
    pub chosen_binary: Option<PathBuf>,
    pub invalid_candidates: Vec<InvalidSidecarCandidate>,
}

pub fn install_codegraph_sidecar_sync(from_source: bool) -> Result<SidecarInstallOutcome> {
    let resolution = inspect_codegraph_candidates();
    let path_res = if let Ok(_handle) = tokio::runtime::Handle::try_current() {
        std::thread::scope(|s| {
            s.spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(install_codegraph_sidecar(from_source))
            })
            .join()
            .unwrap()
        })
    } else {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(install_codegraph_sidecar(from_source))
    };

    let path_res =
        path_res.and_then(|path| probe_version_sync(&path).map(|version| (path, version)));
    match path_res {
        Ok((bin_path, version)) => Ok(SidecarInstallOutcome {
            success: true,
            message: format!(
                "CodeGraph sidecar installed successfully at {}",
                bin_path.display()
            ),
            chosen_binary: Some(bin_path.clone()),
            bin_path: Some(bin_path),
            version,
            verified: true,
            invalid_candidates: resolution.invalid_candidates,
        }),
        Err(e) => Ok(SidecarInstallOutcome {
            success: false,
            message: format!("CodeGraph sidecar install failed: {}", e),
            bin_path: None,
            version: env!("CARGO_PKG_VERSION").to_string(),
            verified: false,
            chosen_binary: resolution.bin_path,
            invalid_candidates: resolution.invalid_candidates,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mark this whole lib-test binary as "inside a test" before `main`.
    ///
    /// `install_codegraph_sidecar` already refuses to spawn
    /// `cargo build --release -p code-graph` when `XAVIER_INSIDE_TEST` is set
    /// (issue #2260 cascade guard), but nothing in the repo ever sets it, so any
    /// unit test that reaches the install path release-builds the sidecar from
    /// inside the suite — repo rule: unit tests never run `cargo build`.
    /// Under nextest the `NEXTEST` variable already covers this; this hook
    /// covers plain `cargo test`, where sibling tests matched by the
    /// `codegraph_sidecar` filter (e.g.
    /// `cli::commands::code::tests::test_install_codegraph_sidecar_json_output`)
    /// used to build. Same `.init_array` mechanism as
    /// `crate::isolate_test_process!()`.
    #[cfg(target_os = "linux")]
    #[allow(unsafe_code)]
    const _: () = {
        extern "C" fn __xavier_inside_test_init() {
            std::env::set_var("XAVIER_INSIDE_TEST", "1");
        }
        #[used]
        #[link_section = ".init_array"]
        static __XAVIER_INSIDE_TEST_INIT: extern "C" fn() = __xavier_inside_test_init;
    };

    /// Restores the process-global state a test overrides (env vars + cwd), even
    /// if the test panics, so the override cannot leak into the next test that
    /// shares this process (`--test-threads=1`).
    struct EnvRestore {
        vars: Vec<(&'static str, Option<std::ffi::OsString>)>,
        cwd: PathBuf,
    }

    impl EnvRestore {
        fn new(vars: &[&'static str]) -> Self {
            let saved = vars
                .iter()
                .map(|k| (*k, std::env::var_os(k)))
                .collect::<Vec<_>>();
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            Self { vars: saved, cwd }
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            for (key, value) in &self.vars {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
            let _ = std::env::set_current_dir(&self.cwd);
        }
    }

    #[test]
    fn test_candidate_names_includes_exe_suffix_when_present() {
        let names = candidate_names(&["codegraph", "code-graph"]);
        if !std::env::consts::EXE_SUFFIX.is_empty() {
            let suffix = std::env::consts::EXE_SUFFIX;
            assert!(names.contains(&format!("codegraph{suffix}")));
            assert!(names.contains(&"codegraph".to_string()));
            assert!(names.contains(&format!("code-graph{suffix}")));
            assert!(names.contains(&"code-graph".to_string()));
            let idx_exe = names
                .iter()
                .position(|n| n == &format!("codegraph{suffix}"))
                .unwrap();
            let idx_bare = names.iter().position(|n| n == "codegraph").unwrap();
            assert!(
                idx_exe < idx_bare,
                "Windows binary should prefer .exe suffix first"
            );
        } else {
            assert_eq!(names, vec!["codegraph", "code-graph"]);
        }
    }

    #[test]
    #[serial_test::serial]
    fn test_sidecar_candidates_sanitizes_quoted_path() {
        let _guard = EnvRestore::new(&["PATH", "XAVIER_CODEGRAPH_BIN"]);
        std::env::remove_var("XAVIER_CODEGRAPH_BIN");
        // Simulate Windows-style quoted PATH entries
        #[cfg(windows)]
        let test_path =
            "\"C:\\Program Files\\Some App\";'C:\\Another Path';C:\\Normal\\Path;   ;\"\"";
        #[cfg(not(windows))]
        let test_path = "\"/usr/local/some app\":'/opt/custom bin':/usr/bin:   :\"\"";

        std::env::set_var("PATH", test_path);
        let candidates = sidecar_candidates();
        assert!(!candidates.is_empty());
        for c in &candidates {
            let s = c.to_string_lossy();
            assert!(
                !s.contains('"'),
                "candidate path must not contain quotes: {s}"
            );
            assert!(
                !s.contains('\''),
                "candidate path must not contain single quotes: {s}"
            );
        }
    }

    #[test]
    #[serial_test::serial]
    fn test_sidecar_candidates_sanitizes_quoted_override_bin() {
        let _guard = EnvRestore::new(&["PATH", "XAVIER_CODEGRAPH_BIN"]);
        std::env::set_var("XAVIER_CODEGRAPH_BIN", "\"C:\\opt\\bin\\codegraph.exe\"");
        let candidates = sidecar_candidates();
        assert!(!candidates.is_empty());
        assert_eq!(candidates[0], PathBuf::from("C:\\opt\\bin\\codegraph.exe"));
    }

    #[test]
    fn test_is_absent_candidate_error() {
        let not_found = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert!(is_absent_candidate_error(&not_found));

        let invalid_filename = std::io::Error::from(std::io::ErrorKind::InvalidFilename);
        assert!(is_absent_candidate_error(&invalid_filename));

        let win_err_123 = std::io::Error::from_raw_os_error(123);
        assert!(is_absent_candidate_error(&win_err_123));

        let win_err_2 = std::io::Error::from_raw_os_error(2);
        assert!(is_absent_candidate_error(&win_err_2));

        let win_err_3 = std::io::Error::from_raw_os_error(3);
        assert!(is_absent_candidate_error(&win_err_3));

        let win_err_53 = std::io::Error::from_raw_os_error(53);
        assert!(is_absent_candidate_error(&win_err_53));

        let win_err_161 = std::io::Error::from_raw_os_error(161);
        assert!(is_absent_candidate_error(&win_err_161));

        let permission_denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert!(!is_absent_candidate_error(&permission_denied));
    }

    #[test]
    fn test_resolve_codegraph_binary_none_or_some() {
        let res = resolve_codegraph_binary();
        if let Some(ref path) = res {
            assert!(path.exists() || !path.as_os_str().is_empty());
        }
    }

    #[test]
    fn test_get_sidecar_health_status_report() {
        let report = get_sidecar_health_status();
        assert!(!report.message.is_empty());
        if report.available {
            assert!(report.executable);
            assert!(report.path.is_some());
        }
    }

    #[tokio::test]
    async fn test_install_codegraph_sidecar_mock_download() {
        let temp_dir = tempfile::tempdir().unwrap();
        let destination = temp_dir.path().join("codegraph");
        let bytes = b"\x7fELFfixture";
        let checksum = "26587dd4da66ca8d8a22b44abbea037a5e0a191ff97ff2a53adea144cbb51fcc";
        let installed = download_sidecar(
            "stub://sidecar",
            &destination,
            |url| async move {
                Ok(if url.ends_with(".sha256") {
                    checksum.as_bytes().to_vec()
                } else {
                    bytes.to_vec()
                })
            },
            |_| async { Ok("codegraph fixture".to_string()) },
        )
        .await
        .unwrap();
        assert_eq!(installed, destination);
        assert_eq!(std::fs::read(installed).unwrap(), bytes);
    }

    /// Regresión issue #2260: el guard de reentrada debe abortar la instalación
    /// anidada en vez de lanzar otro `cargo build --release -p code-graph`.
    ///
    /// Sin el fix, esta llamada (con la bandera puesta) intentaría construir de
    /// nuevo, que es exactamente lo que produjo la fork bomb (19 codegraph / 59 cargo).
    ///
    /// Issue #4157: el test resolvía el sidecar contra el estado ambiente, así que
    /// un `~/.local/bin/codegraph` dejado por otro test cambiaba el resultado con
    /// `code-graph --version failed`. Ahora todo lo que `resolve_codegraph_binary`
    /// consulta (`HOME`, `PATH`, `CARGO_TARGET_DIR`, cwd y `XAVIER_CODEGRAPH_BIN`)
    /// apunta a un sandbox vacío, y `EnvRestore` devuelve cada variable a su valor
    /// previo incluso si el test entra en pánico. `serial_test::serial` lo excluye
    /// de los otros tests que también reescriben el entorno del proceso.
    #[tokio::test]
    #[serial_test::serial]
    async fn test_recursive_install_is_blocked_by_guard() {
        // El orden de declaración importa: `_restore` (último) suelta primero y
        // devuelve el cwd antes de que `sandbox` borre su directorio.
        let sandbox = tempfile::tempdir().unwrap();
        let _restore = EnvRestore::new(&[
            "HOME",
            "PATH",
            "CARGO_TARGET_DIR",
            "XAVIER_CODEGRAPH_BIN",
            "XAVIER_CODEGRAPH_INSTALL_ACTIVE",
        ]);
        let home = sandbox.path().join("home");
        let bin = sandbox.path().join("bin");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::env::set_var("HOME", &home);
        std::env::set_var("PATH", &bin);
        std::env::set_var("CARGO_TARGET_DIR", sandbox.path().join("target"));
        std::env::remove_var("XAVIER_CODEGRAPH_BIN");
        std::env::set_current_dir(sandbox.path()).unwrap();
        assert!(
            resolve_codegraph_binary().is_none(),
            "the sandbox must not expose a sidecar binary"
        );

        // Bandera heredable puesta => el hijo nunca debe construir.
        std::env::set_var("XAVIER_CODEGRAPH_INSTALL_ACTIVE", "1");
        let error = install_codegraph_sidecar(true)
            .await
            .expect_err("a nested install must be blocked, not return a binary");

        let msg = error.to_string();
        assert!(
            msg.contains("recursive") || msg.contains("refusing"),
            "el guard debe explicar el bloqueo de recursión, mensaje: {}",
            msg
        );
    }

    #[test]
    fn test_target_triple_for_supported_and_unsupported_targets() {
        assert_eq!(
            target_triple_for("macos", "aarch64").unwrap(),
            "macos-aarch64"
        );
        assert_eq!(
            target_triple_for("macos", "x86_64").unwrap(),
            "macos-x86_64"
        );
        assert_eq!(
            target_triple_for("linux", "aarch64").unwrap(),
            "linux-aarch64"
        );
        assert_eq!(
            target_triple_for("linux", "x86_64").unwrap(),
            "linux-x86_64"
        );
        assert_eq!(
            target_triple_for("windows", "x86_64").unwrap(),
            "windows-x86_64"
        );
        assert_eq!(
            target_triple_for("windows", "aarch64").unwrap(),
            "windows-aarch64"
        );

        for (os, arch) in [
            ("freebsd", "x86_64"),
            ("linux", "riscv64"),
            ("windows", "x86"),
        ] {
            let err = target_triple_for(os, arch).unwrap_err().to_string();
            assert!(
                err.contains("code-graph") && err.contains("XAVIER_CODEGRAPH_BIN"),
                "unsupported target error should be actionable for {os}-{arch}, got: {err}"
            );
        }
    }

    #[test]
    fn test_default_target_dir_uses_injected_temp_dir() {
        let sandbox = tempfile::tempdir().unwrap();
        let cwd = sandbox.path().join("workspace");
        let temp_dir = sandbox.path().join("tmp");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&temp_dir).unwrap();

        assert_eq!(default_target_dir(&cwd, &temp_dir), cwd.join("target"));

        let xavier_target = temp_dir.join("xavier-target");
        std::fs::create_dir_all(&xavier_target).unwrap();
        assert_eq!(default_target_dir(&cwd, &temp_dir), xavier_target);
    }

    #[test]
    fn test_sidecar_install_paths_respect_exe_suffix() {
        let bin_dir = tempfile::tempdir().unwrap();
        let (unix_bin, unix_alt) = sidecar_install_paths(bin_dir.path(), "");
        assert_eq!(unix_bin, bin_dir.path().join("codegraph"));
        assert_eq!(unix_alt, bin_dir.path().join("code-graph"));

        let (win_bin, win_alt) = sidecar_install_paths(bin_dir.path(), ".exe");
        assert_eq!(win_bin, bin_dir.path().join("codegraph.exe"));
        assert_eq!(win_alt, bin_dir.path().join("code-graph.exe"));
    }

    #[tokio::test]
    async fn test_install_bytes_stages_with_exe_suffix() {
        let temp_dir = tempfile::tempdir().unwrap();
        let destination = temp_dir.path().join("codegraph.exe");
        let bytes = b"\x7fELFfixture";
        let mut staged_name = String::new();
        let installed = install_bytes_with_suffix(bytes, None, &destination, ".exe", |staged| {
            staged_name = staged
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            async { Ok("codegraph fixture".to_string()) }
        })
        .await
        .unwrap();

        assert!(
            staged_name.starts_with(".codegraph-") && staged_name.ends_with(".exe"),
            "staged file must preserve .exe suffix, got: {staged_name}"
        );
        assert_eq!(installed, destination);
        assert_eq!(std::fs::read(&destination).unwrap(), bytes);
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "codegraph_sidecar_tests.rs"]
mod hardening_tests;
