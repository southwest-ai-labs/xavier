use crate::cli::commands::enums::ServiceCommand;
use crate::system::service::{
    configured_log_source, detect_platform, read_log_file_lines, resolve_log_file_in,
    CommandResult, CommandRunner, ServicePlatform, SystemCommandRunner,
};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::env;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

fn systemctl_cmd() -> String {
    env::var("XAVIER_SYSTEMCTL_CMD").unwrap_or_else(|_| "systemctl".to_string())
}

fn journalctl_cmd() -> String {
    env::var("XAVIER_JOURNALCTL_CMD").unwrap_or_else(|_| "journalctl".to_string())
}

fn systemctl_with(runner: &dyn CommandRunner, action: &str) -> Result<CommandResult> {
    let program = systemctl_cmd();
    runner
        .run(
            &program,
            &["--user", action, "xavier.service", "--no-pager"],
        )
        .with_context(|| format!("failed to execute systemctl {action}"))
}

fn require_success(action: &str, output: &CommandResult) -> Result<()> {
    if !output.success() {
        let status = output
            .exit_code
            .map(|c| format!("exit status: {c}"))
            .unwrap_or_else(|| "terminated by signal".to_string());
        bail!(
            "systemctl {action} failed ({status}): {} {}",
            output.stdout.trim(),
            output.stderr.trim()
        );
    }
    Ok(())
}

async fn service_response_with(
    cmd: &ServiceCommand,
    platform: ServicePlatform,
    runner: &dyn CommandRunner,
    base_url: &str,
) -> Result<(Value, i32)> {
    if !platform.is_systemd() {
        let lbl = platform.label();
        return match cmd {
            ServiceCommand::Status { .. } => {
                let url = format!("{}/ready", base_url.trim_end_matches('/'));
                let ok = reqwest::Client::new()
                    .get(&url)
                    .timeout(Duration::from_secs(2))
                    .send()
                    .await
                    .is_ok_and(|r| r.status().is_success());
                let details = if ok {
                    format!("Xavier daemon is responding at {url} on {lbl}.")
                } else {
                    format!("Xavier daemon is not reachable at {url} on {lbl}. Run 'xavier http' to start it.")
                };
                Ok((
                    json!({ "status": if ok { "active" } else { "inactive" }, "platform": lbl, "endpoint": url, "details": details, "stderr": "" }),
                    if ok { 0 } else { 1 },
                ))
            }
            _ => {
                let action = match cmd {
                    ServiceCommand::Restart { .. } => "restart",
                    ServiceCommand::Reload { .. } => "reload",
                    ServiceCommand::Start { .. } => "start",
                    ServiceCommand::Stop { .. } => "stop",
                    ServiceCommand::Status { .. } => unreachable!(),
                };
                Ok((
                    json!({ "error": platform.service_guidance(action), "platform": lbl, "supported": false }),
                    1,
                ))
            }
        };
    }

    match cmd {
        ServiceCommand::Status { .. } => {
            let output = systemctl_with(runner, "status")?;
            let active = output.success();
            Ok((
                json!({
                    "status": if active { "active" } else { "inactive" },
                    "details": output.stdout.trim(),
                    "stderr": output.stderr.trim()
                }),
                if active { 0 } else { 1 },
            ))
        }
        ServiceCommand::Restart { timeout, .. } => {
            require_success("restart", &systemctl_with(runner, "restart")?)?;
            let start = Instant::now();
            let timeout_dur = Duration::from_secs(*timeout);
            let http_client = reqwest::Client::new();
            let url = format!("{}/ready", base_url.trim_end_matches('/'));

            loop {
                let remaining = timeout_dur.saturating_sub(start.elapsed());
                if remaining.is_zero() {
                    break;
                }
                // Bound the entire request, including connection and response headers.
                if let Ok(resp) = http_client.get(&url).timeout(remaining).send().await {
                    if resp.status().is_success() {
                        return Ok((json!({ "ready": true }), 0));
                    }
                }
                let remaining = timeout_dur.saturating_sub(start.elapsed());
                tokio::time::sleep(Duration::from_millis(500).min(remaining)).await;
            }
            Ok((
                json!({
                    "ready": false,
                    "error": "service restarted but did not become ready in time"
                }),
                1,
            ))
        }
        ServiceCommand::Reload { .. } => {
            if let Ok(output) = systemctl_with(runner, "reload") {
                if output.success() {
                    return Ok((json!({ "status": "reloaded" }), 0));
                }
            }
            require_success("restart", &systemctl_with(runner, "restart")?)?;
            Ok((json!({ "status": "restarted" }), 0))
        }
        ServiceCommand::Start { .. } => {
            require_success("start", &systemctl_with(runner, "start")?)?;
            Ok((json!({ "status": "started" }), 0))
        }
        ServiceCommand::Stop { .. } => {
            require_success("stop", &systemctl_with(runner, "stop")?)?;
            Ok((json!({ "status": "stopped" }), 0))
        }
    }
}

async fn service_exit_code_with(
    cmd: &ServiceCommand,
    platform: ServicePlatform,
    runner: &dyn CommandRunner,
    base_url: &str,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<i32> {
    let json = match cmd {
        ServiceCommand::Status { json }
        | ServiceCommand::Restart { json, .. }
        | ServiceCommand::Reload { json }
        | ServiceCommand::Start { json }
        | ServiceCommand::Stop { json } => *json,
    };
    let (response, code) = match service_response_with(cmd, platform, runner, base_url).await {
        Ok(response) => response,
        Err(error) => (json!({ "error": format!("{error:#}") }), 1),
    };
    if json {
        writeln!(stdout, "{response}")?;
    } else if let Some(error) = response["error"].as_str() {
        writeln!(stderr, "{error}")?;
    } else {
        match cmd {
            ServiceCommand::Status { .. } => {
                writeln!(
                    stderr,
                    "{}",
                    response["details"].as_str().unwrap_or_default()
                )?;
                let err_text = response["stderr"].as_str().unwrap_or_default();
                if !err_text.is_empty() {
                    writeln!(stderr, "{err_text}")?;
                }
            }
            ServiceCommand::Restart { .. } => writeln!(stderr, "Service restarted successfully.")?,
            ServiceCommand::Reload { .. } if response["status"] == "restarted" => {
                writeln!(stderr, "Service restarted (reload unavailable).")?;
            }
            ServiceCommand::Reload { .. } => writeln!(stderr, "Service reloaded.")?,
            ServiceCommand::Start { .. } => writeln!(stderr, "Service started.")?,
            ServiceCommand::Stop { .. } => writeln!(stderr, "Service stopped.")?,
        }
    }
    Ok(code)
}

async fn service_exit_code(cmd: &ServiceCommand, stdout: &mut impl Write) -> Result<i32> {
    let platform = detect_platform(env::var_os("XAVIER_SYSTEMCTL_CMD").is_some());
    let base_url = crate::cli::config::resolve_base_url();
    service_exit_code_with(
        cmd,
        platform,
        &SystemCommandRunner,
        &base_url,
        stdout,
        &mut std::io::stderr(),
    )
    .await
}

pub async fn run_service_cmd(cmd: &ServiceCommand) -> Result<()> {
    if service_exit_code(cmd, &mut std::io::stdout()).await? != 0 {
        // Returning an error lets the CLI entry point choose exit code 1.
        bail!("service command failed");
    }
    Ok(())
}

fn logs_command(
    since: &Option<String>,
    grep: &Option<String>,
    lines: &Option<usize>,
    follow: bool,
    json: bool,
) -> Command {
    let mut cmd = Command::new(journalctl_cmd());
    cmd.args(["--user", "-u", "xavier.service", "--no-pager"]);
    if let Some(s) = since {
        cmd.arg("--since").arg(s);
    }
    if let Some(g) = grep {
        cmd.arg("--grep").arg(g);
    }
    if let Some(l) = lines {
        cmd.arg("-n").arg(l.to_string());
    }
    if follow {
        cmd.arg("-f");
    }
    if json {
        cmd.arg("-o").arg("json");
    }
    cmd
}

fn logs_exit_code(cmd: &mut Command, json: bool, stdout: &mut impl Write) -> Result<i32> {
    // Inherit journal output so --follow streams JSON journal records immediately.
    let result = cmd
        .status()
        .context("failed to execute journalctl")
        .and_then(|status| {
            if !status.success() {
                bail!("journalctl failed ({status})");
            }
            Ok(())
        });
    if let Err(error) = result {
        if json {
            writeln!(stdout, "{}", json!({ "error": format!("{error:#}") }))?;
        } else {
            eprintln!("{error:#}");
        }
        return Ok(1);
    }
    Ok(0)
}

#[derive(Default)]
struct LogFilter<'a> {
    since: Option<&'a str>,
    grep: Option<&'a str>,
    lines: Option<usize>,
    follow: bool,
    json: bool,
}

fn logs_file_exit_code(
    platform: ServicePlatform,
    explicit_file: Option<&Path>,
    log_dir: &Path,
    f: &LogFilter<'_>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<i32> {
    let lbl = platform.label();
    let emit_err = |msg: &str, out: &mut dyn Write, err: &mut dyn Write| -> Result<i32> {
        if f.json {
            writeln!(out, "{}", json!({ "error": msg, "platform": lbl }))?;
        } else {
            writeln!(err, "{msg}")?;
        }
        Ok(1)
    };
    let Some(path) = resolve_log_file_in(explicit_file, log_dir) else {
        let msg = platform.logs_guidance(Some(explicit_file.unwrap_or(log_dir)));
        return emit_err(&msg, out, err);
    };
    let pstr = path.display().to_string();
    let entries = match read_log_file_lines(&path, f.grep, f.lines) {
        Ok(entries) => entries,
        Err(e) => return emit_err(&format!("Failed to read log file '{pstr}': {e}"), out, err),
    };
    if entries.is_empty() {
        let msg = format!("Log file '{pstr}' exists but contains no matching entries.");
        if f.json {
            writeln!(
                out,
                "{}",
                json!({ "file": pstr, "platform": lbl, "lines": [], "message": msg })
            )?;
        } else {
            writeln!(err, "{msg}")?;
        }
        return Ok(0);
    }
    for line in &entries {
        let is_obj =
            line.trim_start().starts_with('{') && serde_json::from_str::<Value>(line).is_ok();
        if f.json && !is_obj {
            writeln!(out, "{}", json!({ "file": pstr, "line": line }))?;
        } else {
            writeln!(out, "{line}")?;
        }
    }
    if !f.json && (f.since.is_some() || f.follow) {
        writeln!(
            err,
            "Note: --since/--follow require journalctl; showing entries from '{pstr}'."
        )?;
    }
    Ok(0)
}

pub async fn run_logs_cmd(
    since: &Option<String>,
    grep: &Option<String>,
    lines: &Option<usize>,
    follow: bool,
    json: bool,
) -> Result<()> {
    let platform = detect_platform(env::var_os("XAVIER_JOURNALCTL_CMD").is_some());
    let code = if platform.is_systemd() {
        let mut cmd = logs_command(since, grep, lines, follow, json);
        logs_exit_code(&mut cmd, json, &mut std::io::stdout())?
    } else {
        let (explicit_file, log_dir) = configured_log_source();
        let filter = LogFilter {
            since: since.as_deref(),
            grep: grep.as_deref(),
            lines: *lines,
            follow,
            json,
        };
        logs_file_exit_code(
            platform,
            explicit_file.as_deref(),
            &log_dir,
            &filter,
            &mut std::io::stdout(),
            &mut std::io::stderr(),
        )?
    };
    if code != 0 {
        bail!("logs command failed");
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serial_test::serial;
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use tempfile::TempDir;

    struct EnvGuard(Vec<(&'static str, Option<OsString>)>);

    impl EnvGuard {
        fn capture() -> Self {
            Self(
                [
                    "XAVIER_SYSTEMCTL_CMD",
                    "XAVIER_JOURNALCTL_CMD",
                    "XAVIER_URL",
                    "XAVIER_HOST",
                    "XAVIER_PORT",
                ]
                .into_iter()
                .map(|key| (key, env::var_os(key)))
                .collect(),
            )
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.0 {
                match value {
                    Some(value) => env::set_var(key, value),
                    None => env::remove_var(key),
                }
            }
        }
    }

    fn mock_script(dir: &TempDir, body: &str) -> PathBuf {
        let path = dir.path().join("mock.sh");
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    async fn response(cmd: ServiceCommand, expected_code: i32) -> Value {
        let mut stdout = Vec::new();
        let code = service_exit_code(&cmd, &mut stdout).await.unwrap();
        assert_eq!(code, expected_code);
        // Parsing the whole buffer rejects child output or multiple JSON objects.
        serde_json::from_slice(&stdout).unwrap()
    }

    #[tokio::test]
    #[serial]
    async fn service_success_captures_child_output() {
        let dir = TempDir::new().unwrap();
        let _env = EnvGuard::capture();
        let path = mock_script(&dir, "echo child-stdout; echo child-stderr >&2; exit 0");
        env::set_var("XAVIER_SYSTEMCTL_CMD", path);
        let status = response(ServiceCommand::Status { json: true }, 0).await;
        assert_eq!(status["status"], "active");
        assert_eq!(status["details"], "child-stdout");
        assert_eq!(status["stderr"], "child-stderr");
        assert_eq!(
            response(ServiceCommand::Start { json: true }, 0).await["status"],
            "started"
        );
        assert_eq!(
            response(ServiceCommand::Stop { json: true }, 0).await["status"],
            "stopped"
        );
        assert_eq!(
            response(ServiceCommand::Reload { json: true }, 0).await["status"],
            "reloaded"
        );
    }

    #[tokio::test]
    #[serial]
    async fn nonzero_systemctl_returns_failure_json() {
        let dir = TempDir::new().unwrap();
        let _env = EnvGuard::capture();
        env::set_var(
            "XAVIER_SYSTEMCTL_CMD",
            mock_script(&dir, "echo child-output; echo denied >&2; exit 3"),
        );
        assert_eq!(
            response(ServiceCommand::Status { json: true }, 1).await["status"],
            "inactive"
        );
        for cmd in [
            ServiceCommand::Start { json: true },
            ServiceCommand::Stop { json: true },
            ServiceCommand::Reload { json: true },
            ServiceCommand::Restart {
                timeout: 1,
                json: true,
            },
        ] {
            let value = response(cmd, 1).await;
            assert!(value["error"].as_str().unwrap().contains("denied"));
        }
        assert!(run_service_cmd(&ServiceCommand::Start { json: false })
            .await
            .is_err());
    }

    #[tokio::test]
    #[serial]
    async fn missing_systemctl_returns_failure_json_without_panicking() {
        let dir = TempDir::new().unwrap();
        let _env = EnvGuard::capture();
        env::set_var("XAVIER_SYSTEMCTL_CMD", dir.path().join("missing"));
        for cmd in [
            ServiceCommand::Status { json: true },
            ServiceCommand::Start { json: true },
            ServiceCommand::Stop { json: true },
            ServiceCommand::Reload { json: true },
            ServiceCommand::Restart {
                timeout: 1,
                json: true,
            },
        ] {
            assert!(response(cmd, 1).await["error"]
                .as_str()
                .unwrap()
                .contains("failed to execute systemctl"));
        }
    }

    #[tokio::test]
    #[serial]
    async fn reload_falls_back_to_restart_and_never_uses_a_pager() {
        let dir = TempDir::new().unwrap();
        let _env = EnvGuard::capture();
        env::set_var(
            "XAVIER_SYSTEMCTL_CMD",
            mock_script(
                &dir,
                r#"
[ "$1" = "--user" ] && [ "$3" = "xavier.service" ] && [ "$4" = "--no-pager" ] || exit 9
echo child-output
echo child-error >&2
case "$2" in
  reload) exit 1 ;;
  restart) exit 0 ;;
esac
exit 9
"#,
            ),
        );
        assert_eq!(
            response(ServiceCommand::Reload { json: true }, 0).await["status"],
            "restarted"
        );
    }

    #[tokio::test]
    #[serial]
    async fn restart_uses_configured_port() {
        let dir = TempDir::new().unwrap();
        let _env = EnvGuard::capture();
        env::set_var("XAVIER_SYSTEMCTL_CMD", mock_script(&dir, "exit 0"));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        env::remove_var("XAVIER_URL");
        env::set_var("XAVIER_HOST", "127.0.0.1");
        env::set_var(
            "XAVIER_PORT",
            listener.local_addr().unwrap().port().to_string(),
        );
        let server = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            let n = stream.read(&mut request).await.unwrap();
            assert!(String::from_utf8_lossy(&request[..n]).starts_with("GET /ready "));
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
        });
        let value = response(
            ServiceCommand::Restart {
                timeout: 2,
                json: true,
            },
            0,
        )
        .await;
        server.await.unwrap();
        assert_eq!(value["ready"], true);
    }

    #[tokio::test]
    #[serial]
    async fn readiness_deadline_bounds_a_server_that_never_responds() {
        let dir = TempDir::new().unwrap();
        let _env = EnvGuard::capture();
        env::set_var("XAVIER_SYSTEMCTL_CMD", mock_script(&dir, "exit 0"));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        env::set_var(
            "XAVIER_URL",
            format!("http://{}", listener.local_addr().unwrap()),
        );
        let (accepted_tx, accepted_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let _ = accepted_tx.send(());
            std::future::pending::<()>().await;
            drop(stream);
        });
        let start = Instant::now();
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            response(
                ServiceCommand::Restart {
                    timeout: 1,
                    json: true,
                },
                1,
            ),
        )
        .await;
        server.abort();
        let value = result.expect("restart hung past its deadline");
        accepted_rx.await.unwrap();
        assert_eq!(value["ready"], false);
        assert!(value["error"].is_string());
        assert!(start.elapsed() < Duration::from_millis(1800));
    }

    #[tokio::test]
    #[serial]
    async fn journalctl_is_noninteractive_and_preserves_filters() {
        let dir = TempDir::new().unwrap();
        let _env = EnvGuard::capture();
        env::set_var("XAVIER_JOURNALCTL_CMD", mock_script(&dir, "exit 0"));
        let cmd = logs_command(
            &Some("1 hour ago".into()),
            &Some("error.*timeout".into()),
            &Some(17),
            true,
            true,
        );
        let args: Vec<_> = cmd.get_args().map(|arg| arg.to_str().unwrap()).collect();
        assert_eq!(
            args,
            [
                "--user",
                "-u",
                "xavier.service",
                "--no-pager",
                "--since",
                "1 hour ago",
                "--grep",
                "error.*timeout",
                "-n",
                "17",
                "-f",
                "-o",
                "json"
            ]
        );
        run_logs_cmd(&None, &None, &None, false, true)
            .await
            .unwrap();
        for binary in [mock_script(&dir, "exit 4"), dir.path().join("missing")] {
            env::set_var("XAVIER_JOURNALCTL_CMD", binary);
            let mut cmd = logs_command(&None, &None, &None, false, true);
            let mut stdout = Vec::new();
            assert_eq!(logs_exit_code(&mut cmd, true, &mut stdout).unwrap(), 1);
            let value: Value = serde_json::from_slice(&stdout).unwrap();
            assert!(value["error"].is_string());
            assert!(run_logs_cmd(&None, &None, &None, false, false)
                .await
                .is_err());
        }
    }
}

#[cfg(test)]
mod platform_fallback_tests {
    use super::*;
    use std::cell::Cell;
    use std::fs;
    use tempfile::TempDir;

    struct PanicRunner(Cell<bool>);
    impl CommandRunner for PanicRunner {
        fn run(&self, _: &str, _: &[&str]) -> std::io::Result<CommandResult> {
            self.0.set(true);
            panic!("systemctl must not be spawned when systemd is unavailable");
        }
    }

    async fn run_svc(
        cmd: &ServiceCommand,
        platform: ServicePlatform,
        runner: &PanicRunner,
        url: &str,
    ) -> (i32, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = service_exit_code_with(cmd, platform, runner, url, &mut out, &mut err)
            .await
            .unwrap();
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn run_log(p: ServicePlatform, dir: &Path, f: &LogFilter<'_>) -> (i32, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = logs_file_exit_code(p, None, dir, f, &mut out, &mut err).unwrap();
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    #[tokio::test]
    async fn non_systemd_service_and_status_fallback() {
        let runner = PanicRunner(Cell::new(false));
        for (platform, needle) in [
            (ServicePlatform::LinuxNonSystemd { wsl: true }, "WSL"),
            (ServicePlatform::MacOs, "macOS"),
            (ServicePlatform::Windows, "Windows"),
        ] {
            for cmd in [
                ServiceCommand::Start { json: true },
                ServiceCommand::Stop { json: true },
                ServiceCommand::Reload { json: true },
                ServiceCommand::Restart {
                    timeout: 1,
                    json: true,
                },
            ] {
                let (code, out, _) = run_svc(&cmd, platform, &runner, "http://127.0.0.1:1").await;
                let val: Value = serde_json::from_str(&out).unwrap();
                assert_eq!((code, val["supported"].as_bool()), (1, Some(false)));
                assert!(val["error"].as_str().unwrap().contains(needle));
            }
            let (code, _, err) = run_svc(
                &ServiceCommand::Start { json: false },
                platform,
                &runner,
                "http://127.0.0.1:1",
            )
            .await;
            assert_eq!(code, 1);
            assert!(err.contains(needle) && err.contains("xavier http"), "{err}");
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let srv = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut s, _) = listener.accept().await.unwrap();
            let _ = s.read(&mut [0; 1024]).await;
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
        });
        let (code, out, _) = run_svc(
            &ServiceCommand::Status { json: true },
            ServicePlatform::MacOs,
            &runner,
            &url,
        )
        .await;
        srv.await.unwrap();
        let val: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            (code, val["status"].as_str(), val["platform"].as_str()),
            (0, Some("active"), Some("macos"))
        );
        assert!(!runner.0.get());
    }

    #[test]
    fn non_systemd_logs_reads_temp_file_or_returns_guidance() {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join("xavier.2026-12-27"),
            "info\nerror a\nerror timeout\n",
        )
        .unwrap();
        let filter = LogFilter {
            since: None,
            grep: Some("error"),
            lines: Some(1),
            follow: false,
            json: true,
        };
        let (code, out, _) = run_log(ServicePlatform::Windows, dir.path(), &filter);
        assert_eq!(code, 0);
        assert_eq!(
            serde_json::from_str::<Value>(&out).unwrap()["line"],
            "error timeout"
        );

        let empty = TempDir::new().unwrap();
        let jf = LogFilter {
            since: None,
            grep: None,
            lines: None,
            follow: false,
            json: true,
        };
        let tf = LogFilter {
            since: None,
            grep: None,
            lines: None,
            follow: false,
            json: false,
        };
        for (platform, needle) in [
            (ServicePlatform::LinuxNonSystemd { wsl: true }, "WSL"),
            (ServicePlatform::MacOs, "macOS"),
            (ServicePlatform::Windows, "Windows"),
        ] {
            let (jc, jo, _) = run_log(platform, empty.path(), &jf);
            assert_eq!(jc, 1);
            assert!(serde_json::from_str::<Value>(&jo).unwrap()["error"]
                .as_str()
                .unwrap()
                .contains(needle));
            let (tc, _, te) = run_log(platform, empty.path(), &tf);
            assert_eq!(tc, 1);
            assert!(te.contains(needle), "{te}");
        }
    }
}
