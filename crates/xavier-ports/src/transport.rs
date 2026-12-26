use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::error::PortError;
use crate::fallback::NamedAdapter;

/// Supported transport and BYO remote persistence backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportKind {
    P2pEdgeMesh,
    HttpsRelay,
    TorOnionV3,
    CloudflareByoR2,
    NeonByoPostgres,
    CpanelByoHttp,
    LocalOfflineQueue,
}

impl TransportKind {
    /// Returns true if the transport can reveal the origin IP to passive network observers
    /// or relay operators without onion routing.
    pub fn exposes_clearnet_ip(&self) -> bool {
        matches!(
            self,
            TransportKind::P2pEdgeMesh
                | TransportKind::HttpsRelay
                | TransportKind::CloudflareByoR2
                | TransportKind::NeonByoPostgres
                | TransportKind::CpanelByoHttp
        )
    }
}

/// Anti-correlation routing modes across multiple protocols.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingMode {
    /// Try ordered adapters via FallbackChain (e.g. P2P -> Cloudflare -> cPanel -> LocalQueue).
    OrderedFallback,
    /// Strict anonymity: ONLY Tor Onion v3 (or LocalOfflineQueue). Rejects clearnet adapters
    /// to prevent IP/timing correlation.
    StealthOnly,
    /// Information dispersal: splits a sealed pack into k-of-N encrypted shares with distinct
    /// per-share wire IDs and sends each share over a different transport path.
    /// NEVER duplicates the same wire envelope ID across clearnet and Tor.
    SplitMultipath { threshold_k: u8, total_shares_n: u8 },
}

/// Uniformly padded transport frame preventing packet-size fingerprinting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaddedWireShare {
    /// Unique random per-route identifier (MUST differ across routes in SplitMultipath).
    pub wire_envelope_id: String,
    pub share_index: u8,
    pub threshold_k: u8,
    pub total_shares_n: u8,
    pub padded_payload: Vec<u8>,
}

/// Validates anti-correlation security invariants before dispatching shares across routes.
pub fn validate_dispatch_plan(
    mode: RoutingMode,
    routes: &[(TransportKind, &PaddedWireShare)],
) -> Result<(), PortError> {
    if routes.is_empty() {
        return Err(PortError::InvalidInput {
            detail: "dispatch plan must include at least one route".to_string(),
        });
    }

    match mode {
        RoutingMode::OrderedFallback => Ok(()),
        RoutingMode::StealthOnly => {
            for (kind, _) in routes {
                if kind.exposes_clearnet_ip() {
                    return Err(PortError::PrivacyPolicyViolation {
                        mode: "stealth_only".to_string(),
                        detail: format!(
                            "clearnet transport '{kind:?}' forbidden in StealthOnly mode"
                        ),
                    });
                }
            }
            Ok(())
        }
        RoutingMode::SplitMultipath {
            threshold_k,
            total_shares_n,
        } => {
            if threshold_k < 2 || total_shares_n < threshold_k {
                return Err(PortError::InvalidInput {
                    detail: format!(
                        "invalid k-of-N parameters: k={threshold_k}, n={total_shares_n}"
                    ),
                });
            }
            if routes.len() < usize::from(threshold_k) {
                return Err(PortError::PrivacyPolicyViolation {
                    mode: "split_multipath".to_string(),
                    detail: format!(
                        "need at least {threshold_k} distinct routes, got {}",
                        routes.len()
                    ),
                });
            }
            let mut seen_ids = HashSet::new();
            let mut seen_kinds = HashSet::new();
            for (kind, share) in routes {
                if !seen_ids.insert(share.wire_envelope_id.as_str()) {
                    return Err(PortError::PrivacyPolicyViolation {
                        mode: "split_multipath".to_string(),
                        detail: format!(
                            "duplicate wire_envelope_id '{}' across routes enables traffic correlation",
                            share.wire_envelope_id
                        ),
                    });
                }
                seen_kinds.insert(*kind);
            }
            if seen_kinds.len() < 2 {
                return Err(PortError::PrivacyPolicyViolation {
                    mode: "split_multipath".to_string(),
                    detail: "SplitMultipath requires at least 2 distinct transport protocols"
                        .to_string(),
                });
            }
            Ok(())
        }
    }
}

/// Outbound port for sending opaque sealed packs or shares over a transport.
pub trait PackTransportPort: NamedAdapter {
    fn kind(&self) -> TransportKind;
    fn send_share(&self, destination: &str, share: &PaddedWireShare) -> Result<(), PortError>;
}

/// Outbound port for BYO encrypted persistence (Cloudflare R2, Neon, cPanel, LocalQueue).
pub trait RemoteStorePort: NamedAdapter {
    fn kind(&self) -> TransportKind;
    fn put_chunk(&self, namespace: &str, content_hash: &str, bytes: &[u8])
        -> Result<(), PortError>;
    fn get_chunk(&self, namespace: &str, content_hash: &str) -> Result<Option<Vec<u8>>, PortError>;
    fn has_chunk(&self, namespace: &str, content_hash: &str) -> Result<bool, PortError>;
}
