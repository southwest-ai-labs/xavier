//! Shared platform service adapter for CLI `service`/`logs` and `self_manage`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;
use std::{env, fs, io};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServicePlatform {
    LinuxSystemd,
    LinuxNonSystemd { wsl: bool },
    MacOs,
    Windows,
    Other,
}

impl ServicePlatform {
    pub fn label(self) -> &'static str {
        match self {
            Self::LinuxSystemd => "linux (systemd)",
            Self::LinuxNonSystemd { wsl: true } => "wsl (non-systemd)",
            Self::LinuxNonSystemd { wsl: false } => "linux (non-systemd)",
            Self::MacOs => "macos",
            Self::Windows => "windows",
            Self::Other => "unsupported platform",
        }
    }

    pub fn is_systemd(self) -> bool {
        matches!(self, Self::LinuxSystemd)
    }

    pub fn service_guidance(self, action: &str) -> String {
        let hint = match self {
            Self::LinuxSystemd => {
                return format!("Use 'systemctl --user {action} xavier.service'.")
            }
            Self::Windows => "Windows: run 'xavier http' or use Windows Services",
            Self::MacOs => "macOS: run 'xavier http' or use launchctl / LaunchAgent",
            Self::LinuxNonSystemd { wsl: true } => {
                "WSL: run 'xavier http' or enable systemd in /etc/wsl.conf"
            }
            Self::LinuxNonSystemd { wsl: false } | Self::Other => "this host: run 'xavier http'",
        };
        format!("systemd is unavailable on {hint}; cannot run 'xavier service {action}'.")
    }

    pub fn logs_guidance(self, expected: Option<&Path>) -> String {
        let chk = expected
            .map(|p| format!(" (checked '{}')", p.display()))
            .unwrap_or_default();
        let hint = match self {
            Self::LinuxSystemd => {
                return format!("No logs{chk}. Run 'journalctl --user -u xavier.service'.")
            }
            Self::Windows => "Windows (%USERPROFILE%\\.xavier\\logs)",
            Self::MacOs => "macOS (~/.xavier/logs)",
            Self::LinuxNonSystemd { wsl: true } => "non-systemd WSL (~/.xavier/logs)",
            Self::LinuxNonSystemd { wsl: false } | Self::Other => "this host (~/.xavier/logs)",
        };
        format!("journalctl is unavailable on {hint} and no log file was found{chk}. Start 'xavier http' or set XAVIER_LOG_FILE / XAVIER_LOG_DIR.")
    }
}

pub fn detect_platform(systemd_override: bool) -> ServicePlatform {
    if cfg!(target_os = "windows") {
        ServicePlatform::Windows
    } else if cfg!(target_os = "macos") {
        ServicePlatform::MacOs
    } else if cfg!(target_os = "linux") {
        if systemd_override || Path::new("/run/systemd/system").is_dir() {
            ServicePlatform::LinuxSystemd
        } else {
            ServicePlatform::LinuxNonSystemd { wsl: detect_wsl() }
        }
    } else {
        ServicePlatform::Other
    }
}

fn detect_wsl() -> bool {
    env::var_os("WSL_DISTRO_NAME").is_some()
        || env::var_os("WSL_INTEROP").is_some()
        || fs::read_to_string("/proc/version")
            .is_ok_and(|v| v.to_ascii_lowercase().contains("microsoft"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandResult {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl CommandResult {
    pub fn success(&self) -> bool {
        self.exit_code == Some(0)
    }
}

pub trait CommandRunner {
    fn run(&self, program: &str, args: &[&str]) -> io::Result<CommandResult>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemCommandRunner;

impl CommandRunner for SystemCommandRunner {
    fn run(&self, program: &str, args: &[&str]) -> io::Result<CommandResult> {
        let out = Command::new(program).args(args).output()?;
        Ok(CommandResult {
            exit_code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

pub fn resolve_daemon_addr() -> String {
    if let Ok(raw) = env::var("XAVIER_URL") {
        if let Ok(u) = url::Url::parse(raw.trim()) {
            if let Some(h) = u.host_str() {
                let host = if h == "0.0.0.0" { "127.0.0.1" } else { h };
                return format!("{host}:{}", u.port_or_known_default().unwrap_or(8006));
            }
        }
    }
    let host = env::var("XAVIER_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let h = if host == "0.0.0.0" {
        "127.0.0.1"
    } else {
        &host
    };
    let port = env::var("XAVIER_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(8006);
    format!("{h}:{port}")
}

fn parse_is_active(res: &CommandResult, scope: &str) -> Option<Result<String, ()>> {
    let (out, err) = (res.stdout.trim(), res.stderr.trim());
    if err.contains("Failed to connect to bus") {
        return None;
    }
    if res.exit_code == Some(4) || matches!(out, "not-found" | "unknown") {
        return Some(Err(()));
    }
    Some(if out.is_empty() {
        res.success().then(|| format!("active ({scope})")).ok_or(())
    } else {
        Ok(format!("{out} ({scope})"))
    })
}

pub fn check_service_status_with<F: FnOnce(&str) -> bool>(
    service: &str,
    platform: ServicePlatform,
    runner: &dyn CommandRunner,
    addr: &str,
    probe: F,
) -> String {
    let mut active_platform = platform;
    if platform.is_systemd() {
        let prog = env::var("XAVIER_SYSTEMCTL_CMD").unwrap_or_else(|_| "systemctl".into());
        if let Ok(out) = runner.run(&prog, &["--user", "is-active", service]) {
            if let Some(Ok(s)) = parse_is_active(&out, "user") {
                return s;
            }
        }
        if let Ok(out) = runner.run(&prog, &["--system", "is-active", service]) {
            match parse_is_active(&out, "system") {
                Some(Ok(s)) => return s,
                Some(Err(())) => return "not-found".into(),
                None => {}
            }
        }
        if !matches!(service, "xavier.service" | "xavier") {
            return "unknown (systemctl unavailable)".into();
        }
        active_platform = ServicePlatform::LinuxNonSystemd { wsl: detect_wsl() };
    }
    let lbl = active_platform.label();
    if !matches!(service, "xavier.service" | "xavier") {
        return format!("unsupported ({lbl}; systemd unavailable for '{service}')");
    }
    if probe(addr) {
        format!("active ({lbl}; daemon reachable at {addr})")
    } else {
        format!("inactive ({lbl}; daemon not reachable at {addr} — run 'xavier http')")
    }
}

pub fn configured_log_source() -> (Option<PathBuf>, PathBuf) {
    let env_p = |k| {
        env::var(k)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
    };
    let dir = env_p("XAVIER_LOG_DIR").unwrap_or_else(|| {
        let root = env::var("XAVIER_STATE_DIR")
            .or_else(|_| env::var("HOME"))
            .or_else(|_| env::var("USERPROFILE"))
            .unwrap_or_else(|_| ".".into());
        PathBuf::from(root).join(".xavier").join("logs")
    });
    (env_p("XAVIER_LOG_FILE"), dir)
}

pub fn resolve_log_file_in(explicit_file: Option<&Path>, log_dir: &Path) -> Option<PathBuf> {
    if let Some(file) = explicit_file {
        return file.is_file().then(|| file.to_path_buf());
    }
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for entry in fs::read_dir(log_dir).ok()?.flatten() {
        let p = entry.path();
        let n = entry.file_name();
        let s = n.to_string_lossy();
        if !p.is_file() || (!s.starts_with("xavier") && !s.ends_with(".log")) {
            continue;
        }
        let t = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(bt, _)| t >= *bt) {
            best = Some((t, p));
        }
    }
    best.map(|(_, p)| p)
}

pub fn read_log_file_lines(
    path: &Path,
    grep: Option<&str>,
    lines: Option<usize>,
) -> io::Result<Vec<String>> {
    let re = grep.and_then(|p| regex::Regex::new(p).ok());
    let mut out = Vec::new();
    for line in fs::read_to_string(path)?.lines() {
        let keep = match (grep, &re) {
            (Some(_), Some(r)) => r.is_match(line),
            (Some(p), None) => line.contains(p),
            (None, _) => true,
        };
        if keep {
            out.push(line.to_string());
        }
    }
    if let Some(n) = lines.filter(|&n| out.len() > n) {
        out = out.split_off(out.len() - n);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct BusUnavailableRunner;
    impl CommandRunner for BusUnavailableRunner {
        fn run(&self, _: &str, _: &[&str]) -> io::Result<CommandResult> {
            Ok(CommandResult {
                exit_code: Some(1),
                stdout: String::new(),
                stderr: "Failed to connect to bus: unavailable\n".into(),
            })
        }
    }

    #[test]
    fn non_xavier_unit_on_systemd_reports_systemctl_unavailable_when_bus_fails() {
        let s = check_service_status_with(
            "xavier-guardian-missing.service",
            ServicePlatform::LinuxSystemd,
            &BusUnavailableRunner,
            "127.0.0.1:8006",
            |_| false,
        );
        assert_eq!(s, "unknown (systemctl unavailable)");

        let non_systemd = check_service_status_with(
            "hermes.service",
            ServicePlatform::LinuxNonSystemd { wsl: true },
            &BusUnavailableRunner,
            "127.0.0.1:8006",
            |_| false,
        );
        assert!(non_systemd.starts_with("unsupported (wsl (non-systemd);"));
    }
}
