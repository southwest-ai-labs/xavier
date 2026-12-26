use std::sync::Arc;

use xavier_ports::{
    CapabilityHealth, CircuitBreakerConfig, FallbackChain, FallbackOutcome, FallbackPolicy,
    NamedAdapter, PortError, RemoteStorePort,
};

pub struct BoxedRemoteStore {
    inner: Arc<dyn RemoteStorePort>,
}

impl BoxedRemoteStore {
    pub fn new(inner: Arc<dyn RemoteStorePort>) -> Self {
        Self { inner }
    }
}

impl NamedAdapter for BoxedRemoteStore {
    fn adapter_id(&self) -> &str {
        self.inner.adapter_id()
    }

    fn security_tier(&self) -> u8 {
        self.inner.security_tier()
    }
}

/// Resilient multi-backend BYO pack store (e.g. Cloudflare -> cPanel -> Neon -> LocalOfflineQueue).
/// Every backend can be hot-connected or disconnected at runtime and emits `/health` telemetry.
pub struct MultiBackendByoStore {
    chain: FallbackChain<BoxedRemoteStore>,
}

impl MultiBackendByoStore {
    pub fn new(cb_config: CircuitBreakerConfig, backends: Vec<Arc<dyn RemoteStorePort>>) -> Self {
        let wrapped = backends.into_iter().map(BoxedRemoteStore::new).collect();
        Self {
            chain: FallbackChain::new(
                "byo_remote_store",
                FallbackPolicy::Ordered,
                cb_config,
                wrapped,
            ),
        }
    }

    pub fn set_backend_enabled(&self, adapter_id: &str, enabled: bool) -> bool {
        self.chain.set_adapter_enabled(adapter_id, enabled)
    }

    pub fn health_snapshot(&self) -> CapabilityHealth {
        self.chain.health_snapshot()
    }

    pub fn put_pack(
        &self,
        namespace: &str,
        content_hash: &str,
        bytes: &[u8],
    ) -> Result<FallbackOutcome<()>, PortError> {
        self.chain
            .execute(|slot| slot.inner.put_chunk(namespace, content_hash, bytes))
    }

    pub fn get_pack(
        &self,
        namespace: &str,
        content_hash: &str,
    ) -> Result<FallbackOutcome<Option<Vec<u8>>>, PortError> {
        self.chain
            .execute(|slot| slot.inner.get_chunk(namespace, content_hash))
    }
}
