//! # Health Monitoring
//!
//! Native runtime health loop that monitors system resources, database integrity,
//! embedding providers, and mesh peers.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

use crate::codebase::connection_manager::ConnectionManager;
use crate::domain::cycle_breaks::w30_04::{
    MeshMaturityReport, OperationalMode, PeerInfo, PeerRegistry, SYSTEM_ALERTS,
};
use crate::embedding::Embedder;
use crate::health::repair::{should_retry_peer, PeerRetryDecision};
use crate::notifications::{IslandId, NOTIFICATIONS};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum HealthLevel {
    Healthy,
    Degraded,
    Unhealthy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmHealth {
    pub provider: String,
    pub model: String,
    pub endpoint: String,
    pub reachable: bool,
    pub status: HealthLevel,
    #[serde(default)]
    pub configured: bool,
    #[serde(default)]
    pub api_key: String, // "set" | "unset"
    #[serde(default)]
    pub model_available: Option<bool>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VectorDbHealth {
    pub backend: String,
    pub path: String,
    pub status: HealthLevel,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemHealth {
    pub cpu_usage: f32,
    pub ram_usage_percent: f32,
    pub disk_usage_percent: f32,
    pub uptime_secs: u64,
    pub status: HealthLevel,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbHealth {
    pub integrity_ok: bool,
    /// `false` = no se pudo EJECUTAR la comprobacion (pool ocupado, timeout...). Distinto de
    /// "corrupta": antes cualquier error se reportaba como `integrity_ok: false` y el nodo entero
    /// pasaba a `unhealthy` sin que la base tuviera nada.
    #[serde(default)]
    pub integrity_verified: bool,
    #[serde(default = "default_fts_ok")]
    pub fts_ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fts_detail: Option<String>,
    pub fragmentation_percent: f32,
    pub wal_size_bytes: u64,
    pub page_count: u32,
    pub status: HealthLevel,
}

fn default_fts_ok() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingHealth {
    pub provider: String,
    pub model: String,
    pub latency_ms: u64,
    pub error_rate: f32,
    pub status: HealthLevel,
    /// `true` when an embedder is configured *and* answered a live health
    /// ping within budget. `false` on a fresh install with no embedder
    /// configured, or one that's unreachable/timing out — memory add/search
    /// still work in that case via lexical/FTS fallback (see
    /// `HealthStatus.status`, which only reaches `Unhealthy` for
    /// system/database failures, never for embeddings alone).
    #[serde(default = "default_true")]
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<crate::embedding::cache::EmbeddingCacheMetrics>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerHealth {
    pub node_id: String,
    pub connectivity_ok: bool,
    pub sync_lag_secs: u64,
    pub trust_score: f32,
    #[serde(default)]
    pub is_stale: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshHealth {
    pub active_peers: usize,
    pub peers: Vec<PeerHealth>,
    pub status: HealthLevel,
    #[serde(default)]
    pub maturity: MeshMaturityReport,
}

/// HOST resource thresholds, shared by `check_system` and
/// `HealthStatus::compute_degraded_reasons` so a reason never contradicts the
/// aggregate status that produced it.
const CPU_DEGRADED_PCT: f32 = 80.0;
const CPU_UNHEALTHY_PCT: f32 = 95.0;
const RAM_DEGRADED_PCT: f32 = 85.0;
const RAM_UNHEALTHY_PCT: f32 = 95.0;
const DISK_DEGRADED_PCT: f32 = 85.0;
const DISK_UNHEALTHY_PCT: f32 = 95.0;

fn host_resource_level(value: f32, degraded_pct: f32, unhealthy_pct: f32) -> HealthLevel {
    if value > unhealthy_pct {
        HealthLevel::Unhealthy
    } else if value > degraded_pct {
        HealthLevel::Degraded
    } else {
        HealthLevel::Healthy
    }
}

/// Decides whether a TGD consolidation progress report degrades the node.
///
/// A stalled or failed cycle degrades the node so operators are alerted to
/// dead or overrunning cycles. Completed cycles and uninitialized/empty states
/// (prior to first run) stay Healthy.
fn tgd_consolidation_level(
    progress: Option<&crate::tgd::consolidation::ProgressReport>,
) -> HealthLevel {
    match progress {
        Some(p) if p.status == "stalled" || p.status == "failed" => HealthLevel::Degraded,
        _ => HealthLevel::Healthy,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthStatus {
    pub timestamp: Timestamp,
    pub status: HealthLevel,
    /// Build that produced this snapshot (`CARGO_PKG_VERSION` of this process).
    /// Without it `xavier health` printed `Version: unknown`: the payload carried
    /// no version to read.
    #[serde(default)]
    pub version: String,
    /// One entry per component that is NOT `Healthy`, none when the overall
    /// status is `Healthy`. `host:<name>` for machine resources (cpu, memory,
    /// disk) and `subsystem:<name>` for Xavier components.
    #[serde(default)]
    pub degraded_reasons: Vec<String>,
    pub mode: OperationalMode,
    pub system: SystemHealth,
    pub database: DbHealth,
    pub embedding: EmbeddingHealth,
    pub llm: LlmHealth,
    pub vector_db: VectorDbHealth,
    pub mesh: MeshHealth,
    pub tgd_consolidation: Option<crate::tgd::consolidation::ProgressReport>,
    /// Per-port `FallbackChain<A>` snapshots (ADR-033): primary vs. degraded vs.
    /// fail-closed mode for each hexagonal port. Omitted from the payload while no
    /// chain is registered, so pre-Fase-1 clients see the exact same JSON, and
    /// absent on older payloads (`default`), so newer clients still parse them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<xavier_ports::CapabilityHealth>,
}

impl HealthStatus {
    /// Reasons for the overall status: one entry per non-`Healthy` component, empty
    /// when the node is `Healthy`.
    ///
    /// Machine resources are tagged `host:<name>` (the OS is not a Xavier subsystem and
    /// operators read it separately); components are tagged `subsystem:<name>`.
    /// The SAME thresholds that produced the aggregate status are used, so every reason
    /// actually explains the reported level.
    pub fn compute_degraded_reasons(&self) -> Vec<String> {
        if self.status == HealthLevel::Healthy {
            return Vec::new();
        }

        let mut reasons = Vec::new();
        for (name, value, degraded_pct, unhealthy_pct) in [
            (
                "cpu",
                self.system.cpu_usage,
                CPU_DEGRADED_PCT,
                CPU_UNHEALTHY_PCT,
            ),
            (
                "memory",
                self.system.ram_usage_percent,
                RAM_DEGRADED_PCT,
                RAM_UNHEALTHY_PCT,
            ),
            (
                "disk",
                self.system.disk_usage_percent,
                DISK_DEGRADED_PCT,
                DISK_UNHEALTHY_PCT,
            ),
        ] {
            let level = host_resource_level(value, degraded_pct, unhealthy_pct);
            if level != HealthLevel::Healthy {
                reasons.push(format!("host:{name}"));
            }
        }

        for (name, level) in [
            ("database", &self.database.status),
            ("embedding", &self.embedding.status),
            ("llm", &self.llm.status),
            ("vector_db", &self.vector_db.status),
            ("mesh", &self.mesh.status),
        ] {
            if *level != HealthLevel::Healthy {
                reasons.push(format!("subsystem:{name}"));
            }
        }

        if tgd_consolidation_level(self.tgd_consolidation.as_ref()) != HealthLevel::Healthy {
            reasons.push("subsystem:tgd_consolidation".to_string());
        }

        // The overall status cannot degrade unless a component does, but if the
        // aggregation ever changes, admit the unknown rather than print a causeless
        // `degraded` again — the very defect this fixes.
        if reasons.is_empty() {
            reasons.push("subsystem:overall".to_string());
        }
        reasons
    }
}

impl Default for HealthStatus {
    fn default() -> Self {
        Self {
            timestamp: Timestamp::now(),
            status: HealthLevel::Healthy,
            version: env!("CARGO_PKG_VERSION").to_string(),
            degraded_reasons: Vec::new(),
            mode: OperationalMode::LocalHealthy,
            system: SystemHealth {
                cpu_usage: 0.0,
                ram_usage_percent: 0.0,
                disk_usage_percent: 0.0,
                uptime_secs: 0,
                status: HealthLevel::Healthy,
            },
            database: DbHealth {
                integrity_ok: true,
                integrity_verified: false,
                fts_ok: true,
                fts_detail: None,
                fragmentation_percent: 0.0,
                wal_size_bytes: 0,
                page_count: 0,
                status: HealthLevel::Healthy,
            },
            embedding: EmbeddingHealth {
                provider: "unknown".into(),
                model: "unknown".into(),
                latency_ms: 0,
                error_rate: 0.0,
                status: HealthLevel::Healthy,
                available: true,
                cache: None,
            },
            llm: LlmHealth {
                provider: "unknown".into(),
                model: "unknown".into(),
                endpoint: "unknown".into(),
                reachable: false,
                status: HealthLevel::Healthy,
                configured: false,
                api_key: "unset".into(),
                model_available: None,
                error: None,
            },
            vector_db: VectorDbHealth {
                backend: "unknown".into(),
                path: "unknown".into(),
                status: HealthLevel::Healthy,
            },
            mesh: MeshHealth {
                active_peers: 0,
                peers: vec![],
                status: HealthLevel::Healthy,
                // Skeleton state: no checks ran here, report unmeasured.
                maturity: MeshMaturityReport::unmeasured(),
            },
            tgd_consolidation: None,
            capabilities: Vec::new(),
        }
    }
}

type CapabilitySource = Arc<dyn Fn() -> xavier_ports::CapabilityHealth + Send + Sync>;

/// Replaces credential-bearing fragments in a health string before it is
/// serialized. Capability snapshots are operational telemetry; they must never
/// echo bearer tokens, URL userinfo or `token=...`/`secret=...` values.
fn redact_health_text(input: &str) -> String {
    static BEARER_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)\b(bearer\s+)[A-Za-z0-9._~+/=-]+").expect("valid bearer regex")
    });
    static ASSIGN_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r#"(?i)\b((?:token|secret|password|passwd|api[_-]?key|authorization)\s*[=:]\s*)[^\s,&;"']+"#,
        )
        .expect("valid credential regex")
    });
    static USERINFO_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(://)[^/@\s]+@").expect("valid userinfo regex")
    });
    let step1 = BEARER_RE.replace_all(input, "${1}[redacted]");
    let step2 = USERINFO_RE.replace_all(&step1, "${1}[redacted]@");
    ASSIGN_RE
        .replace_all(&step2, "${1}[redacted]")
        .into_owned()
}

/// Sanitizes a `CapabilityHealth` snapshot so `/health` never leaks secrets.
pub fn sanitize_capability_health(cap: xavier_ports::CapabilityHealth) -> xavier_ports::CapabilityHealth {
    xavier_ports::CapabilityHealth {
        port_name: redact_health_text(&cap.port_name),
        state: cap.state,
        active_adapter: cap
            .active_adapter
            .map(|adapter| redact_health_text(&adapter)),
        degraded_reason: cap
            .degraded_reason
            .map(|reason| redact_health_text(&reason)),
        adapters: cap
            .adapters
            .into_iter()
            .map(|adapter| xavier_ports::AdapterHealthSnapshot {
                adapter_id: redact_health_text(&adapter.adapter_id),
                circuit_state: adapter.circuit_state,
                consecutive_failures: adapter.consecutive_failures,
                total_successes: adapter.total_successes,
                total_failures: adapter.total_failures,
                last_error: adapter.last_error.map(|e| redact_health_text(&e)),
            })
            .collect(),
    }
}

fn push_capability(
    capabilities: &mut Vec<xavier_ports::CapabilityHealth>,
    capability: xavier_ports::CapabilityHealth,
) {
    let capability = sanitize_capability_health(capability);
    if let Some(existing) = capabilities
        .iter_mut()
        .find(|existing| existing.port_name == capability.port_name)
    {
        *existing = capability;
    } else {
        capabilities.push(capability);
    }
}

pub struct HealthMonitor {
    /// Set once by the composition root when a BYO store is configured.
    #[cfg(feature = "byo-remote")]
    pub byo_store: std::sync::OnceLock<Arc<xavier_adapter_remote::MultiBackendByoStore>>,
    /// Use the actual verifier instance so circuit state is shared.
    #[cfg(feature = "chain-bridge")]
    pub market_gate: std::sync::OnceLock<Arc<xavier_adapter_chain::SwalChainMarketGate>>,
    /// Additional `FallbackChain` health sources registered by the composition
    /// root (for example the market-v2 chain gate).
    capability_sources: std::sync::Mutex<Vec<CapabilitySource>>,
    current_status: Arc<RwLock<HealthStatus>>,
    cm: &'static ConnectionManager,
    peer_registry: Arc<RwLock<Option<Arc<PeerRegistry>>>>,
    embedder: Arc<RwLock<Option<Arc<dyn Embedder>>>>,
    tgd_progress: Arc<RwLock<Option<Arc<RwLock<crate::tgd::consolidation::ProgressReport>>>>>,
    llm_failure_count: Arc<RwLock<u32>>,
    peer_attempts: Arc<RwLock<HashMap<String, u64>>>,
    http_client: reqwest::Client,
}

/// Decide el estado de la base a partir de lo observado.
///
/// Regla que importa: **no poder verificar no es estar corrupta**. Un `integrity_check` que no se
/// puede ejecutar (pool ocupado, timeout) antes ponia el nodo entero en `Unhealthy` y ademas
/// escondia la corrupcion real. Ahora:
///   * verificada y ok                        -> Healthy (o Degraded por fragmentacion/WAL)
///   * verificada y NO ok (corrupcion real)   -> Unhealthy
///   * no verificada                          -> Degraded, nunca Unhealthy
fn db_status_from(
    verified: bool,
    integrity_ok: bool,
    fts_ok: bool,
    fragmentation_percent: f32,
    wal_size_bytes: u64,
) -> HealthLevel {
    let mut status = if !verified {
        HealthLevel::Degraded
    } else if !integrity_ok {
        HealthLevel::Unhealthy
    } else if !fts_ok {
        HealthLevel::Degraded
    } else {
        HealthLevel::Healthy
    };

    if fragmentation_percent > 60.0 || wal_size_bytes > 1024 * 1024 * 1024 {
        status = HealthLevel::Unhealthy;
    } else if status == HealthLevel::Healthy
        && (fragmentation_percent > 30.0 || wal_size_bytes > 256 * 1024 * 1024)
    {
        status = HealthLevel::Degraded;
    }
    status
}

impl HealthMonitor {
    /// New.
    pub fn new(cm: &'static ConnectionManager) -> Self {
        Self {
            #[cfg(feature = "byo-remote")]
            byo_store: std::sync::OnceLock::new(),
            #[cfg(feature = "chain-bridge")]
            market_gate: std::sync::OnceLock::new(),
            capability_sources: std::sync::Mutex::new(Vec::new()),
            current_status: Arc::new(RwLock::new(HealthStatus::default())),
            cm,
            peer_registry: Arc::new(RwLock::new(None)),
            embedder: Arc::new(RwLock::new(None)),
            tgd_progress: Arc::new(RwLock::new(None)),
            llm_failure_count: Arc::new(RwLock::new(0)),
            peer_attempts: Arc::new(RwLock::new(HashMap::new())),
            http_client: reqwest::Client::builder()
                .timeout(Duration::from_secs(2))
                .build()
                .unwrap_or_default(),
        }
    }

    /// Set tgd progress.
    pub async fn set_tgd_progress(
        &self,
        progress: Arc<RwLock<crate::tgd::consolidation::ProgressReport>>,
    ) {
        let mut prg = self.tgd_progress.write().await;
        *prg = Some(progress);
    }

    /// Set peer registry.
    pub async fn set_peer_registry(&self, peer_registry: Arc<PeerRegistry>) {
        let mut reg = self.peer_registry.write().await;
        *reg = Some(peer_registry);
    }

    /// Set embedder.
    pub async fn set_embedder(&self, embedder: Arc<dyn Embedder>) {
        let mut emb = self.embedder.write().await;
        *emb = Some(embedder);
    }

    /// Registers an additional `FallbackChain` health source (composition root).
    pub fn register_capability_source<F>(&self, source: F)
    where
        F: Fn() -> xavier_ports::CapabilityHealth + Send + Sync + 'static,
    {
        let mut sources = self
            .capability_sources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sources.push(Arc::new(source));
    }

    /// Every live `FallbackChain` snapshot (retrieval, remote store, chain and
    /// any registered source), deduplicated by `port_name` and redacted.
    pub fn capability_snapshots(&self) -> Vec<xavier_ports::CapabilityHealth> {
        let mut capabilities = Vec::new();
        push_capability(
            &mut capabilities,
            crate::memory::hybrid_retrieval::retrieval_health_snapshot(),
        );
        #[cfg(feature = "byo-remote")]
        if let Some(store) = self.byo_store.get() {
            push_capability(&mut capabilities, store.health_snapshot());
        }
        #[cfg(feature = "chain-bridge")]
        if let Some(gate) = self.market_gate.get() {
            push_capability(&mut capabilities, gate.health_snapshot());
        }
        let sources = self
            .capability_sources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        for source in sources {
            push_capability(&mut capabilities, source());
        }
        capabilities
    }

    /// Get status.
    pub async fn get_status(&self) -> HealthStatus {
        self.current_status.read().await.clone()
    }

    /// Run checks.
    pub async fn run_checks(&self) -> HealthStatus {
        let system = match sysinfo::System::new_all() {
            Ok(mut sys_info) => self.check_system(&mut sys_info).await,
            Err(err) => {
                tracing::warn!("Failed to initialize sysinfo System: {err}");
                SystemHealth {
                    cpu_usage: 0.0,
                    ram_usage_percent: 0.0,
                    disk_usage_percent: 0.0,
                    uptime_secs: sysinfo::System::uptime().unwrap_or(0),
                    status: HealthLevel::Degraded,
                }
            }
        };
        let database = self.check_database().await;
        let embedding = self.check_embedding().await;
        let llm = self.check_llm().await;
        let vector_db = self.check_vector_db().await;
        let mesh = self.check_mesh().await;
        let tgd_consolidation = self.check_tgd_progress().await;

        let mut status = HealthLevel::Healthy;
        // Critical failures: system or database. Embedding/LLM failures only degrade the system.
        if system.status == HealthLevel::Unhealthy || database.status == HealthLevel::Unhealthy {
            status = HealthLevel::Unhealthy;
        } else if system.status == HealthLevel::Degraded
            || database.status == HealthLevel::Degraded
            || embedding.status == HealthLevel::Unhealthy
            || embedding.status == HealthLevel::Degraded
            || llm.status == HealthLevel::Unhealthy
            || llm.status == HealthLevel::Degraded
            || mesh.status == HealthLevel::Degraded
            || tgd_consolidation_level(tgd_consolidation.as_ref()) != HealthLevel::Healthy
        {
            status = HealthLevel::Degraded;
        }

        let mode = SYSTEM_ALERTS.get_mode();

        let mut new_status = HealthStatus {
            timestamp: Timestamp::now(),
            status,
            version: env!("CARGO_PKG_VERSION").to_string(),
            degraded_reasons: Vec::new(),
            mode,
            system,
            database,
            embedding,
            llm,
            vector_db,
            mesh,
            tgd_consolidation,
            capabilities: self.capability_snapshots(),
        };
        new_status.degraded_reasons = new_status.compute_degraded_reasons();

        // Notify if status changed
        let previous_level = {
            let current = self.current_status.read().await;
            current.status.clone()
        };

        if new_status.status != previous_level {
            let (title, severity) = match new_status.status {
                HealthLevel::Healthy => ("System Health Restored", "success"),
                HealthLevel::Degraded => ("System Health Degraded", "warning"),
                HealthLevel::Unhealthy => ("System Health Critical", "error"),
            };
            let _ = NOTIFICATIONS
                .notify(
                    IslandId::System,
                    title,
                    &format!("System status is now {:?}", new_status.status),
                    severity,
                )
                .await;
        }

        // Auto-repair actions
        if new_status.database.fragmentation_percent > 30.0 {
            tracing::info!(
                "Auto-repair: High fragmentation ({:.1}%), running VACUUM...",
                new_status.database.fragmentation_percent
            );
            let config = crate::memory::sqlite_vec_store::VecSqliteStoreConfig::from_env();
            let project_id = crate::memory::sqlite_vec_store::project_id_for_path(&config.path);
            let _ = self
                .cm
                .with_conn(&project_id, |conn| {
                    conn.execute("VACUUM", [])?;
                    Ok(())
                })
                .await;
        }

        let auto_repair_enabled = std::env::var("XAVIER_MESH_AUTO_REPAIR")
            .map(|v| v != "0" && v.to_lowercase() != "false")
            .unwrap_or(true);

        if auto_repair_enabled {
            let mut attempts = self.peer_attempts.write().await;
            for peer in &new_status.mesh.peers {
                let attempt = attempts.get(&peer.node_id).copied().unwrap_or(0);
                let decision = should_retry_peer(peer.sync_lag_secs, attempt);

                match decision {
                    PeerRetryDecision::Healthy => {
                        attempts.remove(&peer.node_id);
                    }
                    PeerRetryDecision::RetryImmediately => {
                        attempts.insert(peer.node_id.clone(), attempt + 1);
                        tracing::info!(
                            "Auto-repair: High lag for peer {} ({}s), attempting reconnection hint...",
                            peer.node_id,
                            peer.sync_lag_secs
                        );
                    }
                    PeerRetryDecision::RetryWithBackoff { should_log } => {
                        attempts.insert(peer.node_id.clone(), attempt + 1);
                        if should_log {
                            tracing::info!(
                                "Auto-repair: High lag for peer {} ({}s), attempting reconnection hint...",
                                peer.node_id,
                                peer.sync_lag_secs
                            );
                        }
                    }
                    PeerRetryDecision::Stale => {
                        attempts.insert(peer.node_id.clone(), attempt + 1);
                        tracing::debug!(
                            "Auto-repair: Peer {} is stale (lag {}s > 7 days), skipping reconnection hint",
                            peer.node_id,
                            peer.sync_lag_secs
                        );
                    }
                }
            }
        }

        let mut current = self.current_status.write().await;
        *current = new_status.clone();
        new_status
    }

    async fn check_system(&self, sys: &mut sysinfo::System) -> SystemHealth {
        sys.refresh_cpu_usage();
        sys.refresh_memory();

        let cpu_usage = sys.global_cpu_usage();
        let total_memory = sys.total_memory();
        let used_memory = sys.used_memory();
        let ram_usage_percent = if total_memory > 0 {
            (used_memory as f32 / total_memory as f32) * 100.0
        } else {
            0.0
        };

        let mut disk_usage_percent = 0.0;
        if let Ok(disks) = sysinfo::Disks::new_with_refreshed_list() {
            if let Some(main_disk) = disks.iter().next() {
                let total = main_disk.total_space();
                let available = main_disk.available_space();
                if total > 0 {
                    disk_usage_percent = ((total - available) as f32 / total as f32) * 100.0;
                }
            }
        }

        let uptime_secs = sysinfo::System::uptime().unwrap_or(0);

        // Thresholds shared with `compute_degraded_reasons`: if they diverged, a
        // reason could contradict the aggregate status that produced it.
        let mut status = HealthLevel::Healthy;
        for (value, degraded_pct, unhealthy_pct) in [
            (cpu_usage, CPU_DEGRADED_PCT, CPU_UNHEALTHY_PCT),
            (ram_usage_percent, RAM_DEGRADED_PCT, RAM_UNHEALTHY_PCT),
            (disk_usage_percent, DISK_DEGRADED_PCT, DISK_UNHEALTHY_PCT),
        ] {
            let level = host_resource_level(value, degraded_pct, unhealthy_pct);
            if level == HealthLevel::Unhealthy {
                status = HealthLevel::Unhealthy;
            } else if level == HealthLevel::Degraded && status == HealthLevel::Healthy {
                status = HealthLevel::Degraded;
            }
        }

        SystemHealth {
            cpu_usage,
            ram_usage_percent,
            disk_usage_percent,
            uptime_secs,
            status,
        }
    }

    /// Realiza una verificacion rapida y de solo lectura de los indices FTS.
    /// Se limita con busy_timeout para no bloquear las comprobaciones de salud.
    pub fn probe_fts_integrity(conn: &rusqlite::Connection) -> (bool, Option<String>) {
        let _ = conn.busy_timeout(Duration::from_millis(50));

        let mut stmt = match conn.prepare(
        "SELECT name FROM sqlite_master WHERE type='table' AND (sql LIKE '%USING fts5%' OR sql LIKE '%USING fts4%')"
    ) {
        Ok(s) => s,
        Err(e) => return (false, Some(format!("Error consultando tablas FTS: {}", e))),
    };

        let fts_tables: Vec<String> = match stmt.query_map([], |row| row.get(0)) {
            Ok(rows) => rows.filter_map(|r| r.ok()).collect(),
            Err(e) => return (false, Some(format!("Error listando tablas FTS: {}", e))),
        };

        if fts_tables.is_empty() {
            return (true, None);
        }

        for table in fts_tables {
            let query = format!(
                "SELECT count(*) FROM \"{}\" WHERE \"{}\" MATCH 'a*'",
                table, table
            );
            if let Err(e) = conn.query_row(&query, [], |r| r.get::<_, i64>(0)) {
                return (
                    false,
                    Some(format!("Indice FTS corrupto en tabla '{}': {}", table, e)),
                );
            }
        }

        (true, None)
    }

    async fn check_database(&self) -> DbHealth {
        // El monitor corre cada 60 s: `PRAGMA integrity_check` COMPLETO sobre esta base (991 MB,
        // 253k paginas) cuesta una barbaridad y se ejecutaba en cada vuelta. Se usa `quick_check`,
        // que detecta la corrupcion real a una fraccion del coste.
        let mut integrity_ok = false;
        let mut integrity_verified = false;
        let mut fts_ok = true;
        let mut fts_detail = None;
        let mut fragmentation_percent = 0.0;
        let mut page_count = 0;

        let config = crate::memory::sqlite_vec_store::VecSqliteStoreConfig::from_env();
        let project_id = crate::memory::sqlite_vec_store::project_id_for_path(&config.path);

        // La integridad se verifica en una conexion EFIMERA de solo lectura, no en una del pool
        // (#2479): una conexion reutilizada del pool reportaba de forma intermitente
        // "malformed inverted index" en memory_fts mientras que cualquier conexion nueva sobre
        // la misma base daba `ok`. El estado por-conexion (transaccion abierta / estructura FTS5
        // cacheada) no debe hacerse pasar por corrupcion en disco.
        let db_path = config.path.clone();
        let fresh = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let conn = rusqlite::Connection::open_with_flags(
                &db_path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            conn.busy_timeout(Duration::from_millis(2000))?;
            let integrity: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
            let (f_ok, f_detail) = Self::probe_fts_integrity(&conn);
            Ok((integrity, f_ok, f_detail))
        })
        .await
        .map_err(anyhow::Error::from)
        .and_then(|r| r);

        let pooled = self
            .cm
            .with_conn(&project_id, |conn| {
                if !conn.is_autocommit() {
                    // Una conexion devuelta al pool con transaccion abierta es una fuga.
                    tracing::warn!("conexion del pool con transaccion abierta (posible fuga)");
                }
                let pc: u32 = conn.query_row("PRAGMA page_count", [], |r| r.get(0))?;
                let fc: u32 = conn.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;

                let frag = if pc > 0 {
                    (fc as f32 / pc as f32) * 100.0
                } else {
                    0.0
                };

                Ok((frag, pc))
            })
            .await;

        let res = match (fresh, pooled) {
            (Ok((integrity, f_ok, f_detail)), Ok((frag, pc))) => {
                Ok((integrity, frag, pc, f_ok, f_detail))
            }
            (Err(e), _) | (_, Err(e)) => Err(e),
        };

        match res {
            Ok((integrity, frag, pc, f_ok, f_detail)) => {
                integrity_verified = true;
                integrity_ok = integrity == "ok";
                if !integrity_ok {
                    tracing::error!(detalle = %integrity, "integridad de la base comprometida");
                }
                fts_ok = f_ok;
                fts_detail = f_detail;
                if !fts_ok {
                    tracing::error!(
                        detail = ?fts_detail,
                        "indice FTS malformado o corrupto detectado en health check"
                    );
                }
                fragmentation_percent = frag;
                page_count = pc;
            }
            Err(e) => {
                // NO se pudo verificar. Se registra y se marca degradado, no corrupto.
                tracing::warn!(error = %e, "no se pudo verificar la integridad de la base");
            }
        }

        let mut wal_size_bytes = 0;
        let wal_path = config.path.clone();
        let mut os_str = wal_path.into_os_string();
        os_str.push("-wal");
        let wal_path = std::path::PathBuf::from(os_str);
        if let Ok(metadata) = std::fs::metadata(wal_path) {
            wal_size_bytes = metadata.len();
        }

        let status = db_status_from(
            integrity_verified,
            integrity_ok,
            fts_ok,
            fragmentation_percent,
            wal_size_bytes,
        );

        DbHealth {
            integrity_ok,
            integrity_verified,
            fts_ok,
            fts_detail,
            fragmentation_percent,
            wal_size_bytes,
            page_count,
            status,
        }
    }

    async fn check_embedding(&self) -> EmbeddingHealth {
        let provider = std::env::var("XAVIER_EMBEDDER").unwrap_or_else(|_| "openai".into());
        let model = std::env::var("XAVIER_EMBEDDING_MODEL").unwrap_or_else(|_| "unknown".into());
        let mut latency_ms = 0;
        let mut status = HealthLevel::Healthy;
        let mut available = true;

        let embedder_opt = self.embedder.read().await;
        if let Some(ref embedder) = *embedder_opt {
            let start = std::time::Instant::now();
            // Bounded: an unreachable/misconfigured embedding endpoint must
            // not hang the periodic health-check loop. Reuses the same short,
            // configurable budget as the memory add/search fallback paths.
            match tokio::time::timeout(
                crate::memory::embedder::embedding_timeout(),
                embedder.encode("health check ping"),
            )
            .await
            {
                Ok(Ok(_)) => {
                    latency_ms = start.elapsed().as_millis() as u64;
                    if latency_ms > 3000 {
                        status = HealthLevel::Degraded;
                    }
                }
                Ok(Err(_)) => {
                    status = HealthLevel::Unhealthy;
                    available = false;
                }
                Err(_) => {
                    // Timed out: unavailable, but memory itself stays
                    // operational via lexical/FTS — only degrade, never
                    // escalate the whole node to Unhealthy for this alone.
                    status = HealthLevel::Degraded;
                    available = false;
                }
            }
        } else {
            // Si el embedder no está configurado o inicializado, el estado del subsistema es Degraded
            status = HealthLevel::Degraded;
            available = false;
        }

        let cache = embedder_opt.as_ref().and_then(|e| e.cache_metrics());

        EmbeddingHealth {
            provider,
            model,
            latency_ms,
            error_rate: 0.0,
            status,
            available,
            cache,
        }
    }

    async fn check_llm(&self) -> LlmHealth {
        let config = crate::agents::provider::ModelProviderConfig::from_env();
        if let Some(h) = llm_health_unconfigured(&config) {
            return h;
        }
        let provider = config.provider_label.clone();
        let api_key = config.api_key_state().to_string();
        let endpoint = redacted_llm_endpoint(&config);

        let model = config.model.clone();
        let mut p = config.probe().await;

        if (config.provider_mode == crate::agents::provider::types::ProviderMode::Local
            || config.provider_mode == crate::agents::provider::types::ProviderMode::ManagedLocal)
            && p.reachability
                != crate::agents::provider::types::ProviderReachability::ConfiguredAndReachable
        {
            if let Some(url) = &config.get_resolved_base_url() {
                let trimmed = url.trim_end_matches('/');
                let base = trimmed.trim_end_matches("/v1");
                let legacy_url = format!("{}/api/version", base);
                if let Ok(resp) = self.http_client.get(&legacy_url).send().await {
                    if resp.status().is_success() {
                        p.reachability = crate::agents::provider::types::ProviderReachability::ConfiguredAndReachable;
                    }
                }
            }
        }

        let reachable = p.reachability
            == crate::agents::provider::types::ProviderReachability::ConfiguredAndReachable;
        let mut status = HealthLevel::Healthy;

        if reachable {
            let mut fail_count = self.llm_failure_count.write().await;
            *fail_count = 0;
        } else {
            let mut fail_count = self.llm_failure_count.write().await;
            *fail_count += 1;
            if *fail_count >= 3 {
                SYSTEM_ALERTS.push_alert(
                    "ERROR",
                    &format!("LLM provider '{provider}' is not responding; degraded mode"),
                    "llm",
                );
                status = HealthLevel::Unhealthy;
            } else {
                status = HealthLevel::Degraded;
            }
        }

        let mut error = (!reachable)
            .then(|| format!("LLM provider '{provider}' is not reachable at {endpoint}"));
        if p.model_listed == Some(false) {
            status = HealthLevel::Degraded;
            error = Some(format!(
                "model '{model}' is not listed by {provider} at {endpoint}"
            ));
        }

        LlmHealth {
            provider,
            model,
            endpoint,
            reachable,
            status,
            configured: true,
            api_key,
            model_available: p.model_listed,
            error,
        }
    }

    async fn check_vector_db(&self) -> VectorDbHealth {
        let settings = crate::settings::XavierSettings::current();
        let backend = settings.memory.backend.clone();
        let config = crate::memory::sqlite_vec_store::VecSqliteStoreConfig::from_env();
        let path = config.path.to_string_lossy().to_string();

        VectorDbHealth {
            backend,
            path,
            status: HealthLevel::Healthy,
        }
    }

    async fn check_tgd_progress(&self) -> Option<crate::tgd::consolidation::ProgressReport> {
        let prg_opt = self.tgd_progress.read().await;
        if let Some(ref prg) = *prg_opt {
            Some(prg.read().await.clone())
        } else {
            None
        }
    }

    async fn check_mesh(&self) -> MeshHealth {
        let mut peer_healths = vec![];

        // El disco es la FUENTE DE VERDAD: tanto la API HTTP como el CLI (`mesh join`,
        // `mesh add-peer`) persisten ahi. El registro en memoria es un snapshot del arranque
        // (src/cli/server.rs set_peer_registry) y quedaba desactualizado: emparejar por CLI
        // no se reflejaba en /health hasta reiniciar el nodo. Se prefiere el disco.
        let loaded_registry = PeerRegistry::load().ok();
        let reg_opt = self.peer_registry.read().await;

        let peers: Vec<&PeerInfo> = if let Some(ref registry) = loaded_registry {
            registry.list_peers()
        } else if let Some(ref registry) = *reg_opt {
            registry.list_peers()
        } else {
            vec![]
        };

        let active_peers = peers.len();

        for peer in peers {
            let now = Timestamp::now().as_second();
            let lag = peer_lag_secs(peer, now);

            peer_healths.push(PeerHealth {
                node_id: peer.node_id.to_string(),
                connectivity_ok: lag < 60, // 1 minute threshold for mesh connectivity alert
                sync_lag_secs: lag,
                trust_score: 1.0,
                is_stale: lag > 604800,
            });
        }

        let mut status = HealthLevel::Healthy;
        if peer_healths.iter().any(|p| !p.connectivity_ok) {
            status = HealthLevel::Degraded;
        }

        MeshHealth {
            active_peers,
            peers: peer_healths,
            status,
            // Background monitor without settings context: report unmeasured.
            maturity: MeshMaturityReport::unmeasured(),
        }
    }

    /// Spawn.
    pub fn spawn(self: Arc<Self>) {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            loop {
                interval.tick().await;
                let _ = self.run_checks().await;
            }
        });
    }
}

pub static HEALTH: std::sync::LazyLock<Arc<HealthMonitor>> =
    std::sync::LazyLock::new(|| Arc::new(HealthMonitor::new(ConnectionManager::global())));

/// Segundos de desfase de un peer respecto a `now`.
///
/// `last_seen_at` puede ser `None` (peer emparejado pero aun sin handshake verificado): en ese
/// caso se usa `added_at` como referencia. Nunca se usa `0` como sustituto, que producia un lag
/// absurdo (~1.79e9 s) y marcaba el mesh como `degraded` de forma permanente.
fn peer_lag_secs(peer: &PeerInfo, now: i64) -> u64 {
    let reference = peer.last_seen_at.unwrap_or(peer.added_at);
    if reference > 0 {
        (now - reference).max(0) as u64
    } else {
        0
    }
}

/// Endpoint of the configured LLM provider with any URL credentials removed.
fn redacted_llm_endpoint(config: &crate::agents::provider::ModelProviderConfig) -> String {
    let raw_endpoint = config
        .base_url
        .clone()
        .unwrap_or_else(|| "none".to_string());
    if let Ok(mut u) = url::Url::parse(&raw_endpoint) {
        let _ = u.set_username("");
        let _ = u.set_password(None);
        u.to_string()
    } else {
        raw_endpoint
    }
}

/// True when no LLM was chosen at all: the provider is disabled, or it is the
/// local/managed-local provider with no model set. Pure: reads no env.
fn llm_left_unset_by_choice(config: &crate::agents::provider::ModelProviderConfig) -> bool {
    use crate::agents::provider::types::ProviderMode;
    match config.provider_mode {
        ProviderMode::Disabled => true,
        ProviderMode::Local | ProviderMode::ManagedLocal => config.model.trim().is_empty(),
        ProviderMode::Cloud => false,
    }
}

/// Health for a provider that has no usable model/key, or `None` when the
/// provider is configured and must be probed. Pure: reads no env.
///
/// Xavier ships no default LLM: each user picks their own model and provider.
/// "No LLM chosen" (provider disabled, or the default local provider with no
/// model) is therefore a valid setup, not a failure: it is reported as
/// information (`configured: false` plus the setup hint in `error`) and does
/// NOT degrade the node or appear in `degraded_reasons`.
///
/// A provider the user DID pick but left incomplete (e.g. a hosted provider
/// whose API key never reached the process) is a real failure: every call
/// would fail, so it stays `Degraded`.
fn llm_health_unconfigured(
    config: &crate::agents::provider::ModelProviderConfig,
) -> Option<LlmHealth> {
    let reason = config.unconfigured_reason()?;
    let status = if llm_left_unset_by_choice(config) {
        HealthLevel::Healthy
    } else {
        HealthLevel::Degraded
    };
    Some(LlmHealth {
        provider: config.provider_label.clone(),
        model: String::new(),
        endpoint: redacted_llm_endpoint(config),
        reachable: false,
        status,
        configured: false,
        api_key: config.api_key_state().to_string(),
        model_available: None,
        error: Some(reason),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_status_no_verificada_no_es_corrupcion() {
        // El caso que rompia: no se pudo comprobar -> Degraded, jamas Unhealthy.
        assert_eq!(
            db_status_from(false, false, true, 1.0, 0),
            HealthLevel::Degraded
        );
        // Y una base verificada y sana es Healthy.
        assert_eq!(
            db_status_from(true, true, true, 1.2, 6_439_592),
            HealthLevel::Healthy
        );
    }

    #[test]
    fn db_status_corrupcion_confirmada_es_unhealthy() {
        assert_eq!(
            db_status_from(true, false, true, 1.0, 0),
            HealthLevel::Unhealthy
        );
    }

    #[test]
    fn db_status_umbrales_de_fragmentacion_y_wal() {
        assert_eq!(
            db_status_from(true, true, true, 45.0, 0),
            HealthLevel::Degraded
        );
        assert_eq!(
            db_status_from(true, true, true, 70.0, 0),
            HealthLevel::Unhealthy
        );
        assert_eq!(
            db_status_from(true, true, true, 0.0, 300 * 1024 * 1024),
            HealthLevel::Degraded
        );
        assert_eq!(
            db_status_from(true, true, true, 0.0, 2 * 1024 * 1024 * 1024),
            HealthLevel::Unhealthy
        );
    }

    #[test]
    fn test_peer_lag_secs_uses_added_at_when_never_seen() {
        let mut peer = crate::mesh::PeerInfo {
            node_id: crate::mesh::node::NodeId("xv1-test".into()),
            alias: None,
            endpoint_url: "http://localhost:8006".into(),
            public_key_hex: String::new(),
            added_at: 1_000,
            last_seen_at: None,
            sync_enabled: true,
            is_cloud: false,
            iroh_addr: None,
            shared_workspace_ids: Vec::new(),
            shared_workspace_tokens: std::collections::HashMap::new(),
            capabilities: Vec::new(),
        };
        // Nunca visto: referencia = added_at, NO 0 (que daria lag ~1.79e9 y "degraded" eterno).
        assert_eq!(peer_lag_secs(&peer, 1_060), 60);
        // Recien emparejado: el mesh debe salir sano.
        assert!(peer_lag_secs(&peer, 1_030) < 60);

        // Con last_seen_at presente manda last_seen_at.
        peer.last_seen_at = Some(2_000);
        assert_eq!(peer_lag_secs(&peer, 2_010), 10);

        // added_at 0 (registro incompleto) no produce lag negativo ni absurdo.
        peer.added_at = 0;
        peer.last_seen_at = None;
        assert_eq!(peer_lag_secs(&peer, 5_000), 0);
    }

    #[test]
    fn test_health_status_default() {
        let status = HealthStatus::default();
        assert_eq!(status.status, HealthLevel::Healthy);
        assert_eq!(status.system.status, HealthLevel::Healthy);
        assert_eq!(status.database.status, HealthLevel::Healthy);
    }

    #[tokio::test]
    async fn test_peer_health_stale_flag() {
        let peer_normal = PeerHealth {
            node_id: "node1".into(),
            connectivity_ok: true,
            sync_lag_secs: 100,
            trust_score: 1.0,
            is_stale: false,
        };
        assert!(!peer_normal.is_stale);

        let peer_stale = PeerHealth {
            node_id: "node2".into(),
            connectivity_ok: false,
            sync_lag_secs: 700_000, // > 7 days (604800)
            trust_score: 1.0,
            is_stale: 700_000 > 604800,
        };
        assert!(peer_stale.is_stale);
    }

    #[tokio::test]
    async fn test_health_monitor_initial_state() {
        let cm = ConnectionManager::global();
        let monitor = HealthMonitor::new(cm);
        let status = monitor.get_status().await;
        assert_eq!(status.status, HealthLevel::Healthy);
    }

    #[test]
    fn fts_probe_healthy_db_true() {
        let dir = tempfile::tempdir().expect("tempdir failed");
        let db_path = dir.path().join("test_healthy.db");
        let conn = rusqlite::Connection::open(&db_path).expect("open db failed");

        conn.execute(
            "CREATE VIRTUAL TABLE memory_fts USING fts5(id UNINDEXED, path, content, code_tokens);",
            [],
        )
        .expect("create fts table failed");

        conn.execute(
            "INSERT INTO memory_fts (id, path, content, code_tokens) VALUES ('1', '/a.rs', 'hello world', 'tok1');",
            [],
        )
        .expect("insert failed");

        let (fts_ok, fts_detail) = HealthMonitor::probe_fts_integrity(&conn);
        assert!(fts_ok, "expected fts_ok to be true for healthy db");
        assert!(
            fts_detail.is_none(),
            "expected fts_detail to be None for healthy db"
        );
    }

    #[test]
    fn fts_probe_reports_corruption() {
        let dir = tempfile::tempdir().expect("tempdir failed");
        let db_path = dir.path().join("test_corrupt.db");
        let conn = rusqlite::Connection::open(&db_path).expect("open db failed");

        conn.execute(
            "CREATE VIRTUAL TABLE memory_fts USING fts5(id UNINDEXED, path, content, code_tokens);",
            [],
        )
        .expect("create fts table failed");

        conn.execute(
            "INSERT INTO memory_fts (id, path, content, code_tokens) VALUES ('1', '/a.rs', 'hello world', 'tok1');",
            [],
        )
        .expect("insert failed");

        // Simular corrupcion tirando la tabla shadow memory_fts_idx
        conn.execute("DROP TABLE memory_fts_idx;", [])
            .expect("drop shadow table failed");

        let (fts_ok, fts_detail) = HealthMonitor::probe_fts_integrity(&conn);
        assert!(!fts_ok, "expected fts_ok to be false for corrupted fts db");
        assert!(
            fts_detail.is_some(),
            "expected fts_detail to contain error detail"
        );
    }

    #[test]
    fn test_tgd_consolidation_stalled_degrades_health_status() {
        let mut status = HealthStatus::default();
        status.tgd_consolidation = Some(crate::tgd::consolidation::ProgressReport {
            status: "stalled".to_string(),
            reason: "cycle exceeded 1800".to_string(),
            ..Default::default()
        });
        status.status = tgd_consolidation_level(status.tgd_consolidation.as_ref());
        assert_eq!(status.status, HealthLevel::Degraded);

        let reasons = status.compute_degraded_reasons();
        assert!(
            reasons.contains(&"subsystem:tgd_consolidation".to_string()),
            "degraded reasons must contain subsystem:tgd_consolidation, got: {reasons:?}"
        );
    }

    #[test]
    fn test_tgd_consolidation_failed_degrades_health_status() {
        let mut status = HealthStatus::default();
        status.tgd_consolidation = Some(crate::tgd::consolidation::ProgressReport {
            status: "failed".to_string(),
            reason: "database lock timeout".to_string(),
            ..Default::default()
        });
        status.status = tgd_consolidation_level(status.tgd_consolidation.as_ref());
        assert_eq!(status.status, HealthLevel::Degraded);

        let reasons = status.compute_degraded_reasons();
        assert!(
            reasons.contains(&"subsystem:tgd_consolidation".to_string()),
            "degraded reasons must contain subsystem:tgd_consolidation, got: {reasons:?}"
        );
    }

    #[test]
    fn test_tgd_consolidation_completed_stays_healthy() {
        let mut status = HealthStatus::default();
        status.tgd_consolidation = Some(crate::tgd::consolidation::ProgressReport {
            status: "completed".to_string(),
            reason: String::new(),
            processed: 10,
            total: 10,
            ..Default::default()
        });
        status.status = tgd_consolidation_level(status.tgd_consolidation.as_ref());
        assert_eq!(status.status, HealthLevel::Healthy);

        let reasons = status.compute_degraded_reasons();
        assert!(
            reasons.is_empty(),
            "completed consolidation must have empty degraded reasons, got: {reasons:?}"
        );
    }

    #[test]
    fn test_tgd_consolidation_empty_default_stays_healthy() {
        let mut status = HealthStatus::default();
        status.tgd_consolidation = Some(crate::tgd::consolidation::ProgressReport::default());
        status.status = tgd_consolidation_level(status.tgd_consolidation.as_ref());
        assert_eq!(status.status, HealthLevel::Healthy);

        let reasons = status.compute_degraded_reasons();
        assert!(
            reasons.is_empty(),
            "empty default consolidation must have empty degraded reasons, got: {reasons:?}"
        );

        // Also test None
        status.tgd_consolidation = None;
        status.status = tgd_consolidation_level(status.tgd_consolidation.as_ref());
        assert_eq!(status.status, HealthLevel::Healthy);
        assert!(status.compute_degraded_reasons().is_empty());
    }

    #[test]
    fn check_llm_unconfigured_is_informational() {
        // Hand-built config: no env mutation, so this cannot race other tests.
        let mut config = crate::agents::provider::ModelProviderConfig::local_from_env();
        config.model = String::new();
        config.api_key = None;
        config.base_url = Some("http://user:secret@127.0.0.1:9/v1".to_string());

        let llm_health = llm_health_unconfigured(&config).expect("unconfigured");

        assert!(!llm_health.configured);
        // No default model is shipped, so "not configured" must not degrade the node.
        assert_eq!(llm_health.status, HealthLevel::Healthy);
        assert!(llm_health
            .error
            .as_deref()
            .is_some_and(|e| e.contains("XAVIER_LOCAL_LLM_MODEL")));
        assert_eq!(llm_health.api_key, "unset");
        assert!(!llm_health.endpoint.contains("secret"));
    }

    #[test]
    fn check_llm_configured_is_probed() {
        let mut config = crate::agents::provider::ModelProviderConfig::local_from_env();
        config.model = "test-model".to_string();
        config.base_url = Some("http://127.0.0.1:9/v1".to_string());
        assert!(llm_health_unconfigured(&config).is_none());
    }

    #[test]
    fn unconfigured_llm_does_not_add_degraded_reason() {
        let mut config = crate::agents::provider::ModelProviderConfig::local_from_env();
        config.model = String::new();
        config.base_url = Some("http://127.0.0.1:9/v1".to_string());

        // Overall status must be non-healthy, otherwise compute_degraded_reasons
        // returns early and this test could not fail.
        let status = HealthStatus {
            status: HealthLevel::Degraded,
            llm: llm_health_unconfigured(&config).expect("unconfigured"),
            ..Default::default()
        };

        assert!(!status.llm.configured);
        assert!(
            !status
                .compute_degraded_reasons()
                .iter()
                .any(|r| r == "subsystem:llm"),
            "an unconfigured LLM is information, not a degraded subsystem"
        );
    }

    #[test]
    fn chosen_hosted_provider_without_api_key_stays_degraded() {
        use crate::agents::provider::types::ProviderMode;
        let mut config = crate::agents::provider::ModelProviderConfig::local_from_env();
        config.provider_mode = ProviderMode::Cloud;
        config.provider_label = "openrouter".to_string();
        config.model = "some/model".to_string();
        config.api_key = None;
        config.lease_config = None;

        let llm = llm_health_unconfigured(&config).expect("missing key is unconfigured");
        assert!(!llm.configured);
        assert_eq!(llm.status, HealthLevel::Degraded);

        let status = HealthStatus {
            status: HealthLevel::Degraded,
            llm,
            ..Default::default()
        };
        assert!(status
            .compute_degraded_reasons()
            .iter()
            .any(|r| r == "subsystem:llm"));
    }

    #[test]
    fn disabled_provider_is_informational() {
        use crate::agents::provider::types::ProviderMode;
        let mut config = crate::agents::provider::ModelProviderConfig::local_from_env();
        config.provider_mode = ProviderMode::Disabled;
        config.model = String::new();
        let llm = llm_health_unconfigured(&config).expect("disabled is unconfigured");
        assert_eq!(llm.status, HealthLevel::Healthy);
    }

    #[test]
    fn capabilities_are_omitted_when_empty_and_tolerated_when_absent() {
        // Backward compatibility (ADR-019): no registered chain -> no new key.
        let status = HealthStatus::default();
        let json = serde_json::to_value(&status).expect("serialize");
        assert!(
            json.get("capabilities").is_none(),
            "empty capabilities must not change the /health payload, got: {json}"
        );

        // A payload from an older node (no `capabilities`) still parses.
        let old: HealthStatus = serde_json::from_value(json).expect("old payload parses");
        assert!(old.capabilities.is_empty());
    }

    #[test]
    fn capabilities_report_degraded_fallback_chain() {
        let mut status = HealthStatus::default();
        status.capabilities.push(xavier_ports::CapabilityHealth {
            port_name: "remote_pack_store".to_string(),
            state: xavier_ports::SubsystemHealthState::Degraded,
            active_adapter: Some("cpanel-byo".to_string()),
            degraded_reason: Some("primary unavailable; failing over to 'cpanel-byo'".to_string()),
            adapters: Vec::new(),
        });
        let json = serde_json::to_value(&status).expect("serialize");
        assert_eq!(json["capabilities"][0]["state"], "degraded");
        assert_eq!(json["capabilities"][0]["active_adapter"], "cpanel-byo");

        let back: HealthStatus = serde_json::from_value(json).expect("roundtrip");
        assert_eq!(back.capabilities, status.capabilities);
    }

    #[test]
    fn fasec_health_capabilities_always_include_the_retrieval_chain() {
        let monitor = HealthMonitor::new(ConnectionManager::global());
        let capabilities = monitor.capability_snapshots();
        let retrieval = capabilities
            .iter()
            .find(|cap| cap.port_name == "retrieval_reranker")
            .expect("retrieval capability must be exposed");
        assert_eq!(
            retrieval.active_adapter.as_deref(),
            Some("lexical-window-deterministic")
        );
        assert_eq!(
            retrieval.state,
            xavier_ports::SubsystemHealthState::Healthy
        );
    }

    #[test]
    fn fasec_health_capabilities_expose_registered_chains_without_secrets() {
        let monitor = HealthMonitor::new(ConnectionManager::global());
        monitor.register_capability_source(|| xavier_ports::CapabilityHealth {
            port_name: "swal_chain_verifier".to_string(),
            state: xavier_ports::SubsystemHealthState::FailClosed,
            active_adapter: None,
            degraded_reason: Some(
                "node http://user:super-secret-pass@127.0.0.1:8545 Authorization: Bearer tok_live_12345 failed token=abc123"
                    .to_string(),
            ),
            adapters: vec![xavier_ports::AdapterHealthSnapshot {
                adapter_id: "swal-node-primary".to_string(),
                circuit_state: "open".to_string(),
                consecutive_failures: 3,
                total_successes: 0,
                total_failures: 3,
                last_error: Some("Bearer tok_live_12345 api_key=sk-test-secret".to_string()),
            }],
        });
        let capabilities = monitor.capability_snapshots();
        let chain = capabilities
            .iter()
            .find(|cap| cap.port_name == "swal_chain_verifier")
            .expect("registered chain capability must be exposed");
        let json = serde_json::to_string(chain).expect("serialize");
        for secret in [
            "super-secret-pass",
            "tok_live_12345",
            "abc123",
            "sk-test-secret",
        ] {
            assert!(
                !json.contains(secret),
                "secret {secret:?} leaked into /health capabilities: {json}"
            );
        }
        assert!(json.contains("[redacted]"));
        assert!(json.contains("token=[redacted]"));
        // The same capabilities are exported under the `capabilities` key.
        let status = HealthStatus {
            capabilities,
            ..Default::default()
        };
        let status_json = serde_json::to_value(&status).expect("serialize status");
        assert_eq!(
            status_json["capabilities"][0]["port_name"],
            "retrieval_reranker"
        );
        assert!(status_json["capabilities"]
            .as_array()
            .expect("array")
            .iter()
            .any(|cap| cap["port_name"] == "swal_chain_verifier"));
    }
}
