use std::sync::Arc;

use serde::{Deserialize, Serialize};
use xavier_ports::{
    CapabilityHealth, ChainVerifierPort, CircuitBreakerConfig, DatasetAccessReceipt,
    Ed25519AccountId, FallbackChain, FallbackPolicy, HybridKemPublicKey, NamedAdapter,
    NodeKarmaProfile, PortError,
};

pub struct BoxedChainVerifier {
    inner: Arc<dyn ChainVerifierPort>,
}

impl BoxedChainVerifier {
    pub fn new(inner: Arc<dyn ChainVerifierPort>) -> Self {
        Self { inner }
    }
}

impl NamedAdapter for BoxedChainVerifier {
    fn adapter_id(&self) -> &str {
        self.inner.adapter_id()
    }

    fn security_tier(&self) -> u8 {
        self.inner.security_tier()
    }
}

/// Signed grant request separating on-chain identity (`buyer_ed25519`) from the encryption
/// target (`recipient_kem_key`) and pinning `on_chain_dataset_id` + `pack_content_hash`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketGrantRequest {
    pub on_chain_dataset_id: String,
    pub pinned_content_hash: String,
    pub listing_price_micro_swal: u128,
    pub buyer_ed25519: Ed25519AccountId,
    pub recipient_kem_key: HybridKemPublicKey,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorizedDekRelease {
    pub verified_by_node: String,
    pub degraded_replica: bool,
    pub receipt: DatasetAccessReceipt,
    pub recipient_kem_key: HybridKemPublicKey,
}

/// Fail-closed marketplace access gate + Karma source discovery backed by `FallbackChain`
/// across primary + standby `swal-node` replicas.
pub struct SwalChainMarketGate {
    chain: FallbackChain<BoxedChainVerifier>,
}

impl SwalChainMarketGate {
    pub fn new(
        cb_config: CircuitBreakerConfig,
        verifiers: Vec<Arc<dyn ChainVerifierPort>>,
    ) -> Self {
        let wrapped = verifiers.into_iter().map(BoxedChainVerifier::new).collect();
        Self {
            chain: FallbackChain::new(
                "swal_chain_verifier",
                FallbackPolicy::FailClosedNoDowngrade,
                cb_config,
                wrapped,
            ),
        }
    }

    pub fn health_snapshot(&self) -> CapabilityHealth {
        self.chain.health_snapshot()
    }

    /// Authorizes DEK / `.swalpack` release ONLY if a verified on-chain receipt exists and
    /// matches `on_chain_dataset_id`, `buyer_ed25519`, `pinned_content_hash`, and `listing_price`.
    /// NEVER fails open on transport errors or missing receipts.
    pub fn authorize_release(
        &self,
        req: &MarketGrantRequest,
    ) -> Result<AuthorizedDekRelease, PortError> {
        let outcome = self.chain.execute(|v| {
            v.inner
                .verify_dataset_access(&req.on_chain_dataset_id, &req.buyer_ed25519)
        })?;

        let receipt = outcome
            .value
            .ok_or_else(|| PortError::ChainVerificationFailed {
                detail: format!(
                    "no on-chain access receipt for dataset '{}' and buyer '{}'",
                    req.on_chain_dataset_id,
                    req.buyer_ed25519.as_hex()
                ),
            })?;

        receipt.verify_against(
            &req.on_chain_dataset_id,
            &req.buyer_ed25519,
            &req.pinned_content_hash,
            req.listing_price_micro_swal,
        )?;

        Ok(AuthorizedDekRelease {
            verified_by_node: outcome.adapter_id,
            degraded_replica: outcome.degraded,
            receipt,
            recipient_kem_key: req.recipient_kem_key.clone(),
        })
    }

    /// Discovers and ranks valid peer nodes ("nodos válidos") by on-chain Soulbound Karma:
    /// excludes slashed nodes and nodes below `min_karma_bps`, sorted descending by Karma.
    pub fn filter_trusted_sources(
        &self,
        candidates: &[Ed25519AccountId],
        min_karma_bps: u64,
    ) -> Result<Vec<NodeKarmaProfile>, PortError> {
        let mut trusted = Vec::new();
        for account in candidates {
            let outcome = self.chain.execute(|v| v.inner.fetch_node_karma(account))?;
            if let Some(profile) = outcome.value {
                if &profile.account_id != account || profile.karma_bps > 10_000 {
                    return Err(PortError::ChainVerificationFailed {
                        detail: "invalid karma profile".into(),
                    });
                }
                if !profile.slashed && profile.karma_bps >= min_karma_bps {
                    trusted.push(profile);
                }
            }
        }
        trusted.sort_by(|a, b| {
            b.karma_bps
                .cmp(&a.karma_bps)
                .then_with(|| a.account_id.as_hex().cmp(b.account_id.as_hex()))
        });
        Ok(trusted)
    }
}
