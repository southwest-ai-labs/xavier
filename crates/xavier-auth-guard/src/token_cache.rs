use std::sync::Arc;

use zeroize::Zeroizing;

/// Startup-resolved, immutable shared token holder (closes #4147).
/// Eliminates per-request `std::env::var("XAVIER_TOKEN")` lookups and verifies tokens
/// in constant time without leaking length/prefix timing signals.
#[derive(Clone)]
pub struct CachedXavierToken {
    inner: Option<Arc<Zeroizing<String>>>,
}

impl CachedXavierToken {
    /// Captures the token once at daemon startup from a resolved environment value.
    /// Empty or whitespace-only values are normalized to `None` (fail-closed).
    pub fn from_startup_value(raw: Option<String>) -> Self {
        let cleaned = raw
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(|s| Arc::new(Zeroizing::new(s)));
        Self { inner: cleaned }
    }

    pub fn is_configured(&self) -> bool {
        self.inner.is_some()
    }

    /// Constant-time comparison against the startup-cached token.
    /// Fails closed (returns `false`) if no token is configured.
    pub fn verify(&self, candidate: &str) -> bool {
        let Some(expected) = &self.inner else {
            return false;
        };
        constant_time_eq(expected.as_bytes(), candidate.as_bytes())
    }
}

/// Constant-time byte slice equality (no early exit on first mismatch).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff: u8 = if a.len() == b.len() { 0 } else { 1 };
    for i in 0..max_len {
        let ba = a.get(i).copied().unwrap_or(0);
        let bb = b.get(i).copied().unwrap_or(0);
        diff |= ba ^ bb;
    }
    diff == 0
}
