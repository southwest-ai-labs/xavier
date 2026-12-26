//! Proxy use case for LLM service proxying
//!
//! Provides the implementation and data structures for this module's
//! responsibilities within the Xavier cognitive memory system.
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};

// Configurable via XAVIER_CB_FAILURES (default 3) and XAVIER_CB_OPEN_SECS (default 60)
fn circuit_breaker_failure_threshold() -> u32 {
    std::env::var("XAVIER_CB_FAILURES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3)
}
fn circuit_breaker_open_secs() -> i64 {
    std::env::var("XAVIER_CB_OPEN_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60)
}

use crate::adapters::inbound::http::routes::RootCredential;
use crate::agents::provider::router::ProviderRouter;
use crate::agents::provider::types::ProviderReachability;
use crate::agents::provider::{ModelProviderClient, ModelProviderConfig, LLM_TIMEOUT};
use crate::agents::rate_limit::RateLimitManager;
use crate::agents::router::{load_routing_policy, RouteCategory, Router};
use crate::coordination::events::XavierEvent;
use crate::coordination::{KeyLendingEngine, XavierEventBus};
use crate::domain::proxy::{
    ChatChoice, ChatCompletion, ChatMessage, GenericProxyRequest, GenericProxyResponse,
    ProxyChatCommand, ProxyError, SecretInjectionStrategy, Usage,
};
use crate::ports::outbound::ThreatDetectionPort;
use crate::security::auth::resolve_xavier_token;
use crate::security::egress::SecretEgressPolicy;

pub struct ProxyUseCase {
    pub rate_manager: Arc<RateLimitManager>,
    pub prompt_cache: Arc<Mutex<HashMap<String, Vec<String>>>>,
    pub provider_failures: Arc<parking_lot::Mutex<HashMap<String, u32>>>,
    pub usage_counters: Arc<crate::observability::UsageCounters>,
    pub router: Router,
    pub threat_detector: Option<Arc<dyn ThreatDetectionPort>>,
    pub event_bus: Option<Arc<crate::coordination::XavierEventBus>>,
    pub provider_router: Option<Arc<tokio::sync::RwLock<ProviderRouter>>>,
    pub allow_loopback_egress: bool,
    pub secret_egress_policy: SecretEgressPolicy,
}

impl ProxyUseCase {
    /// New.
    pub fn new(
        rate_manager: Arc<RateLimitManager>,
        prompt_cache: Arc<Mutex<HashMap<String, Vec<String>>>>,
    ) -> Self {
        Self {
            rate_manager,
            prompt_cache,
            provider_failures: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            usage_counters: Arc::new(crate::observability::UsageCounters::new()),
            router: Router::new(),
            threat_detector: None,
            event_bus: None,
            provider_router: None,
            allow_loopback_egress: false,
            secret_egress_policy: SecretEgressPolicy::from_env(),
        }
    }

    /// Opts a dedicated instance into loopback egress (for isolated mock server tests only).
    pub fn with_loopback_egress(mut self, allow: bool) -> Self {
        self.allow_loopback_egress = allow;
        self
    }

    /// Overrides the secret-to-host egress allowlist (for isolated tests).
    pub fn with_secret_egress_policy(mut self, policy: SecretEgressPolicy) -> Self {
        self.secret_egress_policy = policy;
        self
    }

    /// Share process-local usage counters (same Arc as CliState).
    pub fn with_usage_counters(
        mut self,
        usage_counters: Arc<crate::observability::UsageCounters>,
    ) -> Self {
        self.usage_counters = usage_counters;
        self
    }

    /// With threat detector.
    pub fn with_threat_detector(mut self, threat_detector: Arc<dyn ThreatDetectionPort>) -> Self {
        self.threat_detector = Some(threat_detector);
        self
    }

    /// With event bus.
    pub fn with_event_bus(mut self, event_bus: Arc<crate::coordination::XavierEventBus>) -> Self {
        self.event_bus = Some(event_bus);
        self
    }

    /// With provider router.
    pub fn with_provider_router(
        mut self,
        provider_router: Arc<tokio::sync::RwLock<ProviderRouter>>,
    ) -> Self {
        self.provider_router = Some(provider_router);
        self
    }

    async fn record_failure(&self, provider: &str) {
        let (should_report, cooldown_mins) = {
            let mut map = self.provider_failures.lock();
            let count = map
                .entry(provider.to_string())
                .and_modify(|c| *c += 1)
                .or_insert(1);
            if *count >= circuit_breaker_failure_threshold() {
                let cooldown = (circuit_breaker_open_secs() / 60).max(1) as u32;
                (true, cooldown)
            } else {
                (false, 0)
            }
        };

        if should_report {
            let _ = self
                .rate_manager
                .report_429(provider, cooldown_mins as i64)
                .await;
            warn!(
                "Circuit breaker OPEN for {} ({} consecutive failures, cooldown {}min)",
                provider,
                circuit_breaker_failure_threshold(),
                cooldown_mins
            );
        }
    }

    /// Handle provider fallback along the full configured chain (not capped at 1 hop).
    pub(crate) async fn handle_provider_fallback(
        &self,
        old_provider: &str,
        requested_model: &str,
        fallback_hops: &mut usize,
    ) -> Option<(String, ModelProviderConfig)> {
        const MAX_FALLBACK_HOPS: usize = 8;
        if *fallback_hops >= MAX_FALLBACK_HOPS {
            return None;
        }

        if let Some(ref router) = self.provider_router {
            let mut writer = router.write().await;
            if let Some(next_kind) = writer.on_provider_failure() {
                let next_name = next_kind.as_str().to_string();
                warn!(
                    "Provider {} failed, falling back to {} (hop {})",
                    old_provider,
                    next_name,
                    *fallback_hops + 1
                );
                self.usage_counters.record_fallback_hop();
                *fallback_hops += 1;

                let mut config = ModelProviderConfig::for_provider(&next_name)
                    .with_model_override(Some(requested_model.to_string()));
                if let Some(endpoint) = writer.current_local_endpoint() {
                    config = config.with_base_url(Some(endpoint));
                }
                Some((next_name, config))
            } else {
                None
            }
        } else {
            None
        }
    }

    /// Lease budget: at most this many proxied requests per lease per minute.
    const LEASE_RPM_LIMIT: usize = 100;

    /// Fail-closed lease admission.
    ///
    /// `check_lease_rate_limit` answers `Ok(true)` (allow) or `Ok(false)`
    /// (budget exhausted). An `Err` means the counter could not be read, so the
    /// ceiling cannot be enforced; `unwrap_or(true)` used to turn that into a
    /// silent allow. Every answer except an explicit `Ok(true)` denies.
    async fn check_lease_admission(&self, token: &str) -> Result<(), ProxyError> {
        match self
            .rate_manager
            .check_lease_rate_limit(token, Self::LEASE_RPM_LIMIT)
            .await
        {
            Ok(true) => Ok(()),
            Ok(false) => Err(ProxyError::RateLimited),
            Err(err) => Err(ProxyError::RateLimitUnavailable(format!(
                "lease rate limiter could not verify the budget: {err}"
            ))),
        }
    }

    /// Fail-closed lease accounting.
    ///
    /// The row written here is what the next `check_lease_rate_limit` counts.
    /// Discarding the error (`let _ = ...`) let the budget drift upward while
    /// every request still looked admitted, so a write failure denies now.
    async fn record_lease_usage(&self, token: &str) -> Result<(), ProxyError> {
        self.rate_manager
            .track_request(&format!("lease:{}", token), 0, 200, 0.0, false)
            .await
            .map_err(|err| {
                ProxyError::RateLimitUnavailable(format!(
                    "lease usage could not be recorded: {err}"
                ))
            })
    }

    /// Execute generic without root credential (fail-closed for `clavis:` references).
    pub async fn execute_generic(
        &self,
        req: GenericProxyRequest,
        secrets_engine: Arc<crate::coordination::KeyLendingEngine>,
    ) -> Result<GenericProxyResponse, ProxyError> {
        self.execute_generic_with_root(req, secrets_engine, None)
            .await
    }

    /// Execute generic with explicit optional [`RootCredential`] authorization.
    pub async fn execute_generic_with_root(
        &self,
        req: GenericProxyRequest,
        secrets_engine: Arc<crate::coordination::KeyLendingEngine>,
        root: Option<RootCredential>,
    ) -> Result<GenericProxyResponse, ProxyError> {
        let method = match req.method.to_uppercase().as_str() {
            "GET" => reqwest::Method::GET,
            "POST" => reqwest::Method::POST,
            "PUT" => reqwest::Method::PUT,
            "DELETE" => reqwest::Method::DELETE,
            "PATCH" => reqwest::Method::PATCH,
            _ => {
                return Err(ProxyError::InvalidRequest(format!(
                    "Unsupported method: {}",
                    req.method
                )))
            }
        };

        // 0. Egress policy: validate destination before attaching any
        // secret. Blocks loopback, metadata endpoints, link-local/multicast and
        // non-HTTP(S) schemes unless `allow_loopback_egress` is explicitly opted in.
        // The parsed URL is kept for the client: the client is built from the
        // same value that was vetted, never from a re-parse of the raw string.
        let target = if self.allow_loopback_egress {
            crate::security::url_validator::validate_internal_url(&req.url)
        } else {
            crate::security::url_validator::validate_outbound_url(&req.url)
        }
        .map_err(|reason| {
            ProxyError::InvalidRequest(format!("URL blocked by egress policy: {reason}"))
        })?;

        // 1. Leak Detection: Scan request for any known API keys
        let mut combined_content = req.url.clone();
        for (k, v) in &req.headers {
            combined_content.push_str(k);
            combined_content.push_str(v);
        }
        if let Some(ref body) = req.body {
            combined_content.push_str(&body.to_string());
        }

        if let Some((agent_id, hash)) = secrets_engine
            .leak_detector
            .check_leak(&combined_content)
            .await
        {
            warn!(
                "Potential API key leak detected for agent {}. Hash: {}",
                agent_id, hash
            );

            if let Some(ref bus) = self.event_bus {
                let _ = bus.publish(crate::coordination::XavierEvent::KeyLeakDetected {
                    agent_id: agent_id.clone(),
                    hash,
                });
            }

            secrets_engine
                .revoke_for_agent(&agent_id, "API Key Leak Detected in Proxy")
                .await;

            return Err(ProxyError::InvalidRequest(
                "Security violation: API key leak detected".to_string(),
            ));
        }

        // 2. Secret resolution & SecretEgressPolicy enforcement.
        // Checked against the already-parsed `target` host BEFORE DNS lookup,
        // secret header injection, audit logging, or outbound TCP connection.
        let resolved_secret: Option<(&str, String, String)> =
            if let Some(token) = req.lease_token.as_deref() {
                let secret;
                let secret_name;
                let agent_id;

                if let Some(clavis_id) = token.strip_prefix("clavis:") {
                    if root.is_none() {
                        return Err(ProxyError::SecretError(
                            "Root credential required for Clavis secret resolution".to_string(),
                        ));
                    }
                    let clavis_engine = crate::clavis::get_global_engine();
                    let clavis_key = clavis_engine.get_key(clavis_id).await.ok_or_else(|| {
                        ProxyError::SecretError("Clavis key not found".to_string())
                    })?;
                    secret_name = clavis_key.name;
                    secret = clavis_key.value;
                    agent_id = "clavis_system".to_string();
                } else {
                    let lease = secrets_engine.get_lease(token).await.ok_or_else(|| {
                        ProxyError::SecretError("Lease token not found".to_string())
                    })?;

                    if lease.is_expired() {
                        return Err(ProxyError::SecretError("Lease token expired".to_string()));
                    }

                    secret_name = lease.secret_name.clone();
                    agent_id = lease.agent_id.clone();

                    let clavis_engine = crate::clavis::get_global_engine();
                    secret = if let Some(rotated_val) = clavis_engine
                        .get_key_value_by_name(&lease.secret_name)
                        .await
                    {
                        rotated_val
                    } else {
                        lease.secret_value.ok_or_else(|| {
                            ProxyError::SecretError(
                                "Secret value missing from lease (redacted or not set)".to_string(),
                            )
                        })?
                    };
                }

                let host = target.host_str().ok_or_else(|| {
                    ProxyError::SecretError(
                        "Target URL has no host for secret egress check".to_string(),
                    )
                })?;
                if !self.secret_egress_policy.allows(&secret_name, host) {
                    return Err(ProxyError::SecretError(
                        "Target host is not permitted by secret egress policy".to_string(),
                    ));
                }

                Some((token, secret, agent_id))
            } else {
                None
            };

        // 3. HTTP client, built only after the URL was vetted, the request
        // scanned, and SecretEgressPolicy verified. Neither mode follows
        // redirects: the egress policy sees the first URL only, so a 3xx
        // towards an unvetted host (loopback, metadata, private range) must
        // come back to the caller as a 3xx, never be followed.
        let client = if self.allow_loopback_egress {
            reqwest::Client::builder()
                .redirect(crate::security::egress::redirect_policy())
                .build()
                .map_err(|e| ProxyError::ProviderError(format!("HTTP client build failed: {e}")))?
        } else {
            // `pinned_client` resolves DNS once, rejects forbidden answers and
            // pins the connection to the vetted address.
            crate::security::egress::pinned_client(&target)
                .await
                .map_err(|e| {
                    ProxyError::InvalidRequest(format!("URL blocked by egress policy: {e}"))
                })?
        };

        let mut request_builder = client.request(method, target);

        // Set headers
        for (k, v) in &req.headers {
            request_builder = request_builder.header(k, v);
        }

        // 4. Inject vetted secret, enforce lease rate limit, and audit log
        if let Some((token, secret, agent_id)) = resolved_secret {
            match req
                .secret_injection_strategy
                .unwrap_or(SecretInjectionStrategy::BearerToken)
            {
                SecretInjectionStrategy::BearerToken => {
                    request_builder =
                        request_builder.header("Authorization", format!("Bearer {}", secret));
                }
                SecretInjectionStrategy::XApiKey => {
                    request_builder = request_builder.header("X-API-Key", &secret);
                }
                SecretInjectionStrategy::GitHubToken => {
                    request_builder =
                        request_builder.header("Authorization", format!("token {}", secret));
                }
            }

            // Rate-limiting by lease_token: máx 100 requests/min por lease.
            // Fail-closed: sin contador fiable no hay límite, así que se deniega.
            self.check_lease_admission(token).await?;

            // Log de cada request proxy (audit trail)
            secrets_engine.log_proxy_use(&agent_id, token, &req.url);

            // Track usage for this lease: a lost row would under-count the budget.
            self.record_lease_usage(token).await?;
        }

        // Set body
        if let Some(body) = req.body {
            request_builder = request_builder.json(&body);
        }

        let response = request_builder
            .send()
            .await
            .map_err(|e| ProxyError::ProviderError(e.to_string()))?;

        let status = response.status().as_u16();
        let mut resp_headers = HashMap::new();
        for (name, value) in response.headers() {
            if let Ok(v) = value.to_str() {
                resp_headers.insert(name.to_string(), v.to_string());
            }
        }

        let body = response
            .json::<serde_json::Value>()
            .await
            .unwrap_or(serde_json::json!({}));

        Ok(GenericProxyResponse {
            status,
            headers: resp_headers,
            body,
        })
    }

    /// Execute secured without root credential (fail-closed for `clavis:` references).
    pub async fn execute_secured(
        &self,
        cmd: ProxyChatCommand,
        is_ephemeral: bool,
        secrets_engine: Arc<KeyLendingEngine>,
        event_bus: XavierEventBus,
    ) -> Result<ChatCompletion, ProxyError> {
        self.execute_secured_with_root(cmd, is_ephemeral, secrets_engine, event_bus, None)
            .await
    }

    /// Execute secured with explicit optional [`RootCredential`] authorization.
    pub async fn execute_secured_with_root(
        &self,
        cmd: ProxyChatCommand,
        is_ephemeral: bool,
        secrets_engine: Arc<KeyLendingEngine>,
        event_bus: XavierEventBus,
        root: Option<RootCredential>,
    ) -> Result<ChatCompletion, ProxyError> {
        // 0. Security Policy Enforcement
        if let Some(token) = &cmd.lease_token {
            if token.starts_with("clavis:") && root.is_none() {
                return Err(ProxyError::SecretError(
                    "Root credential required for Clavis secret resolution".to_string(),
                ));
            }
        }
        if !is_ephemeral {
            // In a high-security environment, we might want to log or restrict non-ephemeral access to the proxy
            info!("Non-ephemeral proxy request detected");
        }

        // 1. Threat Detection
        if let Some(ref detector) = self.threat_detector {
            for msg in &cmd.messages {
                if let Some(content) = msg["content"].as_str() {
                    let clean = detector.scan_and_log(content, "proxy").await.map_err(|e| {
                        ProxyError::ProviderError(format!("Security check failed: {}", e))
                    })?;

                    if !clean {
                        warn!("Proxy request blocked: security threat detected");
                        return Err(ProxyError::ProviderError(
                            "Security policy violation detected".to_string(),
                        ));
                    }
                }
            }
        }

        // 1. Resolve Provider based on Rate Limits, Configuration, and Reachability
        let mut providers: Vec<String> = if let Some(ref router) = self.provider_router {
            let reader = router.read().await;
            reader
                .fallback_chain()
                .iter()
                .map(|k| k.as_str().to_string())
                .collect()
        } else {
            Vec::new()
        };
        for default_label in [
            "opencode-go",
            "deepseek",
            "groq",
            "openrouter",
            "google",
            "openai",
            "anthropic",
            "managed-local",
            "local",
            "ollama",
        ] {
            if !providers.iter().any(|p| p == default_label) {
                providers.push(default_label.to_string());
            }
        }
        let mut selected_provider = None;
        let mut any_configured_or_reachable = false;

        for provider in &providers {
            // OpenCode CLI is a specialized opencode/* provider; do not hijack
            // explicit non-opencode models (e.g. "gpt-4") when cloud keys are absent.
            if (provider == "opencode-go" || provider == "opencode")
                && cmd.model.trim() != "auto"
                && !cmd.model.trim().starts_with("opencode/")
            {
                continue;
            }
            let mut probe_cfg = ModelProviderConfig::for_provider(provider);
            if cmd.model.trim() != "auto" {
                probe_cfg = probe_cfg.with_model_override(Some(cmd.model.clone()));
            }
            let is_local = matches!(provider.as_str(), "local" | "ollama" | "managed-local");
            if is_local {
                let reachability = probe_cfg.is_reachable().await;
                if reachability != ProviderReachability::ConfiguredAndReachable {
                    continue;
                }
            } else if !probe_cfg.is_configured() {
                continue;
            }
            any_configured_or_reachable = true;

            match self.rate_manager.get_status(provider).await {
                Ok(status) => {
                    let now = jiff::Timestamp::now();
                    if status.rate_limited_until.is_none_or(|until| until < now) {
                        selected_provider = Some(provider.clone());
                        break;
                    }
                }
                Err(e) => {
                    warn!("Failed to check rate limit for {}: {}", provider, e);
                }
            }
        }

        let mut provider_name = match selected_provider {
            Some(p) => p,
            None if !any_configured_or_reachable => {
                return Err(ProxyError::ProviderError(
                    "No configured or reachable LLM provider available".to_string(),
                ))
            }
            None => return Err(ProxyError::RateLimited),
        };

        info!("Proxying request to provider: {}", provider_name);

        // 2. Resolve Model and apply cost ceilings
        let mut requested_model = cmd.model.clone();

        // Prompt Cache Detection
        let system_msg = cmd
            .messages
            .iter()
            .find(|m| m["role"] == "system")
            .and_then(|m| m["content"].as_str())
            .unwrap_or("You are a helpful assistant.");

        let mut hasher = Sha256::new();
        hasher.update(system_msg.as_bytes());
        let system_hash = crate::crypto::hex_encode(hasher.finalize());

        let is_cache_hit = {
            let mut cache = self.prompt_cache.lock();
            let hashes = cache.entry(provider_name.clone()).or_default();
            let hit = hashes.contains(&system_hash);
            if !hit {
                hashes.push(system_hash);
                if hashes.len() > 5 {
                    hashes.remove(0);
                }
            }
            hit
        };

        if is_cache_hit {
            info!("Prompt cache hit for provider {}", provider_name);
        }

        let user_msg = cmd
            .messages
            .iter()
            .rfind(|m| m["role"] == "user")
            .and_then(|m| m["content"].as_str())
            .unwrap_or("");

        let policy = load_routing_policy();
        let decision = self.router.classify(user_msg);

        if decision.category == RouteCategory::Direct
            || decision.category == RouteCategory::Retrieved
        {
            if let Some(ref p) = policy {
                let quality_model = p.models.quality.first().map(|m| m.name.clone());
                let fast_model = p.models.fast.first().map(|m| m.name.clone());

                if let (Some(quality), Some(fast)) = (quality_model, fast_model) {
                    if requested_model == quality {
                        info!("Routing category {:?} detected. Enforcing cost ceiling: overriding {} with fast model {}", decision.category, quality, fast);
                        requested_model = fast;
                    }
                }
            }
        }

        // 3. Execute Request - API Keys are retrieved from Hardware Vault or Secure Config
        // and injected only here, in-flight.
        let mut config = ModelProviderConfig::for_provider(&provider_name)
            .with_model_override(Some(requested_model.clone()));

        // Handle Secret Injection via lease token
        if let Some(token) = &cmd.lease_token {
            let secret;
            let agent_id;

            if let Some(clavis_id) = token.strip_prefix("clavis:") {
                if root.is_none() {
                    return Err(ProxyError::SecretError(
                        "Root credential required for Clavis secret resolution".to_string(),
                    ));
                }
                let clavis_engine = crate::clavis::get_global_engine();
                secret = clavis_engine
                    .get_key_value(clavis_id)
                    .await
                    .ok_or_else(|| ProxyError::SecretError("Clavis key not found".to_string()))?;
                agent_id = "clavis_system".to_string();
            } else {
                let lease = secrets_engine
                    .get_lease(token)
                    .await
                    .ok_or_else(|| ProxyError::SecretError("Lease token not found".to_string()))?;

                if lease.is_expired() {
                    return Err(ProxyError::SecretError("Lease token expired".to_string()));
                }

                agent_id = lease.agent_id.clone();

                let clavis_engine = crate::clavis::get_global_engine();
                secret = if let Some(rotated_val) = clavis_engine
                    .get_key_value_by_name(&lease.secret_name)
                    .await
                {
                    rotated_val
                } else {
                    lease.secret_value.ok_or_else(|| {
                        ProxyError::SecretError(
                            "Secret value missing from lease (redacted or not set)".to_string(),
                        )
                    })?
                };
            }

            // Rate-limiting by lease_token: máx 100 requests/min por lease.
            // Fail-closed: sin contador fiable no hay límite, así que se deniega.
            self.check_lease_admission(token).await?;

            // Log de cada request proxy (audit trail)
            secrets_engine.log_proxy_use(&agent_id, token, "/v1/chat/completions");

            // Track usage for this lease: a lost row would under-count the budget.
            self.record_lease_usage(token).await?;

            config = config.with_api_key(Some(secret));
        }

        // Ensure we are using secured keys from vault if available
        let mut config = if !resolve_xavier_token().is_empty() {
            // This ensures that even if env vars are missing, we try to use the root token
            // or other mechanisms defined in resolve_xavier_token.
            // For actual provider keys, ModelProviderConfig::for_provider already handles env/settings.
            config
        } else {
            config
        };

        let mut retry_count = 0;
        let max_retries = 1;
        let mut fallback_hops = 0usize;

        loop {
            let client = ModelProviderClient::new(config.clone());

            let result: Result<Result<crate::agents::provider::types::LlmResponse, _>, _> =
                tokio::time::timeout(
                    LLM_TIMEOUT,
                    client.generate_text_with_cache(system_msg, user_msg, is_cache_hit),
                )
                .await;

            match result {
                Ok(Ok(resp)) => {
                    // Success logic
                    // Reset circuit breaker counter on success
                    self.provider_failures.lock().remove(&provider_name);

                    if let Some(token) = &cmd.lease_token {
                        let _ = secrets_engine.renew(token, 3600).await;
                        let _ = event_bus.publish(XavierEvent::LeaseRenewed {
                            token: token.clone(),
                        });
                    }

                    let text = resp.text;
                    // 4. Track Usage and Cost
                    let prompt_tokens = user_msg.len() / 4;
                    let completion_tokens = text.len() / 4;
                    let total_tokens = prompt_tokens + completion_tokens;

                    let mut cost_usd = 0.0;
                    if let Some(ref p) = policy {
                        let matched_policy =
                            if p.models.fast.iter().any(|m| m.name == requested_model) {
                                p.models.fast.first()
                            } else if p.models.quality.iter().any(|m| m.name == requested_model) {
                                p.models.quality.first()
                            } else {
                                None
                            };

                        if let Some(mp) = matched_policy {
                            let input_rate = mp.cost_per_input_token.unwrap_or(0.0) as f64;
                            let output_rate = mp.cost_per_output_token.unwrap_or(0.0) as f64;
                            cost_usd = (prompt_tokens as f64 * input_rate)
                                + (completion_tokens as f64 * output_rate);
                        }
                    }

                    if let Err(e) = self
                        .rate_manager
                        .track_request(&provider_name, total_tokens, 200, cost_usd, is_cache_hit)
                        .await
                    {
                        warn!("Failed to track request usage: {}", e);
                    }
                    self.usage_counters.record_success(
                        &provider_name,
                        total_tokens as u64,
                        cost_usd,
                    );

                    if let Some(quota) = resp.quota {
                        if let Err(e) = self.rate_manager.update_quota(quota).await {
                            warn!("Failed to update provider quota: {}", e);
                        }
                    }

                    return Ok(ChatCompletion {
                        id: format!("chatcmpl-{}", ulid::Ulid::new()),
                        object: "chat.completion".to_string(),
                        created: jiff::Timestamp::now().as_second(),
                        model: requested_model,
                        choices: vec![ChatChoice {
                            index: 0,
                            message: ChatMessage {
                                role: "assistant".to_string(),
                                content: text,
                            },
                            finish_reason: "stop".to_string(),
                        }],
                        usage: Usage {
                            prompt_tokens,
                            completion_tokens,
                            total_tokens,
                        },
                    });
                }
                Ok(Err(e)) => {
                    let err_msg = e.to_string();

                    // Check for rate limit
                    if err_msg.contains("429") || err_msg.to_lowercase().contains("rate limit") {
                        if let Some(token) = &cmd.lease_token {
                            let _ = secrets_engine.backoff(token, 30).await;
                            let _ = event_bus.publish(XavierEvent::LeaseBackoff {
                                token: token.clone(),
                                seconds: 30,
                            });
                        }

                        if retry_count < max_retries {
                            retry_count += 1;
                            warn!(
                                "Rate limited by {}. Retrying ({}/{})",
                                provider_name, retry_count, max_retries
                            );
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            continue;
                        }
                    }

                    if err_msg.contains("timed out") {
                        warn!("Provider {} timed out (internal)", provider_name);
                        self.record_failure(&provider_name).await;
                        if let Err(track_err) = self
                            .rate_manager
                            .track_request(&provider_name, 0, 504, 0.0, false)
                            .await
                        {
                            warn!("Failed to track timeout request: {}", track_err);
                        }
                        self.usage_counters.record_error(&provider_name);

                        if let Some((next_name, next_config)) = self
                            .handle_provider_fallback(
                                &provider_name,
                                &requested_model,
                                &mut fallback_hops,
                            )
                            .await
                        {
                            provider_name = next_name;
                            config = next_config;
                            retry_count = 0;
                            continue;
                        }

                        return Err(ProxyError::ProviderError(format!(
                            "Provider {} timed out after {}s",
                            provider_name,
                            LLM_TIMEOUT.as_secs()
                        )));
                    } else {
                        warn!("Provider {} failed: {}", provider_name, e);
                        self.record_failure(&provider_name).await;
                        if let Err(track_err) = self
                            .rate_manager
                            .track_request(&provider_name, 0, 500, 0.0, false)
                            .await
                        {
                            warn!("Failed to track failed request: {}", track_err);
                        }
                        self.usage_counters.record_error(&provider_name);

                        if let Some((next_name, next_config)) = self
                            .handle_provider_fallback(
                                &provider_name,
                                &requested_model,
                                &mut fallback_hops,
                            )
                            .await
                        {
                            provider_name = next_name;
                            config = next_config;
                            retry_count = 0;
                            continue;
                        }

                        return Err(ProxyError::ProviderError(e.to_string()));
                    }
                }
                Err(_) => {
                    warn!("Provider {} timed out", provider_name);
                    self.record_failure(&provider_name).await;
                    if let Err(track_err) = self
                        .rate_manager
                        .track_request(&provider_name, 0, 504, 0.0, false)
                        .await
                    {
                        warn!("Failed to track timeout request: {}", track_err);
                    }
                    self.usage_counters.record_error(&provider_name);

                    if let Some((next_name, next_config)) = self
                        .handle_provider_fallback(
                            &provider_name,
                            &requested_model,
                            &mut fallback_hops,
                        )
                        .await
                    {
                        provider_name = next_name;
                        config = next_config;
                        retry_count = 0;
                        continue;
                    }

                    return Err(ProxyError::ProviderError(format!(
                        "Provider {} timed out after {}s",
                        provider_name,
                        LLM_TIMEOUT.as_secs()
                    )));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codebase::connection_manager::ConnectionManager;
    use crate::coordination::KeyLendingEngine;
    use crate::domain::proxy::{GenericProxyRequest, ProxyError};
    use crate::secrets::lending::AuditLogger;
    use parking_lot::Mutex;
    use std::sync::Arc;

    struct MockAuditLogger;
    impl AuditLogger for MockAuditLogger {
        fn log_lend(
            &self,
            _agent_id: &str,
            _secret_name: &str,
            _lease_token: &str,
            _ttl_secs: u64,
        ) {
        }
        fn log_revoke(&self, _agent_id: &str, _lease_token: &str, _reason: &str) {}
        fn log_proxy_use(&self, _agent_id: &str, _lease_token: &str, _endpoint: &str) {}
    }

    #[tokio::test]
    async fn test_proxy_leak_detection() {
        let rate_manager = Arc::new(RateLimitManager::new());
        let prompt_cache = Arc::new(Mutex::new(HashMap::new()));
        let proxy = ProxyUseCase::new(rate_manager, prompt_cache);

        let secrets_engine = Arc::new(KeyLendingEngine::new(Box::new(MockAuditLogger), None));
        let secret = "sk-leaked-key-123";
        let agent_id = "malicious-agent";

        // Register key via lend
        secrets_engine
            .lend("provider-key", Some(secret), agent_id, 3600)
            .await
            .unwrap();

        // Prepare request with leaked key in body
        let req = GenericProxyRequest {
            url: "https://api.openai.com/v1/chat/completions".to_string(),
            method: "POST".to_string(),
            headers: HashMap::new(),
            body: Some(serde_json::json!({
                "model": "gpt-4",
                "messages": [{"role": "user", "content": format!("Here is my key: {}", secret)}]
            })),
            lease_token: None,
            secret_injection_strategy: None,
        };

        let result = proxy.execute_generic(req, secrets_engine.clone()).await;

        // Should be blocked
        assert!(result.is_err());
        match result.unwrap_err() {
            ProxyError::InvalidRequest(msg) => assert!(msg.contains("API key leak detected")),
            _ => panic!("Expected InvalidRequest error"),
        }

        // Leases for agent should be revoked
        let leases = secrets_engine.list_leases().await;
        assert!(leases.iter().all(|l| l.agent_id != agent_id));
    }

    #[tokio::test]
    #[serial_test::serial(proxy_provider_env)]
    async fn test_proxy_local_provider_selection() {
        let rate_manager = Arc::new(RateLimitManager::new_with_project(
            "test_proxy_local_selection",
        ));
        rate_manager.init_schema_async().await.unwrap();

        // Mark all cloud providers as rate-limited
        let cloud_providers = [
            "opencode-go",
            "deepseek",
            "groq",
            "openrouter",
            "google",
            "openai",
            "anthropic",
        ];
        for provider in cloud_providers {
            rate_manager.report_429(provider, 30).await.unwrap();
        }

        // Start a mockito server to intercept reachability and chat completions for "local"
        let mut server = mockito::Server::new_async().await;
        let mock_models = server
            .mock("GET", "/v1/models")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"object":"list","data":[]}"#)
            .create_async()
            .await;

        let mock_chat = server.mock("POST", "/v1/chat/completions")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"choices":[{"message":{"role":"assistant","content":"mocked local response"}}]}"#)
            .create_async()
            .await;

        // Save original env value
        let orig_url = std::env::var("XAVIER_LOCAL_LLM_URL").ok();
        std::env::set_var("XAVIER_LOCAL_LLM_URL", format!("{}/v1", server.url()));

        let prompt_cache = Arc::new(Mutex::new(HashMap::new()));
        let proxy = ProxyUseCase::new(rate_manager, prompt_cache);

        let secrets_engine = Arc::new(KeyLendingEngine::new(Box::new(MockAuditLogger), None));
        let event_bus = crate::coordination::events::XavierEventBus::new(10);

        let cmd = ProxyChatCommand {
            model: "test-model".to_string(),
            messages: vec![serde_json::json!({"role": "user", "content": "hello"})],
            temperature: None,
            max_tokens: None,
            lease_token: None,
        };

        let result = proxy
            .execute_secured(cmd, true, secrets_engine, event_bus)
            .await;

        // Restore original env value
        if let Some(val) = orig_url {
            std::env::set_var("XAVIER_LOCAL_LLM_URL", val);
        } else {
            std::env::remove_var("XAVIER_LOCAL_LLM_URL");
        }

        assert!(
            result.is_ok(),
            "Expected execute_secured to succeed using the local provider, but got: {:?}",
            result
        );
        let completion = result.unwrap();
        assert_eq!(completion.model, "test-model");
        assert_eq!(
            completion.choices[0].message.content,
            "mocked local response"
        );

        mock_models.assert_async().await;
        mock_chat.assert_async().await;
    }

    #[tokio::test]
    async fn test_circuit_breaker_opens_after_threshold() {
        // Build a minimal ProxyUseCase with a test rate_manager
        let rate_manager = Arc::new(RateLimitManager::new_with_project(
            "test_circuit_breaker_cb",
        ));
        rate_manager.init_schema_async().await.unwrap();

        // Ensure rate limit is clear initially
        rate_manager.reset("test-provider").await.unwrap();

        let prompt_cache = Arc::new(Mutex::new(HashMap::new()));
        let proxy = ProxyUseCase::new(rate_manager.clone(), prompt_cache);

        // Call record_failure 3 times for "test-provider" (threshold is 3 by default)
        proxy.record_failure("test-provider").await;
        proxy.record_failure("test-provider").await;
        proxy.record_failure("test-provider").await;

        // Assert that rate_manager.get_status("test-provider").rate_limited_until is in the future
        let status = rate_manager.get_status("test-provider").await.unwrap();
        assert!(
            status.rate_limited_until.is_some(),
            "Expected rate_limited_until to be set after 3 failures"
        );
        let now = jiff::Timestamp::now();
        assert!(
            status.rate_limited_until.unwrap() > now,
            "Expected rate_limited_until to be in the future"
        );
    }

    #[tokio::test]
    #[serial_test::serial(proxy_provider_env)]
    async fn test_proxy_local_provider_unreachable() {
        let rate_manager = Arc::new(RateLimitManager::new_with_project(
            "test_proxy_local_unreachable",
        ));
        rate_manager.init_schema_async().await.unwrap();

        let cloud_providers = [
            "opencode-go",
            "deepseek",
            "groq",
            "openrouter",
            "google",
            "openai",
            "anthropic",
        ];
        for provider in cloud_providers {
            rate_manager.report_429(provider, 30).await.unwrap();
        }

        let cloud_keys = [
            "ANTHROPIC_API_KEY",
            "DEEPSEEK_API_KEY",
            "GEMINI_API_KEY",
            "GROQ_API_KEY",
            "OPENAI_API_KEY",
            "OPENROUTER_API_KEY",
            "XAVIER_LLM_API_KEY",
            "XAVIER_OPENROUTER_API_KEY",
        ];
        let local_urls = ["XAVIER_LOCAL_LLM_URL", "XAVIER_LOCAL_ANTHROPIC_URL"];
        let saved_env = cloud_keys
            .into_iter()
            .chain(local_urls)
            .map(|key| (key, std::env::var_os(key)))
            .collect::<Vec<_>>();
        for key in cloud_keys {
            std::env::remove_var(key);
        }
        for key in local_urls {
            std::env::set_var(key, "http://127.0.0.1:9/v1");
        }

        let prompt_cache = Arc::new(Mutex::new(HashMap::new()));
        let proxy = ProxyUseCase::new(rate_manager, prompt_cache);

        let secrets_engine = Arc::new(KeyLendingEngine::new(Box::new(MockAuditLogger), None));
        let event_bus = crate::coordination::events::XavierEventBus::new(10);

        let cmd = ProxyChatCommand {
            model: "test-model".to_string(),
            messages: vec![serde_json::json!({"role": "user", "content": "hello"})],
            temperature: None,
            max_tokens: None,
            lease_token: None,
        };

        let result = proxy
            .execute_secured(cmd, true, secrets_engine, event_bus)
            .await;

        for (key, saved) in saved_env {
            match saved {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }

        assert!(
            matches!(&result, Err(ProxyError::ProviderError(message))
                if message == "No configured or reachable LLM provider available"),
            "Expected an unavailable provider error, got {result:?}"
        );
    }

    /// Fail-closed regression: when the lease counter cannot be read, the
    /// request is denied. `unwrap_or(true)` used to let it through silently.
    #[tokio::test]
    async fn test_lease_rate_limit_check_failure_denies_request() {
        let project = "test_gate_lease_check_failure";
        let rate_manager = Arc::new(RateLimitManager::new_with_project(project));
        rate_manager.init_schema_async().await.unwrap();
        // Break only the read side: the counter table disappears.
        ConnectionManager::global()
            .with_conn(project, |conn| {
                conn.execute(
                    "ALTER TABLE rate_limit_usage RENAME TO rate_limit_usage_off",
                    (),
                )?;
                Ok(())
            })
            .await
            .unwrap();

        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("POST", "/gate")
            .expect(0)
            .with_status(200)
            .create_async()
            .await;

        let proxy = ProxyUseCase::new(rate_manager, Arc::new(Mutex::new(HashMap::new())))
            .with_loopback_egress(true)
            .with_secret_egress_policy(SecretEgressPolicy::parse("provider-key=127.0.0.1"));
        let secrets_engine = Arc::new(KeyLendingEngine::new(Box::new(MockAuditLogger), None));
        let lease = secrets_engine
            .lend("provider-key", Some("sk-gate-secret"), "gate-agent", 3600)
            .await
            .unwrap();

        let req = GenericProxyRequest {
            url: format!("{}/gate", server.url()),
            method: "POST".to_string(),
            headers: HashMap::new(),
            body: None,
            lease_token: Some(lease.token),
            secret_injection_strategy: None,
        };
        let result = proxy.execute_generic(req, secrets_engine).await;

        assert!(
            matches!(
                &result,
                Err(ProxyError::RateLimitUnavailable(msg))
                    if msg.contains("could not verify the budget")
            ),
            "a limiter that cannot read the counter must deny the request, got {result:?}"
        );
        // Nothing reached the provider: the denial happened before the send.
        mock.assert_async().await;
    }

    /// Fail-closed regression: if the usage row cannot be written, the request
    /// is denied instead of being forwarded uncounted (`let _ = ...` before).
    #[tokio::test]
    async fn test_lease_usage_tracking_failure_denies_request() {
        let project = "test_gate_lease_tracking_failure";
        let rate_manager = Arc::new(RateLimitManager::new_with_project(project));
        rate_manager.init_schema_async().await.unwrap();
        ConnectionManager::global()
            .with_conn(project, |conn| {
                conn.execute_batch(
                    "CREATE TRIGGER gate_deny_usage BEFORE INSERT ON rate_limit_usage
                     BEGIN SELECT RAISE(ABORT, 'gate: usage write blocked'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();

        // The read side still allows, so the denial below can only come from
        // the tracking write.
        assert!(
            rate_manager
                .check_lease_rate_limit("gate-probe", 100)
                .await
                .unwrap(),
            "the check side must still allow"
        );

        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("POST", "/gate")
            .expect(0)
            .with_status(200)
            .create_async()
            .await;

        let proxy = ProxyUseCase::new(rate_manager, Arc::new(Mutex::new(HashMap::new())))
            .with_loopback_egress(true)
            .with_secret_egress_policy(SecretEgressPolicy::parse("provider-key=127.0.0.1"));
        let secrets_engine = Arc::new(KeyLendingEngine::new(Box::new(MockAuditLogger), None));
        let lease = secrets_engine
            .lend("provider-key", Some("sk-gate-secret"), "gate-agent", 3600)
            .await
            .unwrap();

        let req = GenericProxyRequest {
            url: format!("{}/gate", server.url()),
            method: "POST".to_string(),
            headers: HashMap::new(),
            body: None,
            lease_token: Some(lease.token),
            secret_injection_strategy: None,
        };
        let result = proxy.execute_generic(req, secrets_engine).await;

        assert!(
            matches!(
                &result,
                Err(ProxyError::RateLimitUnavailable(msg))
                    if msg.contains("could not be recorded")
            ),
            "a request whose usage cannot be recorded must be denied, got {result:?}"
        );
        mock.assert_async().await;
    }

    /// Serves `app` on an ephemeral loopback port and returns its address.
    async fn spawn_local_server(app: axum::Router) -> std::net::SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback listener");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        addr
    }

    /// A minimal proxy that lets tests reach loopback servers.
    fn loopback_proxy(allow_loopback_egress: bool) -> ProxyUseCase {
        ProxyUseCase::new(
            Arc::new(RateLimitManager::new()),
            Arc::new(Mutex::new(HashMap::new())),
        )
        .with_loopback_egress(allow_loopback_egress)
    }

    fn generic_get(url: String) -> GenericProxyRequest {
        GenericProxyRequest {
            url,
            method: "GET".to_string(),
            headers: HashMap::new(),
            body: None,
            lease_token: None,
            secret_injection_strategy: None,
        }
    }

    /// Regression A-6 (SSRF, non-blind).
    ///
    /// `execute_generic` used `reqwest::Client::new()`, whose default policy
    /// follows up to 10 redirects. The egress policy only vets the first URL,
    /// so a vetted destination answering
    /// `307 Location: http://127.0.0.1:8006/v1/secrets` made the proxy hand
    /// back the loopback body. No mode may follow a redirect now: the 3xx is
    /// returned as-is (or surfaced as an error), and the redirect target is
    /// never contacted.
    #[tokio::test]
    async fn generic_proxy_does_not_follow_a_redirect_into_loopback() {
        use axum::routing::get;
        use axum::Router;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // The loopback payload that must never be returned to the caller.
        let secret_hits = Arc::new(AtomicUsize::new(0));
        let hits = secret_hits.clone();
        let secret_app = Router::new().route(
            "/v1/secrets",
            get(move || {
                let hits = hits.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    axum::Json(serde_json::json!({ "secret": "SECRET" }))
                }
            }),
        );
        let secret_addr = spawn_local_server(secret_app).await;

        // The vetted destination: answers 307 pointing at the loopback payload.
        let location = format!("http://{secret_addr}/v1/secrets");
        let redirect_app = Router::new().route(
            "/v1/echo",
            get(move || {
                let location = location.clone();
                async move { axum::response::Redirect::temporary(&location) }
            }),
        );
        let redirect_addr = spawn_local_server(redirect_app).await;

        let proxy = loopback_proxy(true);
        let secrets_engine = Arc::new(KeyLendingEngine::new(Box::new(MockAuditLogger), None));
        let req = generic_get(format!("http://{redirect_addr}/v1/echo"));

        match proxy.execute_generic(req, secrets_engine).await {
            Ok(resp) => {
                assert!(
                    (300..400).contains(&resp.status),
                    "a redirect must be returned unfollowed, got status {} with body {}",
                    resp.status,
                    resp.body
                );
                let body = resp.body.to_string();
                assert!(
                    !body.contains("SECRET"),
                    "the loopback body leaked through the redirect: {body}"
                );
            }
            Err(e) => {
                let msg = e.to_string();
                assert!(
                    !msg.contains("SECRET"),
                    "the loopback body leaked through the error: {msg}"
                );
            }
        }

        assert_eq!(
            secret_hits.load(Ordering::SeqCst),
            0,
            "the proxy followed the redirect and reached the loopback target"
        );
    }

    /// The strict policy must reject a loopback destination before any client
    /// is built, so the server is never contacted.
    #[tokio::test]
    async fn generic_proxy_rejects_a_loopback_target_without_touching_it() {
        use axum::routing::get;
        use axum::Router;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let app = Router::new().route(
            "/v1/echo",
            get(move || {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    axum::Json(serde_json::json!({ "secret": "SECRET" }))
                }
            }),
        );
        let addr = spawn_local_server(app).await;

        let proxy = loopback_proxy(false);
        let secrets_engine = Arc::new(KeyLendingEngine::new(Box::new(MockAuditLogger), None));
        let err = proxy
            .execute_generic(
                generic_get(format!("http://{addr}/v1/echo")),
                secrets_engine,
            )
            .await
            .expect_err("a loopback destination must be refused");

        match err {
            ProxyError::InvalidRequest(msg) => assert!(
                msg.contains("URL blocked by egress policy"),
                "expected the egress policy refusal, got: {msg}"
            ),
            other => panic!("expected InvalidRequest from the egress policy, got {other:?}"),
        }
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "the refused destination was contacted anyway"
        );
    }

    struct CountingAuditLogger {
        proxy_uses: Arc<parking_lot::Mutex<Vec<(String, String)>>>,
    }
    impl AuditLogger for CountingAuditLogger {
        fn log_lend(&self, _a: &str, _s: &str, _t: &str, _ttl: u64) {}
        fn log_revoke(&self, _a: &str, _t: &str, _r: &str) {}
        fn log_proxy_use(&self, agent_id: &str, _lease_token: &str, endpoint: &str) {
            self.proxy_uses
                .lock()
                .push((agent_id.to_string(), endpoint.to_string()));
        }
    }

    #[tokio::test]
    async fn execute_generic_enforces_secret_egress_policy_fail_closed() {
        use axum::routing::get;
        use axum::Router;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let app = Router::new().route(
            "/check",
            get(move || {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    axum::Json(serde_json::json!({ "ok": true }))
                }
            }),
        );
        let addr = spawn_local_server(app).await;

        let audit_rows = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let secrets_engine = Arc::new(KeyLendingEngine::new(
            Box::new(CountingAuditLogger {
                proxy_uses: audit_rows.clone(),
            }),
            None,
        ));
        let lease = secrets_engine
            .lend("SECRET_A", Some("sk-secret-a"), "agent-a", 3600)
            .await
            .unwrap();

        let rate_manager = Arc::new(RateLimitManager::new_with_project(
            "test_egress_policy_fail_closed",
        ));
        rate_manager.init_schema_async().await.unwrap();

        // 1. Empty policy (unset XAVIER_SECRET_EGRESS) must deny with SecretError (403).
        let proxy_empty =
            ProxyUseCase::new(rate_manager.clone(), Arc::new(Mutex::new(HashMap::new())))
                .with_loopback_egress(true)
                .with_secret_egress_policy(SecretEgressPolicy::default());

        let mut req = generic_get(format!("http://{addr}/check"));
        req.lease_token = Some(lease.token.clone());

        let err = proxy_empty
            .execute_generic(req.clone(), secrets_engine.clone())
            .await
            .expect_err("unset egress policy must reject secret injection");
        assert!(
            matches!(err, ProxyError::SecretError(_)),
            "expected SecretError (403), got {err:?}"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 0, "must not contact host");
        assert!(audit_rows.lock().is_empty(), "must not log PROXY_USE");

        // 2. Policy binding a different host must also deny with SecretError (403).
        let proxy_wrong_host =
            ProxyUseCase::new(rate_manager.clone(), Arc::new(Mutex::new(HashMap::new())))
                .with_loopback_egress(true)
                .with_secret_egress_policy(SecretEgressPolicy::parse(
                    "SECRET_A=api.allowed-a.example",
                ));

        let err = proxy_wrong_host
            .execute_generic(req.clone(), secrets_engine.clone())
            .await
            .expect_err("disallowed host must reject secret injection");
        assert!(
            matches!(err, ProxyError::SecretError(_)),
            "expected SecretError (403), got {err:?}"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 0, "must not contact host");
        assert!(audit_rows.lock().is_empty(), "must not log PROXY_USE");

        // 3. Policy binding exact host 127.0.0.1 for SECRET_A must succeed.
        let proxy_allowed = ProxyUseCase::new(rate_manager, Arc::new(Mutex::new(HashMap::new())))
            .with_loopback_egress(true)
            .with_secret_egress_policy(SecretEgressPolicy::parse("SECRET_A=127.0.0.1"));

        let resp = proxy_allowed
            .execute_generic(req, secrets_engine)
            .await
            .expect("allowlisted host must succeed");
        assert_eq!(resp.status, 200);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(audit_rows.lock().len(), 1);
    }

    #[tokio::test]
    async fn execute_generic_and_secured_gate_clavis_behind_root_credential() {
        use axum::routing::get;
        use axum::Router;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let app = Router::new().route(
            "/clavis-check",
            get(move || {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    axum::Json(serde_json::json!({ "ok": true }))
                }
            }),
        );
        let addr = spawn_local_server(app).await;

        let clavis_engine = crate::clavis::get_global_engine();
        clavis_engine
            .register_key(
                "root_gate_key_id",
                "ROOT_GATE_SECRET",
                "sk-clavis-val",
                3600,
            )
            .await;

        let rate_manager = Arc::new(RateLimitManager::new_with_project("test_clavis_root_gate"));
        rate_manager.init_schema_async().await.unwrap();

        let audit_rows = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let secrets_engine = Arc::new(KeyLendingEngine::new(
            Box::new(CountingAuditLogger {
                proxy_uses: audit_rows.clone(),
            }),
            None,
        ));

        let proxy_allowed =
            ProxyUseCase::new(rate_manager.clone(), Arc::new(Mutex::new(HashMap::new())))
                .with_loopback_egress(true)
                .with_secret_egress_policy(SecretEgressPolicy::parse("ROOT_GATE_SECRET=127.0.0.1"));

        let mut req = generic_get(format!("http://{addr}/clavis-check"));
        req.lease_token = Some("clavis:root_gate_key_id".to_string());

        // Non-root execute_generic must reject clavis: even when host is allowlisted.
        let err = proxy_allowed
            .execute_generic(req.clone(), secrets_engine.clone())
            .await
            .expect_err("non-root must not resolve clavis:");
        assert!(matches!(err, ProxyError::SecretError(_)));
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert!(audit_rows.lock().is_empty());

        // Root execute_generic_with_root with disallowed host must still be rejected by SecretEgressPolicy.
        let proxy_denied_host =
            ProxyUseCase::new(rate_manager.clone(), Arc::new(Mutex::new(HashMap::new())))
                .with_loopback_egress(true)
                .with_secret_egress_policy(SecretEgressPolicy::parse(
                    "ROOT_GATE_SECRET=api.other.example",
                ));
        let err = proxy_denied_host
            .execute_generic_with_root(req.clone(), secrets_engine.clone(), Some(RootCredential))
            .await
            .expect_err("root clavis: request must still respect SecretEgressPolicy");
        assert!(matches!(err, ProxyError::SecretError(_)));
        assert_eq!(hits.load(Ordering::SeqCst), 0);

        // Root execute_generic_with_root with allowlisted host must succeed.
        let resp = proxy_allowed
            .execute_generic_with_root(req, secrets_engine.clone(), Some(RootCredential))
            .await
            .expect("root clavis: request to allowlisted host must succeed");
        assert_eq!(resp.status, 200);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Non-root execute_secured must also reject clavis: immediately with SecretError.
        let cmd = ProxyChatCommand {
            model: "gpt-4".to_string(),
            messages: vec![serde_json::json!({"role": "user", "content": "hi"})],
            temperature: None,
            max_tokens: None,
            lease_token: Some("clavis:root_gate_key_id".to_string()),
        };
        let err = proxy_allowed
            .execute_secured(cmd, true, secrets_engine, XavierEventBus::new(4))
            .await
            .expect_err("non-root execute_secured must reject clavis:");
        assert!(matches!(err, ProxyError::SecretError(_)));
    }
}
