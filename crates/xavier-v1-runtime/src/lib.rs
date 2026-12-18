//! `xavier-v1-runtime` — Unified Xavier 1.0.0 Kernel Facade (ADR-055 / RFC-001).
//!
//! Pure sans-IO Rust orchestrator connecting all 8 v1 core crates into one cohesive kernel
//! ready for Flutter FFI (Android/iOS/Desktop), Tauri Desktop, CLI, and WASM targets.

use serde::{Deserialize, Serialize};
use xavier_audit::{AuditConfig, AuditMode, AuditReport};
use xavier_audit_bridge::{
    build_combined_audit_report, dispatch_mcp_audit_query, McpAuditRequest, StoreHealthMetrics,
};
use xavier_cortex::{inspect_egress_dlp, CortexOrganization, EgressDestination};
use xavier_decision_engine::{
    triage_audit_findings_batch, CascadeAction, DeterministicLocalDecisionDriver, TriagedDecision,
};
use xavier_net_router::{BlindMailboxQueue, MultiTransportRouter, WireEnvelope};
use xavier_spaces::EncryptedSpace;
use xavier_v1_contracts::{
    validate_for_training, DecisionPort, SynapticPacket, TrainingGateError, TrustRing,
};

pub const XAVIER_V1_KERNEL_VERSION: &str = "1.0.0";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KernelDisposition {
    ExecutedLocally,
    EscalatedToSystem2OrHuman,
    BlockedByDlp { rules: Vec<String> },
    StoredInBlindMailbox,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PacketExecutionReceipt {
    pub packet_id: String,
    pub disposition: KernelDisposition,
    pub training_eligible: bool,
    pub dlp_allowed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnterpriseAuditBundle {
    pub kernel_version: String,
    pub report: AuditReport,
    pub triaged_findings: Vec<TriagedDecision>,
}

/// Unified Xavier 1.0.0 Kernel facade suitable for embedding inside PC, Android, iOS, or WASM.
pub struct XavierV1Kernel {
    pub node_id: String,
    pub router: MultiTransportRouter,
    pub calibration_healthy: bool,
    decision_driver: Box<dyn DecisionPort>,
}

impl XavierV1Kernel {
    pub fn new(node_id: impl Into<String>, corporate_strict_firewall: bool) -> Self {
        Self {
            node_id: node_id.into(),
            router: MultiTransportRouter::new(
                corporate_strict_firewall,
                BlindMailboxQueue::new(128, 4 * 1024 * 1024),
            ),
            calibration_healthy: true,
            decision_driver: Box::new(DeterministicLocalDecisionDriver),
        }
    }

    pub fn set_decision_driver(&mut self, driver: Box<dyn DecisionPort>) {
        self.decision_driver = driver;
    }

    /// Evaluates a `SynapticPacket` through the physical anti-distillation gate, bidirectional DLP,
    /// and Ring-aware multi-protocol router.
    pub fn process_outgoing_packet(
        &mut self,
        packet: &SynapticPacket,
        payload_plaintext: &str,
        target_node: &str,
        destination: EgressDestination,
        org_allows_frontier: bool,
        now_ms: u64,
    ) -> PacketExecutionReceipt {
        let training_eligible = validate_for_training(packet).is_ok();
        let dlp = inspect_egress_dlp(
            packet.header.ring,
            destination,
            payload_plaintext,
            org_allows_frontier,
        );
        if !dlp.allowed {
            return PacketExecutionReceipt {
                packet_id: packet.header.packet_id.clone(),
                disposition: KernelDisposition::BlockedByDlp {
                    rules: dlp.triggered_rules,
                },
                training_eligible,
                dlp_allowed: false,
            };
        }

        let env = WireEnvelope {
            envelope_id: format!("env_{}", packet.header.packet_id),
            sender_node: self.node_id.clone(),
            target_node: target_node.to_string(),
            ring: packet.header.ring,
            space_id: packet.header.space_id.clone(),
            created_at_ms: now_ms,
            ttl_ms: packet.header.ttl_ms.unwrap_or(86_400_000),
            ciphertext: payload_plaintext.as_bytes().to_vec(),
        };

        let disposition = match self.router.dispatch(env, now_ms) {
            Ok(rep) if rep.via_blind_mailbox => KernelDisposition::StoredInBlindMailbox,
            Ok(_) => KernelDisposition::ExecutedLocally,
            Err(_) => KernelDisposition::EscalatedToSystem2OrHuman,
        };

        PacketExecutionReceipt {
            packet_id: packet.header.packet_id.clone(),
            disposition,
            training_eligible,
            dlp_allowed: true,
        }
    }

    /// Enforces the anti-distillation firewall before any LoRA/JEPA dataset export.
    pub fn check_training_firewall(
        &self,
        packet: &SynapticPacket,
    ) -> Result<(), TrainingGateError> {
        validate_for_training(packet)
    }

    /// Runs a full Information Audit combining local SQLite store metrics, active Spaces,
    /// and Cortex Enterprise compliance records, then triages findings via System 1 `DecisionPort`.
    pub fn run_enterprise_v1_audit(
        &self,
        scope_label: &str,
        mode: AuditMode,
        metrics: &StoreHealthMetrics,
        spaces: &[&EncryptedSpace],
        org: Option<&CortexOrganization>,
        now_ms: u64,
    ) -> EnterpriseAuditBundle {
        let mut records = Vec::new();
        let mut peers = Vec::new();

        for sp in spaces {
            let (mut sp_records, mut sp_peers) = sp.export_for_audit();
            records.append(&mut sp_records);
            peers.append(&mut sp_peers);
        }
        if let Some(organization) = org {
            let mut org_records = organization.export_compliance_records(now_ms);
            records.append(&mut org_records);
        }

        let config = AuditConfig {
            mode,
            scope_label: scope_label.to_string(),
            generated_at_ms: now_ms,
            staleness_threshold_ms: 7 * 86_400_000,
            require_evidence_for_facts: true,
        };
        let report = build_combined_audit_report(&config, metrics, &records, &peers);
        let ctx_bytes = serde_json::to_vec(&report.inventory).unwrap_or_else(|_| b"audit".to_vec());
        let triaged_findings = triage_audit_findings_batch(
            self.decision_driver.as_ref(),
            &ctx_bytes,
            &report.findings,
            self.calibration_healthy,
        )
        .unwrap_or_default();

        EnterpriseAuditBundle {
            kernel_version: XAVIER_V1_KERNEL_VERSION.into(),
            report,
            triaged_findings,
        }
    }

    /// Serves any of the 4 read-only MCP audit tools directly over a computed audit bundle.
    pub fn query_mcp_audit(
        &self,
        req: &McpAuditRequest,
        bundle: &EnterpriseAuditBundle,
    ) -> Result<serde_json::Value, String> {
        dispatch_mcp_audit_query(req, &bundle.report)
    }

    /// Summarizes how many findings require human / System 2 review vs auto-applied.
    pub fn count_escalations(bundle: &EnterpriseAuditBundle) -> usize {
        bundle
            .triaged_findings
            .iter()
            .filter(|d| d.action == CascadeAction::EscalateToSystem2OrHuman)
            .count()
    }
}

/// Validates that no Ring 3 Organization record can leak into a Ring 1 Personal audit scope.
pub fn enforce_ring_isolation(source: TrustRing, target: TrustRing) -> bool {
    if source == TrustRing::Organization && target != TrustRing::Organization {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use xavier_cortex::{CortexRole, DelegationRequest};
    use xavier_social_vault::{
        split_master_key, GuardianApproval, RecoverySession, MASTER_KEY_LEN,
    };
    use xavier_spaces::{
        ActorKind, ProjectTask, SpaceMember, SpaceOp, SpaceOpKind, SpaceRole, TaskStatus,
    };
    use xavier_v1_contracts::{
        Attestation, MemoryTier, Provenance, ProvenanceSource, SchedulerMeta,
        ShamirThresholdPolicy, SynapticHeader,
    };

    #[test]
    fn e2e_xavier_v1_full_ecosystem_pipeline() {
        let now = 1_800_000_000_000u64;
        let mut kernel = XavierV1Kernel::new("did:xavier:belal_cali", true);

        // 1. Anti-distillation firewall + Bidirectional DLP + Offline Blind Mailbox
        let frontier_pkt = SynapticPacket {
            header: SynapticHeader {
                packet_id: "pkt_frontier_1".into(),
                timestamp_ms: now,
                origin_node: "did:xavier:belal_cali".into(),
                ring: TrustRing::Organization,
                space_id: "space_tripro".into(),
                memory_tier: MemoryTier::Working,
                ttl_ms: Some(3_600_000),
            },
            provenance: Provenance::new(
                ProvenanceSource::FrontierExternal,
                true,
                vec!["external_api".into()],
            ),
            symbolic_refs: vec![],
            payload_ref: "blob:1".into(),
            scheduler: SchedulerMeta {
                surprise_energy: 0.4,
                decision_route: "frontier".into(),
                decision_confidence: 0.80,
                energy_budget: 20,
            },
            attestation: Attestation {
                sig_dual: "sig".into(),
                bilateral_receipt_hash: None,
                blind_commitment: None,
            },
        };
        assert_eq!(
            kernel.check_training_firewall(&frontier_pkt),
            Err(TrainingGateError::FrontierDistillationForbidden)
        );

        let blocked = kernel.process_outgoing_packet(
            &frontier_pkt,
            "Confidencial C.C. 1144029182 sk-secret-token-xyz",
            "frontier_cloud",
            EgressDestination::ExternalFrontierApi,
            false,
            now,
        );
        assert!(!blocked.dlp_allowed);
        assert!(!blocked.training_eligible);
        assert!(matches!(
            blocked.disposition,
            KernelDisposition::BlockedByDlp { .. }
        ));

        let safe_pkt = SynapticPacket {
            provenance: Provenance::new(
                ProvenanceSource::UserNative,
                true,
                vec!["cargo_test_ok".into()],
            ),
            ..frontier_pkt
        };
        let queued = kernel.process_outgoing_packet(
            &safe_pkt,
            "Resumen tecnico de arquitectura aprobado",
            "did:xavier:leonardo_chile",
            EgressDestination::SameOrganizationSpace,
            false,
            now,
        );
        assert!(queued.dlp_allowed);
        assert!(queued.training_eligible);
        assert_eq!(queued.disposition, KernelDisposition::StoredInBlindMailbox);

        // 2. Cortex Organization + Tripro Space + Live Enterprise Information Audit + MCP Query
        let (mut org, root_cap) = CortexOrganization::new(
            "tripro",
            "Tripro SpA",
            "did:xavier:leonardo_chile",
            now,
            30 * 86_400_000,
        );
        org.register_space("space_tripro", "ingenieria");
        let _lead_cap = org
            .delegate_capability(
                &root_cap.cap_id,
                DelegationRequest {
                    new_cap_id: "cap_belal".into(),
                    target_node: "did:xavier:belal_cali".into(),
                    target_role: CortexRole::AreaAdmin,
                    target_scope_prefix: "org/tripro/area/ingenieria".into(),
                    ttl_ms: 14 * 86_400_000,
                    now_ms: now,
                    sig_dual: "sig_leo".into(),
                },
            )
            .unwrap();

        let mut space = EncryptedSpace::new(
            "space_tripro",
            "Proyecto Tripro Cali-Chile",
            TrustRing::Organization,
            "did:xavier:belal_cali",
            "Belal",
        );
        space
            .add_member(
                "did:xavier:belal_cali",
                SpaceMember {
                    node_id: "did:xavier:leonardo_chile".into(),
                    display_name: "Leonardo".into(),
                    role: SpaceRole::Lead,
                    joined_epoch: 1,
                    active: true,
                    transport_hint: "iroh_quic".into(),
                },
            )
            .unwrap();
        space
            .apply_op(SpaceOp {
                op_id: "op_1".into(),
                space_id: "space_tripro".into(),
                key_epoch: 1,
                lamport_ts: 1,
                timestamp_ms: now,
                actor_node: "did:xavier:belal_cali".into(),
                actor_kind: ActorKind::Human,
                sig_dual: "sig_belal".into(),
                kind: SpaceOpKind::UpsertTask(ProjectTask {
                    task_id: "T-01".into(),
                    title: "Release Xavier 1.0.0".into(),
                    assignee: Some("did:xavier:belal_cali".into()),
                    status: TaskStatus::InProgress,
                    dependencies: vec![],
                    acceptance_criteria: vec!["9 crates v1 en verde".into()],
                    code_refs: vec!["apps/xavier/Cargo.toml".into()],
                    updated_by: "did:xavier:belal_cali".into(),
                    updated_by_kind: ActorKind::Human,
                    updated_at_ms: now,
                    version_lamport: 1,
                }),
            })
            .unwrap();

        let metrics = StoreHealthMetrics {
            memory_records: 46_998,
            memory_fts: 46_994,
            memory_embeddings_768: 34_992,
            memory_embeddings_legacy: 485,
            entities: 49_488,
            memory_entities: 35,
            relations: 35,
            memory_chain: 56_139,
            timeline_events: 56_092,
            pageindex_documents: 72,
            pageindex_nodes: 619,
            code_graph_symbols: 106_360,
            code_graph_edges: 1_332_132,
            code_graph_files: 1_926,
            code_graph_memory_symbol_links: 0,
            unreadable_quarantined: 2_513,
            orphan_empty_dbs: vec!["code_graph.db".into(), "memory-store.sqlite3".into()],
        };

        let bundle = kernel.run_enterprise_v1_audit(
            "SWAL-Tripro-v1.0.0",
            AuditMode::EnterpriseInternal,
            &metrics,
            &[&space],
            Some(&org),
            now + 1000,
        );
        assert_eq!(bundle.kernel_version, "1.0.0");
        assert_eq!(bundle.report.findings.len(), 5);
        assert_eq!(bundle.triaged_findings.len(), 5);

        let mcp_topo = kernel
            .query_mcp_audit(
                &McpAuditRequest {
                    tool: "audit_topology_map".into(),
                    scope: None,
                    mode: None,
                    severity_filter: None,
                    subject_filter: None,
                },
                &bundle,
            )
            .unwrap();
        assert!(mcp_topo.get("peers").is_some());

        // 3. Social Recovery 2-of-3 E2E check
        let key: [u8; MASTER_KEY_LEN] = [0xAB; MASTER_KEY_LEN];
        let guardians = vec![
            ("did:xavier:pc".into(), "PC".into()),
            ("did:xavier:sammy".into(), "Sammy".into()),
            ("did:xavier:leo".into(), "Leonardo".into()),
        ];
        let shares = split_master_key(
            "vault_v1",
            &ShamirThresholdPolicy {
                total_guardians: 3,
                threshold_m: 2,
                epoch: 1,
            },
            &key,
            &guardians,
            &[0x33; 32],
        )
        .unwrap();
        let mut rec = RecoverySession::start(
            "sess_v1",
            "vault_v1",
            1,
            2,
            "did:xavier:lost_phone",
            "did:xavier:new_phone",
            "pk_ephemeral",
            "SAS-100",
            guardians.iter().map(|(id, _)| id.clone()),
        );
        for sh in [&shares[0], &shares[2]] {
            rec.submit_guardian_approval(GuardianApproval {
                guardian_node_id: sh.guardian_node_id.clone(),
                approved_at_ms: now,
                sas_code_verified: true,
                reencrypted_for_ephemeral_pk: "pk_ephemeral".into(),
                share: sh.clone(),
            })
            .unwrap();
        }
        let outcome = rec.finalize_and_revoke_lost_device(now + 5000).unwrap();
        assert_eq!(outcome.recovered_key, key);
        assert!(!enforce_ring_isolation(
            TrustRing::Organization,
            TrustRing::Personal
        ));
    }
}
