//! Pure sans-IO contracts for Xavier 1.0.0 (Fase 1 / v0.3.0).
//! Zero dependency on tokio, filesystem, or OS clocks so it compiles identically
//! on native desktop, Android/iOS FFI, and wasm32-unknown-unknown.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The 4 strict trust rings governing synchronization and SWAL network reciprocity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustRing {
    Personal,
    Trust,
    Organization,
    SwalNetwork,
}

/// Memory lifecycle tier inside Xavier OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryTier {
    Working,
    Short,
    Long,
}

/// Legal and epistemic provenance of every packet entering Xavier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProvenanceSource {
    UserNative,
    SystemVerified,
    PeerSigned,
    FrontierExternal,
}

/// Provenance block enforcing the physical anti-distillation firewall.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    pub source: ProvenanceSource,
    trainable: bool,
    pub verified_by: Vec<String>,
}

impl Provenance {
    /// Constructs a provenance record enforcing that FrontierExternal is NEVER trainable.
    pub fn new(
        source: ProvenanceSource,
        requested_trainable: bool,
        verified_by: Vec<String>,
    ) -> Self {
        let trainable = match source {
            ProvenanceSource::FrontierExternal => false,
            ProvenanceSource::UserNative | ProvenanceSource::SystemVerified => requested_trainable,
            ProvenanceSource::PeerSigned => requested_trainable && !verified_by.is_empty(),
        };
        Self {
            source,
            trainable,
            verified_by,
        }
    }

    pub fn is_trainable(&self) -> bool {
        if self.source == ProvenanceSource::FrontierExternal {
            return false;
        }
        self.trainable
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SynapticHeader {
    pub packet_id: String,
    pub timestamp_ms: u64,
    pub origin_node: String,
    pub ring: TrustRing,
    pub space_id: String,
    pub memory_tier: MemoryTier,
    pub ttl_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SchedulerMeta {
    pub surprise_energy: f32,
    pub decision_route: String,
    pub decision_confidence: f32,
    pub energy_budget: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attestation {
    pub sig_dual: String,
    pub bilateral_receipt_hash: Option<String>,
    pub blind_commitment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SynapticPacket {
    pub header: SynapticHeader,
    pub provenance: Provenance,
    pub symbolic_refs: Vec<String>,
    pub payload_ref: String,
    pub scheduler: SchedulerMeta,
    pub attestation: Attestation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrainingGateError {
    FrontierDistillationForbidden,
    PacketMarkedNonTrainable,
    MissingVerification,
}

/// Physical training firewall checked before any dataset export or LoRA/JEPA ingestion.
pub fn validate_for_training(packet: &SynapticPacket) -> Result<(), TrainingGateError> {
    if packet.provenance.source == ProvenanceSource::FrontierExternal {
        return Err(TrainingGateError::FrontierDistillationForbidden);
    }
    if !packet.provenance.is_trainable() {
        return Err(TrainingGateError::PacketMarkedNonTrainable);
    }
    if packet.provenance.verified_by.is_empty() {
        return Err(TrainingGateError::MissingVerification);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// DecisionPort (System 1 Calibrated Decisions: Noul / Choice / Score + Bands)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionBand {
    /// p >= 0.90: execute automatically without calling System 2.
    AutoExecute,
    /// 0.50 < p < 0.90: escalate to System 2 or human auditor.
    EscalateSystem2,
    /// p <= 0.50: discard or apply safe default route.
    SafeDefault,
}

impl DecisionBand {
    pub fn from_calibrated_probability(p: f32) -> Self {
        if p >= 0.90 {
            DecisionBand::AutoExecute
        } else if p > 0.50 {
            DecisionBand::EscalateSystem2
        } else {
            DecisionBand::SafeDefault
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionChoiceOption {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DecisionQuestion {
    Noul {
        id: String,
        prompt: String,
    },
    Choice {
        id: String,
        prompt: String,
        options: Vec<DecisionChoiceOption>,
    },
    Score {
        id: String,
        prompt: String,
        scale_max: u8,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalibratedDecision {
    pub question_id: String,
    pub selected_id: Option<String>,
    pub probability: f32,
    pub score_value: Option<u8>,
    pub band: DecisionBand,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionError {
    EmptyContext,
    EmptyBatch,
    DriverUnavailable(String),
}

/// Core synchronous sans-IO contract for System 1 Decision Models.
/// Async or FFI drivers (ONNX Laya, MediaPipe .litertlm, Android ML Kit Nano 4, Gemini Decision 2)
/// wrap this contract in their runtime adapter.
pub trait DecisionPort: Send + Sync {
    fn driver_id(&self) -> &'static str;
    fn evaluate_batch(
        &self,
        shared_context: &[u8],
        questions: &[DecisionQuestion],
    ) -> Result<Vec<CalibratedDecision>, DecisionError>;
}

/// Deterministic mock driver for unit tests and CI validation.
pub struct MockCalibratedDecisionDriver {
    pub fixed_probs: BTreeMap<String, f32>,
}

impl DecisionPort for MockCalibratedDecisionDriver {
    fn driver_id(&self) -> &'static str {
        "mock-calibrated-v1"
    }

    fn evaluate_batch(
        &self,
        shared_context: &[u8],
        questions: &[DecisionQuestion],
    ) -> Result<Vec<CalibratedDecision>, DecisionError> {
        if shared_context.is_empty() {
            return Err(DecisionError::EmptyContext);
        }
        if questions.is_empty() {
            return Err(DecisionError::EmptyBatch);
        }
        let mut out = Vec::with_capacity(questions.len());
        for q in questions {
            let (qid, selected, score_val) = match q {
                DecisionQuestion::Noul { id, .. } => (id.clone(), Some("yes".to_string()), None),
                DecisionQuestion::Choice { id, options, .. } => {
                    (id.clone(), options.first().map(|o| o.id.clone()), None)
                }
                DecisionQuestion::Score { id, scale_max, .. } => {
                    (id.clone(), None, Some(*scale_max))
                }
            };
            let p = self.fixed_probs.get(&qid).copied().unwrap_or(0.50);
            out.push(CalibratedDecision {
                question_id: qid,
                selected_id: selected,
                probability: p,
                score_value: score_val,
                band: DecisionBand::from_calibrated_probability(p),
            });
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// Multi-Protocol Transport & Bilateral Privacy Contracts
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolId {
    LanMdns,
    IrohQuic,
    WebRtcData,
    HttpsRelay,
    TorOnion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportCaps {
    pub nat_traversal: bool,
    pub realtime_media: bool,
    pub firewall_safe: bool,
    pub anonymity_layer: bool,
    pub offline_mailbox: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BilateralReceipt {
    pub receipt_id: String,
    pub space_id: String,
    pub timestamp_ms: u64,
    pub payload_digest: String,
    pub sender_node: String,
    pub receiver_node: String,
    pub sender_sig_dual: String,
    pub receiver_sig_dual: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShamirThresholdPolicy {
    pub total_guardians: u8,
    pub threshold_m: u8,
    pub epoch: u32,
}

impl ShamirThresholdPolicy {
    pub fn is_valid(&self) -> bool {
        self.threshold_m >= 2 && self.total_guardians >= self.threshold_m
    }
}

/// Selects the ordered preferred protocols for a given TrustRing.
pub fn preferred_protocols_for_ring(
    ring: TrustRing,
    corporate_strict_firewall: bool,
) -> Vec<ProtocolId> {
    match ring {
        TrustRing::Personal => vec![
            ProtocolId::LanMdns,
            ProtocolId::IrohQuic,
            ProtocolId::HttpsRelay,
        ],
        TrustRing::Trust => vec![
            ProtocolId::IrohQuic,
            ProtocolId::WebRtcData,
            ProtocolId::HttpsRelay,
        ],
        TrustRing::Organization => {
            if corporate_strict_firewall {
                vec![ProtocolId::HttpsRelay, ProtocolId::IrohQuic]
            } else {
                vec![ProtocolId::IrohQuic, ProtocolId::HttpsRelay]
            }
        }
        TrustRing::SwalNetwork => vec![
            ProtocolId::IrohQuic,
            ProtocolId::HttpsRelay,
            ProtocolId::TorOnion,
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_packet(source: ProvenanceSource, requested_trainable: bool) -> SynapticPacket {
        SynapticPacket {
            header: SynapticHeader {
                packet_id: "pkt_001".into(),
                timestamp_ms: 1_797_356_940_000,
                origin_node: "did:xavier:node_a".into(),
                ring: TrustRing::Personal,
                space_id: "space_personal".into(),
                memory_tier: MemoryTier::Working,
                ttl_ms: Some(86_400_000),
            },
            provenance: Provenance::new(source, requested_trainable, vec!["compiler_ok".into()]),
            symbolic_refs: vec!["ast://apps/xavier/src/lib.rs#L1".into()],
            payload_ref: "blob:abc123".into(),
            scheduler: SchedulerMeta {
                surprise_energy: 0.2,
                decision_route: "symbolic".into(),
                decision_confidence: 0.95,
                energy_budget: 10,
            },
            attestation: Attestation {
                sig_dual: "sig_ed25519_mldsa65".into(),
                bilateral_receipt_hash: None,
                blind_commitment: None,
            },
        }
    }

    #[test]
    fn frontier_external_can_never_be_trainable() {
        let pkt = sample_packet(ProvenanceSource::FrontierExternal, true);
        assert!(!pkt.provenance.is_trainable());
        assert_eq!(
            validate_for_training(&pkt),
            Err(TrainingGateError::FrontierDistillationForbidden)
        );
    }

    #[test]
    fn user_native_verified_passes_training_gate() {
        let pkt = sample_packet(ProvenanceSource::UserNative, true);
        assert!(pkt.provenance.is_trainable());
        assert_eq!(validate_for_training(&pkt), Ok(()));
    }

    #[test]
    fn calibrated_bands_respect_thresholds() {
        assert_eq!(
            DecisionBand::from_calibrated_probability(0.95),
            DecisionBand::AutoExecute
        );
        assert_eq!(
            DecisionBand::from_calibrated_probability(0.90),
            DecisionBand::AutoExecute
        );
        assert_eq!(
            DecisionBand::from_calibrated_probability(0.75),
            DecisionBand::EscalateSystem2
        );
        assert_eq!(
            DecisionBand::from_calibrated_probability(0.50),
            DecisionBand::SafeDefault
        );
        assert_eq!(
            DecisionBand::from_calibrated_probability(0.12),
            DecisionBand::SafeDefault
        );
    }

    #[test]
    fn decision_batch_evaluates_all_primitives() {
        let mut probs = BTreeMap::new();
        probs.insert("q1".into(), 0.94);
        probs.insert("q2".into(), 0.68);
        probs.insert("q3".into(), 0.30);
        let driver = MockCalibratedDecisionDriver { fixed_probs: probs };
        let res = driver
            .evaluate_batch(
                b"shared audit context",
                &[
                    DecisionQuestion::Noul {
                        id: "q1".into(),
                        prompt: "Is secret exposed?".into(),
                    },
                    DecisionQuestion::Choice {
                        id: "q2".into(),
                        prompt: "Classify artifact".into(),
                        options: vec![DecisionChoiceOption {
                            id: "task".into(),
                            label: "Task".into(),
                        }],
                    },
                    DecisionQuestion::Score {
                        id: "q3".into(),
                        prompt: "Risk".into(),
                        scale_max: 5,
                    },
                ],
            )
            .unwrap();
        assert_eq!(res.len(), 3);
        assert_eq!(res[0].band, DecisionBand::AutoExecute);
        assert_eq!(res[1].band, DecisionBand::EscalateSystem2);
        assert_eq!(res[2].band, DecisionBand::SafeDefault);
    }

    #[test]
    fn shamir_policy_validation() {
        assert!(ShamirThresholdPolicy {
            total_guardians: 5,
            threshold_m: 3,
            epoch: 1
        }
        .is_valid());
        assert!(!ShamirThresholdPolicy {
            total_guardians: 2,
            threshold_m: 3,
            epoch: 1
        }
        .is_valid());
        assert!(!ShamirThresholdPolicy {
            total_guardians: 3,
            threshold_m: 1,
            epoch: 1
        }
        .is_valid());
    }
}
