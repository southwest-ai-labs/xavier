//! `xavier-training-exporter` — Legal Anti-Distillation Exporter for JEPA & Mini-Experts (v1.3.0 / Fase 8).
//!
//! Pure sans-IO Rust (compiles natively on PC/Android/iOS and to `wasm32-unknown-unknown`).
//! Enforces three hard security/legal gates before emitting any training record:
//! 1. **Physical Anti-Distillation Firewall:** `validate_for_training(&packet)` rejects 100% of
//!    `FrontierExternal`, non-trainable, or unverified packets.
//! 2. **Bidirectional DLP Scrub Gate:** `inspect_egress_dlp` rejects any payload containing
//!    secrets (`sk-`, `ghp_`, PEM, `.jks`), Ley 1581 PII, or high-entropy tokens.
//! 3. **Ring 3 Corporate Isolation:** Organization records are excluded from shared/personal
//!    exports unless explicitly scoped to a private organization-local export.

use serde::{Deserialize, Serialize};
use xavier_cortex::{inspect_egress_dlp, EgressDestination};
use xavier_v1_contracts::{validate_for_training, SynapticPacket, TrainingGateError, TrustRing};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportTargetScope {
    PersonalLocalOnly,
    PrivateOrganizationLocal,
    SwalPublicCommons,
}

/// Candidate verified trace from Xavier wake-mode operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrainingTraceCandidate {
    pub packet: SynapticPacket,
    pub state_before_ref: String,
    pub action_taken: String,
    pub state_after_ref: String,
    pub instruction_text: String,
    pub verified_output_text: String,
    pub decision_predicted_prob: Option<f32>,
    pub decision_actual_outcome: Option<bool>,
}

/// Latent transition tuple `(s_x, z, s_y)` for self-supervised LeJEPA + SIGReg training.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JepaTransitionRecord {
    pub packet_id: String,
    pub state_x_ref: String,
    pub action_z: String,
    pub state_y_ref: String,
    pub surprise_energy: f32,
    pub verified_by: Vec<String>,
}

/// Clean JSONL instruction record for Apache-2.0 / MIT open-weights mini-experts (0.5B–4B LoRA).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoraInstructionSample {
    pub packet_id: String,
    pub space_id: String,
    pub instruction: String,
    pub verified_response: String,
    pub verified_by: Vec<String>,
}

/// Outcome record for continuous System 1 RLCD / Brier Score recalibration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionCalibrationSample {
    pub packet_id: String,
    pub route: String,
    pub predicted_prob: f32,
    pub actual_outcome: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportRejectionSummary {
    pub rejected_frontier_distillation: usize,
    pub rejected_non_trainable_or_unverified: usize,
    pub rejected_dlp_secrets_or_pii: usize,
    pub rejected_ring_isolation: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrainingDatasetManifest {
    pub export_scope: ExportTargetScope,
    pub generated_at_ms: u64,
    pub total_candidates: usize,
    pub accepted_records: usize,
    pub rejections: ExportRejectionSummary,
    pub deterministic_fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrainingExportBundle {
    pub manifest: TrainingDatasetManifest,
    pub jepa_transitions: Vec<JepaTransitionRecord>,
    pub lora_samples: Vec<LoraInstructionSample>,
    pub calibration_samples: Vec<DecisionCalibrationSample>,
}

impl TrainingExportBundle {
    /// Renders clean JSONL lines for Apache-2.0 / MIT LoRA fine-tuning pipelines.
    pub fn render_lora_jsonl(&self) -> String {
        self.lora_samples
            .iter()
            .filter_map(|s| serde_json::to_string(s).ok())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Renders clean JSONL lines for LeJEPA + SIGReg latent predictor training.
    pub fn render_jepa_jsonl(&self) -> String {
        self.jepa_transitions
            .iter()
            .filter_map(|t| serde_json::to_string(t).ok())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Filters and exports strictly legal, DLP-clean, ring-isolated training artifacts.
pub fn build_legal_training_export(
    scope: ExportTargetScope,
    candidates: &[TrainingTraceCandidate],
    now_ms: u64,
) -> TrainingExportBundle {
    let mut rejections = ExportRejectionSummary {
        rejected_frontier_distillation: 0,
        rejected_non_trainable_or_unverified: 0,
        rejected_dlp_secrets_or_pii: 0,
        rejected_ring_isolation: 0,
    };

    let mut jepa_transitions = Vec::new();
    let mut lora_samples = Vec::new();
    let mut calibration_samples = Vec::new();

    for cand in candidates {
        // Gate 1: Physical anti-distillation firewall
        match validate_for_training(&cand.packet) {
            Ok(()) => {}
            Err(TrainingGateError::FrontierDistillationForbidden) => {
                rejections.rejected_frontier_distillation += 1;
                continue;
            }
            Err(
                TrainingGateError::PacketMarkedNonTrainable
                | TrainingGateError::MissingVerification,
            ) => {
                rejections.rejected_non_trainable_or_unverified += 1;
                continue;
            }
        }

        // Gate 2: Strict Ring 3 Organization isolation
        if cand.packet.header.ring == TrustRing::Organization
            && scope != ExportTargetScope::PrivateOrganizationLocal
        {
            rejections.rejected_ring_isolation += 1;
            continue;
        }
        if cand.packet.header.ring == TrustRing::Personal
            && scope == ExportTargetScope::SwalPublicCommons
        {
            rejections.rejected_ring_isolation += 1;
            continue;
        }

        // Gate 3: Bidirectional DLP inspection (secrets, Ley 1581 PII, Shannon entropy)
        let combined_text = format!(
            "{}\n{}\n{}",
            cand.action_taken, cand.instruction_text, cand.verified_output_text
        );
        let dlp_dest = match scope {
            ExportTargetScope::SwalPublicCommons => EgressDestination::SwalPublicNetwork,
            ExportTargetScope::PersonalLocalOnly | ExportTargetScope::PrivateOrganizationLocal => {
                EgressDestination::ExternalFrontierApi
            }
        };
        let dlp = inspect_egress_dlp(cand.packet.header.ring, dlp_dest, &combined_text, true);
        if !dlp.allowed {
            rejections.rejected_dlp_secrets_or_pii += 1;
            continue;
        }

        // Accepted -> emit JEPA transition, LoRA instruction sample, and optional RLCD sample
        jepa_transitions.push(JepaTransitionRecord {
            packet_id: cand.packet.header.packet_id.clone(),
            state_x_ref: cand.state_before_ref.clone(),
            action_z: cand.action_taken.clone(),
            state_y_ref: cand.state_after_ref.clone(),
            surprise_energy: cand.packet.scheduler.surprise_energy,
            verified_by: cand.packet.provenance.verified_by.clone(),
        });

        lora_samples.push(LoraInstructionSample {
            packet_id: cand.packet.header.packet_id.clone(),
            space_id: cand.packet.header.space_id.clone(),
            instruction: cand.instruction_text.clone(),
            verified_response: cand.verified_output_text.clone(),
            verified_by: cand.packet.provenance.verified_by.clone(),
        });

        if let (Some(p), Some(outcome)) =
            (cand.decision_predicted_prob, cand.decision_actual_outcome)
        {
            calibration_samples.push(DecisionCalibrationSample {
                packet_id: cand.packet.header.packet_id.clone(),
                route: cand.packet.scheduler.decision_route.clone(),
                predicted_prob: p,
                actual_outcome: outcome,
            });
        }
    }

    let accepted_records = jepa_transitions.len();
    let mut bundle = TrainingExportBundle {
        manifest: TrainingDatasetManifest {
            export_scope: scope,
            generated_at_ms: now_ms,
            total_candidates: candidates.len(),
            accepted_records,
            rejections,
            deterministic_fingerprint: String::new(),
        },
        jepa_transitions,
        lora_samples,
        calibration_samples,
    };
    bundle.manifest.deterministic_fingerprint = compute_fingerprint(&bundle);
    bundle
}

fn compute_fingerprint(bundle: &TrainingExportBundle) -> String {
    let serialized = serde_json::to_string(bundle).unwrap_or_default();
    let mut hash: u128 = 0x6c62272e07bb014262b821756295c58d;
    for byte in serialized.as_bytes() {
        hash ^= *byte as u128;
        hash = hash.wrapping_mul(0x0000000001000000000000000000013b);
    }
    format!("fnv1a128:{:032x}", hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use xavier_v1_contracts::{
        Attestation, MemoryTier, Provenance, ProvenanceSource, SchedulerMeta, SynapticHeader,
    };

    fn mk_candidate(
        id: &str,
        ring: TrustRing,
        source: ProvenanceSource,
        verified_by: Vec<String>,
        output: &str,
    ) -> TrainingTraceCandidate {
        TrainingTraceCandidate {
            packet: SynapticPacket {
                header: SynapticHeader {
                    packet_id: id.into(),
                    timestamp_ms: 1_800_000_000_000,
                    origin_node: "did:xavier:belal_cali".into(),
                    ring,
                    space_id: "space_personal".into(),
                    memory_tier: MemoryTier::Long,
                    ttl_ms: None,
                },
                provenance: Provenance::new(source, true, verified_by),
                symbolic_refs: vec!["ast://apps/xavier/src/lib.rs#L1".into()],
                payload_ref: format!("blob:{}", id),
                scheduler: SchedulerMeta {
                    surprise_energy: 0.35,
                    decision_route: "mini_expert_rust".into(),
                    decision_confidence: 0.94,
                    energy_budget: 10,
                },
                attestation: Attestation {
                    sig_dual: "sig_dual".into(),
                    bilateral_receipt_hash: None,
                    blind_commitment: None,
                },
            },
            state_before_ref: "vec:before".into(),
            action_taken: "run_cargo_test".into(),
            state_after_ref: "vec:after".into(),
            instruction_text: "Verifica integridad de migración".into(),
            verified_output_text: output.into(),
            decision_predicted_prob: Some(0.94),
            decision_actual_outcome: Some(true),
        }
    }

    #[test]
    fn enforces_frontier_firewall_dlp_and_ring_isolation_on_export() {
        let candidates = vec![
            // 1. Valid UserNative verified trace -> ACCEPTED
            mk_candidate(
                "ok_1",
                TrustRing::Personal,
                ProvenanceSource::UserNative,
                vec!["cargo_test_ok".into()],
                "Todos los tests pasaron sin regresiones.",
            ),
            // 2. FrontierExternal attempting to sneak in -> REJECTED (firewall)
            mk_candidate(
                "bad_frontier",
                TrustRing::Personal,
                ProvenanceSource::FrontierExternal,
                vec!["external_llm".into()],
                "Respuesta generada por proveedor frontier.",
            ),
            // 3. Contains secret & Ley 1581 PII -> REJECTED (DLP)
            mk_candidate(
                "bad_dlp",
                TrustRing::Personal,
                ProvenanceSource::UserNative,
                vec!["user_confirmed".into()],
                "Cliente C.C. 1144029182 usa sk-secret-live-key",
            ),
            // 4. Ring 3 Organization leaking into PersonalLocalOnly -> REJECTED (Ring isolation)
            mk_candidate(
                "bad_ring",
                TrustRing::Organization,
                ProvenanceSource::SystemVerified,
                vec!["compiler_ok".into()],
                "Dato interno de Tripro.",
            ),
            // 5. Unverified trace -> REJECTED (missing verification)
            mk_candidate(
                "bad_unverified",
                TrustRing::Personal,
                ProvenanceSource::UserNative,
                vec![],
                "Sin verificar todavía.",
            ),
        ];

        let bundle = build_legal_training_export(
            ExportTargetScope::PersonalLocalOnly,
            &candidates,
            1_800_000_010_000,
        );

        assert_eq!(bundle.manifest.total_candidates, 5);
        assert_eq!(bundle.manifest.accepted_records, 1);
        assert_eq!(bundle.manifest.rejections.rejected_frontier_distillation, 1);
        assert_eq!(bundle.manifest.rejections.rejected_dlp_secrets_or_pii, 1);
        assert_eq!(bundle.manifest.rejections.rejected_ring_isolation, 1);
        assert_eq!(
            bundle
                .manifest
                .rejections
                .rejected_non_trainable_or_unverified,
            1
        );
        assert_eq!(bundle.jepa_transitions.len(), 1);
        assert_eq!(bundle.lora_samples.len(), 1);
        assert_eq!(bundle.calibration_samples.len(), 1);
        assert!(bundle.render_lora_jsonl().contains("ok_1"));
        assert!(bundle.render_jepa_jsonl().contains("run_cargo_test"));
    }
}
