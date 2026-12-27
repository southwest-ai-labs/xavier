//! Self-managed runtime — Xavier como guardian del nodo (P0, 2026-08-08)
//!
//! Monitoreo read-only del HOST donde corre Xavier: PSI, swap, load average,
//! top procesos por RSS, conteo D-state y alertas derivadas de umbrales.
//! Sin dependencias externas (solo std + serde) — lectura directa de /proc.
//!
//! Diseño validado en docs/research/SELF-MANAGEMENT-RUNTIME.md §9-12.
//! Siguientes fases: log_scan (P1), env_status (P1), ticket_create (P2).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;

/// Una línea `some`/`full` de /proc/pressure/*.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PsiLine {
    pub avg10: f64,
    pub avg60: f64,
    pub avg300: f64,
}

/// Muestra PSI completa de un recurso (cpu/memory/io).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PsiSample {
    pub some: PsiLine,
    pub full: PsiLine,
}

/// Estado del swap del host.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SwapInfo {
    pub total_mb: u64,
    pub used_mb: u64,
    pub used_percent: f64,
    pub devices: Vec<String>,
}

/// Proceso del host (top por RSS).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcInfo {
    pub pid: i32,
    pub name: String,
    pub state: char,
    pub rss_mb: u64,
    pub vmswap_mb: u64,
}

/// Alerta derivada de los umbrales (tabla §5 del análisis).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Alert {
    pub severity: String, // "critical" | "warn"
    pub metric: String,
    pub value: String,
    pub threshold: String,
}

/// Snapshot completo del host (P0).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SystemSnapshot {
    pub psi: HashMap<String, PsiSample>,
    pub swap: SwapInfo,
    pub load_avg: [f64; 3],
    pub top_rss: Vec<ProcInfo>,
    pub d_state_count: usize,
    pub alerts: Vec<Alert>,
    pub overall: String, // "healthy" | "degraded" | "critical"
}

fn parse_psi_file(path: &str) -> Option<PsiSample> {
    let content = fs::read_to_string(path).ok()?;
    let mut sample = PsiSample::default();
    for line in content.lines() {
        let mut parts = line.split_whitespace();
        let kind = parts.next()?;
        let mut avg10 = 0.0;
        let mut avg60 = 0.0;
        let mut avg300 = 0.0;
        for part in parts {
            if let Some((k, v)) = part.split_once('=') {
                let val: f64 = v.parse().unwrap_or(0.0);
                match k {
                    "avg10" => avg10 = val,
                    "avg60" => avg60 = val,
                    "avg300" => avg300 = val,
                    _ => {}
                }
            }
        }
        let line = PsiLine {
            avg10,
            avg60,
            avg300,
        };
        match kind {
            "some" => sample.some = line,
            "full" => sample.full = line,
            _ => {}
        }
    }
    Some(sample)
}

fn read_psi() -> HashMap<String, PsiSample> {
    let mut out = HashMap::new();
    for resource in ["cpu", "memory", "io"] {
        if let Some(sample) = parse_psi_file(&format!("/proc/pressure/{resource}")) {
            out.insert(resource.to_string(), sample);
        } else {
            // Robust fallback for Docker/sandbox containers where PSI is not available
            out.insert(resource.to_string(), PsiSample::default());
        }
    }
    out
}

fn read_swap() -> SwapInfo {
    let mut info = SwapInfo::default();
    if let Ok(meminfo) = fs::read_to_string("/proc/meminfo") {
        let mut total_kb = 0u64;
        let mut free_kb = 0u64;
        for line in meminfo.lines() {
            if let Some(rest) = line.strip_prefix("SwapTotal:") {
                total_kb = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("SwapFree:") {
                free_kb = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
            }
        }
        info.total_mb = total_kb / 1024;
        info.used_mb = total_kb.saturating_sub(free_kb) / 1024;
        info.used_percent = if total_kb > 0 {
            (total_kb - free_kb) as f64 / total_kb as f64 * 100.0
        } else {
            0.0
        };
    }
    if let Ok(swaps) = fs::read_to_string("/proc/swaps") {
        for line in swaps.lines().skip(1) {
            if let Some(dev) = line.split_whitespace().next() {
                info.devices.push(dev.to_string());
            }
        }
    }
    info
}

fn read_load_avg() -> [f64; 3] {
    if let Ok(content) = fs::read_to_string("/proc/loadavg") {
        let vals: Vec<f64> = content
            .split_whitespace()
            .take(3)
            .filter_map(|v| v.parse().ok())
            .collect();
        if vals.len() == 3 {
            return [vals[0], vals[1], vals[2]];
        }
    }
    [0.0, 0.0, 0.0]
}

fn read_processes() -> (Vec<ProcInfo>, usize) {
    let mut procs: Vec<ProcInfo> = Vec::new();
    let mut d_state = 0usize;
    let entries = match fs::read_dir("/proc") {
        Ok(e) => e,
        Err(_) => return (procs, d_state),
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy().to_string();
        let pid: i32 = match name.parse() {
            Ok(pid) => pid,
            Err(_) => continue,
        };
        let status_path = format!("/proc/{pid}/status");
        let Ok(status) = fs::read_to_string(&status_path) else {
            continue;
        };
        let mut pname = String::from("?");
        let mut rss_kb = 0u64;
        let mut vmswap_kb = 0u64;
        let mut state = '?';
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Name:") {
                pname = rest.trim().to_string();
            } else if let Some(rest) = line.strip_prefix("State:") {
                state = rest.trim().chars().next().unwrap_or('?');
            } else if let Some(rest) = line.strip_prefix("VmRSS:") {
                rss_kb = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("VmSwap:") {
                vmswap_kb = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
            }
        }
        if state == 'D' {
            d_state += 1;
        }
        procs.push(ProcInfo {
            pid,
            name: pname,
            state,
            rss_mb: rss_kb / 1024,
            vmswap_mb: vmswap_kb / 1024,
        });
    }
    procs.sort_by_key(|p| std::cmp::Reverse(p.rss_mb));
    procs.truncate(10);
    (procs, d_state)
}

/// Umbrales iniciales (análisis §5, validados contra el caso 2026-08-08).
fn evaluate_alerts(
    psi: &HashMap<String, PsiSample>,
    swap: &SwapInfo,
    top: &[ProcInfo],
) -> Vec<Alert> {
    let mut alerts = Vec::new();
    if let Some(io) = psi.get("io") {
        let full10 = io.full.avg10;
        if full10 > 50.0 {
            alerts.push(Alert {
                severity: "critical".into(),
                metric: "psi.io.full.avg10".into(),
                value: format!("{full10:.1}%"),
                threshold: ">50% critical (thrashing)".into(),
            });
        } else if full10 > 30.0 {
            alerts.push(Alert {
                severity: "warn".into(),
                metric: "psi.io.full.avg10".into(),
                value: format!("{full10:.1}%"),
                threshold: ">30% warn".into(),
            });
        }
    }
    if swap.used_percent > 80.0 {
        alerts.push(Alert {
            severity: "critical".into(),
            metric: "swap.used_percent".into(),
            value: format!("{:.1}%", swap.used_percent),
            threshold: ">80% critical".into(),
        });
    } else if swap.used_percent > 60.0 {
        alerts.push(Alert {
            severity: "warn".into(),
            metric: "swap.used_percent".into(),
            value: format!("{:.1}%", swap.used_percent),
            threshold: ">60% warn".into(),
        });
    }
    for p in top {
        if p.vmswap_mb > 4096 {
            alerts.push(Alert {
                severity: "warn".into(),
                metric: "process.vmswap".into(),
                value: format!("{} pid={} {}MB", p.name, p.pid, p.vmswap_mb),
                threshold: ">4GB VmSwap warn".into(),
            });
        }
    }
    alerts
}

/// Recopila el snapshot completo del host.
pub fn collect_system_snapshot() -> SystemSnapshot {
    let psi = read_psi();
    let swap = read_swap();
    let load_avg = read_load_avg();
    let (top_rss, d_state_count) = read_processes();
    let alerts = evaluate_alerts(&psi, &swap, &top_rss);
    let overall = if alerts.iter().any(|a| a.severity == "critical") {
        "critical".to_string()
    } else if !alerts.is_empty() {
        "degraded".to_string()
    } else {
        "healthy".to_string()
    };
    SystemSnapshot {
        psi,
        swap,
        load_avg,
        top_rss,
        d_state_count,
        alerts,
        overall,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sys_health_snapshot_has_expected_fields() {
        let s = collect_system_snapshot();
        // PSI: los tres recursos deben estar presentes
        assert!(s.psi.contains_key("cpu"), "psi cpu");
        assert!(s.psi.contains_key("memory"), "psi memory");
        assert!(s.psi.contains_key("io"), "psi io");
        // Rango válido de PSI
        for sample in s.psi.values() {
            assert!((0.0..=100.0).contains(&sample.some.avg10), "avg10 0-100");
            assert!(
                (0.0..=100.0).contains(&sample.full.avg10),
                "full avg10 0-100"
            );
        }
        // Swap: total >= 0 (puede ser 0 si no hay swap configurado)
        assert!(s.swap.used_percent >= 0.0 && s.swap.used_percent <= 100.0);
        // Load average: 3 valores finitos
        assert_eq!(s.load_avg.len(), 3);
        // Top procesos: máx 10
        assert!(s.top_rss.len() <= 10);
        // overall siempre uno de los tres estados
        assert!(
            matches!(s.overall.as_str(), "healthy" | "degraded" | "critical"),
            "overall={}",
            s.overall
        );
    }

    #[test]
    fn sys_health_alerts_fire_on_high_swap() {
        // Umbrales: swap >80% critical, >60% warn
        let mut snap = SystemSnapshot::default();
        snap.swap.total_mb = 1000;
        snap.swap.used_mb = 850;
        snap.swap.used_percent = 85.0;
        let alerts = evaluate_alerts(&HashMap::new(), &snap.swap, &[]);
        assert!(
            alerts
                .iter()
                .any(|a| a.severity == "critical" && a.metric == "swap.used_percent"),
            "swap 85% debe alertar critical: {:?}",
            alerts
        );
    }

    #[test]
    fn sys_health_alerts_fire_on_high_psi_io() {
        let mut psi = HashMap::new();
        let mut sample = PsiSample::default();
        sample.full.avg10 = 60.0; // >50 critical
        psi.insert("io".to_string(), sample);
        let alerts = evaluate_alerts(&psi, &SwapInfo::default(), &[]);
        assert!(
            alerts
                .iter()
                .any(|a| a.severity == "critical" && a.metric == "psi.io.full.avg10"),
            "PSI io 60% debe alertar critical: {:?}",
            alerts
        );
    }

    #[test]
    fn sys_health_no_false_alerts_on_healthy_host() {
        let mut psi = HashMap::new();
        let mut sample = PsiSample::default();
        sample.full.avg10 = 5.0;
        psi.insert("io".to_string(), sample);
        let swap = SwapInfo {
            total_mb: 1000,
            used_mb: 100,
            used_percent: 10.0,
            ..Default::default()
        };
        let alerts = evaluate_alerts(&psi, &swap, &[]);
        assert!(alerts.is_empty(), "host sano no debe alertar: {:?}", alerts);
    }
}

// ═══════════════════════════════════════════════
// Fase P1: log_scan
// ═══════════════════════════════════════════════

/// Input options for log_scan MCP tool
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogScanArgs {
    pub since: Option<String>,
    pub level_min: Option<String>,
    pub pattern: Option<String>,
    pub source: Option<String>, // "xavier" | "hermes" | "journalctl"
    #[serde(default = "default_max_entries")]
    pub max_entries: usize,
}

fn default_max_entries() -> usize {
    500
}

fn default_entry_count() -> usize {
    1
}

/// A parsed, redacted log entry
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogScanEntry {
    pub timestamp: String,
    pub level: String,
    pub message: String,
    pub source: String,
    #[serde(default = "default_entry_count")]
    pub count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_seen: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<String>,
}

/// Persisted scan cursor
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct LogCursor {
    pub last_file: String,
    pub last_line: usize,
}

/// Response returned by log_scan MCP tool
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogScanResult {
    pub entries: Vec<LogScanEntry>,
    pub truncated: bool,
    pub cursor: LogCursor,
    pub histogram: HashMap<String, usize>,
    pub telegram_polling_dead: bool,
    #[serde(default)]
    pub earliest_timestamp: Option<String>,
    #[serde(default)]
    pub latest_timestamp: Option<String>,
    #[serde(default)]
    pub cursor_reset: bool,
    #[serde(default)]
    pub cursor_reset_reason: Option<String>,
}

/// Helper to redact potential secrets (tokens, bearer keys, passwords)
pub fn redact_secrets(line: &str) -> String {
    // Basic redaction pattern that replaces large hex/alphanumeric tokens safely without backtracking
    let re = regex::Regex::new(
        r"(?i)(bearer\s+|api[-_]?key\s*[:=]\s*|token\s*[:=]\s*|password\s*[:=]\s*)[a-zA-Z0-9_\-\.\:\=]{8,}"
    ).unwrap();
    re.replace_all(line, "$1[REDACTED]").to_string()
}

fn level_to_val(l: &str) -> u32 {
    match l.to_lowercase().as_str() {
        "trace" => 0,
        "debug" => 1,
        "info" => 2,
        "warn" | "warning" => 3,
        "error" | "err" | "critical" => 4,
        _ => 2,
    }
}

/// Resolves log directory
pub fn resolve_logs_dir() -> std::path::PathBuf {
    if let Some(home) = dirs::home_dir() {
        let p = home.join(".xavier/logs");
        if p.exists() {
            return p;
        }
    }
    std::env::temp_dir().join("xavier_logs")
}

fn get_sorted_log_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                files.push(path);
            }
        }
    }
    files.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    files
}

/// Parses a single log line (JSON or raw format)
pub fn parse_log_line(line: &str) -> Option<LogScanEntry> {
    if line.trim().is_empty() {
        return None;
    }
    let redacted = redact_secrets(line);
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&redacted) {
        let timestamp = v
            .get("timestamp")
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .to_string();
        let level = v
            .get("level")
            .and_then(|l| l.as_str())
            .unwrap_or("INFO")
            .to_string();
        let message = v
            .get("fields")
            .and_then(|f| f.get("message"))
            .and_then(|m| m.as_str())
            .or_else(|| v.get("message").and_then(|m| m.as_str()))
            .unwrap_or("")
            .to_string();
        let ts = timestamp.clone();
        Some(LogScanEntry {
            timestamp,
            level,
            message,
            source: "xavier".to_string(),
            count: 1,
            first_seen: if ts.is_empty() {
                None
            } else {
                Some(ts.clone())
            },
            last_seen: if ts.is_empty() { None } else { Some(ts) },
        })
    } else {
        // Fallback standard text line parse [timestamp] [level] message
        let parts: Vec<&str> = redacted.splitn(3, ' ').collect();
        if parts.len() == 3 {
            let ts = parts[0].to_string();
            Some(LogScanEntry {
                timestamp: ts.clone(),
                level: parts[1].replace(['[', ']'], ""),
                message: parts[2].to_string(),
                source: "xavier".to_string(),
                count: 1,
                first_seen: Some(ts.clone()),
                last_seen: Some(ts),
            })
        } else {
            let ts = jiff::Timestamp::now().to_string();
            Some(LogScanEntry {
                timestamp: ts.clone(),
                level: "INFO".to_string(),
                message: redacted,
                source: "xavier".to_string(),
                count: 1,
                first_seen: Some(ts.clone()),
                last_seen: Some(ts),
            })
        }
    }
}

/// `<data dir>/state/<name>`. A file left in `~/.xavier/state`, which every data
/// dir used to share, is copied over the first time.
fn state_file(name: &str) -> std::path::PathBuf {
    let path = crate::settings::XavierSettings::resolve_data_dir()
        .join("state")
        .join(name);
    let legacy = dirs::home_dir().map(|h| h.join(".xavier/state").join(name));
    if let (false, Some(legacy)) = (path.exists(), legacy.filter(|l| l.is_file())) {
        let copied = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::copy(&legacy, &path));
        if let Err(e) = copied {
            tracing::warn!("could not copy {} to the data dir: {e}", legacy.display());
        }
    }
    path
}

pub fn default_cursor_path() -> Option<std::path::PathBuf> {
    Some(state_file("scan.cursor"))
}

pub fn load_cursor_from(path: &std::path::Path) -> LogCursor {
    if let Ok(content) = std::fs::read_to_string(path) {
        if let Ok(cursor) = serde_json::from_str(&content) {
            return cursor;
        }
    }
    LogCursor::default()
}

pub fn save_cursor_to(cursor: &LogCursor, path: &std::path::Path) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(content) = serde_json::to_string(cursor) {
        let _ = std::fs::write(path, content);
    }
}

pub fn load_cursor() -> LogCursor {
    if let Some(p) = default_cursor_path() {
        load_cursor_from(&p)
    } else {
        LogCursor::default()
    }
}

pub fn save_cursor(cursor: &LogCursor) {
    if let Some(p) = default_cursor_path() {
        save_cursor_to(cursor, &p);
    }
}

fn update_seen_timestamps(entry: &mut LogScanEntry, new_ts: &str) {
    if new_ts.is_empty() {
        return;
    }
    if let Some(fs) = &entry.first_seen {
        let is_earlier = match (
            new_ts.parse::<jiff::Timestamp>(),
            fs.parse::<jiff::Timestamp>(),
        ) {
            (Ok(a), Ok(b)) => a < b,
            _ => new_ts < fs.as_str(),
        };
        if is_earlier {
            entry.first_seen = Some(new_ts.to_string());
        }
    } else {
        entry.first_seen = Some(new_ts.to_string());
    }

    if let Some(ls) = &entry.last_seen {
        let is_later = match (
            new_ts.parse::<jiff::Timestamp>(),
            ls.parse::<jiff::Timestamp>(),
        ) {
            (Ok(a), Ok(b)) => a > b,
            _ => new_ts > ls.as_str(),
        };
        if is_later {
            entry.last_seen = Some(new_ts.to_string());
            entry.timestamp = new_ts.to_string();
        }
    } else {
        entry.last_seen = Some(new_ts.to_string());
        entry.timestamp = new_ts.to_string();
    }
}

/// Scan logs under home directory (~/.xavier/logs) or fallbacks
pub fn log_scan(args: LogScanArgs) -> LogScanResult {
    let dir = resolve_logs_dir();
    let cursor_path = default_cursor_path();
    log_scan_internal(args, &dir, cursor_path.as_deref())
}

/// Internal log scanning implementation with configurable directories for isolation
pub fn log_scan_internal(
    args: LogScanArgs,
    dir: &std::path::Path,
    cursor_file: Option<&std::path::Path>,
) -> LogScanResult {
    let files = get_sorted_log_files(dir);
    if files.is_empty() {
        return LogScanResult {
            entries: Vec::new(),
            truncated: false,
            cursor: LogCursor::default(),
            histogram: HashMap::new(),
            telegram_polling_dead: false,
            earliest_timestamp: None,
            latest_timestamp: None,
            cursor_reset: false,
            cursor_reset_reason: None,
        };
    }

    let cursor = if args.since.is_some() {
        LogCursor::default()
    } else if let Some(cp) = cursor_file {
        load_cursor_from(cp)
    } else {
        load_cursor()
    };

    let mut cursor_reset = false;
    let mut cursor_reset_reason = None;
    let mut effective_cursor = cursor.clone();

    if !cursor.last_file.is_empty() {
        let pos = files.iter().position(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|name| name == cursor.last_file)
                .unwrap_or(false)
        });

        match pos {
            None => {
                cursor_reset = true;
                cursor_reset_reason = Some(format!(
                    "cursor file '{}' is no longer present (rotated away)",
                    cursor.last_file
                ));
                effective_cursor = LogCursor::default();
            }
            Some(idx) if idx > 1 => {
                let newest_name = files[0]
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                cursor_reset = true;
                cursor_reset_reason = Some(format!(
                    "cursor file '{}' is stale ({} rotations behind newest log '{}')",
                    cursor.last_file, idx, newest_name
                ));
                effective_cursor = LogCursor::default();
            }
            Some(_) => {
                // Recent cursor (files[0] or files[1])
            }
        }
    }

    let mut files_to_scan = Vec::new();
    if cursor_reset {
        // Stale or rotated-away cursor: report the newest log only, so history
        // is never replayed as if it were the current state.
        files_to_scan.push(&files[0]);
    } else if effective_cursor.last_file.is_empty() {
        for f in &files {
            files_to_scan.push(f);
        }
    } else {
        for f in &files {
            files_to_scan.push(f);
            if f.file_name().and_then(|n| n.to_str()) == Some(&effective_cursor.last_file) {
                break;
            }
        }
    }

    let mut entries: Vec<LogScanEntry> = Vec::new();
    let mut group_indices: HashMap<(String, String, String), usize> = HashMap::new();
    let mut histogram: HashMap<String, usize> = HashMap::new();
    let mut truncated = false;

    let newest_file_name = files[0]
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let mut new_cursor = LogCursor {
        last_file: newest_file_name,
        last_line: 0,
    };

    let since_time = args
        .since
        .as_ref()
        .and_then(|s| s.parse::<jiff::Timestamp>().ok());

    for (file_idx, file_path) in files_to_scan.iter().enumerate() {
        let file_name = file_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        let is_cursor_file = file_name == effective_cursor.last_file;
        let min_line = if is_cursor_file {
            effective_cursor.last_line
        } else {
            0
        };

        if let Ok(content) = std::fs::read_to_string(file_path) {
            let mut line_num = 0;
            for line in content.lines() {
                line_num += 1;

                if line_num <= min_line {
                    continue;
                }

                if let Some(mut entry) = parse_log_line(line) {
                    if let Some(lvl_min) = &args.level_min {
                        if level_to_val(&entry.level) < level_to_val(lvl_min) {
                            continue;
                        }
                    }

                    if let Some(since) = since_time {
                        if let Ok(entry_time) = entry.timestamp.parse::<jiff::Timestamp>() {
                            if entry_time < since {
                                continue;
                            }
                        }
                    }

                    if let Some(pat) = &args.pattern {
                        if let Ok(re) = regex::Regex::new(pat) {
                            if !re.is_match(&entry.message) {
                                continue;
                            }
                        }
                    }

                    let level = entry.level.clone();
                    let key = (level.clone(), entry.message.clone(), entry.source.clone());
                    if let Some(&existing_idx) = group_indices.get(&key) {
                        entries[existing_idx].count += 1;
                        update_seen_timestamps(&mut entries[existing_idx], &entry.timestamp);
                        *histogram.entry(level).or_insert(0) += 1;
                    } else if entries.len() >= args.max_entries {
                        truncated = true;
                        if file_idx == 0 {
                            // Keep the cursor on the last recorded line so the
                            // dropped overflow line is re-read on the next scan
                            // instead of being skipped forever.
                            new_cursor.last_line = line_num.saturating_sub(1);
                        }
                        break;
                    } else {
                        entry.count = 1;
                        if !entry.timestamp.is_empty() {
                            entry.first_seen = Some(entry.timestamp.clone());
                            entry.last_seen = Some(entry.timestamp.clone());
                        }
                        *histogram.entry(level).or_insert(0) += 1;
                        group_indices.insert(key, entries.len());
                        entries.push(entry);
                    }
                }

                if file_idx == 0 {
                    new_cursor.last_line = line_num;
                }
            }

            if file_idx == 0 && !truncated {
                new_cursor.last_line = line_num;
            }
        }

        if truncated {
            break;
        }
    }

    if args.since.is_none() {
        if let Some(cp) = cursor_file {
            save_cursor_to(&new_cursor, cp);
        } else {
            save_cursor(&new_cursor);
        }
    }

    let mut earliest_timestamp: Option<String> = None;
    let mut latest_timestamp: Option<String> = None;

    for entry in &entries {
        let candidates = [
            entry.first_seen.as_deref(),
            entry.last_seen.as_deref(),
            Some(entry.timestamp.as_str()),
        ];
        for ts in candidates.into_iter().flatten() {
            if ts.trim().is_empty() {
                continue;
            }
            match &earliest_timestamp {
                None => earliest_timestamp = Some(ts.to_string()),
                Some(cur) => {
                    let is_earlier = match (
                        ts.parse::<jiff::Timestamp>(),
                        cur.parse::<jiff::Timestamp>(),
                    ) {
                        (Ok(t), Ok(c)) => t < c,
                        _ => ts < cur.as_str(),
                    };
                    if is_earlier {
                        earliest_timestamp = Some(ts.to_string());
                    }
                }
            }
            match &latest_timestamp {
                None => latest_timestamp = Some(ts.to_string()),
                Some(cur) => {
                    let is_later = match (
                        ts.parse::<jiff::Timestamp>(),
                        cur.parse::<jiff::Timestamp>(),
                    ) {
                        (Ok(t), Ok(c)) => t > c,
                        _ => ts > cur.as_str(),
                    };
                    if is_later {
                        latest_timestamp = Some(ts.to_string());
                    }
                }
            }
        }
    }

    let mut telegram_polling_dead = false;
    let mut get_me_fails = 0;
    let mut has_close_wait = false;

    for entry in &entries {
        let msg = entry.message.to_lowercase();
        if (msg.contains("telegram") || msg.contains("polling"))
            && (msg.contains("failed")
                || msg.contains("error")
                || msg.contains("close-wait")
                || msg.contains("dead")
                || msg.contains("retry"))
        {
            get_me_fails += entry.count;
            if msg.contains("close-wait") || msg.contains("close_wait") {
                has_close_wait = true;
            }
        }
    }

    if get_me_fails >= 2 || has_close_wait {
        telegram_polling_dead = true;
    }

    LogScanResult {
        entries,
        truncated,
        cursor: new_cursor,
        histogram,
        telegram_polling_dead,
        earliest_timestamp,
        latest_timestamp,
        cursor_reset,
        cursor_reset_reason,
    }
}

#[cfg(test)]
mod log_scan_tests {
    use super::*;

    #[test]
    fn test_redact_secrets() {
        let raw = "Some log with token = 123456:ABC-DEF-GHI and bearer sk-proj-12345";
        let redacted = redact_secrets(raw);
        assert!(redacted.contains("token = [REDACTED]"));
        assert!(redacted.contains("bearer [REDACTED]"));
    }

    #[test]
    fn test_parse_log_line_json() {
        let line = r#"{"timestamp":"2026-08-08T04:09:12Z","level":"WARN","fields":{"message":"Telegram polling failed: CLOSE-WAIT"}}"#;
        let parsed = parse_log_line(line).unwrap();
        assert_eq!(parsed.timestamp, "2026-08-08T04:09:12Z");
        assert_eq!(parsed.level, "WARN");
        assert_eq!(parsed.message, "Telegram polling failed: CLOSE-WAIT");
    }

    #[test]
    fn test_telegram_polling_dead_detection() {
        // Isolate from the real ~/.xavier/logs (exists on dev machines with a
        // running server; resolve_logs_dir() prefers it and ignores XAVIER_HOME).
        let orig_home = std::env::var_os("HOME");
        let fake_home = std::env::temp_dir().join("xavier-test-home");
        std::fs::create_dir_all(&fake_home).unwrap();
        std::env::set_var("HOME", &fake_home);
        // Clean the fallback dir so prior runs cannot pollute this one.
        let fallback = std::env::temp_dir().join("xavier_logs");
        let _ = std::fs::remove_dir_all(&fallback);
        std::fs::create_dir_all(&fallback).unwrap();

        let args = LogScanArgs {
            since: Some("2026-08-01T00:00:00Z".to_string()),
            level_min: None,
            pattern: None,
            source: None,
            max_entries: 10,
        };

        // Create a temporary log file in the resolve_logs_dir() path
        let dir = resolve_logs_dir();
        let _ = std::fs::create_dir_all(&dir);
        let temp_file = dir.join("xavier.test_polling.log");
        let sample_logs = r#"{"timestamp":"2026-08-08T04:09:00Z","level":"INFO","fields":{"message":"Starting Telegram bot..."}}
{"timestamp":"2026-08-08T04:10:00Z","level":"WARN","fields":{"message":"Telegram get_me failed: CLOSE-WAIT"}}
{"timestamp":"2026-08-08T04:11:00Z","level":"ERROR","fields":{"message":"Telegram polling failed: CLOSE-WAIT"}}
"#;
        std::fs::write(&temp_file, sample_logs).unwrap();

        let res = log_scan(args);
        assert!(res.telegram_polling_dead, "polling muerto no detectado");
        let _ = std::fs::remove_file(temp_file);
        let _ = std::fs::remove_dir_all(&fallback);
        std::env::remove_var("HOME");
        if let Some(h) = orig_home {
            std::env::set_var("HOME", h);
        }
    }

    #[test]
    fn log_scan_prefers_newest_file_when_cursor_is_stale() {
        let test_dir =
            std::env::temp_dir().join(format!("xavier_test_stale_{}", uuid::Uuid::new_v4()));
        let logs_dir = test_dir.join("logs");
        let state_dir = test_dir.join("state");
        std::fs::create_dir_all(&logs_dir).unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();

        let ancient_file = logs_dir.join("xavier.2026-09-03.log");
        let old_file = logs_dir.join("xavier.2026-09-05.log");
        let new_file = logs_dir.join("xavier.2026-09-26.log");

        let ancient_log = r#"{"timestamp":"2026-09-03T10:00:00Z","level":"ERROR","fields":{"message":"Ancient error from 2026-09-03"}}"#;
        let old_log = r#"{"timestamp":"2026-09-05T10:00:00Z","level":"ERROR","fields":{"message":"Old stale error from 2026-09-05"}}"#;
        let new_log = r#"{"timestamp":"2026-09-26T10:00:00Z","level":"ERROR","fields":{"message":"Active error from 2026-09-26"}}"#;

        std::fs::write(&ancient_file, ancient_log).unwrap();
        std::fs::write(&old_file, old_log).unwrap();
        std::fs::write(&new_file, new_log).unwrap();

        // Cursor two rotations behind the newest log.
        let cursor_path = state_dir.join("scan.cursor");
        let stale_cursor = LogCursor {
            last_file: "xavier.2026-09-03.log".to_string(),
            last_line: 1,
        };
        save_cursor_to(&stale_cursor, &cursor_path);

        let args = LogScanArgs {
            since: None,
            level_min: None,
            pattern: None,
            source: None,
            max_entries: 10,
        };

        let res = log_scan_internal(args, &logs_dir, Some(&cursor_path));

        assert!(
            res.cursor_reset,
            "cursor reset should be true when cursor is stale"
        );
        assert!(
            res.cursor_reset_reason.is_some(),
            "cursor_reset_reason should be populated"
        );
        assert_eq!(res.cursor.last_file, "xavier.2026-09-26.log");
        assert!(
            res.entries
                .iter()
                .any(|e| e.message.contains("Active error from 2026-09-26")),
            "entries must contain lines from newest file"
        );
        assert!(
            !res.entries
                .iter()
                .any(|e| e.message.contains("2026-09-05") || e.message.contains("2026-09-03")),
            "stale entries from older logs must not be returned as current"
        );
        assert_eq!(
            res.entries.len(),
            1,
            "only the newest log is reported after a cursor reset"
        );

        let _ = std::fs::remove_dir_all(&test_dir);
    }

    #[test]
    fn log_scan_keeps_cursor_after_single_rotation() {
        let test_dir =
            std::env::temp_dir().join(format!("xavier_test_rotation_{}", uuid::Uuid::new_v4()));
        let logs_dir = test_dir.join("logs");
        let state_dir = test_dir.join("state");
        std::fs::create_dir_all(&logs_dir).unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();

        let old_file = logs_dir.join("xavier.2026-09-25.log");
        let new_file = logs_dir.join("xavier.2026-09-26.log");

        let old_log = r#"{"timestamp":"2026-09-25T10:00:00Z","level":"INFO","fields":{"message":"Consumed line from 2026-09-25"}}
{"timestamp":"2026-09-25T10:05:00Z","level":"ERROR","fields":{"message":"Unconsumed tail from 2026-09-25"}}
"#;
        let new_log = r#"{"timestamp":"2026-09-26T10:00:00Z","level":"INFO","fields":{"message":"Active line from 2026-09-26"}}
"#;

        std::fs::write(&old_file, old_log).unwrap();
        std::fs::write(&new_file, new_log).unwrap();

        // One rotation behind the newest log: a normal rotation, not a stale cursor.
        let cursor_path = state_dir.join("scan.cursor");
        let recent_cursor = LogCursor {
            last_file: "xavier.2026-09-25.log".to_string(),
            last_line: 1,
        };
        save_cursor_to(&recent_cursor, &cursor_path);

        let args = LogScanArgs {
            since: None,
            level_min: None,
            pattern: None,
            source: None,
            max_entries: 10,
        };

        let res = log_scan_internal(args, &logs_dir, Some(&cursor_path));

        assert!(!res.cursor_reset, "one rotation is not a stale cursor");
        assert!(res.cursor_reset_reason.is_none());
        assert_eq!(res.cursor.last_file, "xavier.2026-09-26.log");
        assert_eq!(
            res.entries.len(),
            2,
            "newest file plus the unconsumed tail of the rotated file"
        );
        assert!(res.entries[0]
            .message
            .contains("Active line from 2026-09-26"));
        assert!(res.entries[1]
            .message
            .contains("Unconsumed tail from 2026-09-25"));
        assert!(
            !res.entries[0]
                .message
                .contains("Consumed line from 2026-09-25"),
            "already consumed lines must not be re-reported"
        );

        let persisted = load_cursor_from(&cursor_path);
        assert_eq!(persisted.last_file, "xavier.2026-09-26.log");
        assert_eq!(persisted.last_line, 1);

        let _ = std::fs::remove_dir_all(&test_dir);
    }

    #[test]
    fn log_scan_reports_time_range_of_returned_entries() {
        let test_dir =
            std::env::temp_dir().join(format!("xavier_test_timerange_{}", uuid::Uuid::new_v4()));
        let logs_dir = test_dir.join("logs");
        let state_dir = test_dir.join("state");
        std::fs::create_dir_all(&logs_dir).unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();

        let log_file = logs_dir.join("xavier.2026-09-26.log");
        let sample_logs = r#"{"timestamp":"2026-09-26T08:00:00Z","level":"INFO","fields":{"message":"Node bootstrap"}}
{"timestamp":"2026-09-26T10:15:30Z","level":"WARN","fields":{"message":"Memory pressure notice"}}
{"timestamp":"2026-09-26T14:45:00Z","level":"ERROR","fields":{"message":"Peer connection dropped"}}
"#;
        std::fs::write(&log_file, sample_logs).unwrap();

        let cursor_path = state_dir.join("scan.cursor");

        let args = LogScanArgs {
            since: None,
            level_min: None,
            pattern: None,
            source: None,
            max_entries: 10,
        };

        let res = log_scan_internal(args, &logs_dir, Some(&cursor_path));

        assert_eq!(
            res.earliest_timestamp.as_deref(),
            Some("2026-09-26T08:00:00Z"),
            "earliest timestamp must match first event"
        );
        assert_eq!(
            res.latest_timestamp.as_deref(),
            Some("2026-09-26T14:45:00Z"),
            "latest timestamp must match last event"
        );

        let _ = std::fs::remove_dir_all(&test_dir);
    }

    #[test]
    fn log_scan_groups_repeated_identical_lines() {
        let test_dir =
            std::env::temp_dir().join(format!("xavier_test_groups_{}", uuid::Uuid::new_v4()));
        let logs_dir = test_dir.join("logs");
        let state_dir = test_dir.join("state");
        std::fs::create_dir_all(&logs_dir).unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();

        let log_file = logs_dir.join("xavier.2026-09-26.log");
        let sample_logs = r#"{"timestamp":"2026-09-26T09:00:00Z","level":"ERROR","fields":{"message":"file is not a database"}}
{"timestamp":"2026-09-26T09:01:00Z","level":"ERROR","fields":{"message":"file is not a database"}}
{"timestamp":"2026-09-26T09:02:00Z","level":"ERROR","fields":{"message":"file is not a database"}}
{"timestamp":"2026-09-26T09:03:00Z","level":"ERROR","fields":{"message":"file is not a database"}}
{"timestamp":"2026-09-26T09:04:00Z","level":"ERROR","fields":{"message":"file is not a database"}}
{"timestamp":"2026-09-26T09:05:00Z","level":"INFO","fields":{"message":"Service recovered"}}
"#;
        std::fs::write(&log_file, sample_logs).unwrap();

        let cursor_path = state_dir.join("scan.cursor");

        let args = LogScanArgs {
            since: None,
            level_min: None,
            pattern: None,
            source: None,
            max_entries: 2,
        };

        let res = log_scan_internal(args, &logs_dir, Some(&cursor_path));

        assert_eq!(
            res.entries.len(),
            2,
            "must collapse identical lines into distinct groups"
        );
        assert!(
            !res.truncated,
            "2 distinct groups fit within max_entries budget of 2"
        );

        let err_entry = res.entries.iter().find(|e| e.level == "ERROR").unwrap();
        assert_eq!(err_entry.count, 5, "count must reflect 5 occurrences");
        assert_eq!(
            err_entry.first_seen.as_deref(),
            Some("2026-09-26T09:00:00Z")
        );
        assert_eq!(err_entry.last_seen.as_deref(), Some("2026-09-26T09:04:00Z"));
        // A grouped entry's `timestamp` is defined as its latest occurrence.
        assert_eq!(
            Some(err_entry.timestamp.as_str()),
            err_entry.last_seen.as_deref()
        );

        let info_entry = res.entries.iter().find(|e| e.level == "INFO").unwrap();
        assert_eq!(info_entry.count, 1);
        assert_eq!(
            info_entry.first_seen.as_deref(),
            Some("2026-09-26T09:05:00Z")
        );
        assert_eq!(
            info_entry.last_seen.as_deref(),
            Some("2026-09-26T09:05:00Z")
        );

        assert_eq!(res.histogram.get("ERROR"), Some(&5));
        assert_eq!(res.histogram.get("INFO"), Some(&1));

        let _ = std::fs::remove_dir_all(&test_dir);
    }
}

// ═══════════════════════════════════════════════
// Fase P1: env_status
// ═══════════════════════════════════════════════

/// Input options for env_status MCP tool
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvStatusArgs {
    pub include_processes: Option<bool>,
    pub top_n: Option<usize>,
}

/// Response returned by env_status MCP tool
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvStatusResult {
    pub psi: HashMap<String, PsiSample>,
    pub swap: SwapInfo,
    pub load_avg: [f64; 3],
    pub top_processes: Vec<ProcInfo>,
    pub services: HashMap<String, String>,
    pub connectivity: HashMap<String, String>,
    pub alerts: Vec<Alert>,
    pub overall: String,
}

/// Scope result of querying systemctl for a service
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceScopeResult {
    Found(String),
    NotFound,
    Unavailable(String),
}

/// Parses the output of `systemctl is-active` for a given scope
pub fn parse_service_status_output(
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
    scope: &str,
) -> ServiceScopeResult {
    let stdout_trimmed = stdout.trim();
    let stderr_trimmed = stderr.trim();

    // Only the systemctl connect failure means "no bus in this scope"; a generic
    // errno string in stderr belongs to the unit, not to the manager.
    if stderr_trimmed.contains("Failed to connect to bus") {
        return ServiceScopeResult::Unavailable(format!("systemctl {scope} bus unavailable"));
    }

    // Exit code 4 means "unit not found" in systemd
    if exit_code == Some(4) || stdout_trimmed == "not-found" || stdout_trimmed == "unknown" {
        return ServiceScopeResult::NotFound;
    }

    if stdout_trimmed.is_empty() {
        if exit_code == Some(0) {
            ServiceScopeResult::Found(format!("active ({scope})"))
        } else {
            ServiceScopeResult::NotFound
        }
    } else {
        ServiceScopeResult::Found(format!("{stdout_trimmed} ({scope})"))
    }
}

/// Helper to query service status safely across Linux systemd, non-systemd WSL, macOS, and Windows.
///
/// On Linux with systemd, queries user scope (`systemctl --user`) first and falls back to
/// system scope (`systemctl --system`). When systemd is unavailable, probes the configured
/// local Xavier daemon endpoint (for `xavier.service`) or reports an actionable platform status.
pub fn check_service_status(service: &str) -> String {
    use crate::system::service::{
        check_service_status_with, detect_platform, resolve_daemon_addr, SystemCommandRunner,
    };
    let platform = detect_platform(std::env::var_os("XAVIER_SYSTEMCTL_CMD").is_some());
    let addr = resolve_daemon_addr();
    check_service_status_with(service, platform, &SystemCommandRunner, &addr, |a| {
        tcp_probe(a) == "established"
    })
}

/// Performs a synchronous TCP connection check with 2s timeout
pub fn tcp_probe(addr: &str) -> String {
    use std::net::{TcpStream, ToSocketAddrs};
    use std::time::Duration;

    // localhost resolves to ::1 before 127.0.0.1: try every resolved address, not only the first.
    let candidates: Vec<std::net::SocketAddr> = match addr.parse::<std::net::SocketAddr>() {
        Ok(sa) => vec![sa],
        Err(_) => addr
            .to_socket_addrs()
            .map(|ips| ips.collect())
            .unwrap_or_default(),
    };
    if candidates.is_empty() {
        return "failed: resolution failed".to_string();
    }

    let mut last_err = None;
    for sa in candidates {
        match TcpStream::connect_timeout(&sa, Duration::from_secs(2)) {
            Ok(_) => return "established".to_string(),
            Err(e) => last_err = Some(e),
        }
    }
    format!(
        "failed: {}",
        last_err.map(|e| e.to_string()).unwrap_or_default()
    )
}

/// Snapshot and status of node environment and dependencies
pub fn env_status(args: EnvStatusArgs) -> EnvStatusResult {
    let snapshot = collect_system_snapshot();

    // Query allowlisted service statuses
    let allowlist = [
        "xavier.service",
        "hermes.service",
        "peerjs.service",
        "openclaw.service",
    ];
    let mut services = HashMap::new();
    for svc in allowlist {
        services.insert(svc.to_string(), check_service_status(svc));
    }

    // Basic network connectivity probes (dns.google is reliable for general internet checks)
    let mut connectivity = HashMap::new();
    connectivity.insert("dns_google".to_string(), tcp_probe("8.8.8.8:53"));
    connectivity.insert(
        "telegram_api".to_string(),
        tcp_probe("api.telegram.org:443"),
    );

    let mut top_processes = snapshot.top_rss.clone();
    if let Some(top_n) = args.top_n {
        top_processes.truncate(top_n.min(20));
    }

    if args.include_processes == Some(false) {
        top_processes.clear();
    }

    EnvStatusResult {
        psi: snapshot.psi,
        swap: snapshot.swap,
        load_avg: snapshot.load_avg,
        top_processes,
        services,
        connectivity,
        alerts: snapshot.alerts,
        overall: snapshot.overall,
    }
}

#[cfg(test)]
mod env_status_tests {
    use super::*;

    #[test]
    fn test_env_status_snapshot() {
        let args = EnvStatusArgs {
            include_processes: Some(true),
            top_n: Some(5),
        };
        let res = env_status(args);
        assert!(!res.overall.is_empty());
        assert!(res.services.contains_key("xavier.service"));
        assert!(res.connectivity.contains_key("dns_google"));
        assert!(res.top_processes.len() <= 5);
    }

    #[test]
    fn test_check_service_status_fallback() {
        let status = check_service_status("nonexistent.service");
        // Should gracefully degrade and not panic
        assert!(!status.is_empty());
    }

    #[test]
    fn test_tcp_probe_reports_failure() {
        // A port that was just released on loopback refuses the connection;
        // an unroutable address may be answered by a local proxy or NAT.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let res = tcp_probe(&addr.to_string());
        assert!(res.contains("failed"));
    }

    #[test]
    fn tcp_probe_reaches_a_local_listener() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let res = tcp_probe(&format!("localhost:{port}"));
        assert_eq!(res, "established");
    }

    #[test]
    fn check_service_status_distinguishes_missing_unit_from_inactive() {
        // 1. Logic unit test with mock outputs
        let inactive = parse_service_status_output(Some(3), "inactive\n", "", "user");
        assert_eq!(
            inactive,
            ServiceScopeResult::Found("inactive (user)".to_string())
        );

        let missing = parse_service_status_output(Some(4), "inactive\n", "", "user");
        assert_eq!(missing, ServiceScopeResult::NotFound);

        let missing_explicit = parse_service_status_output(Some(4), "not-found\n", "", "user");
        assert_eq!(missing_explicit, ServiceScopeResult::NotFound);

        let active = parse_service_status_output(Some(0), "active\n", "", "user");
        assert_eq!(
            active,
            ServiceScopeResult::Found("active (user)".to_string())
        );

        // 2. Integration check with nonexistent service. The exact string depends
        // on the host (systemd versions report a missing unit as exit 3 + "inactive"
        // or as exit 4 + "not-found"), so only the invariant is asserted here: a
        // missing unit is never reported as a bare "inactive".
        let status = check_service_status("xavier-definitely-nonexistent-unit-xyz.service");
        assert!(!status.is_empty(), "status must never be empty");
        assert_ne!(
            status, "inactive",
            "missing unit must not be reported as plain 'inactive'"
        );
    }

    #[test]
    fn check_service_status_reports_platform_aware_fallback_when_systemctl_absent() {
        use crate::system::service::{
            check_service_status_with, CommandResult, CommandRunner, ServicePlatform,
        };
        struct MockRunner(Option<CommandResult>);
        impl CommandRunner for MockRunner {
            fn run(&self, _: &str, _: &[&str]) -> std::io::Result<CommandResult> {
                self.0
                    .clone()
                    .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "missing"))
            }
        }
        let check = |p, r: &MockRunner, ok| {
            check_service_status_with("xavier.service", p, r, "127.0.0.1:8006", |_| ok)
        };
        let ok = MockRunner(Some(CommandResult {
            exit_code: Some(0),
            stdout: "active\n".into(),
            stderr: String::new(),
        }));
        assert_eq!(
            check(ServicePlatform::LinuxSystemd, &ok, false),
            "active (user)"
        );
        let missing = MockRunner(None);
        for (p, lbl) in [
            (
                ServicePlatform::LinuxNonSystemd { wsl: true },
                "wsl (non-systemd)",
            ),
            (ServicePlatform::MacOs, "macos"),
            (ServicePlatform::Windows, "windows"),
        ] {
            let s = check(p, &missing, true);
            assert!(
                s.contains(lbl) && !s.contains("unknown (systemctl unavailable)"),
                "{s}"
            );
        }
        let degraded = check(ServicePlatform::LinuxSystemd, &missing, false);
        assert!(
            degraded.starts_with("inactive (")
                && !degraded.contains("unknown (systemctl unavailable)"),
            "{degraded}"
        );
    }
}

// ═══════════════════════════════════════════════
// Fase P2: ticket_create
// ═══════════════════════════════════════════════

/// Input options for ticket_create MCP tool
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TicketCreateArgs {
    pub title: String,
    pub body: String,
    pub labels: Option<Vec<String>>,
    pub severity: String, // "critical" | "warn"
    pub fingerprint: Option<String>,
    pub backend: Option<String>, // "github" | "maloca"
}

/// Response returned by ticket_create MCP tool
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TicketCreateResult {
    pub id: String,
    pub url: String,
    pub deduplicated: bool,
    pub backend: String,
    /// True when the requested backend failed and the ticket was stored elsewhere.
    #[serde(default)]
    pub fallback: bool,
}

/// Maximum title length of a ticket, in characters.
pub const TICKET_TITLE_MAX_CHARS: usize = 120;
/// Maximum body size of a ticket, in bytes.
pub const TICKET_BODY_MAX_BYTES: usize = 8 * 1024;
const TICKET_SEVERITIES: [&str; 2] = ["critical", "warn"];
const TICKET_BACKENDS: [&str; 2] = ["github", "maloca"];

/// Checks ticket arguments, naming the offending argument on failure.
pub fn validate_ticket_args(args: &TicketCreateArgs) -> Result<(), String> {
    if args.title.trim().is_empty() {
        return Err("Invalid argument 'title': must not be empty".into());
    }
    if args.title.chars().count() > TICKET_TITLE_MAX_CHARS {
        return Err(format!(
            "Invalid argument 'title': exceeds {TICKET_TITLE_MAX_CHARS} characters"
        ));
    }
    if args.body.len() > TICKET_BODY_MAX_BYTES {
        return Err(format!(
            "Invalid argument 'body': exceeds {TICKET_BODY_MAX_BYTES} bytes"
        ));
    }
    if !TICKET_SEVERITIES.contains(&args.severity.as_str()) {
        return Err("Invalid argument 'severity': expected one of critical, warn".into());
    }
    if let Some(backend) = &args.backend {
        if !TICKET_BACKENDS.contains(&backend.as_str()) {
            return Err("Invalid argument 'backend': expected one of github, maloca".into());
        }
    }
    Ok(())
}

/// Ticket sinks used by [`ticket_create`]; tests inject their own.
pub trait TicketBackends {
    /// Opens a GitHub issue and returns its URL.
    fn github(&self, args: &TicketCreateArgs) -> anyhow::Result<String>;
    /// Stores a Maloca support ticket and returns its id.
    fn maloca(&self, args: &TicketCreateArgs) -> String;
    /// Whether a ticket stored by `backend` is still open; `None` when unknown.
    fn is_open(&self, _backend: &str, _ticket_id: &str) -> Option<bool> {
        None
    }
}

/// A Maloca support ticket is open unless its status is terminal.
fn support_status_is_open(status: &str) -> bool {
    !matches!(status, "resolved" | "closed")
}

struct DefaultTicketBackends;

impl TicketBackends for DefaultTicketBackends {
    fn is_open(&self, backend: &str, ticket_id: &str) -> Option<bool> {
        if backend != "maloca" {
            return None;
        }
        crate::maloca::MalocaStore::open_default()
            .list_support()
            .iter()
            .find(|t| t.id == ticket_id)
            .map(|t| support_status_is_open(&t.status))
    }

    fn github(&self, args: &TicketCreateArgs) -> anyhow::Result<String> {
        use std::process::Command;
        let mut cmd = Command::new("gh");
        cmd.args(["issue", "create", "-t", &args.title, "-b", &args.body]);
        if let Some(lbls) = &args.labels {
            for l in lbls {
                cmd.args(["-l", l]);
            }
        }
        let output = cmd.output()?;
        if !output.status.success() {
            anyhow::bail!("gh issue create exited with {}", output.status);
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    fn maloca(&self, args: &TicketCreateArgs) -> String {
        let store = crate::maloca::MalocaStore::open_default();
        store
            .create_support(crate::maloca::types::CreateSupportBody {
                title: args.title.clone(),
                body: args.body.clone(),
                feature_id: None,
            })
            .id
    }
}

/// Created tickets tracker registry for deduplication and sliding rate limit
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CreatedTicketsRegistry {
    pub fingerprints: HashMap<String, String>, // fingerprint -> ticket_id
    #[serde(default)]
    pub backends: HashMap<String, String>, // fingerprint -> backend that stored it
    #[serde(default)]
    pub creation_timestamps: Vec<u64>, // timestamp of ticket creations (seconds since epoch)
}

/// Loads the tickets registry from `<data dir>/state/tickets.json`.
/// Path of the tickets registry. Unit tests use a per-process temp file so they
/// never overwrite the user's real registry.
fn tickets_registry_path() -> Option<std::path::PathBuf> {
    if cfg!(test) {
        Some(std::env::temp_dir().join(format!(
            "xavier-test-state-{}/tickets.json",
            std::process::id()
        )))
    } else {
        Some(state_file("tickets.json"))
    }
}

pub fn load_tickets_registry() -> CreatedTicketsRegistry {
    load_tickets_registry_from(tickets_registry_path().as_deref())
}

fn load_tickets_registry_from(path: Option<&std::path::Path>) -> CreatedTicketsRegistry {
    if let Some(p) = path {
        if let Ok(content) = std::fs::read_to_string(p) {
            if let Ok(registry) = serde_json::from_str(&content) {
                return registry;
            }
        }
    }
    CreatedTicketsRegistry::default()
}

/// Saves the tickets registry to `<data dir>/state/tickets.json`.
pub fn save_tickets_registry(reg: &CreatedTicketsRegistry) {
    save_tickets_registry_to(reg, tickets_registry_path().as_deref())
}

fn save_tickets_registry_to(reg: &CreatedTicketsRegistry, path: Option<&std::path::Path>) {
    if let Some(p) = path {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(content) = serde_json::to_string_pretty(reg) {
            let _ = std::fs::write(p, content);
        }
    }
}

/// Create GitHub issue or Maloca backlog entry, preventing duplicates via fingerprint
pub fn ticket_create(args: TicketCreateArgs) -> anyhow::Result<TicketCreateResult> {
    ticket_create_with(
        args,
        tickets_registry_path().as_deref(),
        &DefaultTicketBackends,
    )
}

/// [`ticket_create`] over an explicit registry path and backend set.
pub fn ticket_create_with(
    args: TicketCreateArgs,
    registry_path: Option<&std::path::Path>,
    backends: &dyn TicketBackends,
) -> anyhow::Result<TicketCreateResult> {
    validate_ticket_args(&args).map_err(anyhow::Error::msg)?;

    let computed_fingerprint = args.fingerprint.clone().unwrap_or_else(|| {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(args.title.trim().as_bytes());
        hasher.update(args.severity.trim().as_bytes());
        crate::crypto::hex_encode(hasher.finalize())
    });

    let mut reg = load_tickets_registry_from(registry_path);
    let now = jiff::Timestamp::now().as_second() as u64;

    // Prune timestamps older than 1 hour (3600s) for rate limit check
    reg.creation_timestamps
        .retain(|&ts| now.saturating_sub(ts) < 3600);

    // 1. Deduplication Check: holds only while the earlier ticket is open.
    if let Some(id) = reg.fingerprints.get(&computed_fingerprint).cloned() {
        // Entries recorded before backends were tracked report "unknown".
        let backend = reg
            .backends
            .get(&computed_fingerprint)
            .cloned()
            .unwrap_or_else(|| "unknown".to_string());
        // Unknown status counts as open: the conservative choice.
        if backends.is_open(&backend, &id) != Some(false) {
            return Ok(TicketCreateResult {
                id,
                url: "".into(),
                deduplicated: true,
                backend,
                fallback: false,
            });
        }
    }

    // 2. Anti-Loop Rate Limit Check (max 3 tickets per hour)
    if reg.creation_timestamps.len() >= 3 {
        anyhow::bail!("Rate limit exceeded: maximum 3 tickets per hour allowed");
    }

    // 3. Create Ticket using specified/detected backend
    let mut backend_used = args.backend.clone().unwrap_or_else(|| "maloca".to_string());
    let mut fallback = false;
    let mut url = "".to_string();

    let ticket_id = if backend_used == "github" {
        match backends.github(&args) {
            Ok(issue_url) => {
                let id = issue_url
                    .split('/')
                    .next_back()
                    .unwrap_or("issue")
                    .to_string();
                url = issue_url;
                id
            }
            Err(e) => {
                // Fallback to maloca if gh command fails or is missing
                tracing::warn!("ticket_create: github backend failed, using maloca: {e}");
                backend_used = "maloca".to_string();
                fallback = true;
                backends.maloca(&args)
            }
        }
    } else {
        // Drop a support ticket into Maloca
        backends.maloca(&args)
    };

    // Record and Save tracking state
    reg.fingerprints
        .insert(computed_fingerprint.clone(), ticket_id.clone());
    reg.backends
        .insert(computed_fingerprint, backend_used.clone());
    reg.creation_timestamps.push(now);
    save_tickets_registry_to(&reg, registry_path);

    Ok(TicketCreateResult {
        id: ticket_id,
        url,
        deduplicated: false,
        backend: backend_used,
        fallback,
    })
}

#[cfg(test)]
mod ticket_create_tests {
    use super::*;

    #[test]
    fn test_ticket_deduplication_and_rate_limiting() {
        // Tickets go to a fake backend and a tempdir registry: never the real
        // Maloca store or ~/.xavier/state.
        let dir = tempfile::tempdir().unwrap();
        let reg = dir.path().join("tickets.json");
        let fake = FakeBackends::new(true);

        let args1 = TicketCreateArgs {
            title: "Test incident issue".into(),
            body: "Swap thrashing detected".into(),
            labels: None,
            severity: "critical".into(),
            fingerprint: None,
            backend: Some("maloca".into()),
        };

        // First creation succeeds
        let res1 = ticket_create_with(args1.clone(), Some(&reg), &fake).unwrap();
        assert!(!res1.deduplicated);

        // Second creation of duplicate triggers deduplication
        let res2 = ticket_create_with(args1.clone(), Some(&reg), &fake).unwrap();
        assert!(res2.deduplicated);
        assert_eq!(res1.id, res2.id);

        // Create 2 more different tickets to hit rate-limit
        let args2 = TicketCreateArgs {
            title: "Test incident issue 2".into(),
            body: "Swap thrashing detected".into(),
            labels: None,
            severity: "critical".into(),
            fingerprint: None,
            backend: Some("maloca".into()),
        };
        let _ = ticket_create_with(args2, Some(&reg), &fake).unwrap();

        let args3 = TicketCreateArgs {
            title: "Test incident issue 3".into(),
            body: "Swap thrashing detected".into(),
            labels: None,
            severity: "critical".into(),
            fingerprint: None,
            backend: Some("maloca".into()),
        };
        let _ = ticket_create_with(args3, Some(&reg), &fake).unwrap();

        // 4th distinct creation should fail with rate-limit
        let args4 = TicketCreateArgs {
            title: "Test incident issue 4".into(),
            body: "Swap thrashing detected".into(),
            labels: None,
            severity: "critical".into(),
            fingerprint: None,
            backend: Some("maloca".into()),
        };
        let res4 = ticket_create_with(args4, Some(&reg), &fake);
        assert!(res4.is_err());
        assert!(res4
            .unwrap_err()
            .to_string()
            .contains("Rate limit exceeded"));

        // Only the three accepted creations reached the backend.
        assert_eq!(fake.maloca_calls.get(), 3);
        assert_eq!(fake.github_calls.get(), 0);
    }

    /// Records calls instead of reaching GitHub or the real Maloca store.
    struct FakeBackends {
        github_ok: bool,
        /// Status reported by `is_open`; `None` models an unknown status.
        open: std::cell::Cell<Option<bool>>,
        github_calls: std::cell::Cell<usize>,
        maloca_calls: std::cell::Cell<usize>,
    }

    impl FakeBackends {
        fn new(github_ok: bool) -> Self {
            Self {
                github_ok,
                open: std::cell::Cell::new(None),
                github_calls: std::cell::Cell::new(0),
                maloca_calls: std::cell::Cell::new(0),
            }
        }

        fn set_open(&self, open: Option<bool>) {
            self.open.set(open);
        }
    }

    impl TicketBackends for FakeBackends {
        fn github(&self, _args: &TicketCreateArgs) -> anyhow::Result<String> {
            self.github_calls.set(self.github_calls.get() + 1);
            if self.github_ok {
                Ok("https://example.invalid/issues/42".to_string())
            } else {
                anyhow::bail!("github unavailable")
            }
        }

        fn maloca(&self, _args: &TicketCreateArgs) -> String {
            self.maloca_calls.set(self.maloca_calls.get() + 1);
            format!("sup-fake-{}", self.maloca_calls.get())
        }

        fn is_open(&self, _backend: &str, _ticket_id: &str) -> Option<bool> {
            self.open.get()
        }
    }

    fn args(title: &str, backend: Option<&str>) -> TicketCreateArgs {
        TicketCreateArgs {
            title: title.into(),
            body: "evidence".into(),
            labels: None,
            severity: "warn".into(),
            fingerprint: None,
            backend: backend.map(str::to_string),
        }
    }

    #[test]
    fn ticket_dedupe_reports_original_backend() {
        let dir = tempfile::tempdir().unwrap();
        let reg = dir.path().join("tickets.json");
        let fake = FakeBackends::new(true);

        let first = ticket_create_with(args("dup", Some("github")), Some(&reg), &fake).unwrap();
        assert!(!first.deduplicated);
        assert_eq!(first.backend, "github");
        assert_eq!(first.id, "42");

        // Same fingerprint, no backend requested: the original backend is reported.
        let again = ticket_create_with(args("dup", None), Some(&reg), &fake).unwrap();
        assert!(again.deduplicated);
        assert_eq!(again.id, "42");
        assert_eq!(again.backend, "github");
        assert!(!again.fallback);
        assert_eq!(fake.github_calls.get(), 1);

        // A different requested backend does not change the stored one.
        let other = ticket_create_with(args("dup", Some("maloca")), Some(&reg), &fake).unwrap();
        assert!(other.deduplicated);
        assert_eq!(other.backend, "github");
        assert_eq!(fake.maloca_calls.get(), 0);
    }

    #[test]
    fn ticket_github_fallback_reports_maloca() {
        let dir = tempfile::tempdir().unwrap();
        let reg = dir.path().join("tickets.json");
        let fake = FakeBackends::new(false);

        let res = ticket_create_with(args("fb", Some("github")), Some(&reg), &fake).unwrap();
        assert_eq!(fake.github_calls.get(), 1);
        assert_eq!(fake.maloca_calls.get(), 1);
        assert_eq!(res.backend, "maloca");
        assert!(res.fallback);
        assert_eq!(res.id, "sup-fake-1");
        assert!(res.url.is_empty());

        let again = ticket_create_with(args("fb", Some("github")), Some(&reg), &fake).unwrap();
        assert!(again.deduplicated);
        assert_eq!(again.backend, "maloca");
    }

    #[test]
    fn ticket_open_fingerprint_dedupes() {
        let dir = tempfile::tempdir().unwrap();
        let reg = dir.path().join("tickets.json");
        let fake = FakeBackends::new(true);
        let req = || args("open-incident", Some("maloca"));

        let first = ticket_create_with(req(), Some(&reg), &fake).unwrap();
        assert!(!first.deduplicated);

        fake.set_open(Some(true));
        let again = ticket_create_with(req(), Some(&reg), &fake).unwrap();
        assert!(again.deduplicated);
        assert_eq!(again.id, first.id);
        assert_eq!(fake.maloca_calls.get(), 1);
    }

    #[test]
    fn ticket_closed_fingerprint_creates_new_ticket() {
        let dir = tempfile::tempdir().unwrap();
        let reg = dir.path().join("tickets.json");
        let fake = FakeBackends::new(true);
        let req = || args("recurring-incident", Some("maloca"));

        let first = ticket_create_with(req(), Some(&reg), &fake).unwrap();
        assert_eq!(first.id, "sup-fake-1");

        // The earlier ticket is closed: the recurrence gets a fresh ticket.
        fake.set_open(Some(false));
        let second = ticket_create_with(req(), Some(&reg), &fake).unwrap();
        assert!(!second.deduplicated);
        assert_eq!(second.id, "sup-fake-2");
        assert_eq!(fake.maloca_calls.get(), 2);

        // The registry now tracks the new ticket, not the closed one.
        let stored = load_tickets_registry_from(Some(&reg));
        let ids: Vec<String> = stored.fingerprints.values().cloned().collect();
        assert_eq!(ids, vec!["sup-fake-2".to_string()]);

        fake.set_open(Some(true));
        let third = ticket_create_with(req(), Some(&reg), &fake).unwrap();
        assert!(third.deduplicated);
        assert_eq!(third.id, "sup-fake-2");
        assert_eq!(fake.maloca_calls.get(), 2);
    }

    #[test]
    fn ticket_unknown_status_dedupes() {
        let dir = tempfile::tempdir().unwrap();
        let reg = dir.path().join("tickets.json");
        let fake = FakeBackends::new(true);
        let req = || args("unknown-status", Some("maloca"));

        ticket_create_with(req(), Some(&reg), &fake).unwrap();
        // `is_open` returns None (the trait default): the conservative choice dedupes.
        let again = ticket_create_with(req(), Some(&reg), &fake).unwrap();
        assert!(again.deduplicated);
        assert_eq!(fake.maloca_calls.get(), 1);
    }

    #[test]
    fn ticket_closed_recurrence_still_rate_limited() {
        let dir = tempfile::tempdir().unwrap();
        let reg = dir.path().join("tickets.json");
        let fake = FakeBackends::new(true);

        for title in ["rl-1", "rl-2", "rl-3"] {
            ticket_create_with(args(title, Some("maloca")), Some(&reg), &fake).unwrap();
        }

        fake.set_open(Some(false));
        let err = ticket_create_with(args("rl-1", Some("maloca")), Some(&reg), &fake).unwrap_err();
        assert!(err.to_string().contains("Rate limit exceeded"));
        assert_eq!(fake.maloca_calls.get(), 3);
    }

    #[test]
    fn support_status_open_unless_terminal() {
        assert!(support_status_is_open("open"));
        assert!(support_status_is_open("in_progress"));
        assert!(!support_status_is_open("resolved"));
        assert!(!support_status_is_open("closed"));
    }

    #[test]
    fn ticket_create_validation_rejects_bad_fields() {
        let dir = tempfile::tempdir().unwrap();
        let reg = dir.path().join("tickets.json");
        let fake = FakeBackends::new(true);
        let cases: Vec<(TicketCreateArgs, &str)> = vec![
            (args("   ", None), "'title'"),
            (
                args(&"t".repeat(TICKET_TITLE_MAX_CHARS + 1), None),
                "'title'",
            ),
            (
                TicketCreateArgs {
                    body: "b".repeat(TICKET_BODY_MAX_BYTES + 1),
                    ..args("ok", None)
                },
                "'body'",
            ),
            (
                TicketCreateArgs {
                    severity: "info".into(),
                    ..args("ok", None)
                },
                "'severity'",
            ),
            (args("ok", Some("jira")), "'backend'"),
        ];
        for (bad, needle) in cases {
            let err = ticket_create_with(bad, Some(&reg), &fake).unwrap_err();
            assert!(err.to_string().contains(needle), "{err}");
        }
        assert!(!reg.exists());
        assert_eq!(fake.github_calls.get() + fake.maloca_calls.get(), 0);

        // Limits are inclusive.
        let edge = TicketCreateArgs {
            body: "b".repeat(TICKET_BODY_MAX_BYTES),
            ..args(&"t".repeat(TICKET_TITLE_MAX_CHARS), None)
        };
        assert!(validate_ticket_args(&edge).is_ok());
    }
}
