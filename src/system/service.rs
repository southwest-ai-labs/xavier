//! Shared platform service adapter for CLI `service`/`logs` and `self_manage`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs, io};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServicePlatform {
    LinuxSystemd,
    LinuxNonSystemd { wsl: bool },
    MacOs,
    Windows,
}

impl ServicePlatform {
    pub fn label(self) -> &'static str {
        match self {
            Self::LinuxSystemd => "linux (systemd)",
            Self::LinuxNonSystemd { wsl: true } => "wsl (non-systemd)",
            Self::LinuxNonSystemd { wsl: false } => "linux (non-systemd)",
            Self::MacOs => "macos",
            Self::Windows => "windows",
        }
    }

    pub fn is_systemd(self) -> bool {
        matches!(self, Self::LinuxSystemd)
    }

    pub fn service_guidance(self, action: &str) -> String {
        let hint = match self {
            Self::Windows => "Windows: run 'xavier http' or use Windows Services",
            Self::MacOs => "macOS: run 'xavier http' or use launchctl / LaunchAgent",
            Self::LinuxNonSystemd { wsl: true } => {
                "WSL: run 'xavier http' or enable systemd in /etc/wsl.conf"
            }
            _ => "this host: run 'xavier http'",
        };
        format!("systemd is unavailable on {hint}; cannot run 'xavier service {action}'.")
    }
}

pub fn detect_platform(systemd_override: bool) -> ServicePlatform {
    if cfg!(target_os = "windows") {
        ServicePlatform::Windows
    } else if cfg!(target_os = "macos") {
        ServicePlatform::MacOs
    } else if cfg!(target_os = "linux")
        && (systemd_override || Path::new("/run/systemd/system").is_dir())
    {
        ServicePlatform::LinuxSystemd
    } else {
        ServicePlatform::LinuxNonSystemd { wsl: detect_wsl() }
    }
}

fn detect_wsl() -> bool {
    env::var_os("WSL_DISTRO_NAME").is_some()
        || env::var_os("WSL_INTEROP").is_some()
        || fs::read_to_string("/proc/version")
            .is_ok_and(|v| v.to_ascii_lowercase().contains("microsoft"))
}

pub type CmdOutput = (Option<i32>, String, String);

pub fn run_system_cmd(program: &str, args: &[&str]) -> io::Result<CmdOutput> {
    let out = Command::new(program).args(args).output()?;
    Ok((
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

pub fn resolve_daemon_addr() -> String {
    url::Url::parse(crate::cli::config::resolve_base_url().trim())
        .ok()
        .and_then(|u| {
            let h = match u.host_str()? {
                "0.0.0.0" => "127.0.0.1",
                h => h,
            };
            Some(format!("{h}:{}", u.port_or_known_default().unwrap_or(8006)))
        })
        .unwrap_or_else(|| "127.0.0.1:8006".into())
}

pub fn check_service_status_with<R, P>(
    service: &str,
    platform: ServicePlatform,
    run: R,
    addr: &str,
    probe: P,
) -> String
where
    R: Fn(&str, &[&str]) -> io::Result<CmdOutput>,
    P: FnOnce(&str) -> bool,
{
    let is_xavier = matches!(service, "xavier.service" | "xavier");
    let mut active = platform;
    if platform.is_systemd() {
        let prog = env::var("XAVIER_SYSTEMCTL_CMD").unwrap_or_else(|_| "systemctl".into());
        for (flag, scope) in [("--user", "user"), ("--system", "system")] {
            let Ok((code, out, err)) = run(&prog, &[flag, "is-active", service]) else {
                continue;
            };
            let (out, err) = (out.trim(), err.trim());
            if err.contains("Failed to connect to bus") {
                continue;
            }
            if code == Some(4) || matches!(out, "not-found" | "unknown") {
                if scope == "system" {
                    return "not-found".into();
                }
                continue;
            }
            if !out.is_empty() {
                return format!("{out} ({scope})");
            } else if code == Some(0) {
                return format!("active ({scope})");
            }
        }
        if !is_xavier {
            return "unknown (systemctl unavailable)".into();
        }
        active = ServicePlatform::LinuxNonSystemd { wsl: detect_wsl() };
    }
    let lbl = active.label();
    if !is_xavier {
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
            .or_else(|_| env::var("HOME").or_else(|_| env::var("USERPROFILE")))
            .unwrap_or_else(|_| ".".into());
        PathBuf::from(root).join(".xavier/logs")
    });
    (env_p("XAVIER_LOG_FILE"), dir)
}

pub fn read_platform_logs(
    platform: ServicePlatform,
    explicit: Option<&Path>,
    dir: &Path,
    grep: Option<&str>,
    lines: Option<usize>,
) -> Result<(PathBuf, Vec<String>), String> {
    let path = match explicit {
        Some(f) => f.is_file().then(|| f.to_path_buf()),
        None => fs::read_dir(dir).ok().and_then(|rd| {
            rd.flatten()
                .filter(|e| {
                    let s = e.file_name().to_string_lossy().into_owned();
                    e.path().is_file() && (s.starts_with("xavier") || s.ends_with(".log"))
                })
                .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())
                .map(|e| e.path())
        }),
    };
    let Some(path) = path else {
        let hint = match platform {
            ServicePlatform::Windows => "Windows (%USERPROFILE%\\.xavier\\logs)",
            ServicePlatform::MacOs => "macOS (~/.xavier/logs)",
            ServicePlatform::LinuxNonSystemd { wsl: true } => "non-systemd WSL (~/.xavier/logs)",
            _ => "this host (~/.xavier/logs)",
        };
        let chk = explicit.unwrap_or(dir).display();
        return Err(format!("journalctl is unavailable on {hint} and no log file was found (checked '{chk}'). Start 'xavier http' or set XAVIER_LOG_FILE / XAVIER_LOG_DIR."));
    };
    let raw = fs::read_to_string(&path)
        .map_err(|e| format!("Failed to read log file '{}': {e}", path.display()))?;
    let re = grep.and_then(|p| regex::Regex::new(p).ok());
    let mut out: Vec<String> = raw
        .lines()
        .filter(|l| match (grep, &re) {
            (Some(_), Some(r)) => r.is_match(l),
            (Some(p), None) => l.contains(p),
            (None, _) => true,
        })
        .map(str::to_string)
        .collect();
    if let Some(n) = lines.filter(|&n| out.len() > n) {
        out = out.split_off(out.len() - n);
    }
    Ok((path, out))
}

#[cfg(test)]
mod tests {
    use super::ServicePlatform::*;
    use super::*;

    #[test]
    fn check_service_status_handles_systemd_and_platform_fallbacks() {
        let ok = |_: &str, _: &[&str]| Ok((Some(0), "active\n".into(), String::new()));
        let bus = |_: &str, _: &[&str]| Ok((Some(1), "".into(), "Failed to connect to bus".into()));
        let miss = |_: &str, _: &[&str]| Err(io::Error::new(io::ErrorKind::NotFound, "missing"));
        let chk = |s, p, f: &dyn Fn(&str, &[&str]) -> io::Result<CmdOutput>, u| {
            check_service_status_with(s, p, f, "127.0.0.1:8006", |_| u)
        };
        assert_eq!(
            chk("xavier.service", LinuxSystemd, &ok, false),
            "active (user)"
        );
        let g = chk("xavier-guardian.service", LinuxSystemd, &bus, false);
        assert_eq!(g, "unknown (systemctl unavailable)");
        let deg = chk("xavier.service", LinuxSystemd, &miss, false);
        assert!(deg.starts_with("inactive (") && !deg.contains("systemctl unavailable"));
        for (p, lbl) in [
            (LinuxNonSystemd { wsl: true }, "wsl (non-systemd)"),
            (MacOs, "macos"),
            (Windows, "windows"),
        ] {
            let s = chk("xavier.service", p, &miss, true);
            assert!(s.contains(lbl) && !s.contains("systemctl unavailable"));
            let u = chk("hermes.service", p, &bus, false);
            assert!(u.starts_with(&format!("unsupported ({lbl};")));
        }
    }
}
