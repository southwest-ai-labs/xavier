//! `xavier-ffi` — Flat FFI Facade for Flutter (PC/Android/iOS) & Tauri Desktop (v1.2.0 / Fase 7).
//!
//! Exposes `XavierV1Kernel`, `EncryptedSpace` (Tripro pilot), `IrohTransportDriver`,
//! and live audit summaries via flat, serializable DTOs with zero Tree-sitter parser bloat.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use xavier_audit::AuditMode;
use xavier_audit_bridge::StoreHealthMetrics;
use xavier_cortex::EgressDestination;
use xavier_spaces::{
    ActorKind, EncryptedSpace, ProjectTask, SpaceMember, SpaceOp, SpaceOpKind, SpaceRole,
    TaskStatus,
};
use xavier_transport_iroh::{IrohEndpointConfig, IrohTransportDriver};
use xavier_v1_contracts::{
    Attestation, MemoryTier, Provenance, ProvenanceSource, SchedulerMeta, SynapticHeader,
    SynapticPacket, TrustRing,
};
use xavier_v1_runtime::{PacketExecutionReceipt, XavierV1Kernel, XAVIER_V1_KERNEL_VERSION};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FfiStatusDto {
    pub kernel_version: String,
    pub node_id: String,
    pub active_spaces: usize,
    pub transport_primary: String,
    pub tree_sitter_bundled: bool,
}

/// Flat stateful bridge intended to be wrapped by `flutter_rust_bridge` v2 or Tauri commands.
pub struct XavierFfiBridge {
    kernel: XavierV1Kernel,
    spaces: BTreeMap<String, EncryptedSpace>,
}

impl XavierFfiBridge {
    pub fn initialize(
        node_id: impl Into<String>,
        relay_url: impl Into<String>,
        corporate_strict_firewall: bool,
    ) -> Self {
        let nid = node_id.into();
        let mut kernel = XavierV1Kernel::new(nid.clone(), corporate_strict_firewall);
        let iroh = IrohTransportDriver::new(IrohEndpointConfig {
            local_node_id: nid,
            relay_url: relay_url.into(),
            ..IrohEndpointConfig::default()
        });
        kernel.router.register_driver(Box::new(iroh));
        Self {
            kernel,
            spaces: BTreeMap::new(),
        }
    }

    pub fn status_json(&self) -> Result<String, String> {
        let dto = FfiStatusDto {
            kernel_version: XAVIER_V1_KERNEL_VERSION.into(),
            node_id: self.kernel.node_id.clone(),
            active_spaces: self.spaces.len(),
            transport_primary: "iroh_quic".into(),
            tree_sitter_bundled: false,
        };
        serde_json::to_string(&dto).map_err(|e| e.to_string())
    }

    pub fn create_space(
        &mut self,
        space_id: &str,
        title: &str,
        owner_display_name: &str,
        ring: TrustRing,
    ) -> Result<(), String> {
        let sp = EncryptedSpace::new(
            space_id,
            title,
            ring,
            self.kernel.node_id.clone(),
            owner_display_name,
        );
        self.spaces.insert(space_id.to_string(), sp);
        Ok(())
    }

    pub fn add_space_member(
        &mut self,
        space_id: &str,
        member_node_id: &str,
        display_name: &str,
        role: SpaceRole,
    ) -> Result<(), String> {
        let sp = self
            .spaces
            .get_mut(space_id)
            .ok_or_else(|| format!("Space not found: {}", space_id))?;
        sp.add_member(
            &self.kernel.node_id,
            SpaceMember {
                node_id: member_node_id.to_string(),
                display_name: display_name.to_string(),
                role,
                joined_epoch: sp.key_epoch,
                active: true,
                transport_hint: "iroh_quic".into(),
            },
        )
        .map_err(|e| format!("{:?}", e))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_project_task(
        &mut self,
        space_id: &str,
        op_id: &str,
        task_id: &str,
        title: &str,
        assignee: Option<String>,
        status: TaskStatus,
        now_ms: u64,
    ) -> Result<bool, String> {
        let sp = self
            .spaces
            .get_mut(space_id)
            .ok_or_else(|| format!("Space not found: {}", space_id))?;
        let lamport = (sp.op_log.len() as u64) + 1;
        let op = SpaceOp {
            op_id: op_id.to_string(),
            space_id: space_id.to_string(),
            key_epoch: sp.key_epoch,
            lamport_ts: lamport,
            timestamp_ms: now_ms,
            actor_node: self.kernel.node_id.clone(),
            actor_kind: ActorKind::Human,
            sig_dual: "ffi_sig_dual".into(),
            kind: SpaceOpKind::UpsertTask(ProjectTask {
                task_id: task_id.to_string(),
                title: title.to_string(),
                assignee,
                status,
                dependencies: vec![],
                acceptance_criteria: vec![],
                code_refs: vec![],
                updated_by: self.kernel.node_id.clone(),
                updated_by_kind: ActorKind::Human,
                updated_at_ms: now_ms,
                version_lamport: lamport,
            }),
        };
        sp.apply_op(op).map_err(|e| format!("{:?}", e))
    }

    pub fn send_protected_message(
        &mut self,
        packet_id: &str,
        space_id: &str,
        target_node: &str,
        plaintext: &str,
        destination: EgressDestination,
        now_ms: u64,
    ) -> PacketExecutionReceipt {
        let pkt = SynapticPacket {
            header: SynapticHeader {
                packet_id: packet_id.to_string(),
                timestamp_ms: now_ms,
                origin_node: self.kernel.node_id.clone(),
                ring: TrustRing::Organization,
                space_id: space_id.to_string(),
                memory_tier: MemoryTier::Working,
                ttl_ms: Some(86_400_000),
            },
            provenance: Provenance::new(
                ProvenanceSource::UserNative,
                true,
                vec!["ffi_user_action".into()],
            ),
            symbolic_refs: vec![],
            payload_ref: format!("ffi:{}", packet_id),
            scheduler: SchedulerMeta {
                surprise_energy: 0.1,
                decision_route: "ffi_direct".into(),
                decision_confidence: 0.95,
                energy_budget: 5,
            },
            attestation: Attestation {
                sig_dual: "ffi_sig_dual".into(),
                bilateral_receipt_hash: None,
                blind_commitment: None,
            },
        };
        self.kernel.process_outgoing_packet(
            &pkt,
            plaintext,
            target_node,
            destination,
            false,
            now_ms,
        )
    }

    pub fn run_mobile_audit_json(
        &self,
        scope_label: &str,
        metrics: &StoreHealthMetrics,
        now_ms: u64,
    ) -> Result<String, String> {
        let space_refs: Vec<&EncryptedSpace> = self.spaces.values().collect();
        let bundle = self.kernel.run_enterprise_v1_audit(
            scope_label,
            AuditMode::EnterpriseInternal,
            metrics,
            &space_refs,
            None,
            now_ms,
        );
        serde_json::to_string(&bundle).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xavier_v1_runtime::KernelDisposition;

    #[test]
    fn ffi_bridge_runs_tripro_space_dlp_and_mobile_audit() {
        let mut ffi = XavierFfiBridge::initialize(
            "did:xavier:belal_android",
            "https://relay.swal.network",
            false,
        );
        ffi.create_space(
            "space_tripro_collab_v1",
            "Tripro Cali-Chile",
            "Belal",
            TrustRing::Organization,
        )
        .unwrap();
        ffi.add_space_member(
            "space_tripro_collab_v1",
            "did:xavier:leonardo_chile",
            "Leonardo",
            SpaceRole::Lead,
        )
        .unwrap();

        let applied = ffi
            .upsert_project_task(
                "space_tripro_collab_v1",
                "op_ffi_1",
                "TRIPRO-201",
                "Probar app instalable PC-Android",
                Some("did:xavier:leonardo_chile".into()),
                TaskStatus::InProgress,
                1_800_000_000_000,
            )
            .unwrap();
        assert!(applied);

        // DLP blocks secret egress to external frontier
        let blocked = ffi.send_protected_message(
            "pkt_bad",
            "space_tripro_collab_v1",
            "frontier_cloud",
            "Confidencial C.C. 1144029182 sk-live-secret",
            EgressDestination::ExternalFrontierApi,
            1_800_000_001_000,
        );
        assert!(!blocked.dlp_allowed);
        assert!(matches!(
            blocked.disposition,
            KernelDisposition::BlockedByDlp { .. }
        ));

        // Status JSON confirms zero Tree-sitter bloat on mobile
        let status: FfiStatusDto = serde_json::from_str(&ffi.status_json().unwrap()).unwrap();
        assert_eq!(status.active_spaces, 1);
        assert!(!status.tree_sitter_bundled);

        let metrics = StoreHealthMetrics {
            memory_records: 100,
            memory_fts: 100,
            memory_embeddings_768: 100,
            memory_embeddings_legacy: 0,
            entities: 10,
            memory_entities: 10,
            relations: 5,
            memory_chain: 100,
            timeline_events: 100,
            pageindex_documents: 2,
            pageindex_nodes: 10,
            code_graph_symbols: 50,
            code_graph_edges: 20,
            code_graph_files: 5,
            code_graph_memory_symbol_links: 5,
            unreadable_quarantined: 0,
            orphan_empty_dbs: vec![],
        };
        let audit_json = ffi
            .run_mobile_audit_json("Tripro-Mobile-Audit", &metrics, 1_800_000_005_000)
            .unwrap();
        assert!(audit_json.contains("Tripro-Mobile-Audit"));
    }
}
