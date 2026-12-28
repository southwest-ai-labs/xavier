//! Runtime / Orchestrator
//!
//! Coordina System 1 → 2 → 3, maneja timeouts y errores.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tracing::{debug, info, warn};

use crate::domain::cycle_breaks::w30_03::{
    CheckpointPort, ContextOrchestratorPort, TgdRuntimePort,
};

use crate::utils::crypto::sha256_hex;

use crate::agents::rate_limit::RateLimitManager;
use crate::agents::router::{RouteCategory, Router};
use crate::agents::system1::{RetrieverConfig, System1Retriever};
use crate::agents::system2::{ReasonerConfig, System2Reasoner};
use crate::agents::system3::{ActorConfig, System3Actor};
use crate::domain::cycle_breaks::w30_12::Checkpoint;
use crate::memory::belief_graph::SharedBeliefGraph;
use crate::memory::qmd_memory::QmdMemory;
use crate::memory::schema::MemoryQueryFilters;
use crate::scheduler::JobScheduler;

pub const DEFAULT_CONTEXT_BUDGET: usize = 4000;

/// Estado de la sesión
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub created_at: jiff::Timestamp,
    pub messages: Vec<ConversationMessage>,
}

pub use crate::domain::cycle_breaks::w30_14::{AgentResponse, SystemTimings};

// Moved to the domain so `crate::memory` can read a transcript without importing
// `crate::agents` (ADR-033 Wave 0); re-exported here so every existing caller of
// `crate::agents::runtime::{ConversationMessage, MessageRole}` keeps compiling.
pub use crate::domain::cycle_breaks::w30_06::{ConversationMessage, MessageRole};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRunTrace {
    pub agent: AgentResponse,
    pub retrieval: crate::agents::system1::RetrievalResult,
    pub reasoning: crate::agents::system2::ReasoningResult,
    pub action: crate::agents::system3::ActionResult,
    pub optimization: RunOptimizationTrace,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunOptimizationTrace {
    pub route_category: RouteCategory,
    pub semantic_cache_hit: bool,
    pub llm_used: bool,
    pub model: Option<String>,
    pub query_fingerprint: String,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum System3Mode {
    #[default]
    Auto,
    Disabled,
    Required,
}

/// Configuración del Runtime
#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub timeout_seconds: u64,
    pub max_retries: usize,
    pub model_provider: Option<String>,
    pub model_api_key: Option<String>,
    pub model_url: Option<String>,
    pub max_context_tokens: usize,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            timeout_seconds: 30,
            max_retries: 2,
            model_provider: None,
            model_api_key: None,
            model_url: None,
            max_context_tokens: 4000,
        }
    }
}

impl RuntimeConfig {
    /// From env.
    pub fn from_env() -> Self {
        Self::from_env_with(|name| std::env::var(name).ok())
    }

    fn from_env_with<F>(mut lookup: F) -> Self
    where
        F: FnMut(&str) -> Option<String>,
    {
        let mut config = Self::default();

        if let Some(tokens) =
            lookup("XAVIER_MAX_CONTEXT_TOKENS").and_then(|v| v.parse::<usize>().ok())
        {
            config.max_context_tokens = tokens;
        }

        if let Some(provider) =
            lookup("XAVIER_MODEL_PROVIDER").map(|value| value.trim().to_ascii_lowercase())
        {
            if provider == "local" {
                if let Some(url) = lookup("XAVIER_LOCAL_LLM_URL").filter(|v| !v.trim().is_empty()) {
                    config.model_provider = Some(provider);
                    config.model_url = Some(url);
                    return config;
                }
            }

            let env_var = match provider.as_str() {
                "gemini" => Some("GEMINI_API_KEY"),
                "openai" => Some("OPENAI_API_KEY"),
                "minimax" => Some("MINIMAX_API_KEY"),
                "deepseek" => Some("DEEPSEEK_API_KEY"),
                "anthropic" => Some("ANTHROPIC_API_KEY"),
                _ => None,
            };

            if let Some(env_var) = env_var {
                config.model_provider = Some(provider);
                config.model_api_key = lookup(env_var).filter(|value| !value.trim().is_empty());
                return config;
            }
        }

        if let Some(url) = lookup("XAVIER_LOCAL_LLM_URL").filter(|v| !v.trim().is_empty()) {
            config.model_provider = Some("local".to_string());
            config.model_url = Some(url);
            return config;
        }

        for (provider, env_var) in [
            ("gemini", "GEMINI_API_KEY"),
            ("openai", "OPENAI_API_KEY"),
            ("minimax", "MINIMAX_API_KEY"),
            ("deepseek", "DEEPSEEK_API_KEY"),
            ("anthropic", "ANTHROPIC_API_KEY"),
        ] {
            if let Some(api_key) = lookup(env_var).filter(|value| !value.trim().is_empty()) {
                config.model_provider = Some(provider.to_string());
                config.model_api_key = Some(api_key);
                break;
            }
        }

        config
    }
}

use crate::memory::semantic_cache::SemanticCache;

/// Runtime que orquesta los tres sistemas
pub struct AgentRuntime {
    memory: Arc<QmdMemory>,
    semantic_cache: Arc<SemanticCache>,
    router: Router,
    system1: System1Retriever,
    system2: System2Reasoner,
    config: RuntimeConfig,
    pub(crate) checkpoint_manager: Option<Box<dyn CheckpointPort>>,
    scheduler: Option<Arc<tokio::sync::Mutex<JobScheduler>>>,
    orchestrator: Option<Arc<dyn ContextOrchestratorPort>>,
    rate_manager: Option<Arc<RateLimitManager>>,
    tgd_engine: Option<Box<dyn TgdRuntimePort>>,
    event_bus: Option<Arc<crate::coordination::events::XavierEventBus>>,
}

impl AgentRuntime {
    /// New.
    pub fn new_with(
        memory: Arc<QmdMemory>,
        belief_graph: Option<SharedBeliefGraph>,
        config: RuntimeConfig,
        orchestrator: Arc<dyn ContextOrchestratorPort>,
    ) -> Result<Self> {
        let semantic_cache =
            Arc::new(SemanticCache::new(0.95)?.with_mutation_epoch(memory.shared_mutation_epoch()));
        memory.attach_semantic_cache(&semantic_cache);
        Ok(Self {
            system1: System1Retriever::new(
                Arc::clone(&memory),
                belief_graph,
                RetrieverConfig::default(),
            ),
            memory,
            semantic_cache,
            router: Router::new(),
            system2: System2Reasoner::new(ReasonerConfig::default()),
            config,
            checkpoint_manager: None,
            scheduler: None,
            orchestrator: Some(orchestrator),
            rate_manager: None,
            tgd_engine: None,
            event_bus: None,
        })
    }

    pub fn with_orchestrator_port(
        mut self,
        orchestrator: Arc<dyn ContextOrchestratorPort>,
    ) -> Self {
        self.orchestrator = Some(orchestrator);
        self
    }

    pub fn with_tgd_port(mut self, engine: Box<dyn TgdRuntimePort>) -> Self {
        self.tgd_engine = Some(engine);
        self
    }

    pub(crate) fn with_reasoning_provider(
        mut self,
        provider: crate::agents::provider::ModelProviderClient,
    ) -> Self {
        self.system2 = System2Reasoner::with_provider(ReasonerConfig::default(), provider);
        self
    }

    /// With scheduler.
    pub fn with_scheduler(mut self, scheduler: JobScheduler) -> Self {
        self.scheduler = Some(Arc::new(tokio::sync::Mutex::new(scheduler)));
        self
    }

    /// With rate manager.
    pub fn with_rate_manager(mut self, manager: Arc<RateLimitManager>) -> Self {
        self.rate_manager = Some(manager);
        self
    }

    /// With event bus.
    pub fn with_event_bus(mut self, bus: Arc<crate::coordination::events::XavierEventBus>) -> Self {
        self.event_bus = Some(bus);
        self
    }

    /// Scheduler.
    pub async fn scheduler(&self) -> Option<tokio::sync::MutexGuard<'_, JobScheduler>> {
        if let Some(scheduler) = &self.scheduler {
            Some(scheduler.lock().await)
        } else {
            None
        }
    }

    /// Memory.
    pub fn memory(&self) -> Arc<QmdMemory> {
        Arc::clone(&self.memory)
    }

    /// Config.
    pub fn config(&self) -> &RuntimeConfig {
        &self.config
    }

    /// Ejecuta el ciclo completo: System 1 → System 2 → System 3
    pub async fn run(
        &self,
        query: &str,
        session_id: Option<String>,
        category: Option<String>,
    ) -> Result<AgentResponse> {
        Ok(self
            .run_with_trace_filtered(query, session_id, category, None, System3Mode::Auto)
            .await?
            .agent)
    }

    /// Run with trace.
    pub async fn run_with_trace(
        &self,
        query: &str,
        session_id: Option<String>,
        category: Option<String>,
    ) -> Result<AgentRunTrace> {
        self.run_with_trace_filtered(query, session_id, category, None, System3Mode::Auto)
            .await
    }

    /// Run with trace filtered.
    pub async fn run_with_trace_filtered(
        &self,
        query: &str,
        session_id: Option<String>,
        category: Option<String>,
        filters: Option<MemoryQueryFilters>,
        system3_mode: System3Mode,
    ) -> Result<AgentRunTrace> {
        match self
            .run_inner(
                query,
                session_id.clone(),
                category,
                filters.clone(),
                system3_mode,
            )
            .await
        {
            Ok(trace) => Ok(trace),
            Err(e) => {
                let _ = crate::notifications::NOTIFICATIONS
                    .notify(
                        crate::notifications::IslandId::Errors,
                        "Agent Execution Failed",
                        &format!("Error running agent for query: {}", e),
                        "error",
                    )
                    .await;

                // Emit failure hook (from PR #378)
                if let Some(ref bus) = self.event_bus {
                    let sid = session_id
                        .clone()
                        .unwrap_or_else(|| ulid::Ulid::new().to_string());
                    let agent_id = extract_agent_id(filters.as_ref());
                    crate::coordination::agents::publish_task_failure(
                        bus,
                        agent_id,
                        sid,
                        e.to_string(),
                    );
                }

                Err(e)
            }
        }
    }

    async fn run_inner(
        &self,
        query: &str,
        session_id: Option<String>,
        category: Option<String>,
        filters: Option<MemoryQueryFilters>,
        system3_mode: System3Mode,
    ) -> Result<AgentRunTrace> {
        let start = std::time::Instant::now();
        let session_id = session_id.unwrap_or_else(|| ulid::Ulid::new().to_string());
        let agent_id = extract_agent_id(filters.as_ref());

        // Emit task start event
        if let Some(ref bus) = self.event_bus {
            crate::coordination::agents::publish_task_start(
                bus,
                agent_id.clone(),
                session_id.clone(),
            );
        }

        let query_fingerprint = query_fingerprint(query);

        // Fire session_start hook into context orchestrator
        let mut retrieved_docs_count = 0;
        if let Some(ref orch) = self.orchestrator {
            retrieved_docs_count = orch.session_start(&session_id, query).await;
            debug!(
                session_id = %session_id,
                docs_count = retrieved_docs_count,
                "context_orchestrator: session_start"
            );
        }

        info!("🚀 Starting agent runtime for session: {}", session_id);
        if let Some(provider) = &self.config.model_provider {
            debug!("Using configured model provider: {}", provider);
        }

        let route = self.router.classify(query);
        debug!(
            query_fingerprint = %query_fingerprint,
            route_category = ?route.category,
            "router_classification"
        );

        let mut current_query = query.to_string();
        let mut retries = 0;
        let mut s1_total_ms = 0;
        let mut s2_total_ms = 0;
        let request_epoch = self.memory.mutation_epoch();

        // 1. Check Semantic Cache
        if let Ok(Some(cached_response)) = self.semantic_cache.get(query).await {
            info!("⚡ Semantic Cache Hit! Returning zero-token cost response.");
            let agent = AgentResponse {
                session_id: session_id.clone(),
                query: query.to_string(),
                response: cached_response.clone(),
                confidence: 1.0,
                system_timings: SystemTimings {
                    system1_ms: 0,
                    system2_ms: 0,
                    system3_ms: 0,
                    total_ms: start.elapsed().as_millis() as u64,
                },
            };
            let trace = AgentRunTrace {
                agent,
                // Provide empty/default results for the bypassed systems
                retrieval: crate::agents::system1::RetrievalResult {
                    query: query.to_string(),
                    documents: vec![],
                    search_type: crate::agents::system1::SearchType::Semantic,
                    total_results: 1,
                },
                reasoning: crate::agents::system2::ReasoningResult {
                    query: query.to_string(),
                    analysis: "Cached Response".to_string(),
                    confidence: 1.0,
                    supporting_evidence: vec![],
                    beliefs_updated: vec![],
                    reasoning_chain: vec![],
                    step_count: 0,
                    total_tokens_used: 0,
                    reasoning_elapsed_ms: 0,
                    calibration: crate::agents::system2::ConfidenceCalibration {
                        raw_confidence: 1.0,
                        entropy: 0.0,
                        calibrated_confidence: 1.0,
                        has_contradiction: false,
                        contradiction_count: 0,
                    },
                },
                action: crate::agents::system3::ActionResult {
                    query: query.to_string(),
                    response: cached_response,
                    actions_taken: vec![],
                    memory_updates: vec![],
                    tool_calls: vec![],
                    success: true,
                    semantic_cache_hit: true,
                    llm_used: false,
                    model: None,
                    meta_observations: None,
                },
                optimization: RunOptimizationTrace {
                    route_category: route.category,
                    semantic_cache_hit: true,
                    llm_used: false,
                    model: None,
                    query_fingerprint,
                },
            };

            // Emit task complete event
            if let Some(ref bus) = self.event_bus {
                crate::coordination::agents::publish_task_complete(
                    bus,
                    agent_id.clone(),
                    session_id,
                );
            }

            return Ok(trace);
        }

        if route.category == RouteCategory::Direct {
            let response = self
                .router
                .direct_response(query)
                .unwrap_or_else(|| System3Actor::simple_response(query, &[], category.as_deref()));
            let total_ms = start.elapsed().as_millis() as u64;
            let agent = AgentResponse {
                session_id: session_id.clone(),
                query: query.to_string(),
                response: response.clone(),
                confidence: 1.0,
                system_timings: SystemTimings {
                    system1_ms: 0,
                    system2_ms: 0,
                    system3_ms: 0,
                    total_ms,
                },
            };
            let trace = AgentRunTrace {
                agent,
                retrieval: crate::agents::system1::RetrievalResult {
                    query: query.to_string(),
                    documents: vec![],
                    search_type: crate::agents::system1::SearchType::Semantic,
                    total_results: 0,
                },
                reasoning: crate::agents::system2::ReasoningResult {
                    query: query.to_string(),
                    analysis: "Direct route".to_string(),
                    confidence: 1.0,
                    supporting_evidence: vec![],
                    beliefs_updated: vec![],
                    reasoning_chain: vec![],
                    step_count: 0,
                    total_tokens_used: 0,
                    reasoning_elapsed_ms: 0,
                    calibration: crate::agents::system2::ConfidenceCalibration {
                        raw_confidence: 1.0,
                        entropy: 0.0,
                        calibrated_confidence: 1.0,
                        has_contradiction: false,
                        contradiction_count: 0,
                    },
                },
                action: crate::agents::system3::ActionResult {
                    query: query.to_string(),
                    response,
                    actions_taken: vec![],
                    memory_updates: vec![],
                    tool_calls: vec![],
                    success: true,
                    semantic_cache_hit: false,
                    llm_used: false,
                    model: None,
                    meta_observations: None,
                },
                optimization: RunOptimizationTrace {
                    route_category: route.category,
                    semantic_cache_hit: false,
                    llm_used: false,
                    model: None,
                    query_fingerprint,
                },
            };

            // Emit task complete event
            if let Some(ref bus) = self.event_bus {
                crate::coordination::agents::publish_task_complete(
                    bus,
                    agent_id.clone(),
                    session_id,
                );
            }

            return Ok(trace);
        }

        let (retrieval_result, reasoning_result) = loop {
            // System 1: Retrieval
            let s1_start = std::time::Instant::now();

            let mut budget = self.config.max_context_tokens;
            if let Some(rate_manager) = &self.rate_manager {
                if let Some(provider) = &self.config.model_provider {
                    if let Ok(true) = rate_manager.is_quota_low(provider).await {
                        debug!(
                            "Low quota detected for provider {}, halving token budget",
                            provider
                        );
                        budget /= 2;
                    }
                }
            }

            let mut retrieval_result = self
                .system1
                .run_with_filters_and_budget(&current_query, None, filters.as_ref(), budget)
                .await?;

            // Explicitly enforce budget on the result
            retrieval_result.truncate_to_budget(budget);

            s1_total_ms += s1_start.elapsed().as_millis() as u64;

            debug!(
                "✅ System 1 completed in {}ms (retry {})",
                s1_start.elapsed().as_millis(),
                retries
            );

            // System 2: Reasoning
            let s2_start = std::time::Instant::now();
            let reasoning_result = self.system2.run(&current_query, &retrieval_result).await?;
            s2_total_ms += s2_start.elapsed().as_millis() as u64;

            debug!(
                "✅ System 2 completed in {}ms (retry {})",
                s2_start.elapsed().as_millis(),
                retries
            );

            // Continuous Observability: Scan for Goal Drift
            let security_service = crate::security::get_security_service();

            // Use Anticipator through the global SecurityService for efficiency
            let scan = security_service.anticipator_scan(&reasoning_result.analysis);
            if !scan.clean {
                for threat in scan.threats {
                    if threat.category == crate::security::ThreatCategory::GoalDrift {
                        warn!("🚨 GOAL DRIFT DETECTED: {}", threat.message);
                    }
                }
            }

            // Reflection / Context Paging Loop
            let paging_threshold = self
                .tgd_engine
                .as_ref()
                .map(|tgd| tgd.confidence_threshold())
                .unwrap_or(0.7);
            if reasoning_result.confidence >= paging_threshold || retries >= self.config.max_retries
            {
                break (retrieval_result, reasoning_result);
            }

            info!(
                "⚠️ System 2 confidence too low ({:.2}). Auto-reflecting and expanding query...",
                reasoning_result.confidence
            );

            // Fire precompact hook before expanding context
            if let Some(ref orch) = self.orchestrator {
                retrieved_docs_count += orch.precompact(&session_id, &current_query).await;
                debug!(
                    session_id = %session_id,
                    new_docs_count = retrieved_docs_count,
                    "context_orchestrator: precompact"
                );
            }

            current_query = format!("{} (expanded context needed)", current_query);
            retries += 1;
        };

        // If confidence is still low after retries, trigger TGD to learn from the gap
        let tgd_threshold = self
            .tgd_engine
            .as_ref()
            .map(|tgd| tgd.confidence_threshold())
            .unwrap_or(0.7);
        if reasoning_result.confidence < tgd_threshold {
            if let Some(ref tgd) = self.tgd_engine {
                // We use a simplified history for TGD here (the current query)
                // In a full implementation, we'd pass the session history
                let messages = vec![ConversationMessage {
                    id: ulid::Ulid::new().to_string(),
                    role: MessageRole::User,
                    content: query.to_string(),
                    timestamp: jiff::Timestamp::now(),
                }];
                if let Err(e) = tgd
                    .generate_rules(&messages, &retrieval_result.documents)
                    .await
                {
                    warn!("TGD rule generation failed: {}", e);
                }
            }
        }

        // System 3: Action
        let should_skip_system3 = match system3_mode {
            System3Mode::Disabled => true,
            System3Mode::Required => false,
            System3Mode::Auto => should_answer_from_evidence(
                query,
                category.as_deref(),
                route.category,
                &retrieval_result,
                &reasoning_result,
            ),
        };

        let (action_result, s3_ms) = if should_skip_system3 {
            (
                crate::agents::system3::ActionResult {
                    query: query.to_string(),
                    response: System3Actor::simple_response(
                        query,
                        &retrieval_result.documents,
                        category.as_deref(),
                    ),
                    actions_taken: vec![],
                    memory_updates: vec![],
                    tool_calls: vec![],
                    success: true,
                    semantic_cache_hit: false,
                    llm_used: false,
                    model: None,
                    meta_observations: None,
                },
                0,
            )
        } else {
            let selected_model_override = self
                .router
                .resolve_model_override(route.category, &retrieval_result, &reasoning_result)
                .or(route.model_override.clone())
                .or(self.config.model_url.clone());

            let mut budget_multiplier = 1.0;
            if let Some(ref rate_manager) = self.rate_manager {
                if let Some(ref provider) = self.config.model_provider {
                    if let Ok(status) = rate_manager.get_status(provider).await {
                        let weekly_budget = std::env::var("XAVIER_WEEKLY_BUDGET")
                            .ok()
                            .and_then(|v| v.parse::<usize>().ok())
                            .unwrap_or(100_000);

                        if status.used_weekly as f64 > 0.9 * weekly_budget as f64 {
                            info!(
                                "Weekly budget usage high ({}/{}). Reducing System 3 tokens.",
                                status.used_weekly, weekly_budget
                            );
                            budget_multiplier = 0.5;
                        }
                    }
                }
            }

            let system3 = if let Some(provider) = &self.config.model_provider {
                // If runtime config has explicit provider, use it
                let p_config = crate::agents::provider::ModelProviderConfig::new_with_params(
                    provider,
                    selected_model_override,
                    self.config.model_api_key.clone(),
                    self.config.model_url.clone(),
                );
                let mut actor_config = ActorConfig {
                    semantic_cache: Some(Arc::clone(&self.semantic_cache)),
                    expected_mutation_epoch: Some(request_epoch),
                    model_override: p_config.model.clone().into(),
                    ..ActorConfig::default()
                };

                if budget_multiplier < 1.0 {
                    actor_config.max_actions =
                        (actor_config.max_actions as f64 * budget_multiplier) as usize;
                }

                System3Actor::with_config(actor_config, p_config)
            } else {
                let mut actor_config = ActorConfig {
                    semantic_cache: Some(Arc::clone(&self.semantic_cache)),
                    expected_mutation_epoch: Some(request_epoch),
                    model_override: selected_model_override,
                    ..ActorConfig::default()
                };

                if budget_multiplier < 1.0 {
                    actor_config.max_actions =
                        (actor_config.max_actions as f64 * budget_multiplier) as usize;
                }

                System3Actor::new(actor_config)
            };

            let s3_start = std::time::Instant::now();
            let action_result = system3
                .run(
                    query,
                    &retrieval_result,
                    &reasoning_result,
                    category.as_deref(),
                )
                .await?;
            (action_result, s3_start.elapsed().as_millis() as u64)
        };

        debug!("✅ System 3 completed in {}ms", s3_ms);

        if action_result.llm_used {
            if let Some(ref rate_manager) = self.rate_manager {
                if let Some(ref provider) = self.config.model_provider {
                    let context_text = retrieval_result
                        .documents
                        .iter()
                        .map(|d| d.content.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");

                    let estimated_tokens = estimate_tokens(query)
                        + estimate_tokens(&context_text)
                        + estimate_tokens(&action_result.response);

                    if let Err(e) = rate_manager
                        .track_request(provider, estimated_tokens, 200, 0.0, false)
                        .await
                    {
                        warn!("Failed to track runtime LLM usage: {e}");
                    }
                }
            }
        }

        let total_ms = start.elapsed().as_millis() as u64;

        info!("✅ Agent runtime completed: {}ms total", total_ms);
        info!(
            query_fingerprint = %query_fingerprint,
            route_category = ?route.category,
            semantic_cache_hit = action_result.semantic_cache_hit,
            llm_used = action_result.llm_used,
            model = action_result.model.as_deref().unwrap_or("none"),
            retrieval_results = retrieval_result.total_results,
            total_ms,
            "runtime_optimization"
        );

        let agent = AgentResponse {
            session_id: session_id.clone(),
            query: query.to_string(),
            response: action_result.response.clone(),
            confidence: reasoning_result.confidence,
            system_timings: SystemTimings {
                system1_ms: s1_total_ms,
                system2_ms: s2_total_ms,
                system3_ms: s3_ms,
                total_ms,
            },
        };
        let optimization = RunOptimizationTrace {
            route_category: route.category,
            semantic_cache_hit: action_result.semantic_cache_hit,
            llm_used: action_result.llm_used,
            model: action_result.model.clone(),
            query_fingerprint,
        };

        let trace = AgentRunTrace {
            agent,
            retrieval: retrieval_result,
            reasoning: reasoning_result,
            action: action_result,
            optimization,
        };

        // Emit task complete event
        if let Some(ref bus) = self.event_bus {
            crate::coordination::agents::publish_task_complete(
                bus,
                agent_id.clone(),
                session_id.clone(),
            );
        }

        let _ = crate::notifications::NOTIFICATIONS
            .notify(
                crate::notifications::IslandId::Agents,
                "Agent Task Completed",
                &format!(
                    "Task completed for session {} ({}) in {}ms",
                    session_id, agent_id, total_ms
                ),
                "info",
            )
            .await;

        Ok(trace)
    }
}

impl AgentRuntime {
    /// Creates a test instance of the runtime with no-op components.
    #[cfg(any(test, feature = "test-utils"))]
    pub fn new_test() -> Self {
        let docs = Arc::new(tokio::sync::RwLock::new(Vec::new()));
        let memory = Arc::new(QmdMemory::new_with_workspace(docs, "test-ws"));
        Self::new(memory, None, RuntimeConfig::default()).expect("failed to create test runtime")
    }
}

fn should_answer_from_evidence(
    query: &str,
    category: Option<&str>,
    route_category: RouteCategory,
    retrieval_result: &crate::agents::system1::RetrievalResult,
    reasoning_result: &crate::agents::system2::ReasoningResult,
) -> bool {
    if route_category == RouteCategory::Complex || retrieval_result.documents.is_empty() {
        return false;
    }

    let lowered = query.to_ascii_lowercase();
    let explicit_category = category.unwrap_or_default();
    let deterministic_shape = lowered.starts_with("when ")
        || lowered.starts_with("where ")
        || lowered.starts_with("who ")
        || lowered.starts_with("what ")
        || lowered.starts_with("which ")
        || explicit_category == "1"
        || explicit_category == "2";
    let top_doc = retrieval_result.documents.first();
    let has_specific_evidence = top_doc.is_some_and(|doc| {
        doc.metadata.get("resolved_date").is_some()
            || doc.metadata.get("normalized_value").is_some()
            || doc.metadata.get("answer_span").is_some()
            || doc
                .metadata
                .get("evidence_kind")
                .and_then(|value| value.as_str())
                .is_some()
            || doc
                .metadata
                .get("provenance")
                .and_then(|value| value.as_object())
                .is_some_and(|value| {
                    value.contains_key("symbol")
                        || value.contains_key("file_path")
                        || value.contains_key("url")
                        || value.contains_key("message_id")
                })
    });

    deterministic_shape && has_specific_evidence && reasoning_result.confidence >= 0.7
    // NOTE: This 0.7 is a separate evidence-based answering threshold,
    // not related to TGD. It controls when a direct answer from structured
    // evidence is good enough without LLM invocation.
}

impl AgentRuntime {
    /// Save checkpoint.
    pub async fn save_checkpoint(
        &self,
        task_id: &str,
        name: &str,
        data: serde_json::Value,
    ) -> Result<()> {
        if let Some(manager) = &self.checkpoint_manager {
            let checkpoint = Checkpoint::new(task_id.to_string(), name.to_string(), data);
            manager.save(checkpoint).await?;
        }
        Ok(())
    }

    /// Load checkpoint.
    pub async fn load_checkpoint(
        &self,
        task_id: &str,
        name: &str,
    ) -> Result<Option<serde_json::Value>> {
        if let Some(manager) = &self.checkpoint_manager {
            let checkpoint = manager.load(task_id.to_string(), name.to_string()).await?;
            return Ok(checkpoint.map(|c| c.data));
        }
        Ok(None)
    }

    /// List checkpoints.
    pub async fn list_checkpoints(&self, task_id: &str) -> Result<Vec<String>> {
        if let Some(manager) = &self.checkpoint_manager {
            let checkpoints = manager.list(task_id.to_string()).await?;
            return Ok(checkpoints.into_iter().map(|c| c.name).collect());
        }
        Ok(Vec::new())
    }
}

fn extract_agent_id(filters: Option<&MemoryQueryFilters>) -> String {
    filters
        .and_then(|f| f.agent_id.as_deref())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or("default-agent")
        .to_string()
}

fn query_fingerprint(query: &str) -> String {
    sha256_hex(query.as_bytes())[..12].to_string()
}

fn estimate_tokens(text: &str) -> usize {
    (text.len() / 4).max(1)
}

/// Builder para crear el runtime
pub struct RuntimeBuilder {
    config: RuntimeConfig,
    memory: Option<Arc<QmdMemory>>,
    belief_graph: Option<SharedBeliefGraph>,
    pub(crate) checkpoint_manager: Option<Box<dyn CheckpointPort>>,
    scheduler: Option<JobScheduler>,
    rate_manager: Option<Arc<RateLimitManager>>,
    event_bus: Option<Arc<crate::coordination::events::XavierEventBus>>,
}

impl RuntimeBuilder {
    /// New.
    pub fn new() -> Self {
        Self {
            config: RuntimeConfig::default(),
            memory: None,
            belief_graph: None,
            checkpoint_manager: None,
            scheduler: None,
            rate_manager: None,
            event_bus: None,
        }
    }

    /// With timeout.
    pub fn with_timeout(mut self, seconds: u64) -> Self {
        self.config.timeout_seconds = seconds;
        self
    }

    /// With memory.
    pub fn with_memory(mut self, memory: Arc<QmdMemory>) -> Self {
        self.memory = Some(memory);
        self
    }

    /// With belief graph.
    pub fn with_belief_graph(mut self, belief_graph: SharedBeliefGraph) -> Self {
        self.belief_graph = Some(belief_graph);
        self
    }

    /// With scheduler.
    pub fn with_scheduler(mut self, scheduler: JobScheduler) -> Self {
        self.scheduler = Some(scheduler);
        self
    }

    /// With rate manager.
    pub fn with_rate_manager(mut self, manager: Arc<RateLimitManager>) -> Self {
        self.rate_manager = Some(manager);
        self
    }

    /// With event bus.
    pub fn with_event_bus(mut self, bus: Arc<crate::coordination::events::XavierEventBus>) -> Self {
        self.event_bus = Some(bus);
        self
    }

    /// Build.
    pub fn build(self) -> Result<AgentRuntime> {
        let memory = self
            .memory
            .ok_or_else(|| anyhow::anyhow!("RuntimeBuilder requires a memory backend"))?;
        let runtime = AgentRuntime::new(memory, self.belief_graph, self.config)?;
        let runtime = if let Some(manager) = self.checkpoint_manager {
            let mut runtime = runtime;
            runtime.checkpoint_manager = Some(manager);
            runtime
        } else {
            runtime
        };
        let runtime = if let Some(scheduler) = self.scheduler {
            runtime.with_scheduler(scheduler)
        } else {
            runtime
        };
        let runtime = if let Some(bus) = self.event_bus {
            runtime.with_event_bus(bus)
        } else {
            runtime
        };
        Ok(if let Some(manager) = self.rate_manager {
            runtime.with_rate_manager(manager)
        } else {
            runtime
        })
    }
}

impl Default for RuntimeBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::router::RouteCategory;

    static ENV_GUARD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[test]
    fn test_runtime_config() {
        let config = RuntimeConfig::default();
        assert_eq!(config.timeout_seconds, 30);
        assert!(config.model_api_key.is_none());
    }

    #[test]
    fn test_runtime_config_from_env_prefers_minimax() {
        let config = RuntimeConfig::from_env_with(|name| match name {
            "GEMINI_API_KEY" => Some("gemini-key".to_string()),
            "OPENAI_API_KEY" => Some("openai-key".to_string()),
            _ => None,
        });

        assert_eq!(config.model_provider.as_deref(), Some("gemini"));
        assert_eq!(config.model_api_key.as_deref(), Some("gemini-key"));
    }

    #[test]
    fn direct_route_is_detected_for_short_greeting() {
        let router = Router::new();
        let decision = router.classify("hello");

        assert_eq!(decision.category, RouteCategory::Direct);
        assert!(decision.should_skip_retrieval);
        assert!(decision.should_skip_reasoning);
    }

    #[tokio::test]
    async fn test_runtime_builder() {
        let _guard = ENV_GUARD.lock().await;
        let docs = Arc::new(tokio::sync::RwLock::new(vec![]));
        let memory = Arc::new(QmdMemory::new_with_workspace(docs, "test".to_string()));

        let builder = RuntimeBuilder::new().with_memory(memory).with_timeout(10);

        let runtime = builder.build().unwrap();
        assert_eq!(runtime.config.timeout_seconds, 10);
        let orchestrator = runtime.orchestrator.as_ref().expect("default orchestrator");
        assert_eq!(
            orchestrator.session_start("builder-session", "hello").await,
            0
        );

        let provider = crate::agents::provider::ModelProviderClient::new(
            crate::agents::provider::ModelProviderConfig::disabled(),
        );
        let engine = crate::tgd::TgdEngine::with_config(
            Arc::new(provider),
            crate::tgd::TgdConfig {
                confidence_threshold: 0.93,
                ..Default::default()
            },
        );
        let runtime = runtime.with_tgd_engine(engine);
        assert_eq!(
            runtime.tgd_engine.as_ref().unwrap().confidence_threshold(),
            0.93
        );
        let runtime =
            runtime.with_provider_config(crate::agents::provider::ModelProviderConfig::disabled());
        assert_eq!(
            runtime.tgd_engine.as_ref().unwrap().confidence_threshold(),
            0.7
        );

        let manager = Arc::new(crate::checkpoint::CheckpointManager::new());
        let runtime = runtime.with_checkpoint_manager(Arc::clone(&manager));
        assert!(Arc::ptr_eq(runtime.checkpoint_manager().unwrap(), &manager));
        runtime
            .save_checkpoint("task", "saved", serde_json::json!({"value": 1}))
            .await
            .unwrap();
        assert_eq!(
            runtime.load_checkpoint("task", "saved").await.unwrap(),
            Some(serde_json::json!({"value": 1}))
        );
    }

    #[test]
    fn test_runtime_config_from_env_with_local_url() {
        let config = RuntimeConfig::from_env_with(|name| match name {
            "XAVIER_LOCAL_LLM_URL" => Some("http://localhost:1234/v1".to_string()),
            _ => None,
        });

        assert_eq!(config.model_provider.as_deref(), Some("local"));
        assert_eq!(
            config.model_url.as_deref(),
            Some("http://localhost:1234/v1")
        );
    }

    #[test]
    fn test_extract_agent_id_helper() {
        let filters = MemoryQueryFilters {
            agent_id: Some("agent-777".to_string()),
            ..Default::default()
        };
        assert_eq!(extract_agent_id(Some(&filters)), "agent-777");

        let whitespace_filters = MemoryQueryFilters {
            agent_id: Some("   ".to_string()),
            ..Default::default()
        };
        assert_eq!(extract_agent_id(Some(&whitespace_filters)), "default-agent");

        assert_eq!(extract_agent_id(None), "default-agent");
    }

    #[tokio::test]
    async fn test_task_events_propagate_custom_agent_id() {
        let _guard = ENV_GUARD.lock().await;
        use crate::coordination::events::{XavierEvent, XavierEventBus};

        let event_bus = Arc::new(XavierEventBus::new(16));
        let mut rx = event_bus.subscribe();

        let runtime = AgentRuntime::new_test().with_event_bus(event_bus);

        let filters = MemoryQueryFilters {
            agent_id: Some("agent-custom-42".to_string()),
            ..Default::default()
        };

        let trace = runtime
            .run_with_trace_filtered(
                "hello",
                Some("sess-1".to_string()),
                None,
                Some(filters),
                System3Mode::Disabled,
            )
            .await
            .unwrap();

        assert_eq!(trace.agent.session_id, "sess-1");

        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }

        assert!(events.iter().any(|ev| matches!(
            ev,
            XavierEvent::AgentTaskStarted { agent_id, .. } if agent_id == "agent-custom-42"
        )));
        assert!(events.iter().any(|ev| matches!(
            ev,
            XavierEvent::AgentTaskCompleted { agent_id, .. } if agent_id == "agent-custom-42"
        )));
    }

    #[tokio::test]
    async fn test_task_events_fallback_default_agent_id() {
        let _guard = ENV_GUARD.lock().await;
        use crate::coordination::events::{XavierEvent, XavierEventBus};

        let event_bus = Arc::new(XavierEventBus::new(16));
        let mut rx = event_bus.subscribe();

        let runtime = AgentRuntime::new_test().with_event_bus(event_bus);

        let trace = runtime
            .run_with_trace_filtered(
                "hello",
                Some("sess-2".to_string()),
                None,
                None,
                System3Mode::Disabled,
            )
            .await
            .unwrap();

        assert_eq!(trace.agent.session_id, "sess-2");

        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }

        assert!(events.iter().any(|ev| matches!(
            ev,
            XavierEvent::AgentTaskStarted { agent_id, .. } if agent_id == "default-agent"
        )));
        assert!(events.iter().any(|ev| matches!(
            ev,
            XavierEvent::AgentTaskCompleted { agent_id, .. } if agent_id == "default-agent"
        )));
    }
}
