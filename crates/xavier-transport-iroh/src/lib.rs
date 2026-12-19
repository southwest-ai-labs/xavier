//! `xavier-transport-iroh` — Iroh 1.0 TransportDriver & Blind Relay Mailbox Codec (v1.2.0 / Fase 7).
//!
//! Pure sans-IO Rust (compiles natively on PC/Android/iOS and to `wasm32-unknown-unknown`).
//! Bridges `xavier-net-router::TransportDriver` to public-key addressed Iroh 1.0 endpoints
//! with automatic NAT traversal metadata and blind store-and-forward framing for `swal-relay`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use xavier_net_router::{RouterError, TransportDriver, WireEnvelope};
use xavier_v1_contracts::{ProtocolId, TransportCaps};

/// Public-key endpoint descriptor for an Iroh 1.0 peer (PC, Android, or Relay).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IrohEndpointConfig {
    pub local_node_id: String,
    pub relay_url: String,
    pub alpn_protocol: String,
    pub allow_lan_discovery: bool,
}

impl Default for IrohEndpointConfig {
    fn default() -> Self {
        Self {
            local_node_id: "did:xavier:local".into(),
            relay_url: "https://relay.swal.network".into(),
            alpn_protocol: "swal/xavier-mesh/1".into(),
            allow_lan_discovery: true,
        }
    }
}

/// Wire frame exchanged with `swal-relay` when a peer is offline (strictly opaque ciphertext).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayMailboxFrame {
    pub version: u8,
    pub target_node: String,
    pub envelope_id: String,
    pub expires_at_ms: u64,
    pub opaque_ciphertext: Vec<u8>,
}

impl RelayMailboxFrame {
    pub fn from_envelope(env: &WireEnvelope) -> Self {
        Self {
            version: 1,
            target_node: env.target_node.clone(),
            envelope_id: env.envelope_id.clone(),
            expires_at_ms: env.created_at_ms.saturating_add(env.ttl_ms),
            opaque_ciphertext: env.ciphertext.clone(),
        }
    }

    pub fn encode_bytes(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(self).map_err(|e| e.to_string())
    }

    pub fn decode_bytes(bytes: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(bytes).map_err(|e| e.to_string())
    }
}

/// Iroh 1.0 QUIC driver implementing `xavier_net_router::TransportDriver`.
/// Maintains a peer reachability table and records direct deliveries; when a peer
/// is unreachable, returns `RouterError::PeerUnreachable` so `MultiTransportRouter`
/// seamlessly falls back to `BlindMailboxQueue` / `swal-relay`.
pub struct IrohTransportDriver {
    pub config: IrohEndpointConfig,
    pub online: bool,
    peer_reachability: BTreeMap<String, bool>,
    delivered_envelopes: Vec<String>,
}

impl IrohTransportDriver {
    pub fn new(config: IrohEndpointConfig) -> Self {
        Self {
            config,
            online: true,
            peer_reachability: BTreeMap::new(),
            delivered_envelopes: Vec::new(),
        }
    }

    pub fn set_peer_reachable(&mut self, node_id: impl Into<String>, reachable: bool) {
        self.peer_reachability.insert(node_id.into(), reachable);
    }

    pub fn delivered_count(&self) -> usize {
        self.delivered_envelopes.len()
    }
}

impl TransportDriver for IrohTransportDriver {
    fn id(&self) -> ProtocolId {
        ProtocolId::IrohQuic
    }

    fn capabilities(&self) -> TransportCaps {
        TransportCaps {
            nat_traversal: true,
            realtime_media: false,
            firewall_safe: true,
            anonymity_layer: false,
            offline_mailbox: false,
        }
    }

    fn is_available(&self) -> bool {
        self.online
    }

    fn send_direct(&mut self, envelope: &WireEnvelope, _now_ms: u64) -> Result<(), RouterError> {
        let reachable = self
            .peer_reachability
            .get(&envelope.target_node)
            .copied()
            .unwrap_or(false);
        if !reachable {
            return Err(RouterError::PeerUnreachable(envelope.target_node.clone()));
        }
        self.delivered_envelopes.push(envelope.envelope_id.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xavier_net_router::{BlindMailboxQueue, MultiTransportRouter};
    use xavier_v1_contracts::TrustRing;

    #[test]
    fn iroh_driver_delivers_online_and_encodes_blind_relay_frame_offline() {
        let mut driver = IrohTransportDriver::new(IrohEndpointConfig {
            local_node_id: "did:xavier:belal_cali".into(),
            ..IrohEndpointConfig::default()
        });
        driver.set_peer_reachable("did:xavier:leonardo_chile", true);

        let mut router = MultiTransportRouter::new(false, BlindMailboxQueue::new(32, 131_072));
        router.register_driver(Box::new(driver));

        let env = WireEnvelope {
            envelope_id: "env_tripro_iroh_1".into(),
            sender_node: "did:xavier:belal_cali".into(),
            target_node: "did:xavier:leonardo_chile".into(),
            ring: TrustRing::Organization,
            space_id: "space_tripro_collab_v1".into(),
            created_at_ms: 1_800_000_000_000,
            ttl_ms: 3_600_000,
            ciphertext: b"e2ee-tripro-delta".to_vec(),
        };

        let rep = router.dispatch(env.clone(), 1_800_000_001_000).unwrap();
        assert_eq!(rep.protocol_used, ProtocolId::IrohQuic);
        assert!(!rep.via_blind_mailbox);

        // Wire codec roundtrip for swal-relay blind store-and-forward
        let frame = RelayMailboxFrame::from_envelope(&env);
        let bytes = frame.encode_bytes().unwrap();
        let decoded = RelayMailboxFrame::decode_bytes(&bytes).unwrap();
        assert_eq!(decoded, frame);
    }

    #[test]
    fn iroh_driver_falls_back_to_blind_mailbox_when_peer_offline() {
        let mut driver = IrohTransportDriver::new(IrohEndpointConfig::default());
        driver.set_peer_reachable("did:xavier:leonardo_chile", false);

        let mut router = MultiTransportRouter::new(false, BlindMailboxQueue::new(32, 131_072));
        router.register_driver(Box::new(driver));

        let env = WireEnvelope {
            envelope_id: "env_tripro_offline_1".into(),
            sender_node: "did:xavier:belal_cali".into(),
            target_node: "did:xavier:leonardo_chile".into(),
            ring: TrustRing::Organization,
            space_id: "space_tripro_collab_v1".into(),
            created_at_ms: 1_800_000_000_000,
            ttl_ms: 3_600_000,
            ciphertext: b"e2ee-offline-delta".to_vec(),
        };

        let rep = router.dispatch(env, 1_800_000_002_000).unwrap();
        assert!(rep.via_blind_mailbox);
        assert_eq!(
            router
                .blind_mailbox
                .pending_count("did:xavier:leonardo_chile"),
            1
        );
    }
}
