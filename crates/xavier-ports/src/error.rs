use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Canonical error taxonomy across Xavier hexagonal ports.
/// Unknown-field tolerance is preserved on serialized payloads (ADR-019).
#[derive(Debug, Error, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PortError {
    #[error("adapter '{adapter}' is unavailable: {reason}")]
    AdapterUnavailable { adapter: String, reason: String },

    #[error("adapter '{adapter}' circuit breaker is open until retry window")]
    CircuitOpen { adapter: String },

    #[error("adapter '{adapter}' timed out after {timeout_ms}ms")]
    Timeout { adapter: String, timeout_ms: u64 },

    #[error("all adapters in fallback chain '{port}' failed ({attempts} attempts): {last_error}")]
    AllAdaptersFailed {
        port: String,
        attempts: usize,
        last_error: String,
    },

    #[error("unsupported cipher suite '{suite_id}' (fail-closed, no downgrade permitted)")]
    UnsupportedCipherSuite { suite_id: String },

    #[error("cryptographic downgrade rejected: required '{required}', offered '{offered}'")]
    DowngradeRejected { required: String, offered: String },

    #[error("cryptographic integrity/authentication verification failed: {detail}")]
    CryptoVerificationFailed { detail: String },

    #[error("transport privacy policy violation ({mode}): {detail}")]
    PrivacyPolicyViolation { mode: String, detail: String },

    #[error("on-chain verification failed (fail-closed): {detail}")]
    ChainVerificationFailed { detail: String },

    #[error("invalid contract input: {detail}")]
    InvalidInput { detail: String },
}

impl PortError {
    /// Returns true if the error is transient and eligible for trying the next adapter
    /// in an ordered fallback chain. Security, privacy, and invalid-input errors NEVER
    /// trigger fallback across security boundaries.
    pub fn is_fallback_eligible(&self) -> bool {
        matches!(
            self,
            PortError::AdapterUnavailable { .. }
                | PortError::CircuitOpen { .. }
                | PortError::Timeout { .. }
        )
    }
}
