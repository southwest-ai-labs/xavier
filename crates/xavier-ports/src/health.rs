use serde::{Deserialize, Serialize};

/// Health state emitted by every FallbackChain<A> and surfaced in `/health` (ADR-033).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubsystemHealthState {
    Healthy,
    Degraded,
    Unavailable,
    FailClosed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterHealthSnapshot {
    pub adapter_id: String,
    pub circuit_state: String,
    pub consecutive_failures: u32,
    pub total_successes: u64,
    pub total_failures: u64,
    pub last_error: Option<String>,
}

/// Observable degraded-mode report for `/health` and operator dashboards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityHealth {
    pub port_name: String,
    pub state: SubsystemHealthState,
    pub active_adapter: Option<String>,
    pub degraded_reason: Option<String>,
    pub adapters: Vec<AdapterHealthSnapshot>,
}
