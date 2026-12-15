use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::PortError;
use crate::health::{AdapterHealthSnapshot, CapabilityHealth, SubsystemHealthState};

/// Trait implemented by any pluggable adapter managed by [`FallbackChain`].
pub trait NamedAdapter: Send + Sync {
    fn adapter_id(&self) -> &str;

    /// Optional security/privacy priority rank (higher = stronger).
    fn security_tier(&self) -> u8 {
        0
    }
}

/// Circuit breaker tuning parameters per port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CircuitBreakerConfig {
    /// Consecutive failures before tripping the circuit open.
    pub failure_threshold: u32,
    /// Milliseconds to keep circuit open before allowing a half-open probe.
    pub cooldown_ms: u64,
    /// Minimum consecutive successes in half-open before closing circuit.
    pub half_open_success_threshold: u32,
}

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        Self {
            failure_threshold: 3,
            cooldown_ms: 15_000,
            half_open_success_threshold: 1,
        }
    }
}

/// Governs how the chain reacts when an adapter fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FallbackPolicy {
    /// Standard resilience: try adapters in priority order; if primary fails and a
    /// secondary succeeds, mark capability as `Degraded` with explicit reason.
    Ordered,
    /// Security-critical ports (crypto / chain auth): NEVER fall back to an adapter
    /// with a lower `security_tier()`. If equal-tier failover fails, report `FailClosed`.
    FailClosedNoDowngrade,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CircuitState {
    Closed,
    Open { opened_at: Instant },
    HalfOpen { successes: u32 },
}

impl CircuitState {
    fn label(&self) -> &'static str {
        match self {
            CircuitState::Closed => "closed",
            CircuitState::Open { .. } => "open",
            CircuitState::HalfOpen { .. } => "half_open",
        }
    }
}

struct AdapterSlot<A> {
    adapter: A,
    enabled: bool,
    state: CircuitState,
    consecutive_failures: u32,
    total_successes: u64,
    total_failures: u64,
    last_error: Option<String>,
}

/// Outcome returned by [`FallbackChain::execute`], preserving observability of which
/// adapter served the call and whether the port entered degraded mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackOutcome<T> {
    pub value: T,
    pub adapter_id: String,
    pub degraded: bool,
    pub attempts: usize,
}

/// Generic, observable hexagonal fallback chain with per-adapter circuit breaking,
/// hot enable/disable toggling, and no-downgrade security enforcement (ADR-033).
pub struct FallbackChain<A: NamedAdapter> {
    port_name: String,
    policy: FallbackPolicy,
    cb_config: CircuitBreakerConfig,
    slots: Mutex<Vec<AdapterSlot<A>>>,
}

impl<A: NamedAdapter> FallbackChain<A> {
    pub fn new(
        port_name: impl Into<String>,
        policy: FallbackPolicy,
        cb_config: CircuitBreakerConfig,
        adapters: Vec<A>,
    ) -> Self {
        let slots = adapters
            .into_iter()
            .map(|adapter| AdapterSlot {
                adapter,
                enabled: true,
                state: CircuitState::Closed,
                consecutive_failures: 0,
                total_successes: 0,
                total_failures: 0,
                last_error: None,
            })
            .collect();

        Self {
            port_name: port_name.into(),
            policy,
            cb_config,
            slots: Mutex::new(slots),
        }
    }

    /// Dynamically connect or disconnect an adapter by its `adapter_id` without rebuilding.
    pub fn set_adapter_enabled(&self, adapter_id: &str, enabled: bool) -> bool {
        let mut guard = self.slots.lock().expect("fallback mutex poisoned");
        for slot in guard.iter_mut() {
            if slot.adapter.adapter_id() == adapter_id {
                slot.enabled = enabled;
                if enabled {
                    slot.state = CircuitState::Closed;
                    slot.consecutive_failures = 0;
                }
                return true;
            }
        }
        false
    }

    /// Execute an operation through the ordered adapter chain with circuit breaking
    /// and explicit security-tier enforcement.
    pub fn execute<T, F>(&self, mut op: F) -> Result<FallbackOutcome<T>, PortError>
    where
        F: FnMut(&A) -> Result<T, PortError>,
    {
        self.execute_at(Instant::now(), |a| op(a))
    }

    /// Deterministic clock variant for unit testing circuit cooldown transitions.
    pub fn execute_at<T, F>(&self, now: Instant, mut op: F) -> Result<FallbackOutcome<T>, PortError>
    where
        F: FnMut(&A) -> Result<T, PortError>,
    {
        let mut guard = self.slots.lock().expect("fallback mutex poisoned");
        let cooldown = Duration::from_millis(self.cb_config.cooldown_ms);

        let mut attempts = 0usize;
        let mut last_error = String::from("no enabled adapters available");
        let mut downgrade_rejection: Option<(u8, String)> = None;
        // The required security tier is fixed by the strongest configured adapter,
        // not by whichever adapters happen to be enabled right now. Disabling the
        // strong adapter must never lower the bar (H1: fail-closed, no downgrade).
        let required_tier = self.required_tier(&guard);

        for (idx, slot) in guard.iter_mut().enumerate() {
            if !slot.enabled {
                continue;
            }

            let tier = slot.adapter.security_tier();
            if let Some(req) = required_tier {
                if tier < req {
                    // Skip non-compliant adapters instead of aborting here: a
                    // compliant adapter later in the list may still serve the
                    // call (configuration order must not cause an outage). If
                    // none succeeds, DowngradeRejected is returned below.
                    let offered = format!("tier={tier} ({})", slot.adapter.adapter_id());
                    last_error = format!(
                        "adapter '{}' rejected: required tier>={req}, offered {offered}",
                        slot.adapter.adapter_id()
                    );
                    if downgrade_rejection.is_none() {
                        downgrade_rejection = Some((req, offered));
                    }
                    continue;
                }
            }

            // Evaluate circuit state
            if let CircuitState::Open { opened_at } = slot.state {
                if now.saturating_duration_since(opened_at) >= cooldown {
                    slot.state = CircuitState::HalfOpen { successes: 0 };
                } else {
                    last_error = format!("circuit open for {}", slot.adapter.adapter_id());
                    continue;
                }
            }

            attempts += 1;
            match op(&slot.adapter) {
                Ok(value) => {
                    slot.total_successes += 1;
                    slot.consecutive_failures = 0;
                    slot.last_error = None;
                    if let CircuitState::HalfOpen { successes } = slot.state {
                        let next = successes + 1;
                        if next >= self.cb_config.half_open_success_threshold {
                            slot.state = CircuitState::Closed;
                        } else {
                            slot.state = CircuitState::HalfOpen { successes: next };
                        }
                    } else {
                        slot.state = CircuitState::Closed;
                    }
                    return Ok(FallbackOutcome {
                        value,
                        adapter_id: slot.adapter.adapter_id().to_string(),
                        degraded: idx > 0,
                        attempts,
                    });
                }
                Err(err) => {
                    slot.total_failures += 1;
                    slot.consecutive_failures += 1;
                    slot.last_error = Some(err.to_string());

                    if !err.is_fallback_eligible() {
                        // Security, privacy, or contract errors abort immediately.
                        return Err(err);
                    }

                    if slot.consecutive_failures >= self.cb_config.failure_threshold {
                        slot.state = CircuitState::Open { opened_at: now };
                    }
                    last_error = err.to_string();
                }
            }
        }

        if let Some((req, offered)) = downgrade_rejection {
            return Err(PortError::DowngradeRejected {
                required: format!("tier>={req}"),
                offered,
            });
        }

        Err(PortError::AllAdaptersFailed {
            port: self.port_name.clone(),
            attempts,
            last_error,
        })
    }

    /// Highest security tier configured in the chain; `None` unless the policy
    /// forbids downgrades.
    fn required_tier(&self, slots: &[AdapterSlot<A>]) -> Option<u8> {
        if self.policy != FallbackPolicy::FailClosedNoDowngrade {
            return None;
        }
        slots.iter().map(|s| s.adapter.security_tier()).max()
    }

    /// Emits a structured `/health` snapshot reflecting primary vs. degraded mode.
    pub fn health_snapshot(&self) -> CapabilityHealth {
        let guard = self.slots.lock().expect("fallback mutex poisoned");
        let required_tier = self.required_tier(&guard);
        let mut adapters = Vec::with_capacity(guard.len());
        let mut active_adapter: Option<String> = None;
        let mut primary_healthy = false;

        for (idx, slot) in guard.iter().enumerate() {
            let tier = slot.adapter.security_tier();
            let tier_compliant = required_tier.is_none_or(|req| tier >= req);
            // A lower-tier adapter that is up is NOT a usable failover under
            // FailClosedNoDowngrade: execute() rejects it with DowngradeRejected,
            // so /health must report FailClosed, never Degraded (H2).
            let healthy =
                slot.enabled && tier_compliant && matches!(slot.state, CircuitState::Closed);
            if idx == 0 && healthy {
                primary_healthy = true;
            }
            if active_adapter.is_none() && healthy {
                active_adapter = Some(slot.adapter.adapter_id().to_string());
            }
            adapters.push(AdapterHealthSnapshot {
                adapter_id: slot.adapter.adapter_id().to_string(),
                circuit_state: if !slot.enabled {
                    "disabled".to_string()
                } else {
                    slot.state.label().to_string()
                },
                consecutive_failures: slot.consecutive_failures,
                total_successes: slot.total_successes,
                total_failures: slot.total_failures,
                last_error: slot.last_error.clone(),
            });
        }

        let (state, degraded_reason) = if primary_healthy {
            (SubsystemHealthState::Healthy, None)
        } else if let Some(ref active) = active_adapter {
            (
                SubsystemHealthState::Degraded,
                Some(format!("primary unavailable; failing over to '{active}'")),
            )
        } else if self.policy == FallbackPolicy::FailClosedNoDowngrade {
            (
                SubsystemHealthState::FailClosed,
                Some("all compliant security adapters unavailable".to_string()),
            )
        } else {
            (
                SubsystemHealthState::Unavailable,
                Some("all adapters open or disabled".to_string()),
            )
        };

        CapabilityHealth {
            port_name: self.port_name.clone(),
            state,
            active_adapter,
            degraded_reason,
            adapters,
        }
    }
}
