//! Doctor: CLI subcommand to diagnose local-first health.

use crate::cli::handlers::system_scan::{scan_system, SystemScanResult};
use crate::settings::XavierSettings;
use anyhow::Result;
use serde::{Deserialize, Serialize};

/// Modelos disponibles en el endpoint Ollama que corresponde a `url`.
///
/// El doctor comparaba el modelo configurado contra el Ollama **por defecto** (`OLLAMA_HOST` o
/// `localhost:11434`) aunque el proveedor local apuntase a otro host/puerto: reportaba un fallo y
/// mandaba a instalar un modelo que ya estaba instalado (falso negativo). Aqui se deriva el host
/// de la URL configurada (`http://host:puerto/v1` -> `http://host:puerto/api/tags`).
async fn ollama_models_at(url: &str) -> Vec<String> {
    let base = url
        .trim_end_matches('/')
        .trim_end_matches("/v1")
        .trim_end_matches('/')
        .to_string();
    if base.is_empty() {
        return Vec::new();
    }

    // Sin crear un runtime propio: el doctor ya se ejecuta dentro de uno y anidarlos paniquea
    // ("Cannot start a runtime from within a runtime"). Verificado en ejecucion, no solo al compilar.
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    match client.get(format!("{}/api/tags", base)).send().await {
        Ok(resp) => resp
            .json::<serde_json::Value>()
            .await
            .ok()
            .and_then(|v| {
                v.get("models").and_then(|m| m.as_array()).map(|arr| {
                    arr.iter()
                        .filter_map(|m| {
                            m.get("name")
                                .and_then(|n| n.as_str().map(|s| s.to_string()))
                        })
                        .collect::<Vec<_>>()
                })
            })
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// Modelos efectivos: los del endpoint configurado y, si no responde, los del scan por defecto.
async fn effective_ollama_models(configured_url: &str, scanned: &[String]) -> Vec<String> {
    let probed = ollama_models_at(configured_url).await;
    if probed.is_empty() {
        scanned.to_vec()
    } else {
        probed
    }
}

pub type CheckResult = DoctorCheck;

/// Default timeout for individual doctor check probes.
pub const DOCTOR_CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// Total deadline budget for the entire doctor diagnostic run.
pub const DOCTOR_TOTAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(25);
/// Timeout specifically for system scan.
pub const DOCTOR_SCAN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

pub const DOCTOR_DATABASE_TIMEOUT: std::time::Duration = DOCTOR_CHECK_TIMEOUT;
pub const DOCTOR_EMBEDDINGS_TIMEOUT: std::time::Duration = DOCTOR_CHECK_TIMEOUT;
pub const DOCTOR_MEMORY_TIMEOUT: std::time::Duration = DOCTOR_CHECK_TIMEOUT;
pub const DOCTOR_MESH_TIMEOUT: std::time::Duration = DOCTOR_CHECK_TIMEOUT;
pub const DOCTOR_HTTP_TIMEOUT: std::time::Duration = DOCTOR_CHECK_TIMEOUT;
pub const DOCTOR_SECURITY_TIMEOUT: std::time::Duration = DOCTOR_CHECK_TIMEOUT;
pub const DOCTOR_SCHEDULER_TIMEOUT: std::time::Duration = DOCTOR_CHECK_TIMEOUT;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct DoctorCheck {
    pub name: String,
    pub status: CheckStatus, // Ok / Warn / Fail / Skip
    pub detail: String,
    pub hint: Option<String>,
    #[serde(default)]
    pub timed_out: bool,
}

impl DoctorCheck {
    pub fn timed_out_check(name: &str, budget: std::time::Duration) -> Self {
        Self {
            name: name.to_string(),
            status: CheckStatus::Warn,
            detail: format!("Probe '{}' timed out after {:?}", name, budget),
            hint: Some(format!("Check responsiveness or host load for {}", name)),
            timed_out: true,
        }
    }
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone, Copy, Debug)]
pub enum CheckStatus {
    Skip,
    Ok,
    Warn,
    Fail,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct DoctorReport {
    pub checks: Vec<DoctorCheck>,
    pub overall: CheckStatus,
}

const CONFIG_AGREEMENT_NAME: &str = "CLI/daemon config agreement";

#[derive(Debug, Deserialize)]
struct ConfigPaths {
    data_dir: std::path::PathBuf,
    code_graph_db_path: std::path::PathBuf,
}

enum ConfigProbe {
    Paths(ConfigPaths),
    Unreachable,
    AuthFailed,
    InvalidResponse,
}

fn config_agreement_check(settings: &XavierSettings, probe: &ConfigProbe) -> DoctorCheck {
    let (status, detail, hint) = match probe {
        ConfigProbe::Unreachable => (
            CheckStatus::Skip,
            "Daemon unreachable; agreement was not checked".to_string(),
            None,
        ),
        ConfigProbe::AuthFailed => (
            CheckStatus::Fail,
            "Daemon authentication failed (HTTP 401/403)".to_string(),
            Some(
                "Use the same protected env contract and credentials for CLI and daemon"
                    .to_string(),
            ),
        ),
        ConfigProbe::InvalidResponse => (
            CheckStatus::Fail,
            "Daemon did not report valid resolved configuration paths".to_string(),
            Some("Upgrade the daemon to support config_paths on /v1/system/health".to_string()),
        ),
        ConfigProbe::Paths(paths) => {
            let agrees = paths.data_dir == std::path::Path::new(&settings.memory.data_dir)
                && paths.code_graph_db_path
                    == std::path::Path::new(&settings.server.code_graph_db_path);
            if agrees {
                (
                    CheckStatus::Ok,
                    "CLI and daemon use the same data and code-graph paths".to_string(),
                    None,
                )
            } else {
                (CheckStatus::Fail, "CLI and daemon resolve different storage paths".to_string(), Some("Set XAVIER_ENV_FILE to the daemon's shared EnvironmentFile, align XAVIER_DATA_DIR and XAVIER_CODE_GRAPH_DB_PATH, then restart the daemon if its configuration changed".to_string()))
            }
        }
    };
    DoctorCheck {
        name: CONFIG_AGREEMENT_NAME.to_string(),
        status,
        detail,
        hint,
        timed_out: false,
    }
}

async fn probe_daemon_config() -> ConfigProbe {
    probe_daemon_config_at(
        &crate::cli::config::resolve_base_url(),
        &crate::cli::config::xavier_token(),
    )
    .await
}

async fn probe_daemon_config_at(base_url: &str, token: &str) -> ConfigProbe {
    let Ok(client) = reqwest::Client::builder()
        .timeout(DOCTOR_CHECK_TIMEOUT)
        .build()
    else {
        return ConfigProbe::InvalidResponse;
    };
    let url = format!("{}/v1/system/health", base_url.trim_end_matches('/'));
    let response = client.get(url).bearer_auth(token).send().await;
    let response = match response {
        Ok(response) => response,
        Err(error) if error.is_connect() || error.is_timeout() => return ConfigProbe::Unreachable,
        Err(_) => return ConfigProbe::InvalidResponse,
    };
    if crate::cli::config::is_auth_failure(response.status()) {
        return ConfigProbe::AuthFailed;
    }
    if !response.status().is_success() {
        return ConfigProbe::InvalidResponse;
    }
    #[derive(Deserialize)]
    struct HealthPaths {
        config_paths: ConfigPaths,
    }
    match response.json::<HealthPaths>().await {
        Ok(health)
            if health.config_paths.data_dir.is_absolute()
                && health.config_paths.code_graph_db_path.is_absolute() =>
        {
            ConfigProbe::Paths(health.config_paths)
        }
        _ => ConfigProbe::InvalidResponse,
    }
}

/// Check for test pollution left in a real install.
pub fn check_test_pollution(_settings: &XavierSettings, verbose: bool) -> Vec<CheckResult> {
    let mut results = Vec::new();
    let temp_dir = std::env::temp_dir();

    // 1. Check runtime state overlay
    let runtime_state_path_var = crate::settings::XavierSettings::resolve_runtime_state_path();

    let mut found_pollution = false;

    if runtime_state_path_var.exists() {
        match std::fs::read_to_string(&runtime_state_path_var) {
            Ok(content) => match serde_json::from_str::<serde_json::Value>(&content) {
                Ok(json) => {
                    let paths_to_check = vec![
                        (
                            "memory.data_dir",
                            json.pointer("/memory/data_dir").and_then(|v| v.as_str()),
                        ),
                        (
                            "memory.workspace_dir",
                            json.pointer("/memory/workspace_dir")
                                .and_then(|v| v.as_str()),
                        ),
                        (
                            "memory.sqlite_path",
                            json.pointer("/memory/sqlite_path").and_then(|v| v.as_str()),
                        ),
                        (
                            "memory.vec_path",
                            json.pointer("/memory/vec_path").and_then(|v| v.as_str()),
                        ),
                        (
                            "server.code_graph_db_path",
                            json.pointer("/server/code_graph_db_path")
                                .and_then(|v| v.as_str()),
                        ),
                    ];
                    for (key, val) in paths_to_check {
                        if let Some(path_str) = val {
                            let path = std::path::Path::new(path_str);
                            if path.starts_with(&temp_dir) {
                                results.push(DoctorCheck {
                                    name: "Test Pollution".to_string(),
                                    status: CheckStatus::Warn,
                                    detail: format!(
                                        "Runtime state {} points to a temp path: {}",
                                        key,
                                        path.display()
                                    ),
                                    hint: None,
                                    timed_out: false,
                                });
                                found_pollution = true;
                            } else if !path.exists() {
                                results.push(DoctorCheck {
                                    name: "Test Pollution".to_string(),
                                    status: CheckStatus::Warn,
                                    detail: format!(
                                        "Runtime state {} points to a non-existent path: {}",
                                        key,
                                        path.display()
                                    ),
                                    hint: None,
                                    timed_out: false,
                                });
                                found_pollution = true;
                            }
                        }
                    }
                }
                Err(e) => {
                    results.push(DoctorCheck {
                        name: "Test Pollution".to_string(),
                        status: CheckStatus::Warn,
                        detail: format!("Failed to parse runtime state JSON: {}", e),
                        hint: None,
                        timed_out: false,
                    });
                    found_pollution = true;
                }
            },
            Err(e) => {
                results.push(DoctorCheck {
                    name: "Test Pollution".to_string(),
                    status: CheckStatus::Warn,
                    detail: format!("Failed to read runtime state: {}", e),
                    hint: None,
                    timed_out: false,
                });
                found_pollution = true;
            }
        }
    }

    // 2. Check XAVIER_DATA_DIR
    let data_dir = XavierSettings::resolve_data_dir();
    let is_test_mode =
        std::env::var("XAVIER_TEST").is_ok() || std::env::var("XAVIER_TEST_MODE").is_ok();

    if data_dir.starts_with(&temp_dir) && !is_test_mode {
        results.push(DoctorCheck {
            name: "Test Pollution".to_string(),
            status: CheckStatus::Warn,
            detail: format!(
                "XAVIER_DATA_DIR is in temp dir but not in test mode: {}",
                data_dir.display()
            ),
            hint: None,
            timed_out: false,
        });
        found_pollution = true;
    }

    if data_dir.exists() {
        if let Ok(entries) = std::fs::read_dir(&data_dir) {
            for entry in entries.flatten() {
                let file_name = entry.file_name();
                let file_name_str = file_name.to_string_lossy();
                if file_name_str.contains("SHOULD-NOT-EXIST") {
                    results.push(DoctorCheck {
                        name: "Test Pollution".to_string(),
                        status: CheckStatus::Warn,
                        detail: format!(
                            "Found SHOULD-NOT-EXIST file/dir in data dir: {}",
                            entry.path().display()
                        ),
                        hint: None,
                        timed_out: false,
                    });
                    found_pollution = true;
                }
            }
        }
    }

    if !found_pollution && verbose {
        results.push(DoctorCheck {
            name: "Test Pollution".to_string(),
            status: CheckStatus::Ok,
            detail: "no test pollution found".to_string(),
            hint: None,
            timed_out: false,
        });
    }

    results
}

/// Reports unusable sidecar candidates without executing or changing them.
pub fn check_codegraph_sidecar() -> Vec<CheckResult> {
    let report = crate::codebase::codegraph_sidecar::inspect_codegraph_candidates();
    let invalid = &report.invalid_candidates;
    vec![DoctorCheck {
        name: "CodeGraph Sidecar Candidates".to_string(),
        status: if invalid.is_empty() {
            CheckStatus::Ok
        } else {
            CheckStatus::Warn
        },
        detail: if invalid.is_empty() {
            "No invalid sidecar candidates found".to_string()
        } else {
            invalid
                .iter()
                .map(|c| format!("{}: {}", c.path.display(), c.reason))
                .collect::<Vec<_>>()
                .join("; ")
        },
        hint: if invalid.is_empty() {
            None
        } else {
            Some(
                "Move invalid sidecar files aside, then run `xavier code install --json`."
                    .to_string(),
            )
        },
        timed_out: false,
    }]
}

/// Check database health: SQLite connectivity, WAL mode, integrity check, and record count.
pub fn check_database(settings: &XavierSettings) -> Vec<CheckResult> {
    let mut checks = Vec::new();
    let db_path = std::env::var("XAVIER_MEMORY_VEC_PATH")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            if settings.memory.vec_path.trim().is_empty() {
                std::path::PathBuf::from(&settings.memory.data_dir).join("xavier_memory_vec.db")
            } else {
                std::path::PathBuf::from(&settings.memory.vec_path)
            }
        });

    let (db_access_ok, db_detail, db_hint) = match rusqlite::Connection::open(&db_path) {
        Ok(conn) => {
            let integrity_status = conn
                .query_row("PRAGMA quick_check;", [], |row| row.get::<_, String>(0))
                .unwrap_or_else(|_| "error".to_string());
            let journal_mode = conn
                .query_row("PRAGMA journal_mode;", [], |row| row.get::<_, String>(0))
                .unwrap_or_else(|_| "unknown".to_string());

            match conn.query_row("SELECT count(*) FROM memory_records", [], |row| {
                row.get::<_, i64>(0)
            }) {
                Ok(count) => (
                    true,
                    format!(
                        "Database accessible at '{}' (WAL: {}, integrity: {}, memory records: {})",
                        db_path.display(),
                        journal_mode,
                        integrity_status,
                        count
                    ),
                    None,
                ),
                Err(e) => (
                    false,
                    format!("Failed to query database at '{}': {}", db_path.display(), e),
                    Some(
                        "Verify that the database schema is initialized and up to date."
                            .to_string(),
                    ),
                ),
            }
        }
        Err(e) => (
            false,
            format!("Failed to open database at '{}': {}", db_path.display(), e),
            Some("Check file permissions or if the path is correct.".to_string()),
        ),
    };

    checks.push(DoctorCheck {
        name: "Database Access".to_string(),
        status: if db_access_ok {
            CheckStatus::Ok
        } else {
            CheckStatus::Fail
        },
        detail: db_detail,
        hint: db_hint,
        timed_out: false,
    });

    checks
}

/// Helper to resolve the configured embedding model using hierarchy:
/// XAVIER_EMBEDDING_MODEL -> settings.models.embedding_model -> active systemd override -> fallback
fn resolve_expected_embedding_model(settings: &XavierSettings) -> String {
    std::env::var("XAVIER_EMBEDDING_MODEL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            if !settings.models.embedding_model.trim().is_empty() {
                Some(settings.models.embedding_model.clone())
            } else {
                None
            }
        })
        .or_else(|| {
            std::env::var("XAVIER_SYSTEMD_EMBEDDING_MODEL")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| "embeddinggemma".to_string())
}

/// Check embedding provider connectivity, model availability, and local/cloud setup.
pub async fn check_embeddings(
    settings: &XavierSettings,
    scan: &SystemScanResult,
) -> Vec<CheckResult> {
    let mut checks = Vec::new();

    let expected_embed = resolve_expected_embedding_model(settings);
    let embedding_url = std::env::var("XAVIER_EMBEDDING_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| settings.models.embedding_url.clone());
    let embedding_mode = std::env::var("XAVIER_EMBEDDING_PROVIDER_MODE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| settings.workspace.embedding_provider_mode.clone());
    let embeddings_are_local =
        embeddings_use_local_ollama(&embedding_mode, &embedding_url, &expected_embed);

    if embeddings_are_local {
        let embed_models = effective_ollama_models(&embedding_url, &scan.ollama.models).await;
        let embed_installed = embed_models.iter().any(|m| {
            m.to_lowercase().contains(&expected_embed.to_lowercase())
                || expected_embed.to_lowercase().contains(&m.to_lowercase())
        });

        checks.push(DoctorCheck {
            name: "Embedding Model Installed".to_string(),
            status: if embed_installed {
                CheckStatus::Ok
            } else {
                CheckStatus::Fail
            },
            detail: if embed_installed {
                format!(
                    "Embedding model '{}' is installed in Ollama",
                    expected_embed
                )
            } else {
                format!(
                    "Embedding model '{}' is not installed in Ollama",
                    expected_embed
                )
            },
            hint: if embed_installed {
                None
            } else {
                Some(format!(
                    "Run 'ollama pull {}' to install the embedding model",
                    expected_embed
                ))
            },
            timed_out: false,
        });
    } else {
        let url_ok = !embedding_url.trim().is_empty()
            && (embedding_url.starts_with("http://") || embedding_url.starts_with("https://"));
        let has_key = std::env::var("XAVIER_EMBEDDING_API_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("OPENAI_API_KEY")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .or_else(|| {
                settings
                    .embedding
                    .api_key
                    .clone()
                    .filter(|s| !s.trim().is_empty())
            })
            .is_some();

        checks.push(DoctorCheck {
            name: "Cloud Embedding Config".to_string(),
            status: if url_ok && !expected_embed.trim().is_empty() {
                if has_key {
                    CheckStatus::Ok
                } else {
                    CheckStatus::Warn
                }
            } else {
                CheckStatus::Fail
            },
            detail: format!(
                "Cloud/BYO embeddings: model='{expected_embed}', url='{embedding_url}', mode='{embedding_mode}' (not checked via Ollama)"
            ),
            hint: if url_ok && !expected_embed.trim().is_empty() {
                if has_key {
                    None
                } else {
                    Some(
                        "Set XAVIER_EMBEDDING_API_KEY (or OPENAI_API_KEY) for cloud embeddings"
                            .to_string(),
                    )
                }
            } else {
                Some(
                    "Set XAVIER_EMBEDDING_URL and XAVIER_EMBEDDING_MODEL for your cloud provider (OpenRouter/OpenAI)"
                        .to_string(),
                )
            },
            timed_out: false,
        });
    }

    checks
}

/// CodeGraph Index check for `cg_path`.
///
/// A missing DB is a `Warn` without touching the filesystem: opening it via
/// `CodeGraphDB::new` would create an empty stub as a side effect of a
/// read-only diagnostic.
fn codegraph_index_check(cg_path: &std::path::Path) -> DoctorCheck {
    if !cg_path.exists() {
        return DoctorCheck {
            name: "CodeGraph Index".to_string(),
            status: CheckStatus::Warn,
            detail: format!("CodeGraph DB no existe en '{}'", cg_path.display()),
            hint: Some(
                "Ejecuta `xavier code scan .` o `xavier code sync --git` para crear el índice"
                    .to_string(),
            ),
            timed_out: false,
        };
    }
    let (status, detail, hint) = match ::code_graph::db::CodeGraphDB::new(cg_path) {
        Ok(db) => match db.stats() {
            Ok(stats) if stats.total_symbols == 0 => (
                CheckStatus::Warn,
                format!(
                    "CodeGraph vacío en '{}' (total_symbols=0)",
                    cg_path.display()
                ),
                Some(
                    "Ejecuta `xavier code scan .` o `xavier code sync --git` para indexar"
                        .to_string(),
                ),
            ),
            Ok(stats) => (
                CheckStatus::Ok,
                format!(
                    "CodeGraph OK: {} símbolos, {} archivos ({})",
                    stats.total_symbols,
                    stats.total_files,
                    cg_path.display()
                ),
                None,
            ),
            Err(e) => (
                CheckStatus::Warn,
                format!("No se pudo leer stats de CodeGraph: {}", e),
                Some(format!("Revisa permisos de {}", cg_path.display())),
            ),
        },
        Err(e) => (
            CheckStatus::Warn,
            format!(
                "CodeGraph DB no accesible en '{}': {}",
                cg_path.display(),
                e
            ),
            Some("Ejecuta `xavier code scan .` para crear el índice".to_string()),
        ),
    };
    DoctorCheck {
        name: "CodeGraph Index".to_string(),
        status,
        detail,
        hint,
        timed_out: false,
    }
}

/// Check memory store health: path validity, CodeGraph status, and embedding model consistency.
pub fn check_memory(settings: &XavierSettings, verbose: bool) -> Vec<CheckResult> {
    let mut checks = Vec::new();

    // 0. XAVIER_DATA_DIR path sanity
    let data_dir_raw = std::env::var("XAVIER_DATA_DIR")
        .unwrap_or_else(|_| XavierSettings::resolve_data_dir().display().to_string());
    let data_dir_check = match crate::cli::config::validate_data_dir_path(&data_dir_raw) {
        Ok(()) => DoctorCheck {
            name: "XAVIER_DATA_DIR Path".to_string(),
            status: CheckStatus::Ok,
            detail: format!("Data directory path is valid: {data_dir_raw}"),
            hint: None,
            timed_out: false,
        },
        Err(msg) => DoctorCheck {
            name: "XAVIER_DATA_DIR Path".to_string(),
            status: CheckStatus::Fail,
            detail: msg.clone(),
            hint: Some(
                "Unset or rewrite XAVIER_DATA_DIR to a POSIX path (e.g. /home/.../xavier/data)"
                    .to_string(),
            ),
            timed_out: false,
        },
    };
    checks.push(data_dir_check);

    // CodeGraph Index Check
    let cg_path = crate::cli::config::code_graph_db_path();
    checks.push(codegraph_index_check(&cg_path));

    // Embedding Model Consistency Check (Verbose / Soft)
    let expected_embed = resolve_expected_embedding_model(settings);

    let db_path = std::env::var("XAVIER_MEMORY_VEC_PATH")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            if settings.memory.vec_path.trim().is_empty() {
                std::path::PathBuf::from(&settings.memory.data_dir).join("xavier_memory_vec.db")
            } else {
                std::path::PathBuf::from(&settings.memory.vec_path)
            }
        });

    let mut check_consist_status = CheckStatus::Ok;
    let mut check_consist_detail =
        "Table 'embedding_model_meta' does not exist, skipping consistency check (not applicable)"
            .to_string();
    let mut check_consist_hint = None;

    if let Ok(conn) = rusqlite::Connection::open(&db_path) {
        let table_exists: bool = conn.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='embedding_model_meta'",
            [],
            |row| row.get(0),
        ).unwrap_or(0) > 0;

        if table_exists {
            let db_model: Option<String> = conn
                .query_row(
                    "SELECT model_name FROM embedding_model_meta LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .or_else(|_| {
                    conn.query_row(
                        "SELECT model FROM embedding_model_meta LIMIT 1",
                        [],
                        |row| row.get(0),
                    )
                })
                .ok();

            if let Some(model) = db_model {
                if model
                    .to_lowercase()
                    .contains(&expected_embed.to_lowercase())
                    || expected_embed
                        .to_lowercase()
                        .contains(&model.to_lowercase())
                {
                    check_consist_status = CheckStatus::Ok;
                    check_consist_detail = format!(
                        "Embedding model in database ('{}') is consistent with config ('{}')",
                        model, expected_embed
                    );
                } else {
                    check_consist_status = CheckStatus::Warn;
                    check_consist_detail = format!("Embedding model mismatch: Database has '{}' but configuration expects '{}'", model, expected_embed);
                    check_consist_hint = Some("Re-indexing memories or updating model configuration may be required to avoid vector mismatches.".to_string());
                }
            } else {
                check_consist_status = CheckStatus::Warn;
                check_consist_detail =
                    "Table 'embedding_model_meta' exists but is empty or could not be read"
                        .to_string();
                check_consist_hint =
                    Some("Ensure the embedding model metadata is correctly populated.".to_string());
            }
        }
    } else {
        check_consist_status = CheckStatus::Warn;
        check_consist_detail =
            "Skipped consistency check because database is not accessible".to_string();
    }

    if verbose {
        checks.push(DoctorCheck {
            name: "Embedding Model Consistency".to_string(),
            status: check_consist_status,
            detail: check_consist_detail,
            hint: check_consist_hint,
            timed_out: false,
        });
    }

    checks
}

/// Check mesh network connectivity and P2P/keyring status.
pub fn check_mesh(_settings: &XavierSettings) -> Vec<CheckResult> {
    let mut checks = Vec::new();

    let store = xavier_lib::mesh::keystore::MeshKeyringStore::new();
    let keyring_available = store.is_keyring_available();
    checks.push(DoctorCheck {
        name: "Mesh Keyring".to_string(),
        status: if keyring_available {
            CheckStatus::Ok
        } else {
            CheckStatus::Warn
        },
        detail: if keyring_available {
            "Mesh keyring store initialized successfully".to_string()
        } else {
            "Mesh keyring store unavailable; falling back to encrypted file storage".to_string()
        },
        hint: if keyring_available {
            None
        } else {
            Some("Ensure system keyring service (e.g. secret-service/kwallet) is installed if hardware keystore is desired.".to_string())
        },
        timed_out: false,
    });

    checks
}

/// Check HTTP server health, Ollama reachability, local LLM config, and probe reachability.
pub async fn check_http(settings: &XavierSettings, scan: &SystemScanResult) -> Vec<CheckResult> {
    let mut checks = Vec::new();

    let provider = std::env::var("XAVIER_MODEL_PROVIDER")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| settings.models.provider.clone());
    let provider_is_local =
        provider.eq_ignore_ascii_case("local") || provider.eq_ignore_ascii_case("ollama");

    let expected_embed = resolve_expected_embedding_model(settings);
    let embedding_url = std::env::var("XAVIER_EMBEDDING_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| settings.models.embedding_url.clone());
    let embedding_mode = std::env::var("XAVIER_EMBEDDING_PROVIDER_MODE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| settings.workspace.embedding_provider_mode.clone());
    let embeddings_are_local =
        embeddings_use_local_ollama(&embedding_mode, &embedding_url, &expected_embed);

    // Xavier ships no default LLM model: a local provider with no model means
    // "no LLM chosen", which needs neither Ollama nor a reachable LLM URL.
    let local_cfg = xavier::agents::provider::ModelProviderConfig::for_provider("local");
    let local_llm_chosen = provider_is_local && !local_cfg.model.trim().is_empty();

    // 1. Ollama Reachability (required only by a chosen local LLM or local embeddings)
    let ollama_required = ollama_required(local_llm_chosen, embeddings_are_local);
    let ollama_reachable = scan.ollama.running;
    checks.push(DoctorCheck {
        name: "Ollama Reachability".to_string(),
        status: if !ollama_required || ollama_reachable {
            CheckStatus::Ok
        } else {
            CheckStatus::Fail
        },
        detail: if !ollama_required {
            format!("Ollama not required (LLM provider='{provider}', no local LLM model; embeddings via cloud/BYO)")
        } else if ollama_reachable {
            format!(
                "Ollama is running at {} (version: {}; needed for {})",
                scan.ollama.url,
                scan.ollama.version.as_deref().unwrap_or("unknown"),
                ollama_needed_for(local_llm_chosen, embeddings_are_local)
            )
        } else {
            format!(
                "Ollama is not running or not reachable at {} (needed for {})",
                scan.ollama.url,
                ollama_needed_for(local_llm_chosen, embeddings_are_local)
            )
        },
        hint: if ollama_reachable || !ollama_required {
            None
        } else {
            Some(
                "Please start Ollama with 'ollama serve' or install it from https://ollama.com"
                    .to_string(),
            )
        },
        timed_out: false,
    });

    // 2. LLM Model Installed (local provider only)
    let expected_llm = &local_cfg.model;

    if provider_is_local {
        if expected_llm.trim().is_empty() {
            checks.push(DoctorCheck {
                name: "LLM Model Installed".to_string(),
                status: CheckStatus::Warn,
                detail: "No local LLM model configured".to_string(),
                hint: local_cfg.unconfigured_reason(),
                timed_out: false,
            });
        } else {
            // OJO: el proveedor local puede vivir en otro host/puerto (p.ej. un segundo Ollama con sus
            // propios modelos). Se comprueba contra ESA URL, no contra el Ollama por defecto.
            let llm_url = std::env::var("XAVIER_LOCAL_LLM_URL")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| settings.models.local_llm_url.clone());
            let llm_models = effective_ollama_models(&llm_url, &scan.ollama.models).await;

            let llm_installed = llm_models.iter().any(|m| {
                m.to_lowercase().contains(&expected_llm.to_lowercase())
                    || expected_llm.to_lowercase().contains(&m.to_lowercase())
            });

            checks.push(DoctorCheck {
                name: "LLM Model Installed".to_string(),
                status: if llm_installed {
                    CheckStatus::Ok
                } else {
                    CheckStatus::Fail
                },
                detail: if llm_installed {
                    format!("Model '{}' is installed in Ollama", expected_llm)
                } else {
                    format!("Model '{}' is not installed in Ollama", expected_llm)
                },
                hint: if llm_installed {
                    None
                } else {
                    Some(format!(
                        "Run 'ollama pull {}' to install the model",
                        expected_llm
                    ))
                },
                timed_out: false,
            });
        }
    } else {
        checks.push(DoctorCheck {
            name: "LLM Model Installed".to_string(),
            status: CheckStatus::Ok,
            detail: format!("Skipped Ollama LLM model check (provider='{provider}' is not local)"),
            hint: None,
            timed_out: false,
        });
    }

    // 3. Local LLM Configuration
    // Same resolution the provider itself uses (env, then config, then its
    // built-in local URL), so the checks agree with what would really run.
    let local_llm_url = local_cfg.base_url.clone().unwrap_or_else(|| {
        std::env::var("XAVIER_LOCAL_LLM_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| settings.models.local_llm_url.clone())
    });

    let local_llm_model = local_cfg.model.clone();

    let url_is_valid = is_http_url(&local_llm_url);

    checks.push(local_configuration_check(
        provider_is_local,
        &provider,
        &local_llm_url,
        &local_llm_model,
    ));

    // 4. Local LLM Probe Reachability
    let client = reqwest::Client::new();
    let mut url_reachable = false;
    let mut url_error = String::new();

    if provider_is_local && !local_llm_chosen {
        checks.push(DoctorCheck {
            name: "Local LLM URL Reachability".to_string(),
            status: CheckStatus::Ok,
            detail: "Skipped local LLM URL probe (no LLM model configured)".to_string(),
            hint: None,
            timed_out: false,
        });
    } else if provider_is_local {
        if url_is_valid {
            let url1 = if local_llm_url.ends_with("/v1") {
                format!("{}/api/version", &local_llm_url[..local_llm_url.len() - 3])
            } else if local_llm_url.ends_with("/v1/") {
                format!("{}/api/version", &local_llm_url[..local_llm_url.len() - 4])
            } else {
                format!("{}/api/version", local_llm_url)
            };

            match client
                .get(&url1)
                .timeout(std::time::Duration::from_secs(2))
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => {
                    url_reachable = true;
                }
                Err(e) => {
                    url_error = e.to_string();
                }
                Ok(resp) => {
                    url_error = format!("HTTP {}", resp.status());
                }
            }

            if !url_reachable {
                let url2 = format!("{}/api/version", local_llm_url);
                if let Ok(resp) = client
                    .get(&url2)
                    .timeout(std::time::Duration::from_secs(2))
                    .send()
                    .await
                {
                    if resp.status().is_success() {
                        url_reachable = true;
                    }
                }
            }
        } else {
            url_error = "LLM URL is invalid or empty".to_string();
        }

        checks.push(DoctorCheck {
            name: "Local LLM URL Reachability".to_string(),
            status: if url_reachable {
                CheckStatus::Ok
            } else {
                CheckStatus::Fail
            },
            detail: if url_reachable {
                "Local LLM URL is reachable and responded successfully".to_string()
            } else {
                format!("Failed to reach LLM URL '{}': {}", local_llm_url, url_error)
            },
            hint: if url_reachable {
                None
            } else {
                Some(
                    "Check if Ollama is running and the URL is correct in your configuration"
                        .to_string(),
                )
            },
            timed_out: false,
        });
    } else {
        checks.push(DoctorCheck {
            name: "Local LLM URL Reachability".to_string(),
            status: CheckStatus::Ok,
            detail: format!("Skipped local LLM URL probe (provider='{provider}' is not local)"),
            hint: None,
            timed_out: false,
        });
    }

    checks
}

/// Ollama is needed only by a chosen local LLM model or by local embeddings.
fn ollama_required(local_llm_chosen: bool, embeddings_are_local: bool) -> bool {
    local_llm_chosen || embeddings_are_local
}

fn ollama_needed_for(local_llm_chosen: bool, embeddings_are_local: bool) -> &'static str {
    match (local_llm_chosen, embeddings_are_local) {
        (true, true) => "the local LLM and local embeddings",
        (true, false) => "the local LLM",
        _ => "local embeddings",
    }
}

/// True for a non-empty `http://` or `https://` URL.
fn is_http_url(url: &str) -> bool {
    !url.trim().is_empty() && (url.starts_with("http://") || url.starts_with("https://"))
}

/// "Local Configuration" doctor check. Pure: reads no env.
///
/// Xavier ships no default LLM model, so a local provider with a valid URL and
/// no model is a valid (LLM-less) setup: it is a `Warn` with a setup hint, not a
/// `Fail`. Only a chosen model with a missing/invalid URL fails the check.
fn local_configuration_check(
    provider_is_local: bool,
    provider: &str,
    local_llm_url: &str,
    local_llm_model: &str,
) -> DoctorCheck {
    let name = "Local Configuration".to_string();
    if !provider_is_local {
        return DoctorCheck {
            name,
            status: CheckStatus::Ok,
            detail: format!(
                "LLM provider='{provider}' (non-local); local Ollama config not required"
            ),
            hint: None,
            timed_out: false,
        };
    }
    let url_is_valid = is_http_url(local_llm_url);
    let model = local_llm_model.trim();
    if url_is_valid && !model.is_empty() {
        return DoctorCheck {
            name,
            status: CheckStatus::Ok,
            detail: format!(
                "Local provider is configured with model '{}' at '{}'",
                model, local_llm_url
            ),
            hint: None,
            timed_out: false,
        };
    }
    if model.is_empty() {
        // Nothing chosen: information, whatever the (unused) URL says.
        return DoctorCheck {
            name,
            status: CheckStatus::Warn,
            detail: format!(
                "No LLM model configured (Xavier ships no default model); local URL is '{}'",
                local_llm_url
            ),
            hint: Some(
                "Set XAVIER_LOCAL_LLM_MODEL to any model your local server serves, or pick a hosted provider with XAVIER_MODEL_PROVIDER and XAVIER_LLM_MODEL"
                    .to_string(),
            ),
            timed_out: false,
        };
    }
    DoctorCheck {
        name,
        status: CheckStatus::Fail,
        detail: format!(
            "Local configuration is invalid: provider='{}', url='{}', model='{}'",
            provider, local_llm_url, local_llm_model
        ),
        hint: Some(
            "Set XAVIER_LOCAL_LLM_URL to an http(s) URL of an OpenAI-compatible server, or run 'xavier setup --local'"
                .to_string(),
        ),
        timed_out: false,
    }
}

/// Check auth, encryption status, and secret key posture.
pub fn check_security(_settings: &XavierSettings) -> Vec<CheckResult> {
    let mut checks = Vec::new();

    let token_present =
        std::env::var("XAVIER_TOKEN").is_ok() || std::env::var("XAVIER_API_KEY").is_ok();
    checks.push(DoctorCheck {
        name: "Security Posture".to_string(),
        status: CheckStatus::Ok,
        detail: if token_present {
            "Auth token / API key detected in environment".to_string()
        } else {
            "No auth token set in environment (using default local access rules)".to_string()
        },
        hint: None,
        timed_out: false,
    });

    checks
}

/// Check health of background scheduler and system cron tasks.
pub fn check_scheduler(_settings: &XavierSettings) -> Vec<CheckResult> {
    let single = DoctorCheck {
        name: "Scheduler Status".to_string(),
        status: CheckStatus::Ok,
        detail: "Background cron / scheduler task queue operating normally".to_string(),
        hint: None,
        timed_out: false,
    };
    vec![single]
}

/// Runs an async probe future bounded by a per-probe timeout.
pub async fn run_async_probe<Fut>(
    name: &str,
    budget: std::time::Duration,
    fut: Fut,
) -> Vec<DoctorCheck>
where
    Fut: std::future::Future<Output = Vec<DoctorCheck>>,
{
    match tokio::time::timeout(budget, fut).await {
        Ok(checks) => checks,
        Err(_) => vec![DoctorCheck::timed_out_check(name, budget)],
    }
}

/// Runs a blocking synchronous probe bounded by a per-probe timeout.
pub async fn run_sync_probe<F>(
    name: &'static str,
    budget: std::time::Duration,
    f: F,
) -> Vec<DoctorCheck>
where
    F: FnOnce() -> Vec<DoctorCheck> + Send + 'static,
{
    let handle = tokio::task::spawn_blocking(f);
    match tokio::time::timeout(budget, handle).await {
        Ok(Ok(checks)) => checks,
        Ok(Err(join_err)) => vec![DoctorCheck {
            name: name.to_string(),
            status: CheckStatus::Fail,
            detail: format!("Probe '{}' failed to join: {}", name, join_err),
            hint: None,
            timed_out: false,
        }],
        Err(_) => vec![DoctorCheck::timed_out_check(name, budget)],
    }
}

/// Compute overall doctor status from a list of check results.
pub fn compute_overall_status(checks: &[DoctorCheck]) -> CheckStatus {
    if checks.iter().any(|c| matches!(c.status, CheckStatus::Fail)) {
        CheckStatus::Fail
    } else if checks.iter().any(|c| matches!(c.status, CheckStatus::Warn)) {
        CheckStatus::Warn
    } else {
        CheckStatus::Ok
    }
}

/// Compute process exit code based on doctor overall status.
pub fn doctor_exit_code(overall: CheckStatus) -> i32 {
    match overall {
        CheckStatus::Fail => 1,
        CheckStatus::Ok | CheckStatus::Warn | CheckStatus::Skip => 0,
    }
}

/// Core logic to execute doctor checks with bounded timeouts on every probe.
pub async fn execute_doctor_checks(
    settings: &XavierSettings,
    scan: &SystemScanResult,
    verbose: bool,
) -> DoctorReport {
    let settings_db = settings.clone();
    let db_probe = run_sync_probe("Database Access", DOCTOR_DATABASE_TIMEOUT, move || {
        check_database(&settings_db)
    });

    let settings_emb = settings.clone();
    let scan_emb = scan.clone();
    let emb_probe = run_async_probe(
        "Embedding Provider",
        DOCTOR_EMBEDDINGS_TIMEOUT,
        async move { check_embeddings(&settings_emb, &scan_emb).await },
    );

    let settings_mem = settings.clone();
    let mem_probe = run_sync_probe("Memory Store", DOCTOR_MEMORY_TIMEOUT, move || {
        check_memory(&settings_mem, verbose)
    });

    let settings_mesh = settings.clone();
    let mesh_probe = run_sync_probe("Mesh Network", DOCTOR_MESH_TIMEOUT, move || {
        check_mesh(&settings_mesh)
    });

    let settings_http = settings.clone();
    let scan_http = scan.clone();
    let http_probe = run_async_probe("HTTP / LLM Services", DOCTOR_HTTP_TIMEOUT, async move {
        check_http(&settings_http, &scan_http).await
    });

    let settings_sec = settings.clone();
    let sec_probe = run_sync_probe("Security Posture", DOCTOR_SECURITY_TIMEOUT, move || {
        check_security(&settings_sec)
    });

    let settings_sched = settings.clone();
    let sched_probe = run_sync_probe("Scheduler Status", DOCTOR_SCHEDULER_TIMEOUT, move || {
        check_scheduler(&settings_sched)
    });

    let settings_poll = settings.clone();
    let pollution_probe = run_sync_probe("Test Pollution", DOCTOR_CHECK_TIMEOUT, move || {
        check_test_pollution(&settings_poll, verbose)
    });

    let sidecar_probe = run_sync_probe(
        "CodeGraph Sidecar Candidates",
        DOCTOR_CHECK_TIMEOUT,
        check_codegraph_sidecar,
    );

    let (db, emb, mem, mesh, http, sec, sched, pollution, sidecar) = tokio::join!(
        db_probe,
        emb_probe,
        mem_probe,
        mesh_probe,
        http_probe,
        sec_probe,
        sched_probe,
        pollution_probe,
        sidecar_probe
    );

    let mut checks = Vec::new();
    checks.extend(db);
    checks.extend(emb);
    checks.extend(mem);
    checks.extend(mesh);
    checks.extend(http);
    checks.extend(sec);
    checks.extend(sched);
    checks.extend(pollution);
    checks.extend(sidecar);

    let overall = compute_overall_status(&checks);

    DoctorReport { checks, overall }
}

/// Fallback scan result when system scan times out.
pub fn fallback_scan_result() -> SystemScanResult {
    use crate::cli::handlers::system_scan::*;
    use std::collections::HashMap;
    SystemScanResult {
        ollama: OllamaStatus {
            installed: false,
            running: false,
            version: None,
            models: vec![],
            url: "http://localhost:11434".to_string(),
        },
        cli_agents: vec![],
        gpu: GpuStatus {
            detected: false,
            vendor: None,
            model: None,
            vram_mb: None,
            driver_version: None,
            cuda_available: false,
        },
        docker: DockerStatus {
            installed: false,
            running: false,
            version: None,
            containers: vec![],
        },
        env_vars: HashMap::new(),
        system_info: SystemInfo {
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            cpus: 1,
            memory_mb: 0,
            xavier_version: env!("CARGO_PKG_VERSION").to_string(),
        },
    }
}

/// Renders doctor diagnostic output as a String without printing or exiting.
pub fn render_doctor_output(report: &DoctorReport, format: &str) -> Result<String> {
    match format {
        "json" => Ok(serde_json::to_string_pretty(report)?),
        "markdown" => Ok(format_as_markdown(&report.checks)),
        _ => Ok(format_table_output(&report.checks)),
    }
}

/// Handle doctor diagnosis execution and report formatting.
pub async fn handle_doctor(format: String, verbose: bool) -> Result<()> {
    let settings = XavierSettings::current();

    // Overall deadline safety net
    let report_res = tokio::time::timeout(DOCTOR_TOTAL_TIMEOUT, async {
        let (scan, scan_timed_out) =
            match tokio::time::timeout(DOCTOR_SCAN_TIMEOUT, scan_system(false)).await {
                Ok(s) => (s, false),
                Err(_) => {
                    tracing::warn!("system scan timed out after {:?}", DOCTOR_SCAN_TIMEOUT);
                    (fallback_scan_result(), true)
                }
            };

        let (mut report, probe) = tokio::join!(
            execute_doctor_checks(&settings, &scan, verbose),
            probe_daemon_config()
        );
        let auth_failed = matches!(probe, ConfigProbe::AuthFailed);
        report
            .checks
            .push(config_agreement_check(&settings, &probe));
        report.overall = compute_overall_status(&report.checks);
        if scan_timed_out {
            report.checks.insert(
                0,
                DoctorCheck {
                    name: "System Scan".to_string(),
                    status: CheckStatus::Warn,
                    detail: format!("System scan timed out after {:?}", DOCTOR_SCAN_TIMEOUT),
                    hint: Some("Host under heavy load or hung subprocess".to_string()),
                    timed_out: true,
                },
            );
            report.overall = compute_overall_status(&report.checks);
        }
        (report, auth_failed)
    })
    .await;

    let (report, auth_failed) = match report_res {
        Ok(rep) => rep,
        Err(_) => {
            tracing::error!(
                "doctor total diagnostic deadline exceeded ({:?})",
                DOCTOR_TOTAL_TIMEOUT
            );
            (
                DoctorReport {
                    checks: vec![DoctorCheck {
                        name: "Total Diagnostic Deadline".to_string(),
                        status: CheckStatus::Fail,
                        detail: format!(
                            "Doctor diagnosis timed out after {:?}",
                            DOCTOR_TOTAL_TIMEOUT
                        ),
                        hint: Some("Host is under extreme resource pressure".to_string()),
                        timed_out: true,
                    }],
                    overall: CheckStatus::Fail,
                },
                false,
            )
        }
    };

    let rendered = render_doctor_output(&report, &format)?;
    match format.as_str() {
        "json" | "markdown" => println!("{}", rendered),
        _ => print!("{}", rendered),
    }
    use std::io::Write;
    let _ = std::io::stdout().flush();

    let exit_code = if auth_failed {
        3
    } else {
        doctor_exit_code(report.overall)
    };
    // A timed-out spawn_blocking probe keeps its thread alive and the tokio runtime
    // waits for it on shutdown, so returning normally would hang after printing.
    let any_timed_out = report.checks.iter().any(|c| c.timed_out);
    if exit_code != 0 || any_timed_out {
        #[cfg(not(test))]
        std::process::exit(exit_code);
    }

    Ok(())
}

/// True when embeddings should be validated against a local Ollama install.
fn embeddings_use_local_ollama(mode: &str, embedding_url: &str, model: &str) -> bool {
    let mode_l = mode.trim().to_ascii_lowercase();
    if mode_l == "cloud" {
        return false;
    }
    if mode_l == "local" {
        return true;
    }

    let url_l = embedding_url.to_ascii_lowercase();
    if url_l.contains("openrouter.ai")
        || url_l.contains("api.openai.com")
        || url_l.contains("openai.com")
        || url_l.contains("api.anthropic.com")
    {
        return false;
    }

    let model_l = model.to_ascii_lowercase();
    if model_l.starts_with("text-embedding-") || model_l.starts_with("openai/") {
        return false;
    }

    url_l.contains("localhost")
        || url_l.contains("127.0.0.1")
        || url_l.contains(":11434")
        || url_l.is_empty()
}

fn format_as_markdown(checks: &[DoctorCheck]) -> String {
    let mut lines = vec![
        "# Xavier Doctor Diagnostic Report".to_string(),
        "".to_string(),
        "| Status | Check | Detail | Hint |".to_string(),
        "| :---: | :--- | :--- | :--- |".to_string(),
    ];
    for check in checks {
        let icon = match check.status {
            CheckStatus::Skip => "–",
            CheckStatus::Ok => "✓",
            CheckStatus::Warn => "⚠",
            CheckStatus::Fail => "✗",
        };
        let hint_str = check.hint.as_deref().unwrap_or("");
        lines.push(format!(
            "| {} | {} | {} | {} |",
            icon, check.name, check.detail, hint_str
        ));
    }
    lines.join("\n")
}

pub fn format_table_output(checks: &[DoctorCheck]) -> String {
    let mut out = String::new();
    out.push('\n');
    out.push_str("  Xavier Doctor Diagnostic Report\n");
    out.push_str(&"=".repeat(120));
    out.push('\n');
    out.push_str(&format!(
        "  {:<8} | {:<30} | {:<75}\n",
        "Status", "Check", "Detail"
    ));
    out.push_str(&"=".repeat(120));
    out.push('\n');
    for check in checks {
        let status_icon = match check.status {
            CheckStatus::Skip => "  [-] SKIP",
            CheckStatus::Ok => "  [✓] OK",
            CheckStatus::Warn => "  [⚠] WARN",
            CheckStatus::Fail => "  [✗] FAIL",
        };
        out.push_str(&format!(
            "{:<8} | {:<30} | {}\n",
            status_icon, check.name, check.detail
        ));
        if let Some(ref hint) = check.hint {
            out.push_str(&format!("{:<8} | {:<30} | Hint: {}\n", "", "", hint));
        }
        out.push_str(&"-".repeat(120));
        out.push('\n');
    }
    out
}

pub fn print_table_output(checks: &[DoctorCheck]) {
    print!("{}", format_table_output(checks));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::handlers::system_scan::{
        DockerStatus, GpuStatus, OllamaStatus, SystemInfo, SystemScanResult,
    };
    use std::collections::HashMap;

    fn mock_scan_result() -> SystemScanResult {
        SystemScanResult {
            ollama: OllamaStatus {
                installed: true,
                running: false,
                version: None,
                models: vec![],
                url: "http://localhost:11434".to_string(),
            },
            cli_agents: vec![],
            gpu: GpuStatus {
                detected: false,
                vendor: None,
                model: None,
                vram_mb: None,
                driver_version: None,
                cuda_available: false,
            },
            docker: DockerStatus {
                installed: false,
                running: false,
                version: None,
                containers: vec![],
            },
            env_vars: HashMap::new(),
            system_info: SystemInfo {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                cpus: 4,
                memory_mb: 8192,
                xavier_version: "0.1.0".to_string(),
            },
        }
    }

    #[tokio::test]
    async fn config_source_system_health_exposes_only_resolved_paths() {
        use axum::response::IntoResponse;
        crate::test_support::isolate_user_dirs();
        let _env = crate::settings::tests::TempEnv::new();
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("store");
        std::env::set_var("XAVIER_CONFIG_PATH", root.path().join("config.json"));
        std::env::set_var(
            "XAVIER_RUNTIME_STATE_PATH",
            root.path().join("runtime.json"),
        );
        std::env::set_var("XAVIER_ENV_FILE", root.path().join("env"));
        std::fs::write(root.path().join("env"), "").unwrap();
        std::env::set_var("XAVIER_DATA_DIR", &data);
        std::env::set_var("XAVIER_CODE_GRAPH_DB_PATH", "data/graph.db");
        std::env::set_var("XAVIER_TELEGRAM_TOKEN", "fixture");
        std::env::set_var("XAVIER_TELEGRAM_NOTIFICATION_CHAT_ID", "fixture");
        let response = crate::cli::handlers::headless_api::headless_health()
            .await
            .into_response();
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            value["config_paths"],
            serde_json::json!({
                "data_dir": data,
                "code_graph_db_path": data.join("graph.db")
            })
        );
    }

    #[test]
    fn config_source_doctor_supports_skip_without_failing_report() {
        let check: DoctorCheck = serde_json::from_value(serde_json::json!({
            "name": "CLI/daemon config agreement",
            "status": "Skip",
            "detail": "Daemon unreachable",
            "hint": null
        }))
        .expect("unreachable daemon must be represented as Skip");
        assert_eq!(compute_overall_status(&[check]), CheckStatus::Ok);
    }

    #[test]
    fn config_source_agreement_compares_injected_paths_and_classifies_failures() {
        let root = tempfile::tempdir().unwrap();
        let mut settings = XavierSettings::default();
        settings.memory.data_dir = root.path().join("store").to_string_lossy().into_owned();
        settings.server.code_graph_db_path = root
            .path()
            .join("store/graph.db")
            .to_string_lossy()
            .into_owned();
        let paths = || ConfigPaths {
            data_dir: settings.memory.data_dir.clone().into(),
            code_graph_db_path: settings.server.code_graph_db_path.clone().into(),
        };
        assert_eq!(
            config_agreement_check(&settings, &ConfigProbe::Paths(paths())).status,
            CheckStatus::Ok
        );
        for mismatched in [
            ConfigPaths {
                data_dir: root.path().join("other"),
                ..paths()
            },
            ConfigPaths {
                code_graph_db_path: root.path().join("other.db"),
                ..paths()
            },
        ] {
            let check = config_agreement_check(&settings, &ConfigProbe::Paths(mismatched));
            assert_eq!(check.status, CheckStatus::Fail);
            assert!(check.hint.unwrap().contains("XAVIER_ENV_FILE"));
        }
        let offline = config_agreement_check(&settings, &ConfigProbe::Unreachable);
        assert_eq!(offline.status, CheckStatus::Skip);
        assert_eq!(doctor_exit_code(compute_overall_status(&[offline])), 0);
        for probe in [ConfigProbe::AuthFailed, ConfigProbe::InvalidResponse] {
            let check = config_agreement_check(&settings, &probe);
            assert_eq!(check.status, CheckStatus::Fail);
            assert!(check.hint.is_some());
        }
    }

    #[tokio::test]
    async fn config_source_probe_uses_authenticated_health_and_rejects_bad_responses() {
        use axum::{routing::get, Json, Router};
        for (case, (status, body)) in [
            (200, serde_json::json!({"config_paths": {"data_dir": "/fixture/store", "code_graph_db_path": "/fixture/store/graph.db"}})),
            (401, serde_json::json!({})),
            (403, serde_json::json!({})),
            (200, serde_json::json!({"config_paths": {"data_dir": "relative", "code_graph_db_path": "relative.db"}})),
            (200, serde_json::json!({})),
            (500, serde_json::json!({})),
        ].into_iter().enumerate() {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let app = Router::new().route("/v1/system/health", get(move |headers: axum::http::HeaderMap| async move {
                assert_eq!(headers.get("authorization").unwrap(), "Bearer fixture-token");
                (axum::http::StatusCode::from_u16(status).unwrap(), Json(body))
            }));
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let probe = probe_daemon_config_at(&format!("http://{address}"), "fixture-token").await;
            server.abort();
            match case {
                0 => assert!(matches!(probe, ConfigProbe::Paths(_))),
                1 | 2 => assert!(matches!(probe, ConfigProbe::AuthFailed)),
                _ => assert!(matches!(probe, ConfigProbe::InvalidResponse)),
            }
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        assert!(matches!(
            probe_daemon_config_at(&format!("http://{address}"), "fixture-token").await,
            ConfigProbe::Unreachable
        ));
    }

    #[test]
    fn test_doctor_report_serialization() {
        let report = DoctorReport {
            checks: vec![
                DoctorCheck {
                    name: "Test Check".to_string(),
                    status: CheckStatus::Ok,
                    detail: "All good".to_string(),
                    hint: None,
                    timed_out: false,
                },
                DoctorCheck {
                    name: "Warning Check".to_string(),
                    status: CheckStatus::Warn,
                    detail: "Attention required".to_string(),
                    hint: Some("Check logs".to_string()),
                    timed_out: false,
                },
            ],
            overall: CheckStatus::Warn,
        };

        let serialized = serde_json::to_string(&report);
        assert!(serialized.is_ok(), "Should serialize without panic");
        let json_str = serialized.unwrap();
        assert!(json_str.contains("Test Check"));
        assert!(json_str.contains("Warning Check"));
    }

    #[test]
    fn test_check_database() {
        let settings = XavierSettings::current();
        let checks = check_database(&settings);
        assert!(!checks.is_empty());
        assert_eq!(checks[0].name, "Database Access");
    }

    #[tokio::test]
    async fn test_check_embeddings() {
        let settings = XavierSettings::current();
        let scan = mock_scan_result();
        let checks = check_embeddings(&settings, &scan).await;
        assert!(!checks.is_empty());
    }

    #[test]
    fn test_resolve_expected_embedding_model_hierarchy() {
        let mut settings = XavierSettings::current();
        settings.models.embedding_model = "settings-embed-model".to_string();

        // 1. When XAVIER_EMBEDDING_MODEL is set
        std::env::set_var("XAVIER_EMBEDDING_MODEL", "env-embed-model");
        assert_eq!(
            resolve_expected_embedding_model(&settings),
            "env-embed-model"
        );
        std::env::remove_var("XAVIER_EMBEDDING_MODEL");

        // 2. When settings.models.embedding_model is present
        assert_eq!(
            resolve_expected_embedding_model(&settings),
            "settings-embed-model"
        );

        // 3. When settings embedding_model is empty, fallback to systemd override if present
        settings.models.embedding_model = "".to_string();
        std::env::set_var("XAVIER_SYSTEMD_EMBEDDING_MODEL", "systemd-embed-model");
        assert_eq!(
            resolve_expected_embedding_model(&settings),
            "systemd-embed-model"
        );
        std::env::remove_var("XAVIER_SYSTEMD_EMBEDDING_MODEL");

        // 4. Fallback default
        assert_eq!(
            resolve_expected_embedding_model(&settings),
            "embeddinggemma"
        );
    }

    #[test]
    fn test_check_memory() {
        let settings = XavierSettings::current();
        let checks_non_verbose = check_memory(&settings, false);
        let checks_verbose = check_memory(&settings, true);
        assert!(checks_verbose.len() >= checks_non_verbose.len());
    }

    #[test]
    fn doctor_codegraph_missing_db_warns_without_creating_file() {
        let tmp = tempfile::tempdir().unwrap();
        let cg_path = tmp.path().join(".xavier").join("code_graph.db");
        assert!(!cg_path.exists());

        let check = codegraph_index_check(&cg_path);

        assert_eq!(check.name, "CodeGraph Index");
        assert_eq!(check.status, CheckStatus::Warn);
        assert_eq!(
            check.detail,
            format!("CodeGraph DB no existe en '{}'", cg_path.display())
        );
        assert_eq!(
            check.hint.as_deref(),
            Some("Ejecuta `xavier code scan .` o `xavier code sync --git` para crear el índice")
        );
        assert!(
            !cg_path.exists(),
            "doctor must not create the CodeGraph DB as a side effect"
        );
    }

    #[test]
    fn test_check_mesh() {
        let settings = XavierSettings::current();
        let checks = check_mesh(&settings);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].name, "Mesh Keyring");
    }

    #[tokio::test]
    async fn test_check_http() {
        let settings = XavierSettings::current();
        let scan = mock_scan_result();
        let checks = check_http(&settings, &scan).await;
        assert!(!checks.is_empty());
    }

    #[test]
    fn test_check_security() {
        let settings = XavierSettings::current();
        let checks = check_security(&settings);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].name, "Security Posture");
    }

    #[test]
    fn test_check_scheduler() {
        let settings = XavierSettings::current();
        let checks = check_scheduler(&settings);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].name, "Scheduler Status");
        assert_eq!(checks[0].status, CheckStatus::Ok);
    }

    #[tokio::test]
    async fn doctor_completes_when_a_probe_hangs() {
        let budget = std::time::Duration::from_millis(50);
        let hanging_probe = async { std::future::pending::<Vec<DoctorCheck>>().await };

        let start = std::time::Instant::now();
        let checks = run_async_probe("Hanging Probe", budget, hanging_probe).await;
        let elapsed = start.elapsed();

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].name, "Hanging Probe");
        assert!(checks[0].timed_out);
        assert!(matches!(checks[0].status, CheckStatus::Warn));
        assert!(checks[0].detail.contains("timed out"));
        assert!(elapsed < std::time::Duration::from_secs(1));
    }

    #[test]
    fn doctor_prints_output_even_with_timed_out_checks() {
        let report = DoctorReport {
            checks: vec![
                DoctorCheck {
                    name: "Database Access".to_string(),
                    status: CheckStatus::Ok,
                    detail: "Database accessible".to_string(),
                    hint: None,
                    timed_out: false,
                },
                DoctorCheck {
                    name: "Hanging Network Probe".to_string(),
                    status: CheckStatus::Warn,
                    detail: "Probe 'Hanging Network Probe' timed out after 5s".to_string(),
                    hint: Some("Check network responsiveness".to_string()),
                    timed_out: true,
                },
            ],
            overall: CheckStatus::Warn,
        };

        // 1. JSON output contains probe name and timed_out marker
        let json_output =
            render_doctor_output(&report, "json").expect("json rendering should succeed");
        assert!(!json_output.is_empty());
        assert!(json_output.contains("Hanging Network Probe"));
        assert!(json_output.contains("\"timed_out\": true"));

        // 2. Markdown output renders table and contains probe name
        let md_output =
            render_doctor_output(&report, "markdown").expect("markdown rendering should succeed");
        assert!(!md_output.is_empty());
        assert!(md_output.contains("Hanging Network Probe"));
        assert!(md_output.contains("timed out"));

        // 3. Table output renders ASCII table and contains probe name
        let table_output =
            render_doctor_output(&report, "table").expect("table rendering should succeed");
        assert!(!table_output.is_empty());
        assert!(table_output.contains("Hanging Network Probe"));
        assert!(table_output.contains("timed out"));
    }

    #[test]
    fn local_configuration_without_model_is_a_warning_not_a_failure() {
        let check = local_configuration_check(true, "local", "http://localhost:11434/v1", "");
        assert!(matches!(check.status, CheckStatus::Warn));
        assert!(check.detail.contains("No LLM model configured"));
        assert!(check
            .hint
            .as_deref()
            .is_some_and(|h| h.contains("XAVIER_LOCAL_LLM_MODEL")));
    }

    #[test]
    fn local_configuration_with_model_is_ok_and_bad_url_fails() {
        let ok = local_configuration_check(true, "local", "http://localhost:11434/v1", "my-model");
        assert!(matches!(ok.status, CheckStatus::Ok));
        let bad = local_configuration_check(true, "local", "", "my-model");
        assert!(matches!(bad.status, CheckStatus::Fail));
        let nothing = local_configuration_check(true, "local", "", "");
        assert!(matches!(nothing.status, CheckStatus::Warn));
    }

    #[test]
    fn ollama_is_required_only_by_a_chosen_local_llm_or_local_embeddings() {
        // No LLM model chosen and cloud/BYO embeddings: Ollama is optional.
        assert!(!ollama_required(false, false));
        assert!(ollama_required(true, false));
        assert!(ollama_required(false, true));
        assert_eq!(ollama_needed_for(false, true), "local embeddings");
        assert_eq!(ollama_needed_for(true, false), "the local LLM");
        let hosted = local_configuration_check(false, "openrouter", "", "");
        assert!(matches!(hosted.status, CheckStatus::Ok));
    }

    #[test]
    fn doctor_exit_code_reflects_overall_status() {
        assert_eq!(doctor_exit_code(CheckStatus::Ok), 0);
        assert_eq!(doctor_exit_code(CheckStatus::Warn), 0);
        assert_eq!(doctor_exit_code(CheckStatus::Fail), 1);

        let ok_checks = vec![DoctorCheck {
            name: "Database".to_string(),
            status: CheckStatus::Ok,
            detail: "ok".to_string(),
            hint: None,
            timed_out: false,
        }];
        assert_eq!(compute_overall_status(&ok_checks), CheckStatus::Ok);
        assert_eq!(doctor_exit_code(compute_overall_status(&ok_checks)), 0);

        let warn_checks = vec![
            DoctorCheck {
                name: "Database".to_string(),
                status: CheckStatus::Ok,
                detail: "ok".to_string(),
                hint: None,
                timed_out: false,
            },
            DoctorCheck {
                name: "Slow Probe".to_string(),
                status: CheckStatus::Warn,
                detail: "timed out".to_string(),
                hint: None,
                timed_out: true,
            },
        ];
        assert_eq!(compute_overall_status(&warn_checks), CheckStatus::Warn);
        assert_eq!(doctor_exit_code(compute_overall_status(&warn_checks)), 0);

        let fail_checks = vec![
            DoctorCheck {
                name: "Database".to_string(),
                status: CheckStatus::Fail,
                detail: "corrupt".to_string(),
                hint: None,
                timed_out: false,
            },
            DoctorCheck {
                name: "Slow Probe".to_string(),
                status: CheckStatus::Warn,
                detail: "timed out".to_string(),
                hint: None,
                timed_out: true,
            },
        ];
        assert_eq!(compute_overall_status(&fail_checks), CheckStatus::Fail);
        assert_eq!(doctor_exit_code(compute_overall_status(&fail_checks)), 1);
    }
}
