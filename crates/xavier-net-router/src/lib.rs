//! `xavier-net-router` — Ring-aware Multi-Protocol Router & Blind Store-and-Forward Mailbox.
//!
//! Pure sans-IO Rust (compatible with native desktop/mobile and wasm32). Concrete drivers
//! (Iroh 1.0 QUIC, LAN mDNS, WebRTC, HTTPS Relay, Tor) plug into `TransportDriver`.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use xavier_v1_contracts::{preferred_protocols_for_ring, ProtocolId, TransportCaps, TrustRing};

/// Opaque end-to-end encrypted frame transported across any driver or stored in a blind mailbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireEnvelope {
    pub envelope_id: String,
    pub sender_node: String,
    pub target_node: String,
    pub ring: TrustRing,
    pub space_id: String,
    pub created_at_ms: u64,
    pub ttl_ms: u64,
    pub ciphertext: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryReport {
    pub envelope_id: String,
    pub protocol_used: ProtocolId,
    pub via_blind_mailbox: bool,
    pub delivered_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouterError {
    NoDriverAvailable(TrustRing),
    PeerUnreachable(String),
    MailboxQuotaExceeded {
        target_node: String,
        max_items: usize,
    },
    EnvelopeExpired(String),
}

/// Pluggable transport driver contract (RFC-001 §4).
pub trait TransportDriver: Send + Sync {
    fn id(&self) -> ProtocolId;
    fn capabilities(&self) -> TransportCaps;
    fn is_available(&self) -> bool;
    fn send_direct(&mut self, envelope: &WireEnvelope, now_ms: u64) -> Result<(), RouterError>;
}

/// Blind store-and-forward mailbox (evolves `swal-relay` for offline Cali–Chile sync).
/// Stores strictly opaque ciphertexts with anti-DoS per-peer caps and TTL eviction.
#[derive(Debug, Clone)]
pub struct BlindMailboxQueue {
    pub max_items_per_peer: usize,
    pub max_bytes_per_peer: usize,
    queues: BTreeMap<String, VecDeque<WireEnvelope>>,
}

impl BlindMailboxQueue {
    pub fn new(max_items_per_peer: usize, max_bytes_per_peer: usize) -> Self {
        Self {
            max_items_per_peer,
            max_bytes_per_peer,
            queues: BTreeMap::new(),
        }
    }

    pub fn enqueue(&mut self, env: WireEnvelope, now_ms: u64) -> Result<(), RouterError> {
        if now_ms > env.created_at_ms.saturating_add(env.ttl_ms) {
            return Err(RouterError::EnvelopeExpired(env.envelope_id));
        }
        let target = env.target_node.clone();
        let queue = self.queues.entry(target.clone()).or_default();

        // Evict expired items first
        queue.retain(|item| now_ms <= item.created_at_ms.saturating_add(item.ttl_ms));

        let current_bytes: usize = queue.iter().map(|i| i.ciphertext.len()).sum();
        if queue.len() >= self.max_items_per_peer
            || current_bytes + env.ciphertext.len() > self.max_bytes_per_peer
        {
            return Err(RouterError::MailboxQuotaExceeded {
                target_node: target,
                max_items: self.max_items_per_peer,
            });
        }
        queue.push_back(env);
        Ok(())
    }

    pub fn drain_for_peer(&mut self, target_node: &str, now_ms: u64) -> Vec<WireEnvelope> {
        let Some(queue) = self.queues.get_mut(target_node) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        while let Some(item) = queue.pop_front() {
            if now_ms <= item.created_at_ms.saturating_add(item.ttl_ms) {
                out.push(item);
            }
        }
        out
    }

    pub fn pending_count(&self, target_node: &str) -> usize {
        self.queues.get(target_node).map_or(0, VecDeque::len)
    }
}

/// Ring-aware multi-protocol router with automatic fallback to `BlindMailboxQueue`.
pub struct MultiTransportRouter {
    drivers: Vec<Box<dyn TransportDriver>>,
    pub corporate_strict_firewall: bool,
    pub blind_mailbox: BlindMailboxQueue,
}

impl MultiTransportRouter {
    pub fn new(corporate_strict_firewall: bool, blind_mailbox: BlindMailboxQueue) -> Self {
        Self {
            drivers: Vec::new(),
            corporate_strict_firewall,
            blind_mailbox,
        }
    }

    pub fn register_driver(&mut self, driver: Box<dyn TransportDriver>) {
        self.drivers.push(driver);
    }

    pub fn dispatch(
        &mut self,
        envelope: WireEnvelope,
        now_ms: u64,
    ) -> Result<DeliveryReport, RouterError> {
        let preferred = preferred_protocols_for_ring(envelope.ring, self.corporate_strict_firewall);

        for proto in &preferred {
            if let Some(driver) = self
                .drivers
                .iter_mut()
                .find(|d| d.id() == *proto && d.is_available())
            {
                if driver.send_direct(&envelope, now_ms).is_ok() {
                    return Ok(DeliveryReport {
                        envelope_id: envelope.envelope_id,
                        protocol_used: *proto,
                        via_blind_mailbox: false,
                        delivered_at_ms: now_ms,
                    });
                }
            }
        }

        // All direct paths unavailable or peer offline -> store in blind relay mailbox
        let env_id = envelope.envelope_id.clone();
        self.blind_mailbox.enqueue(envelope, now_ms)?;
        Ok(DeliveryReport {
            envelope_id: env_id,
            protocol_used: ProtocolId::HttpsRelay,
            via_blind_mailbox: true,
            delivered_at_ms: now_ms,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SimDriver {
        proto: ProtocolId,
        available: bool,
        peer_online: bool,
        delivered: Vec<String>,
    }

    impl TransportDriver for SimDriver {
        fn id(&self) -> ProtocolId {
            self.proto
        }

        fn capabilities(&self) -> TransportCaps {
            TransportCaps {
                nat_traversal: self.proto == ProtocolId::IrohQuic,
                realtime_media: self.proto == ProtocolId::WebRtcData,
                firewall_safe: self.proto == ProtocolId::HttpsRelay,
                anonymity_layer: self.proto == ProtocolId::TorOnion,
                offline_mailbox: self.proto == ProtocolId::HttpsRelay,
            }
        }

        fn is_available(&self) -> bool {
            self.available
        }

        fn send_direct(
            &mut self,
            envelope: &WireEnvelope,
            _now_ms: u64,
        ) -> Result<(), RouterError> {
            if !self.peer_online {
                return Err(RouterError::PeerUnreachable(envelope.target_node.clone()));
            }
            self.delivered.push(envelope.envelope_id.clone());
            Ok(())
        }
    }

    #[test]
    fn routes_via_iroh_online_and_falls_back_to_blind_mailbox_offline() {
        let mut router = MultiTransportRouter::new(false, BlindMailboxQueue::new(16, 65_536));
        router.register_driver(Box::new(SimDriver {
            proto: ProtocolId::IrohQuic,
            available: true,
            peer_online: true,
            delivered: vec![],
        }));

        let env_online = WireEnvelope {
            envelope_id: "env_1".into(),
            sender_node: "did:xavier:belal_cali".into(),
            target_node: "did:xavier:leonardo_chile".into(),
            ring: TrustRing::Organization,
            space_id: "space_tripro_collab_v1".into(),
            created_at_ms: 1_800_000_000_000,
            ttl_ms: 3_600_000,
            ciphertext: b"opaque-e2ee-payload-1".to_vec(),
        };

        let rep = router.dispatch(env_online, 1_800_000_001_000).unwrap();
        assert_eq!(rep.protocol_used, ProtocolId::IrohQuic);
        assert!(!rep.via_blind_mailbox);

        // Now simulate Leonardo offline in Chile -> falls back cleanly to blind mailbox
        let mut offline_router =
            MultiTransportRouter::new(true, BlindMailboxQueue::new(16, 65_536));
        offline_router.register_driver(Box::new(SimDriver {
            proto: ProtocolId::HttpsRelay,
            available: true,
            peer_online: false,
            delivered: vec![],
        }));

        let env_offline = WireEnvelope {
            envelope_id: "env_2".into(),
            sender_node: "did:xavier:belal_cali".into(),
            target_node: "did:xavier:leonardo_chile".into(),
            ring: TrustRing::Organization,
            space_id: "space_tripro_collab_v1".into(),
            created_at_ms: 1_800_000_002_000,
            ttl_ms: 3_600_000,
            ciphertext: b"opaque-e2ee-payload-2".to_vec(),
        };

        let rep2 = offline_router
            .dispatch(env_offline, 1_800_000_003_000)
            .unwrap();
        assert!(rep2.via_blind_mailbox);
        assert_eq!(
            offline_router
                .blind_mailbox
                .pending_count("did:xavier:leonardo_chile"),
            1
        );

        let drained = offline_router
            .blind_mailbox
            .drain_for_peer("did:xavier:leonardo_chile", 1_800_000_010_000);
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].envelope_id, "env_2");
    }

    #[test]
    fn enforces_anti_dos_mailbox_quota() {
        let mut mailbox = BlindMailboxQueue::new(1, 1024);
        let mk = |id: &str| WireEnvelope {
            envelope_id: id.into(),
            sender_node: "n1".into(),
            target_node: "n2".into(),
            ring: TrustRing::Trust,
            space_id: "s1".into(),
            created_at_ms: 1000,
            ttl_ms: 5000,
            ciphertext: vec![1, 2, 3],
        };
        assert!(mailbox.enqueue(mk("e1"), 1100).is_ok());
        assert!(matches!(
            mailbox.enqueue(mk("e2"), 1100),
            Err(RouterError::MailboxQuotaExceeded { .. })
        ));
    }
}
