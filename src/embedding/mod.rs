//! Text embedding generation module
//!
//! Aggregates and re-exports the sub-modules within this module,
//! providing the public API surface for module consumers.
use crate::embedding::fallback::FallbackEmbedder;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;

use crate::domain::cycle_breaks::w30_04::SYSTEM_ALERTS;
use async_trait::async_trait;
use thiserror::Error;
use tracing::info;

pub mod cache;
pub mod downloader;
pub mod fallback;
pub mod gllm;
pub mod ollama;
pub mod openai;
pub mod pipeline;
pub mod selector;

pub const DIMENSION_768: usize = 768;

pub static EMBEDDING_ERROR_COUNT: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

pub fn increment_embedding_error_count() {
    EMBEDDING_ERROR_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

pub fn get_embedding_error_count() -> u64 {
    EMBEDDING_ERROR_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

const DEFAULT_LOCAL_EMBEDDING_ENDPOINT: &str = "http://localhost:11434/v1/embeddings";
const DEFAULT_LOCAL_EMBEDDING_MODEL: &str = "embeddinggemma";
const DEFAULT_CLOUD_EMBEDDING_ENDPOINT: &str = "https://api.openai.com/v1/embeddings";
const DEFAULT_CLOUD_EMBEDDING_MODEL: &str = "text-embedding-3-small";

#[derive(Debug, Error)]
pub enum EmbeddingError {
    #[error("embedding provider configuration error: {0}")]
    Config(String),
    #[error("embedding network error: {0}")]
    Network(String),
    #[error("embedding parse error: {0}")]
    Parse(String),
}

/// Returns a list of available (compiled-in / supported) embedder backend names.
pub fn available_embedders() -> Vec<&'static str> {
    let mut backends = vec!["ollama", "openai", "local", "cloud", "auto", "disabled"];
    if cfg!(any(feature = "local-gllm", feature = "local-gllm-cuda")) {
        backends.push("gllm");
        backends.push("local-gllm");
    }
    backends
}

/// Validates requested embedder backend name and returns a fail-fast error if unknown/uncompiled.
pub fn resolve_embedder(name: &str) -> Result<String, EmbeddingError> {
    let trimmed = name.trim().to_ascii_lowercase();
    let available = available_embedders();
    if available.contains(&trimmed.as_str())
        || trimmed == "openai-compatible"
        || trimmed == "openrouter"
        || trimmed == "local_gllm"
        || trimmed == "local-gllm"
        || trimmed == "gllm"
    {
        Ok(trimmed)
    } else {
        Err(EmbeddingError::Config(format!(
            "embedder '{}' not compiled in; available: [{}]",
            name.trim(),
            available.join(", ")
        )))
    }
}

#[async_trait]
pub trait Embedder: Send + Sync {
    async fn encode(&self, text: &str) -> Result<Vec<f32>, EmbeddingError>;

    /// Live health probe that measures backend response latency in milliseconds.
    /// Standard implementation bypasses caches and tests liveness with "health_probe".
    async fn probe_health(&self) -> Result<f64, EmbeddingError> {
        let start = std::time::Instant::now();
        self.encode("health_probe").await?;
        Ok(start.elapsed().as_secs_f64() * 1000.0)
    }

    fn dimension(&self) -> usize;
    fn cache_metrics(&self) -> Option<cache::EmbeddingCacheMetrics> {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderMode {
    Local,
    LocalGllm,
    Cloud,
    Auto,
    Disabled,
}

impl ProviderMode {
    fn from_env(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "local" => Some(Self::Local),
            "local-gllm" | "local_gllm" | "gllm" => Some(Self::LocalGllm),
            "cloud" => Some(Self::Cloud),
            "auto" => Some(Self::Auto),
            "disabled" => Some(Self::Disabled),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiFlavor {
    OpenAICompatible,
    AnthropicCompatible,
}

impl ApiFlavor {
    fn from_env(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "openai-compatible" | "openai" => Some(Self::OpenAICompatible),
            "anthropic-compatible" | "anthropic" => Some(Self::AnthropicCompatible),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenAICompatibleConfig {
    endpoint: String,
    api_key: Option<String>,
    model: String,
    dimension: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GllmConfig {
    model: String,
    dimension: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OllamaConfig {
    endpoint: String,
    model: String,
    dimension: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EmbedderBackendConfig {
    Gllm(GllmConfig),
    OpenAICompatible(OpenAICompatibleConfig),
    Ollama(OllamaConfig),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EmbedderConfig {
    Fallback(Vec<EmbedderBackendConfig>),
    Noop,
    Invalid(String),
}

impl EmbedderConfig {
    /// From env.
    pub fn from_env() -> Self {
        if let Ok(explicit) = std::env::var("XAVIER_EMBEDDER") {
            let explicit_trimmed = explicit.trim();
            if !explicit_trimmed.is_empty() {
                if let Err(err) = resolve_embedder(explicit_trimmed) {
                    return Self::Invalid(err.to_string());
                }
            }
        }

        if let Ok(mode) = std::env::var("XAVIER_EMBEDDING_PROVIDER_MODE") {
            let mode_trimmed = mode.trim();
            if !mode_trimmed.is_empty() {
                if let Err(err) = resolve_embedder(mode_trimmed) {
                    return Self::Invalid(err.to_string());
                }
            }
        }

        if let Ok(provider) = std::env::var("XAVIER_EMBED_PROVIDER") {
            let provider_trimmed = provider.trim();
            if !provider_trimmed.is_empty() {
                if let Err(err) = resolve_embedder(provider_trimmed) {
                    return Self::Invalid(err.to_string());
                }
            }
        }

        let provider_mode = std::env::var("XAVIER_EMBEDDING_PROVIDER_MODE")
            .ok()
            .and_then(|value| ProviderMode::from_env(&value));
        let api_flavor = std::env::var("XAVIER_EMBEDDING_API_FLAVOR")
            .ok()
            .and_then(|value| ApiFlavor::from_env(&value))
            .unwrap_or(ApiFlavor::OpenAICompatible);

        let explicit_embedder = std::env::var("XAVIER_EMBEDDER")
            .ok()
            .map(|value| value.trim().to_ascii_lowercase());

        let embed_provider = std::env::var("XAVIER_EMBED_PROVIDER")
            .ok()
            .map(|value| value.trim().to_ascii_lowercase());

        if provider_mode == Some(ProviderMode::Disabled)
            || explicit_embedder.as_deref() == Some("disabled")
        {
            return Self::Noop;
        }

        if explicit_embedder.as_deref() == Some("gllm") {
            return Self::gllm_only();
        }

        // Honor an explicit embedder selection by building ONLY the requested backend.
        // Falling through to the generic chain meant a correctly configured backend still
        // waited on unrelated failing backends first: every `EmbeddingClient::from_env()`
        // call paid that startup failure (measured ~10s on the BELA node, gllm without a
        // matching local model) and embedder-dependent routes answered 504 to the client
        // even though the write had already been persisted server-side.
        match explicit_embedder.as_deref() {
            Some("openrouter") => {
                return Self::Fallback(vec![EmbedderBackendConfig::OpenAICompatible(
                    cloud_config(),
                )]);
            }
            Some("openai") | Some("openai-compatible") => {
                return Self::Fallback(vec![EmbedderBackendConfig::OpenAICompatible(
                    local_config(),
                )]);
            }
            Some("ollama") => {
                return Self::Fallback(vec![EmbedderBackendConfig::Ollama(ollama_config())]);
            }
            Some("cloud") => return Self::cloud_only(api_flavor),
            Some("local") => return Self::local_only(api_flavor),
            Some("auto") => return Self::auto_explicit(api_flavor),
            _ => {}
        }

        if api_flavor == ApiFlavor::AnthropicCompatible {
            return Self::Noop;
        }

        if let Some(ref provider) = embed_provider {
            if provider == "openrouter" {
                let mut backends = vec![EmbedderBackendConfig::OpenAICompatible(cloud_config())];
                backends.push(EmbedderBackendConfig::Ollama(ollama_config()));
                return Self::Fallback(backends);
            } else if provider == "ollama" {
                let mut backends = vec![EmbedderBackendConfig::Ollama(ollama_config())];
                if cloud_embedding_signal_present() {
                    backends.push(EmbedderBackendConfig::OpenAICompatible(cloud_config()));
                }
                return Self::Fallback(backends);
            }
        }

        match provider_mode {
            Some(ProviderMode::Local) => Self::local_only(api_flavor),
            Some(ProviderMode::LocalGllm) => Self::gllm_only(),
            Some(ProviderMode::Cloud) => Self::cloud_only(api_flavor),
            Some(ProviderMode::Auto) => Self::auto_explicit(api_flavor),
            Some(ProviderMode::Disabled) => Self::Noop,
            None => {
                let mut backends = vec![EmbedderBackendConfig::Ollama(ollama_config())];
                if cloud_embedding_signal_present() {
                    backends.push(EmbedderBackendConfig::OpenAICompatible(cloud_config()));
                }
                Self::Fallback(backends)
            }
        }
    }

    /// Whether every backend of this configuration is local (loopback endpoint,
    /// unix socket or in-process model). A single remote backend makes the
    /// whole chain non-local, since a fallback could send the text there.
    pub fn is_local_only(&self) -> bool {
        match self {
            Self::Noop | Self::Invalid(_) => true,
            Self::Fallback(backends) => backends.iter().all(|b| match b {
                EmbedderBackendConfig::Gllm(_) => true,
                EmbedderBackendConfig::Ollama(c) => endpoint_is_local(&c.endpoint),
                EmbedderBackendConfig::OpenAICompatible(c) => endpoint_is_local(&c.endpoint),
            }),
        }
    }

    /// Is configured.
    pub fn is_configured(&self) -> bool {
        !matches!(self, Self::Noop)
    }

    /// Active model name.
    pub fn active_model_name(&self) -> Option<String> {
        match self {
            Self::Fallback(backends) => {
                if let Some(backend) = backends.iter().next() {
                    match backend {
                        EmbedderBackendConfig::Gllm(cfg) => return Some(cfg.model.clone()),
                        EmbedderBackendConfig::OpenAICompatible(cfg) => {
                            return Some(cfg.model.clone())
                        }
                        EmbedderBackendConfig::Ollama(cfg) => return Some(cfg.model.clone()),
                    }
                }
                None
            }
            Self::Noop => Some("noop".to_string()),
            Self::Invalid(_) => None,
        }
    }

    /// Build sync embedder instance.
    ///
    /// Constructs an `Arc<dyn Embedder>` according to configured backends.
    /// If a configured Ollama/local backend model is not present in the local Ollama instance,
    /// `build_sync` probes available Ollama models via `probe_ollama_models()` and falls back
    /// to an available embedding-capable model (preferring `nomic-embed-text:latest`, then
    /// `mxbai-embed-large:latest`, then any model containing `embed`). A single `warn!` log
    /// is emitted without pushing to `SYSTEM_ALERTS`. An alert is pushed to `SYSTEM_ALERTS`
    /// only if all known embedding backends fail or are unreachable.
    pub fn build_sync(self) -> Result<Arc<dyn Embedder>, EmbeddingError> {
        match self {
            Self::Invalid(msg) => Err(EmbeddingError::Config(msg)),
            Self::Fallback(backends) => {
                let mut embedders: Vec<Arc<dyn Embedder>> = Vec::new();

                for mut backend in backends {
                    let mut is_ollama = false;
                    let mut configured_model = String::new();

                    match &backend {
                        EmbedderBackendConfig::Ollama(cfg) => {
                            is_ollama = true;
                            configured_model = cfg.model.clone();
                        }
                        EmbedderBackendConfig::OpenAICompatible(cfg)
                            if (cfg.endpoint.contains("11434")
                                || cfg.endpoint.contains("/api/embed"))
                                && cfg.api_key.is_none() =>
                        {
                            is_ollama = true;
                            configured_model = cfg.model.clone();
                        }
                        _ => {}
                    }

                    if is_ollama {
                        if let Some(models) = probe_ollama_models() {
                            let has_configured = models.iter().any(|m| {
                                m == &configured_model
                                    || m.starts_with(&format!("{}:", configured_model))
                            });

                            if !has_configured {
                                if let Some(fallback) = select_ollama_fallback_model(&models) {
                                    tracing::warn!(
                                        "embedding model '{}' not found — falling back to '{}'",
                                        configured_model,
                                        fallback
                                    );
                                    let fallback_dim = embedding_dimension_for_model(&fallback);
                                    match &mut backend {
                                        EmbedderBackendConfig::Ollama(cfg) => {
                                            cfg.model = fallback;
                                            cfg.dimension = fallback_dim;
                                        }
                                        EmbedderBackendConfig::OpenAICompatible(cfg) => {
                                            cfg.model = fallback;
                                            cfg.dimension = fallback_dim;
                                        }
                                        _ => {}
                                    }
                                } else {
                                    tracing::warn!(
                                        "embedding model '{}' not found and no suitable fallback model available in Ollama",
                                        configured_model
                                    );
                                    continue;
                                }
                            }
                        } else {
                            tracing::warn!(
                                "Ollama embedding backend probe failed or backend unreachable"
                            );
                            continue;
                        }
                    }

                    match build_backend(backend) {
                        Ok(embedder) => embedders.push(embedder),
                        Err(error) => {
                            tracing::warn!(
                                "embedding backend unavailable; trying fallback error={}",
                                error
                            );
                        }
                    }
                }

                match embedders.len() {
                    0 => {
                        let msg = "no embedding backend could be initialized; using no-op embedder";
                        tracing::warn!("{}", msg);
                        SYSTEM_ALERTS.push_alert("ERROR", msg, "embedding");
                        Ok(Arc::new(NoopEmbedder))
                    }
                    1 => Ok(embedders.remove(0)),
                    _ => Ok(Arc::new(FallbackEmbedder { embedders })),
                }
            }
            Self::Noop => Ok(Arc::new(NoopEmbedder)),
        }
    }

    /// Build.
    pub async fn build(self) -> Result<Arc<dyn Embedder>, EmbeddingError> {
        self.build_sync()
    }

    fn auto(api_flavor: ApiFlavor) -> Self {
        let local_signal = local_embedding_signal_present();
        let cloud_signal = cloud_embedding_signal_present();
        let explicit_local_llm = std::env::var("XAVIER_MODEL_PROVIDER")
            .map(|value| value.eq_ignore_ascii_case("local"))
            .unwrap_or(false);

        // 1. Explicit XAVIER_EMBEDDING_PROVIDER_MODE is respected by from_env() before entering here.
        // Wait, if there are local/cloud signal variables, we respect them:
        if local_signal || explicit_local_llm || cloud_signal {
            match (local_signal || explicit_local_llm, cloud_signal) {
                (true, true) => {
                    tracing::info!(
                        "Embeddings backend: local-ollama(embeddinggemma) | cloud-openai"
                    );
                    Self::Fallback(vec![
                        EmbedderBackendConfig::OpenAICompatible(local_config()),
                        EmbedderBackendConfig::OpenAICompatible(cloud_config()),
                    ])
                }
                (true, false) => {
                    tracing::info!("Embeddings backend: local-ollama(embeddinggemma)");
                    Self::local_only(api_flavor)
                }
                (false, true) => {
                    tracing::info!("Embeddings backend: cloud-openai");
                    Self::cloud_only(api_flavor)
                }
                _ => unreachable!(),
            }
        } else {
            // No explicit cloud or local signals are present.
            // Let's probe local Ollama.
            let models_opt = probe_ollama_models();

            if let Some(models) = models_opt {
                tracing::info!("Embeddings backend: local-ollama(embeddinggemma)");

                let has_embeddinggemma = models
                    .iter()
                    .any(|m| m == "embeddinggemma" || m.starts_with("embeddinggemma:"));
                if !has_embeddinggemma {
                    tracing::warn!(
                        "Modelo embeddinggemma no encontrado. Ejecuta: ollama pull embeddinggemma"
                    );
                }

                Self::local_only(api_flavor)
            } else {
                tracing::warn!("Ollama no responde en http://localhost:11434/v1/models");
                SYSTEM_ALERTS.push_alert(
                    "WARN",
                    "Ollama no responde en http://localhost:11434/v1/models",
                    "embedding",
                );
                tracing::info!("Embeddings backend: disabled(noop)");
                Self::Noop
            }
        }
    }

    fn auto_explicit(api_flavor: ApiFlavor) -> Self {
        let mut backends = Vec::new();

        // GLLM first when compiled with local-gllm (GPU path); otherwise
        // Ollama native (/api/embed, nomic-embed-text 768d) is the local
        // default — already available on localhost:11434, no rebuild needed.
        if cfg!(any(feature = "local-gllm", feature = "local-gllm-cuda")) {
            backends.push(EmbedderBackendConfig::Gllm(gllm_config()));
        } else {
            backends.push(EmbedderBackendConfig::Ollama(ollama_config()));
        }

        if api_flavor == ApiFlavor::OpenAICompatible {
            backends.push(EmbedderBackendConfig::OpenAICompatible(local_config()));
        }

        if cloud_embedding_signal_present() {
            backends.push(EmbedderBackendConfig::OpenAICompatible(cloud_config()));
        }

        Self::Fallback(backends)
    }

    fn local_only(_api_flavor: ApiFlavor) -> Self {
        // Without the local-gllm feature the Gllm backend can never
        // initialise (see GllmEmbedder::new) and only emits a spurious
        // "embedding backend unavailable" warning on every startup /
        // EmbeddingClient::from_env() call. Gate it so the default
        // local path is Ollama (nomic-embed-text, 768d, localhost:11434)
        // + OpenAI-compatible local fallback — both already available.
        let mut backends = vec![EmbedderBackendConfig::Ollama(ollama_config())];
        if cfg!(any(feature = "local-gllm", feature = "local-gllm-cuda")) {
            backends.push(EmbedderBackendConfig::Gllm(gllm_config()));
        }
        backends.push(EmbedderBackendConfig::OpenAICompatible(local_config()));
        Self::Fallback(backends)
    }

    fn cloud_only(api_flavor: ApiFlavor) -> Self {
        // Primary: cloud endpoint, Fallback: local endpoint if available
        let mut backends = vec![EmbedderBackendConfig::OpenAICompatible(cloud_config())];

        // GLLM as a fallback only when compiled with the feature; otherwise
        // it can never initialise and only spams the startup warning.
        // Always add GLLM as a fallback if in cloud mode to ensure offline/GPU availability
        if api_flavor == ApiFlavor::OpenAICompatible
            && cfg!(any(feature = "local-gllm", feature = "local-gllm-cuda"))
        {
            backends.push(EmbedderBackendConfig::Gllm(gllm_config()));
        }

        if local_embedding_signal_present() {
            match api_flavor {
                ApiFlavor::OpenAICompatible => {
                    backends.push(EmbedderBackendConfig::OpenAICompatible(local_config()));
                }
                ApiFlavor::AnthropicCompatible => {
                    if cfg!(any(feature = "local-gllm", feature = "local-gllm-cuda"))
                        && !backends
                            .iter()
                            .any(|b| matches!(b, EmbedderBackendConfig::Gllm(_)))
                    {
                        backends.push(EmbedderBackendConfig::Gllm(gllm_config()));
                    }
                }
            }
        }

        Self::Fallback(backends)
    }

    fn gllm_only() -> Self {
        let config = gllm_config();
        let model_path = std::env::var("XAVIER_GLLM_MODEL_PATH").ok();

        if let Some(path) = model_path {
            if !std::path::Path::new(&path).exists() {
                return Self::Invalid(format!(
                    "GLLM backend requires model at {}; set XAVIER_GLLM_MODEL_PATH",
                    path
                ));
            }
        } else if config.model.contains('/') || config.model.contains('\\') {
            // If the model looks like a path but XAVIER_GLLM_MODEL_PATH is not set, validate it
            if !std::path::Path::new(&config.model).exists() {
                return Self::Invalid(format!(
                    "GLLM backend requires model at {}; set XAVIER_GLLM_MODEL_PATH",
                    config.model
                ));
            }
        }

        Self::Fallback(vec![EmbedderBackendConfig::Gllm(config)])
    }
}

/// Build embedder from env.
pub async fn build_embedder_from_env() -> Result<Arc<dyn Embedder>, EmbeddingError> {
    build_embedder_from_env_with_cache(true).await
}

/// Embedder for private (sealed) content: refuses any configuration that could
/// send text off the device, and never uses the persistent embedding cache
/// (it is keyed by an unsalted hash of the text).
pub async fn build_private_embedder_from_env() -> Result<Arc<dyn Embedder>, EmbeddingError> {
    if !EmbedderConfig::from_env().is_local_only() {
        return Err(EmbeddingError::Config(
            "private content may only be embedded by a local endpoint".to_string(),
        ));
    }
    build_embedder_from_env_with_cache(false).await
}

/// Whether the configured embedder keeps all text on this machine.
pub fn embedder_is_local_only() -> bool {
    EmbedderConfig::from_env().is_local_only()
}

/// True for loopback hosts and unix sockets: `localhost`, `127.0.0.0/8`,
/// `::1`, `unix:` and absolute paths. Exact host match, so
/// `localhost.example.com` or `127.0.0.1.evil.net` are remote.
pub fn endpoint_is_local(endpoint: &str) -> bool {
    let e = endpoint.trim();
    if e.starts_with("unix:") || e.starts_with('/') {
        return true;
    }
    let rest = e.split_once("://").map(|(_, r)| r).unwrap_or(e);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or("");
    let host = if let Some(h) = hostport.strip_prefix('[') {
        h.split(']').next().unwrap_or("")
    } else {
        hostport.split(':').next().unwrap_or("")
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

async fn build_embedder_from_env_with_cache(
    use_cache: bool,
) -> Result<Arc<dyn Embedder>, EmbeddingError> {
    let embedder = EmbedderConfig::from_env().build().await?;

    // Wrap in the persistent cache if enabled.
    let mut cache_config = cache::EmbeddingCacheConfig::from_env();
    if !use_cache {
        cache_config.enabled = false;
    }
    let embedder: Arc<dyn Embedder> = if cache_config.enabled && embedder.dimension() > 0 {
        info!(
            capacity = cache_config.max_capacity,
            ttl_hours = cache_config.ttl_hours,
            db = %cache_config.db_path.display(),
            "embedding cache enabled"
        );
        Arc::new(cache::CachedEmbedder::new(
            embedder,
            Arc::new(cache::EmbeddingCache::new(cache_config)),
        ))
    } else if cache_config.enabled && embedder.dimension() == 0 {
        info!("embedding cache skipped: noop embedder (dimension=0)");
        embedder
    } else {
        embedder
    };

    // Wrap in circuit breaker: trips after N consecutive failures, cools down for 60s.
    let threshold: u32 = std::env::var("XAVIER_EMBEDDER_CB_THRESHOLD")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);
    let cooldown_secs: u64 = std::env::var("XAVIER_EMBEDDER_CB_COOLDOWN_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    if !matches!(embedder.dimension(), 0) {
        let cb = Arc::new(CircuitBreakerEmbedder::new(
            embedder,
            threshold,
            std::time::Duration::from_secs(cooldown_secs),
        ));
        info!(threshold, cooldown_secs, "embedder circuit breaker enabled");
        Ok(cb)
    } else {
        Ok(embedder)
    }
}

/// Synthetic text sent once at boot. Never written to the memory store.
const EMBED_WARMUP_TEXT: &str = "xavier warmup";
/// Upper bound for the boot warmup; a cold model load can take tens of seconds.
const EMBED_WARMUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Boot warmup is on unless `XAVIER_EMBED_WARMUP` is `0`, `false` or `off`.
pub fn embed_warmup_enabled() -> bool {
    !matches!(
        std::env::var("XAVIER_EMBED_WARMUP")
            .ok()
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref(),
        Some("0" | "false" | "off")
    )
}

/// Re-warm period used when `XAVIER_EMBED_WARMUP_INTERVAL_SECS` is unset or invalid.
/// Chosen to sit under the production Ollama `OLLAMA_KEEP_ALIVE=30m` unload.
const EMBED_WARMUP_DEFAULT_INTERVAL_SECS: u64 = 1200;
/// Smallest accepted re-warm period; shorter values are clamped up to this.
const EMBED_WARMUP_MIN_INTERVAL_SECS: u64 = 60;

/// Re-warm period from `XAVIER_EMBED_WARMUP_INTERVAL_SECS`. `None` means boot
/// only (`0`). Values below 60 s are clamped to 60 s.
pub fn embed_warmup_interval() -> Option<std::time::Duration> {
    embed_warmup_interval_from(
        std::env::var("XAVIER_EMBED_WARMUP_INTERVAL_SECS")
            .ok()
            .as_deref(),
    )
}

fn embed_warmup_interval_from(raw: Option<&str>) -> Option<std::time::Duration> {
    let secs = raw
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(EMBED_WARMUP_DEFAULT_INTERVAL_SECS);
    if secs == 0 {
        return None;
    }
    Some(std::time::Duration::from_secs(
        secs.max(EMBED_WARMUP_MIN_INTERVAL_SECS),
    ))
}

/// One synthetic encode, bounded by `EMBED_WARMUP_TIMEOUT`. Returns the elapsed
/// time and vector length, or the failure reason.
async fn encode_warmup(embedder: &dyn Embedder) -> Result<(std::time::Duration, usize), String> {
    let started = std::time::Instant::now();
    match tokio::time::timeout(EMBED_WARMUP_TIMEOUT, embedder.encode(EMBED_WARMUP_TEXT)).await {
        Ok(Ok(vector)) => Ok((started.elapsed(), vector.len())),
        Ok(Err(error)) => Err(error.to_string()),
        Err(_) => Err(format!(
            "timed out after {}s",
            EMBED_WARMUP_TIMEOUT.as_secs()
        )),
    }
}

/// Sends one synthetic embedding request through `embedder` so the model is
/// loaded before the first real search. Never panics or propagates: success is
/// logged at info with elapsed ms, failure at warn.
pub async fn warm_embedder(embedder: &dyn Embedder, enabled: bool) {
    if !enabled {
        return;
    }
    match encode_warmup(embedder).await {
        Ok((elapsed, dimension)) => info!(
            elapsed_ms = elapsed.as_millis() as u64,
            dimension, "embedder warmup complete"
        ),
        Err(reason) => tracing::warn!(
            %reason,
            "embedder warmup failed; the first search may be slow"
        ),
    }
}

/// Builds an embedder off the async workers. Injectable so tests can script
/// failures and recoveries; production uses `EmbedderConfig::from_env().build_sync()`.
type WarmupBuilder = Arc<dyn Fn() -> Result<Arc<dyn Embedder>, EmbeddingError> + Send + Sync>;

/// Builds one usable embedder. A `NoopEmbedder` fallback (no backend initialised,
/// dimension 0) counts as a failed build, so it is never warmed or kept.
async fn build_real_embedder(build: WarmupBuilder) -> Result<Arc<dyn Embedder>, String> {
    let built = tokio::task::spawn_blocking(move || build())
        .await
        .map_err(|join_error| format!("build task failed: {join_error}"))?;
    let embedder = built.map_err(|error| error.to_string())?;
    if embedder.dimension() == 0 {
        return Err("no embedding backend initialised (noop embedder)".to_string());
    }
    Ok(embedder)
}

/// Re-sends the warmup request every `period` on the same embedder, so the
/// provider does not unload the model after its idle keep-alive. The first
/// tick is consumed because the boot warmup has just run. While no usable
/// embedder exists (`current` is `None`), each tick rebuilds one first.
pub async fn run_periodic_warmup(
    mut current: Option<Arc<dyn Embedder>>,
    build: WarmupBuilder,
    period: std::time::Duration,
) {
    let mut tick = tokio::time::interval(period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await;
    loop {
        tick.tick().await;
        if current.is_none() {
            match build_real_embedder(build.clone()).await {
                Ok(embedder) => {
                    tracing::debug!("embedder rebuilt for re-warm");
                    current = Some(embedder);
                }
                Err(reason) => {
                    tracing::warn!(%reason, "embedder re-warm: rebuild failed, retrying next tick");
                    continue;
                }
            }
        }
        let Some(embedder) = current.as_deref() else {
            continue;
        };
        match encode_warmup(embedder).await {
            Ok((elapsed, _)) => tracing::debug!(
                elapsed_ms = elapsed.as_millis() as u64,
                "embedder re-warm complete"
            ),
            Err(reason) => tracing::warn!(%reason, "embedder re-warm failed"),
        }
    }
}

/// Warmup applies when the chain's primary (first) backend is remote (Ollama,
/// OpenAI-compatible). An in-process gllm primary is loaded by the server itself;
/// warming it would construct a second resident copy. A remote primary is warmed
/// even when later fallbacks are gllm, because only the primary is warmed.
pub(crate) fn warmup_supported(config: &EmbedderConfig) -> bool {
    match config {
        EmbedderConfig::Fallback(backends) => matches!(
            backends.first(),
            Some(primary) if !matches!(primary, EmbedderBackendConfig::Gllm(_))
        ),
        EmbedderConfig::Noop | EmbedderConfig::Invalid(_) => false,
    }
}

/// Keeps only the primary backend, so the warmup builds and warms exactly the
/// backend that serves the first search.
fn warmup_primary(config: EmbedderConfig) -> EmbedderConfig {
    match config {
        EmbedderConfig::Fallback(mut backends) => {
            backends.truncate(1);
            EmbedderConfig::Fallback(backends)
        }
        other => other,
    }
}

/// Process-wide one-shot guard for the boot warmup and its re-warm loop.
static WARMUP_STARTED: AtomicBool = AtomicBool::new(false);

/// Claims `flag` for one caller. Returns `true` only for the first claim.
fn try_claim(flag: &AtomicBool) -> bool {
    flag.compare_exchange(false, true, AtomicOrdering::AcqRel, AtomicOrdering::Acquire)
        .is_ok()
}

/// Test-only: clears the process-wide guard so tests can claim it again.
#[cfg(test)]
fn reset_warmup_guard() {
    WARMUP_STARTED.store(false, AtomicOrdering::SeqCst);
}

/// Boot warmup, then the periodic re-warm when `period` is set. When the boot
/// build yields no usable embedder, the re-warm loop keeps retrying the build.
async fn run_warmup_task(build: WarmupBuilder, period: Option<std::time::Duration>) {
    let current = match build_real_embedder(build.clone()).await {
        Ok(embedder) => {
            warm_embedder(embedder.as_ref(), true).await;
            Some(embedder)
        }
        Err(reason) => {
            tracing::warn!(%reason, "embedder warmup: no usable embedder at boot");
            None
        }
    };
    if let Some(period) = period {
        run_periodic_warmup(current, build, period).await;
    }
}

/// Spawns the boot warmup without blocking startup, then the periodic re-warm
/// unless `XAVIER_EMBED_WARMUP_INTERVAL_SECS=0`. Uses the same builder as the
/// `/memory/search` path (`EmbeddingClient::from_env` -> `build_sync`). Only the
/// first call starts a task; later calls are no-ops.
pub fn spawn_embedder_warmup() {
    if !embed_warmup_enabled() {
        info!("embedder warmup disabled by XAVIER_EMBED_WARMUP");
        return;
    }
    let config = EmbedderConfig::from_env();
    if !config.is_configured() {
        return;
    }
    if !warmup_supported(&config) {
        if matches!(config, EmbedderConfig::Fallback(_)) {
            info!("embedder warmup skipped: primary backend is in-process");
        }
        return;
    }
    if !try_claim(&WARMUP_STARTED) {
        return;
    }
    let period = embed_warmup_interval();
    let config = warmup_primary(config);
    let build: WarmupBuilder = Arc::new(move || config.clone().build_sync());
    tokio::spawn(run_warmup_task(build, period));
}

#[derive(Debug, Default)]
pub struct NoopEmbedder;

#[async_trait]
impl Embedder for NoopEmbedder {
    async fn encode(&self, _text: &str) -> Result<Vec<f32>, EmbeddingError> {
        Ok(Vec::new())
    }

    async fn probe_health(&self) -> Result<f64, EmbeddingError> {
        Err(EmbeddingError::Config(
            "No-op embedder is disabled".to_string(),
        ))
    }

    fn dimension(&self) -> usize {
        0
    }
}

/// Circuit breaker states for the embedder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CircuitState {
    /// Normal operation — requests pass through.
    Closed,
    /// Too many consecutive failures — requests are rejected.
    Open,
    /// Cooldown elapsed — allow a single probe request.
    HalfOpen,
}

/// Embedder wrapper that trips open after `threshold` consecutive failures,
/// then enters a cooldown period before allowing a probe request.
pub struct CircuitBreakerEmbedder {
    inner: Arc<dyn Embedder>,
    failure_count: std::sync::atomic::AtomicU32,
    threshold: u32,
    cooldown: std::time::Duration,
    last_failure: std::sync::atomic::AtomicU64,
}

impl CircuitBreakerEmbedder {
    /// Wrap an embedder with a circuit breaker.
    pub fn new(inner: Arc<dyn Embedder>, threshold: u32, cooldown: std::time::Duration) -> Self {
        Self {
            inner,
            failure_count: std::sync::atomic::AtomicU32::new(0),
            threshold,
            cooldown,
            last_failure: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Current state of the circuit breaker.
    pub fn state(&self) -> CircuitState {
        let failures = self
            .failure_count
            .load(std::sync::atomic::Ordering::Relaxed);
        if failures < self.threshold {
            return CircuitState::Closed;
        }
        let last = self.last_failure.load(std::sync::atomic::Ordering::Relaxed);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if now.saturating_sub(last) >= self.cooldown.as_secs() {
            CircuitState::HalfOpen
        } else {
            CircuitState::Open
        }
    }

    /// Consecutive failure count.
    pub fn consecutive_failures(&self) -> u32 {
        self.failure_count
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[async_trait]
impl Embedder for CircuitBreakerEmbedder {
    async fn encode(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        match self.state() {
            CircuitState::Open => {
                return Err(EmbeddingError::Network(
                    "circuit breaker open: too many consecutive failures".to_string(),
                ));
            }
            CircuitState::HalfOpen => {
                // Allow one probe — if it fails, trip again.
            }
            CircuitState::Closed => {
                // Normal path.
            }
        }

        match self.inner.encode(text).await {
            Ok(vector) => {
                self.failure_count
                    .store(0, std::sync::atomic::Ordering::Relaxed);
                Ok(vector)
            }
            Err(error) => {
                increment_embedding_error_count();
                let prev = self
                    .failure_count
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                self.last_failure
                    .store(now, std::sync::atomic::Ordering::Relaxed);
                if prev + 1 >= self.threshold {
                    tracing::warn!(
                        threshold = self.threshold,
                        cooldown_secs = self.cooldown.as_secs(),
                        "circuit breaker TRIPPED — embedder entering cooldown"
                    );
                    SYSTEM_ALERTS.push_alert(
                        "WARN",
                        &format!(
                            "Embedder circuit breaker tripped after {} consecutive failures; cooldown {}s",
                            self.threshold,
                            self.cooldown.as_secs()
                        ),
                        "embedding",
                    );
                }
                Err(error)
            }
        }
    }

    async fn probe_health(&self) -> Result<f64, EmbeddingError> {
        self.inner.probe_health().await
    }

    fn dimension(&self) -> usize {
        self.inner.dimension()
    }

    fn cache_metrics(&self) -> Option<cache::EmbeddingCacheMetrics> {
        self.inner.cache_metrics()
    }
}

/// How long a failed Ollama probe is trusted before probing again.
const OLLAMA_PROBE_FAILURE_TTL: std::time::Duration = std::time::Duration::from_secs(30);

/// How long a successful Ollama `/v1/models` probe is cached before re-probing.
const OLLAMA_PROBE_SUCCESS_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// Last failed probe. Embedders are rebuilt per query, so without this every
/// search pays the full connect timeout while Ollama is down.
static OLLAMA_PROBE_FAILURE: std::sync::Mutex<Option<(String, std::time::Instant)>> =
    std::sync::Mutex::new(None);

/// Last successful probe (`(probe_url, models, fetched_at)`). Without this,
/// every uncached embedding spawns an OS thread + nested Tokio runtime +
/// blocking `GET /v1/models` even when Ollama is healthy.
static OLLAMA_PROBE_SUCCESS: std::sync::Mutex<Option<(String, Vec<String>, std::time::Instant)>> =
    std::sync::Mutex::new(None);

fn ollama_probe_recently_failed(url: &str) -> bool {
    OLLAMA_PROBE_FAILURE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|(failed, at)| failed == url && at.elapsed() < OLLAMA_PROBE_FAILURE_TTL)
}

fn ollama_probe_cached_success(url: &str) -> Option<Vec<String>> {
    OLLAMA_PROBE_SUCCESS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .filter(|(cached_url, _, at)| cached_url == url && at.elapsed() < OLLAMA_PROBE_SUCCESS_TTL)
        .map(|(_, models, _)| models.clone())
}

pub(crate) fn probe_ollama_models() -> Option<Vec<String>> {
    let probe_url = std::env::var("_XAVIER_TEST_OLLAMA_PROBE_URL")
        .unwrap_or_else(|_| "http://localhost:11434/v1/models".to_string());
    if let Some(models) = ollama_probe_cached_success(&probe_url) {
        return Some(models);
    }
    if ollama_probe_recently_failed(&probe_url) {
        return None;
    }
    let models = probe_ollama_uncached(&probe_url);
    match &models {
        Some(found) => {
            *OLLAMA_PROBE_SUCCESS
                .lock()
                .unwrap_or_else(|e| e.into_inner()) =
                Some((probe_url, found.clone(), std::time::Instant::now()));
        }
        None => {
            *OLLAMA_PROBE_FAILURE
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some((probe_url, std::time::Instant::now()));
        }
    }
    models
}

fn probe_ollama_uncached(probe_url: &str) -> Option<Vec<String>> {
    // The probe gets its own thread. A nested `Handle::block_on` would park on the
    // same per-thread token as an outer `block_on` and swallow a wakeup meant for
    // another future polled there, which then sleeps until some timer fires.
    let probe_url = probe_url.to_string();
    let probe = move || {
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?
                .block_on(probe_ollama_async(&probe_url))
        })
        .join()
        .ok()
        .flatten()
    };
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(probe)
        }
        _ => probe(),
    }
}

pub(crate) fn select_ollama_fallback_model(models: &[String]) -> Option<String> {
    if models.is_empty() {
        return None;
    }

    // Prefer nomic-embed-text:latest or nomic-embed-text variant
    if let Some(m) = models.iter().find(|m| *m == "nomic-embed-text:latest") {
        return Some(m.clone());
    }
    if let Some(m) = models.iter().find(|m| m.starts_with("nomic-embed-text")) {
        return Some(m.clone());
    }

    // Then prefer mxbai-embed-large:latest or mxbai-embed-large variant
    if let Some(m) = models.iter().find(|m| *m == "mxbai-embed-large:latest") {
        return Some(m.clone());
    }
    if let Some(m) = models.iter().find(|m| m.starts_with("mxbai-embed-large")) {
        return Some(m.clone());
    }

    // Then any model containing "embed"
    if let Some(m) = models
        .iter()
        .find(|m| m.to_ascii_lowercase().contains("embed"))
    {
        return Some(m.clone());
    }

    None
}

async fn probe_ollama_async(url: &str) -> Option<Vec<String>> {
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(1))
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .ok()?;
    let resp = client.get(url).send().await.ok()?;
    if resp.status().is_success() {
        let body: serde_json::Value = resp.json().await.ok()?;
        let mut models = Vec::new();
        if let Some(data) = body.get("data").and_then(|d| d.as_array()) {
            for item in data {
                if let Some(id) = item.get("id").and_then(|id| id.as_str()) {
                    models.push(id.to_string());
                }
            }
        }
        Some(models)
    } else {
        None
    }
}

pub fn local_model() -> String {
    std::env::var("XAVIER_EMBEDDING_LOCAL_MODEL")
        .or_else(|_| std::env::var("XAVIER_EMBEDDING_MODEL"))
        .unwrap_or_else(|_| DEFAULT_LOCAL_EMBEDDING_MODEL.to_string())
}

pub fn cloud_model() -> String {
    std::env::var("XAVIER_EMBEDDING_CLOUD_MODEL")
        .or_else(|_| std::env::var("XAVIER_EMBEDDING_MODEL"))
        .unwrap_or_else(|_| DEFAULT_CLOUD_EMBEDDING_MODEL.to_string())
}

fn local_embedding_signal_present() -> bool {
    std::env::var("XAVIER_EMBEDDING_LOCAL_URL").is_ok()
        || std::env::var("XAVIER_EMBEDDING_LOCAL_MODEL").is_ok()
        || std::env::var("XAVIER_EMBEDDING_MODEL").is_ok()
        || std::env::var("XAVIER_EMBEDDING_PROVIDER_MODE")
            .map(|value| value.eq_ignore_ascii_case("local"))
            .unwrap_or(false)
        || crate::settings::XavierSettings::current()
            .embedding
            .endpoint
            .contains("localhost")
        || crate::settings::XavierSettings::current()
            .embedding
            .endpoint
            .contains("://localhost")
}

fn cloud_embedding_signal_present() -> bool {
    std::env::var("OPENAI_API_KEY").is_ok()
        || std::env::var("XAVIER_EMBEDDING_CLOUD_MODEL").is_ok()
        || crate::settings::XavierSettings::current()
            .embedding
            .api_key
            .is_some()
        || std::env::var("XAVIER_EMBEDDING_PROVIDER_MODE")
            .map(|value| value.eq_ignore_ascii_case("cloud"))
            .unwrap_or(false)
}

fn build_backend(config: EmbedderBackendConfig) -> Result<Arc<dyn Embedder>, EmbeddingError> {
    match config {
        EmbedderBackendConfig::Gllm(config) => Ok(Arc::new(gllm::GllmEmbedder::new(
            config.model,
            config.dimension,
        )?)),
        EmbedderBackendConfig::OpenAICompatible(config) => {
            let timeout_secs = crate::settings::XavierSettings::current()
                .embedding
                .timeout_secs;
            Ok(Arc::new(openai::OpenAICompatibleEmbedder::new(
                config.api_key,
                config.model,
                config.endpoint,
                config.dimension,
                std::time::Duration::from_secs(timeout_secs),
            )?))
        }
        EmbedderBackendConfig::Ollama(config) => {
            let timeout_secs = crate::settings::XavierSettings::current()
                .embedding
                .timeout_secs;
            Ok(Arc::new(ollama::OllamaEmbedder::new(
                config.model,
                config.endpoint,
                config.dimension,
                std::time::Duration::from_secs(timeout_secs),
            )?))
        }
    }
}

fn ollama_config() -> OllamaConfig {
    let endpoint = std::env::var("XAVIER_OLLAMA_URL")
        .unwrap_or_else(|_| "http://localhost:11434/api/embed".to_string());
    let model =
        std::env::var("XAVIER_OLLAMA_MODEL").unwrap_or_else(|_| "nomic-embed-text".to_string());
    let dimension = std::env::var("XAVIER_OLLAMA_DIMS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(768);

    OllamaConfig {
        endpoint,
        model,
        dimension,
    }
}

fn gllm_config() -> GllmConfig {
    let settings = crate::settings::XavierSettings::current();
    let raw_model = std::env::var("XAVIER_GLLM_MODEL_PATH")
        .or_else(|_| std::env::var("XAVIER_GLLM_MODEL"))
        .unwrap_or_else(|_| gllm::DEFAULT_GLLM_MODEL.to_string());

    let model = gllm::normalize_model_name(&raw_model);
    let dimension = settings
        .embedding
        .gllm_dimension
        .filter(|d| *d > 0)
        .unwrap_or_else(|| gllm::dimension_for_model(&model));

    GllmConfig { model, dimension }
}

fn local_config() -> OpenAICompatibleConfig {
    let settings = crate::settings::XavierSettings::current();
    // Priority: XAVIER_EMBEDDING_LOCAL_URL > XAVIER_EMBEDDING_URL > settings.models.embedding_url > DEFAULT_LOCAL_EMBEDDING_ENDPOINT
    let endpoint = std::env::var("XAVIER_EMBEDDING_LOCAL_URL")
        .ok()
        .or_else(|| std::env::var("XAVIER_EMBEDDING_URL").ok())
        .map(|value| normalize_openai_embeddings_endpoint(&value))
        .unwrap_or_else(|| {
            if !settings.models.embedding_url.is_empty() {
                normalize_openai_embeddings_endpoint(&settings.models.embedding_url)
            } else {
                DEFAULT_LOCAL_EMBEDDING_ENDPOINT.to_string()
            }
        });

    let model = local_model();

    OpenAICompatibleConfig {
        api_key: settings
            .embedding
            .api_key
            .clone()
            .or_else(|| Some("ollama".to_string())),
        endpoint,
        dimension: embedding_dimension_for_model(&model),
        model,
    }
}

fn cloud_config() -> OpenAICompatibleConfig {
    let settings = crate::settings::XavierSettings::current();
    let endpoint = std::env::var("XAVIER_EMBEDDING_URL")
        .map(|value| normalize_openai_embeddings_endpoint(&value))
        .unwrap_or_else(|_| {
            if !settings.models.embedding_url.is_empty() {
                normalize_openai_embeddings_endpoint(&settings.models.embedding_url)
            } else {
                DEFAULT_CLOUD_EMBEDDING_ENDPOINT.to_string()
            }
        });

    let model = cloud_model();

    OpenAICompatibleConfig {
        api_key: settings
            .embedding
            .api_key
            .clone()
            .or_else(|| std::env::var("OPENAI_API_KEY").ok())
            .or_else(|| std::env::var("XAVIER_OPENROUTER_API_KEY").ok())
            .or_else(|| std::env::var("XAVIER_EMBEDDING_API_KEY").ok()),
        endpoint,
        dimension: embedding_dimension_for_model(&model),
        model,
    }
}

fn normalize_openai_embeddings_endpoint(raw: &str) -> String {
    let trimmed = raw.trim_end_matches('/');
    if trimmed.ends_with("/v1/embeddings") || trimmed.ends_with("/api/embed") {
        trimmed.to_string()
    } else if trimmed.ends_with("/v1") {
        format!("{trimmed}/embeddings")
    } else if trimmed.ends_with("/embeddings") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/v1/embeddings")
    }
}

fn embedding_dimension_for_model(model: &str) -> usize {
    match model.trim().to_ascii_lowercase().as_str() {
        "embeddinggemma" => 768,
        "nomic-embed-text"
        | "nomic-embed-text:latest"
        | "nomic-embed-text-v1"
        | "nomic-embed-text-v1.5" => 768,
        "all-minilm" => 384,
        "qwen3-embedding" | "qwen3-embedding-0.6b" => 1024,
        "text-embedding-3-large" => 3072,
        "text-embedding-3-small" | "text-embedding-ada-002" => 1536,
        _ => 768,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_probe_does_not_swallow_the_wakeup_of_a_sibling_future() {
        use std::time::Duration;

        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                // Accepts the probe and holds it open until the sibling is ready.
                let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let url = format!("http://{}/v1/models", server.local_addr().unwrap());
                let (ready, sibling) = tokio::sync::oneshot::channel();
                std::thread::spawn(move || {
                    let _probe = server.accept();
                    std::thread::sleep(Duration::from_millis(50));
                    let _ = ready.send(());
                    std::thread::sleep(Duration::from_millis(100));
                });
                let (woken, _) = tokio::join!(sibling, async { probe_ollama_uncached(&url) });
                woken.unwrap();
            });
            let _ = done.send(());
        });
        finished
            .recv_timeout(Duration::from_secs(20))
            .expect("the sibling future was never polled again");
    }

    #[test]
    fn test_local_model_and_cloud_model_resolution() {
        let _temp_env = crate::settings::tests::TempEnv::new();

        std::env::remove_var("XAVIER_EMBEDDING_LOCAL_MODEL");
        std::env::remove_var("XAVIER_EMBEDDING_CLOUD_MODEL");
        std::env::remove_var("XAVIER_EMBEDDING_MODEL");

        // 1. Defaults when no env set
        assert_eq!(local_model(), DEFAULT_LOCAL_EMBEDDING_MODEL);
        assert_eq!(cloud_model(), DEFAULT_CLOUD_EMBEDDING_MODEL);

        // 2. Fallback to XAVIER_EMBEDDING_MODEL
        std::env::set_var("XAVIER_EMBEDDING_MODEL", "nomic-embed-text");
        assert_eq!(local_model(), "nomic-embed-text");
        assert_eq!(cloud_model(), "nomic-embed-text");

        // 3. Specific local / cloud model overrides
        std::env::set_var("XAVIER_EMBEDDING_LOCAL_MODEL", "nomic-local-v1");
        std::env::set_var("XAVIER_EMBEDDING_CLOUD_MODEL", "text-embedding-3-large");

        assert_eq!(local_model(), "nomic-local-v1");
        assert_eq!(cloud_model(), "text-embedding-3-large");

        std::env::remove_var("XAVIER_EMBEDDING_LOCAL_MODEL");
        std::env::remove_var("XAVIER_EMBEDDING_CLOUD_MODEL");
        std::env::remove_var("XAVIER_EMBEDDING_MODEL");
    }

    #[test]
    fn provider_mode_accepts_gllm_and_auto_aliases() {
        assert_eq!(
            ProviderMode::from_env("gllm"),
            Some(ProviderMode::LocalGllm)
        );
        assert_eq!(
            ProviderMode::from_env("local-gllm"),
            Some(ProviderMode::LocalGllm)
        );
        assert_eq!(ProviderMode::from_env("auto"), Some(ProviderMode::Auto));
    }

    #[test]
    fn gllm_minilm_aliases_normalize_to_supported_model() {
        assert_eq!(
            gllm::normalize_model_name("minilm-l6-v2-q4"),
            gllm::DEFAULT_GLLM_MODEL
        );
        assert_eq!(gllm::dimension_for_model("all-MiniLM-L6-v2"), 384);
        assert_eq!(gllm::dimension_for_model("qwen3-embedding-0.6b"), 1024);
    }

    #[test]
    fn embedding_dimension_for_model_returns_768_for_nomic() {
        assert_eq!(embedding_dimension_for_model("nomic-embed-text"), 768);
        assert_eq!(
            embedding_dimension_for_model("nomic-embed-text:latest"),
            768
        );
        assert_eq!(embedding_dimension_for_model("nomic-embed-text-v1.5"), 768);
        assert_eq!(
            embedding_dimension_for_model("text-embedding-3-small"),
            1536
        );
    }

    #[test]
    fn test_cloud_config_priorities() {
        let _temp_env = crate::settings::tests::TempEnv::new();

        // 1. Test XAVIER_OPENROUTER_API_KEY as fallback
        std::env::set_var("XAVIER_OPENROUTER_API_KEY", "sk-or-test-key");
        std::env::remove_var("OPENAI_API_KEY");

        let mut settings = crate::settings::XavierSettings::default();
        settings.embedding.api_key = None;

        // Manually simulate what cloud_config() does with specific settings
        let config_with_or = OpenAICompatibleConfig {
            api_key: settings
                .embedding
                .api_key
                .clone()
                .or_else(|| std::env::var("OPENAI_API_KEY").ok())
                .or_else(|| std::env::var("XAVIER_OPENROUTER_API_KEY").ok()),
            endpoint: "http://test".to_string(),
            dimension: 1536,
            model: "test".to_string(),
        };
        assert_eq!(config_with_or.api_key, Some("sk-or-test-key".to_string()));

        // 2. Test OPENAI_API_KEY takes precedence over XAVIER_OPENROUTER_API_KEY
        std::env::set_var("OPENAI_API_KEY", "sk-openai-test-key");
        let config_with_openai = OpenAICompatibleConfig {
            api_key: settings
                .embedding
                .api_key
                .clone()
                .or_else(|| std::env::var("OPENAI_API_KEY").ok())
                .or_else(|| std::env::var("XAVIER_OPENROUTER_API_KEY").ok()),
            endpoint: "http://test".to_string(),
            dimension: 1536,
            model: "test".to_string(),
        };
        assert_eq!(
            config_with_openai.api_key,
            Some("sk-openai-test-key".to_string())
        );

        // 3. Test settings.embedding.api_key takes precedence over env vars
        let test_key = format!("sk-{}", "settings-test-key");
        settings.embedding.api_key = Some(test_key.clone());
        let config_with_settings = OpenAICompatibleConfig {
            api_key: settings
                .embedding
                .api_key
                .clone()
                .or_else(|| std::env::var("OPENAI_API_KEY").ok())
                .or_else(|| std::env::var("XAVIER_OPENROUTER_API_KEY").ok()),
            endpoint: "http://test".to_string(),
            dimension: 1536,
            model: "test".to_string(),
        };
        assert_eq!(config_with_settings.api_key, Some(test_key));

        std::env::remove_var("XAVIER_OPENROUTER_API_KEY");
        std::env::remove_var("OPENAI_API_KEY");
    }

    #[tokio::test]
    async fn test_auto_respects_explicit_local_signal() {
        let _temp_env = crate::settings::tests::TempEnv::new();

        std::env::set_var(
            "XAVIER_EMBEDDING_LOCAL_URL",
            "http://localhost:11434/v1/embeddings",
        );
        std::env::remove_var("OPENAI_API_KEY");
        std::env::remove_var("_XAVIER_TEST_OLLAMA_PROBE_URL");

        let config = EmbedderConfig::auto(ApiFlavor::OpenAICompatible);
        assert!(matches!(config, EmbedderConfig::Fallback(_)));

        std::env::remove_var("XAVIER_EMBEDDING_LOCAL_URL");
    }

    #[tokio::test]
    async fn test_explicit_embedder_selects_single_backend() {
        let _temp_env = crate::settings::tests::TempEnv::new();

        std::env::remove_var("XAVIER_EMBEDDING_PROVIDER_MODE");
        std::env::set_var(
            "XAVIER_EMBEDDING_LOCAL_URL",
            "http://localhost:11434/v1/embeddings",
        );
        std::env::set_var("XAVIER_EMBEDDING_MODEL", "nomic-embed-text");
        std::env::set_var("XAVIER_EMBEDDING_DIMENSIONS", "768");

        // An explicit embedder must resolve to exactly ONE backend: a longer chain makes
        // every construction pay the startup failure of unrelated backends.
        std::env::set_var("XAVIER_EMBEDDER", "openai-compatible");
        match EmbedderConfig::from_env() {
            EmbedderConfig::Fallback(backends) => {
                assert_eq!(
                    backends.len(),
                    1,
                    "explicit 'openai-compatible' must not drag other backends in"
                );
                assert!(matches!(
                    backends[0],
                    EmbedderBackendConfig::OpenAICompatible(_)
                ));
            }
            other => panic!("expected single-backend Fallback, got {:?}", other),
        }

        std::env::set_var("XAVIER_EMBEDDER", "ollama");
        match EmbedderConfig::from_env() {
            EmbedderConfig::Fallback(backends) => {
                assert_eq!(backends.len(), 1);
                assert!(matches!(backends[0], EmbedderBackendConfig::Ollama(_)));
            }
            other => panic!("expected single Ollama backend, got {:?}", other),
        }

        std::env::remove_var("XAVIER_EMBEDDER");
        std::env::remove_var("XAVIER_EMBEDDING_LOCAL_URL");
        std::env::remove_var("XAVIER_EMBEDDING_MODEL");
        std::env::remove_var("XAVIER_EMBEDDING_DIMENSIONS");
    }

    #[tokio::test]
    async fn test_auto_respects_explicit_cloud_signal() {
        let _temp_env = crate::settings::tests::TempEnv::new();

        std::env::set_var("OPENAI_API_KEY", "sk-test-key-123");
        std::env::remove_var("XAVIER_EMBEDDING_LOCAL_URL");
        std::env::remove_var("_XAVIER_TEST_OLLAMA_PROBE_URL");

        let config = EmbedderConfig::auto(ApiFlavor::OpenAICompatible);
        assert!(matches!(config, EmbedderConfig::Fallback(_)));

        std::env::remove_var("OPENAI_API_KEY");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn test_auto_triggers_probe_ollama_reachable_with_embeddinggemma() {
        let _temp_env = crate::settings::tests::TempEnv::new();

        std::env::set_var(
            "XAVIER_CONFIG_PATH",
            "nonexistent_config_file_for_test.json",
        );
        std::env::remove_var("XAVIER_EMBEDDING_LOCAL_URL");
        std::env::remove_var("XAVIER_EMBEDDING_MODEL");
        std::env::remove_var("XAVIER_EMBEDDING_PROVIDER_MODE");
        std::env::remove_var("OPENAI_API_KEY");

        // Start a mockito server
        let mut server = mockito::Server::new_async().await;
        let mock_url = server.url();
        std::env::set_var(
            "_XAVIER_TEST_OLLAMA_PROBE_URL",
            format!("{}/v1/models", mock_url),
        );

        let _mock = server
            .mock("GET", "/v1/models")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "object": "list",
                "data": [
                    {
                        "id": "embeddinggemma",
                        "object": "model"
                    }
                ]
            }"#,
            )
            .create_async()
            .await;

        let config = EmbedderConfig::auto(ApiFlavor::OpenAICompatible);
        // Should use local because Ollama is reachable with embeddinggemma
        assert!(matches!(config, EmbedderConfig::Fallback(_)));

        std::env::remove_var("_XAVIER_TEST_OLLAMA_PROBE_URL");
        std::env::remove_var("XAVIER_CONFIG_PATH");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn test_auto_triggers_probe_ollama_reachable_without_embeddinggemma() {
        let _temp_env = crate::settings::tests::TempEnv::new();

        std::env::set_var(
            "XAVIER_CONFIG_PATH",
            "nonexistent_config_file_for_test.json",
        );
        std::env::remove_var("XAVIER_EMBEDDING_LOCAL_URL");
        std::env::remove_var("XAVIER_EMBEDDING_MODEL");
        std::env::remove_var("XAVIER_EMBEDDING_PROVIDER_MODE");
        std::env::remove_var("OPENAI_API_KEY");

        // Start a mockito server
        let mut server = mockito::Server::new_async().await;
        let mock_url = server.url();
        std::env::set_var(
            "_XAVIER_TEST_OLLAMA_PROBE_URL",
            format!("{}/v1/models", mock_url),
        );

        let _mock = server
            .mock("GET", "/v1/models")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "object": "list",
                "data": [
                    {
                        "id": "other-model",
                        "object": "model"
                    }
                ]
            }"#,
            )
            .create_async()
            .await;

        let config = EmbedderConfig::auto(ApiFlavor::OpenAICompatible);
        // Should still use local but log warning (warning won't fail the test, which is fine)
        assert!(matches!(config, EmbedderConfig::Fallback(_)));

        std::env::remove_var("_XAVIER_TEST_OLLAMA_PROBE_URL");
        std::env::remove_var("XAVIER_CONFIG_PATH");
    }

    #[tokio::test]
    async fn test_auto_triggers_probe_ollama_unreachable() {
        let _temp_env = crate::settings::tests::TempEnv::new();

        std::env::set_var(
            "XAVIER_CONFIG_PATH",
            "nonexistent_config_file_for_test.json",
        );
        std::env::remove_var("XAVIER_EMBEDDING_LOCAL_URL");
        std::env::remove_var("XAVIER_EMBEDDING_MODEL");
        std::env::remove_var("XAVIER_EMBEDDING_PROVIDER_MODE");
        std::env::remove_var("OPENAI_API_KEY");

        // Use an invalid/unreachable URL
        std::env::set_var(
            "_XAVIER_TEST_OLLAMA_PROBE_URL",
            "http://127.0.0.1:1/v1/models",
        );

        let config = EmbedderConfig::auto(ApiFlavor::OpenAICompatible);
        // Should return Noop because Ollama is unreachable
        assert!(matches!(config, EmbedderConfig::Noop));

        std::env::remove_var("_XAVIER_TEST_OLLAMA_PROBE_URL");
        std::env::remove_var("XAVIER_CONFIG_PATH");
    }

    /// While Ollama is down, only the first build may touch the network.
    #[tokio::test]
    async fn failed_ollama_probe_is_not_repeated_per_build() {
        let _temp_env = crate::settings::tests::TempEnv::new();
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("GET", "/v1/models")
            .with_status(503)
            .expect(1)
            .create_async()
            .await;
        std::env::set_var(
            "_XAVIER_TEST_OLLAMA_PROBE_URL",
            format!("{}/v1/models", server.url()),
        );

        for _ in 0..3 {
            assert!(probe_ollama_models().is_none());
        }
        mock.assert_async().await;

        // Another endpoint is not affected by the cached failure.
        assert!(!ollama_probe_recently_failed(
            "http://other.invalid/v1/models"
        ));
        // mockito reuses server addresses: do not leave this one marked as down.
        *OLLAMA_PROBE_FAILURE.lock().unwrap() = None;
        std::env::remove_var("_XAVIER_TEST_OLLAMA_PROBE_URL");
    }

    /// While Ollama is healthy, only the first build/probe may hit `/v1/models`.
    #[tokio::test]
    async fn successful_ollama_probe_and_embedding_client_are_cached() {
        let _temp_env = crate::settings::tests::TempEnv::new();
        *OLLAMA_PROBE_SUCCESS.lock().unwrap() = None;
        *OLLAMA_PROBE_FAILURE.lock().unwrap() = None;

        let mut server = mockito::Server::new_async().await;
        let body = r#"{"data":[{"id":"nomic-embed-text:latest"}]}"#;
        let cached_mock = server
            .mock("GET", "/v1/models")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(body)
            .expect(1)
            .create_async()
            .await;
        let uncached_mock = server
            .mock("GET", "/v1/models-uncached")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(body)
            .expect(20)
            .create_async()
            .await;

        let cached_url = format!("{}/v1/models", server.url());
        let uncached_url = format!("{}/v1/models-uncached", server.url());
        std::env::set_var("_XAVIER_TEST_OLLAMA_PROBE_URL", &cached_url);
        std::env::set_var("XAVIER_EMBEDDING_PROVIDER", "ollama");
        std::env::set_var("XAVIER_OLLAMA_URL", server.url());

        let t0 = std::time::Instant::now();
        for _ in 0..20 {
            assert!(probe_ollama_uncached(&uncached_url).is_some());
        }
        let uncached_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = std::time::Instant::now();
        for _ in 0..20 {
            let models = probe_ollama_models().expect("cached probe");
            assert_eq!(models, vec!["nomic-embed-text:latest".to_string()]);
            let _client =
                crate::memory::embedder::EmbeddingClient::from_env().expect("cached client");
        }
        let cached_ms = t1.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "10WH_EMBEDDER_CACHE_BENCH calls=20 uncached_ms={uncached_ms:.2} cached_ms={cached_ms:.2} speedup={:.1}x",
            uncached_ms / cached_ms.max(0.01)
        );

        cached_mock.assert_async().await;
        uncached_mock.assert_async().await;
        *OLLAMA_PROBE_SUCCESS.lock().unwrap() = None;
        std::env::remove_var("_XAVIER_TEST_OLLAMA_PROBE_URL");
        std::env::remove_var("XAVIER_EMBEDDING_PROVIDER");
        std::env::remove_var("XAVIER_OLLAMA_URL");
    }

    #[test]
    fn test_select_ollama_fallback_model_preference_order() {
        // Preference 1: nomic-embed-text:latest or nomic-embed-text variant
        let models1 = vec![
            "llama3:latest".to_string(),
            "mxbai-embed-large:latest".to_string(),
            "nomic-embed-text:latest".to_string(),
        ];
        assert_eq!(
            select_ollama_fallback_model(&models1),
            Some("nomic-embed-text:latest".to_string())
        );

        let models2 = vec![
            "mxbai-embed-large:latest".to_string(),
            "nomic-embed-text-v1.5".to_string(),
        ];
        assert_eq!(
            select_ollama_fallback_model(&models2),
            Some("nomic-embed-text-v1.5".to_string())
        );

        // Preference 2: mxbai-embed-large:latest or mxbai-embed-large variant
        let models3 = vec![
            "qwen:7b".to_string(),
            "mxbai-embed-large:latest".to_string(),
            "custom-embed".to_string(),
        ];
        assert_eq!(
            select_ollama_fallback_model(&models3),
            Some("mxbai-embed-large:latest".to_string())
        );

        // Preference 3: Any model containing 'embed'
        let models4 = vec![
            "qwen:7b".to_string(),
            "my-custom-embedding-model".to_string(),
        ];
        assert_eq!(
            select_ollama_fallback_model(&models4),
            Some("my-custom-embedding-model".to_string())
        );

        // No match
        let models5 = vec!["qwen:7b".to_string(), "llama3:latest".to_string()];
        assert_eq!(select_ollama_fallback_model(&models5), None);
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn test_build_sync_model_fallback_without_system_alert() {
        let _temp_env = crate::settings::tests::TempEnv::new();

        let mut server = mockito::Server::new_async().await;
        let mock_url = server.url();
        std::env::set_var(
            "_XAVIER_TEST_OLLAMA_PROBE_URL",
            format!("{}/v1/models", mock_url),
        );

        // Ollama returns nomic-embed-text:latest, but NOT embeddinggemma
        let _mock = server
            .mock("GET", "/v1/models")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "object": "list",
                "data": [
                    {
                        "id": "nomic-embed-text:latest",
                        "object": "model"
                    }
                ]
            }"#,
            )
            .create_async()
            .await;

        let backend_config = EmbedderBackendConfig::Ollama(OllamaConfig {
            endpoint: format!("{}/api/embed", mock_url),
            model: "embeddinggemma".to_string(),
            dimension: 768,
        });

        let config = EmbedderConfig::Fallback(vec![backend_config]);
        let embedder = config.build_sync().unwrap();

        // The configured model was missing, but fallback to nomic-embed-text:latest succeeded,
        // so build_sync returned a valid embedder without defaulting to NoopEmbedder.
        assert_ne!(embedder.dimension(), 0);

        std::env::remove_var("_XAVIER_TEST_OLLAMA_PROBE_URL");
    }
}

#[cfg(test)]
mod local_endpoint_tests {
    use super::endpoint_is_local;

    #[test]
    fn classifies_endpoints() {
        for ok in [
            "http://localhost:11434/v1/embeddings",
            "http://127.0.0.1:8080",
            "http://127.1.2.3/x",
            "http://[::1]:9/x",
            "unix:/run/emb.sock",
            "/run/emb.sock",
            "http://user:pw@localhost/x",
        ] {
            assert!(endpoint_is_local(ok), "{ok}");
        }
        for bad in [
            "https://api.openai.com/v1/embeddings",
            "http://localhost.evil.com/v1",
            "http://127.0.0.1.evil.net/v1",
            "http://evil.com/localhost",
            "http://localhost@evil.com/",
            "http://10.0.0.5:11434",
            "http://0.0.0.0:1",
        ] {
            assert!(!endpoint_is_local(bad), "{bad}");
        }
    }
}

#[cfg(test)]
mod embed_warmup_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Counts `encode` calls; fails on demand. Touches no disk or network.
    struct CountingEmbedder {
        calls: AtomicUsize,
        fail: bool,
    }

    #[async_trait]
    impl Embedder for CountingEmbedder {
        async fn encode(&self, _text: &str) -> Result<Vec<f32>, EmbeddingError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                Err(EmbeddingError::Config("mock embed failure".to_string()))
            } else {
                Ok(vec![0.0; 4])
            }
        }

        fn dimension(&self) -> usize {
            4
        }
    }

    #[tokio::test]
    async fn warmup_calls_embed_exactly_once() {
        let embedder = CountingEmbedder {
            calls: AtomicUsize::new(0),
            fail: false,
        };
        warm_embedder(&embedder, true).await;
        assert_eq!(embedder.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn warmup_disabled_does_not_call_embed() {
        let embedder = CountingEmbedder {
            calls: AtomicUsize::new(0),
            fail: false,
        };
        warm_embedder(&embedder, false).await;
        assert_eq!(embedder.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn warmup_embed_error_is_contained() {
        let embedder = CountingEmbedder {
            calls: AtomicUsize::new(0),
            fail: true,
        };
        // Must return normally: no panic, no propagated error.
        warm_embedder(&embedder, true).await;
        assert_eq!(embedder.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn embed_warmup_interval_parsing() {
        use std::time::Duration;
        // Unset or invalid falls back to the 1200 s default.
        assert_eq!(
            embed_warmup_interval_from(None),
            Some(Duration::from_secs(1200))
        );
        assert_eq!(
            embed_warmup_interval_from(Some("soon")),
            Some(Duration::from_secs(1200))
        );
        assert_eq!(
            embed_warmup_interval_from(Some("-5")),
            Some(Duration::from_secs(1200))
        );
        // 0 disables the periodic re-warm (boot only).
        assert_eq!(embed_warmup_interval_from(Some("0")), None);
        // Below the minimum is clamped up to 60 s.
        assert_eq!(
            embed_warmup_interval_from(Some("10")),
            Some(Duration::from_secs(60))
        );
        assert_eq!(
            embed_warmup_interval_from(Some(" 300 ")),
            Some(Duration::from_secs(300))
        );
    }

    #[test]
    fn warmup_skipped_only_for_in_process_primary() {
        let gllm = EmbedderBackendConfig::Gllm(gllm_config());
        let ollama = EmbedderBackendConfig::Ollama(ollama_config());
        assert!(!warmup_supported(&EmbedderConfig::Fallback(vec![
            gllm.clone()
        ])));
        assert!(!warmup_supported(&EmbedderConfig::Fallback(vec![
            gllm.clone(),
            ollama.clone()
        ])));
        assert!(warmup_supported(&EmbedderConfig::Fallback(vec![
            ollama.clone(),
            gllm
        ])));
        assert!(warmup_supported(&EmbedderConfig::Fallback(vec![ollama])));
        assert!(!warmup_supported(&EmbedderConfig::Fallback(vec![])));
        assert!(!warmup_supported(&EmbedderConfig::Noop));
    }

    #[test]
    fn warmup_targets_only_primary_backend() {
        let ollama = EmbedderBackendConfig::Ollama(ollama_config());
        let gllm = EmbedderBackendConfig::Gllm(gllm_config());
        match warmup_primary(EmbedderConfig::Fallback(vec![ollama, gllm])) {
            EmbedderConfig::Fallback(backends) => {
                assert_eq!(backends.len(), 1);
                assert!(matches!(backends[0], EmbedderBackendConfig::Ollama(_)));
            }
            other => panic!("expected a fallback chain, got {other:?}"),
        }
    }

    /// Production config: `XAVIER_EMBEDDER=openai-compatible` with the local
    /// provider mode (Ollama nomic-embed-text). Must resolve to a single remote
    /// backend that is warmed, with or without the `local-gllm` feature.
    #[test]
    fn production_explicit_openai_compatible_is_warmed() {
        let _temp_env = crate::settings::tests::TempEnv::new();
        std::env::set_var("XAVIER_EMBEDDER", "openai-compatible");
        std::env::set_var("XAVIER_EMBEDDING_PROVIDER_MODE", "local");
        std::env::set_var(
            "XAVIER_EMBEDDING_LOCAL_URL",
            "http://localhost:11434/v1/embeddings",
        );
        std::env::set_var("XAVIER_EMBEDDING_LOCAL_MODEL", "nomic-embed-text");

        let config = EmbedderConfig::from_env();
        assert!(matches!(
            &config,
            EmbedderConfig::Fallback(backends)
                if backends.len() == 1
                    && matches!(backends[0], EmbedderBackendConfig::OpenAICompatible(_))
        ));
        assert!(warmup_supported(&config));
        match warmup_primary(config) {
            EmbedderConfig::Fallback(backends) => assert_eq!(backends.len(), 1),
            other => panic!("expected a fallback chain, got {other:?}"),
        }
    }

    #[test]
    fn warmup_guard_claims_once() {
        reset_warmup_guard();
        assert!(try_claim(&WARMUP_STARTED));
        assert!(!try_claim(&WARMUP_STARTED));
        assert!(!try_claim(&WARMUP_STARTED));
        reset_warmup_guard();
    }

    #[tokio::test(start_paused = true)]
    async fn periodic_warmup_rebuilds_after_noop_boot() {
        let builds = Arc::new(AtomicUsize::new(0));
        let counting = Arc::new(CountingEmbedder {
            calls: AtomicUsize::new(0),
            fail: false,
        });
        let build: WarmupBuilder = {
            let builds = builds.clone();
            let counting = counting.clone();
            Arc::new(move || {
                if builds.fetch_add(1, Ordering::SeqCst) == 0 {
                    let noop: Arc<dyn Embedder> = Arc::new(NoopEmbedder);
                    Ok(noop)
                } else {
                    let real: Arc<dyn Embedder> = counting.clone();
                    Ok(real)
                }
            })
        };
        let handle = tokio::spawn(run_warmup_task(
            build,
            Some(std::time::Duration::from_secs(60)),
        ));
        settle_until(|| builds.load(Ordering::SeqCst) == 1).await;
        assert_eq!(counting.calls.load(Ordering::SeqCst), 0);

        tokio::time::advance(std::time::Duration::from_secs(60)).await;
        settle_until(|| counting.calls.load(Ordering::SeqCst) == 1).await;
        assert_eq!(builds.load(Ordering::SeqCst), 2);
        assert_eq!(counting.calls.load(Ordering::SeqCst), 1);
        handle.abort();
    }

    /// Lets spawned tasks (and `spawn_blocking` completions) run until `done`
    /// holds, with a bounded wait.
    async fn settle_until(done: impl Fn() -> bool) {
        for _ in 0..2000 {
            if done() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn periodic_warmup_reencodes_on_each_tick() {
        let embedder = Arc::new(CountingEmbedder {
            calls: AtomicUsize::new(0),
            fail: false,
        });
        let unused: WarmupBuilder = Arc::new(|| Err(EmbeddingError::Config("unused".to_string())));
        let handle = tokio::spawn(run_periodic_warmup(
            Some(embedder.clone()),
            unused,
            std::time::Duration::from_secs(60),
        ));
        // Yield so the task reaches its first tick; the boot tick is consumed.
        for _ in 0..5 {
            tokio::task::yield_now().await;
        }
        assert_eq!(embedder.calls.load(Ordering::SeqCst), 0);

        tokio::time::advance(std::time::Duration::from_secs(60)).await;
        for _ in 0..5 {
            tokio::task::yield_now().await;
        }
        assert_eq!(embedder.calls.load(Ordering::SeqCst), 1);

        tokio::time::advance(std::time::Duration::from_secs(60)).await;
        for _ in 0..5 {
            tokio::task::yield_now().await;
        }
        assert_eq!(embedder.calls.load(Ordering::SeqCst), 2);
        handle.abort();
    }

    #[test]
    fn embed_warmup_env_opt_out() {
        let _temp_env = crate::settings::tests::TempEnv::new();
        std::env::remove_var("XAVIER_EMBED_WARMUP");
        assert!(embed_warmup_enabled());
        for off in ["0", "false", "OFF", " off "] {
            std::env::set_var("XAVIER_EMBED_WARMUP", off);
            assert!(!embed_warmup_enabled(), "{off:?} should disable warmup");
        }
        std::env::set_var("XAVIER_EMBED_WARMUP", "1");
        assert!(embed_warmup_enabled());
        std::env::remove_var("XAVIER_EMBED_WARMUP");
    }

    #[tokio::test]
    async fn circuit_breaker_embedder_trips_and_recovers() {
        use std::sync::atomic::AtomicBool;

        struct ToggleEmbedder {
            fail: AtomicBool,
        }

        #[async_trait]
        impl Embedder for ToggleEmbedder {
            async fn encode(&self, _text: &str) -> Result<Vec<f32>, EmbeddingError> {
                if self.fail.load(Ordering::SeqCst) {
                    Err(EmbeddingError::Network("down".to_string()))
                } else {
                    Ok(vec![1.0, 2.0, 3.0])
                }
            }
            fn dimension(&self) -> usize {
                3
            }
        }

        let inner = Arc::new(ToggleEmbedder {
            fail: AtomicBool::new(true),
        });
        let cb = CircuitBreakerEmbedder::new(inner.clone(), 2, std::time::Duration::from_secs(0));

        assert_eq!(cb.state(), CircuitState::Closed);
        assert!(cb.encode("a").await.is_err());
        assert_eq!(cb.consecutive_failures(), 1);
        assert!(cb.encode("b").await.is_err());
        assert_eq!(cb.consecutive_failures(), 2);

        // Cooldown is 0s so state transitions to HalfOpen; next call probes and succeeds.
        assert_eq!(cb.state(), CircuitState::HalfOpen);
        inner.fail.store(false, Ordering::SeqCst);
        let vec = cb.encode("c").await.expect("probe should succeed");
        assert_eq!(vec, vec![1.0, 2.0, 3.0]);
        assert_eq!(cb.state(), CircuitState::Closed);
        assert_eq!(cb.consecutive_failures(), 0);
    }
}
