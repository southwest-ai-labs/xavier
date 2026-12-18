//! `xavier-spaces` — Encrypted 1-to-N Spaces & Braid Project Orchestration (SPEC-002 Módulo B).
//!
//! Pure sans-IO Rust (compiles cleanly on native desktop, mobile FFI, and wasm32).
//! Enforces the Cognitive Privacy Wall between Ring 1 (Personal) and shared Spaces,
//! emits Bilateral Receipts on milestones, and projects Space state directly into
//! `xavier-audit` for live contradiction and staleness auditing.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use xavier_audit::{
    ArtifactKind, AuditMemoryRecord, ClaimStatus, ConnectedPeerInfo, RingScope, StructuredClaim,
};
use xavier_v1_contracts::{BilateralReceipt, TrustRing};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpaceRole {
    Owner,
    Admin,
    Lead,
    Member,
    Auditor,
    Guest,
}

impl SpaceRole {
    pub fn can_write_tasks(self) -> bool {
        matches!(
            self,
            SpaceRole::Owner | SpaceRole::Admin | SpaceRole::Lead | SpaceRole::Member
        )
    }

    pub fn can_manage_members(self) -> bool {
        matches!(self, SpaceRole::Owner | SpaceRole::Admin)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    Human,
    AgentDelegated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceMember {
    pub node_id: String,
    pub display_name: String,
    pub role: SpaceRole,
    pub joined_epoch: u32,
    pub active: bool,
    pub transport_hint: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Open,
    InProgress,
    Blocked,
    Completed,
}

/// Braid-style CRDT software project task editable by both humans and delegated agents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectTask {
    pub task_id: String,
    pub title: String,
    pub assignee: Option<String>,
    pub status: TaskStatus,
    pub dependencies: Vec<String>,
    pub acceptance_criteria: Vec<String>,
    pub code_refs: Vec<String>,
    pub updated_by: String,
    pub updated_by_kind: ActorKind,
    pub updated_at_ms: u64,
    pub version_lamport: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceMessage {
    pub msg_id: String,
    pub thread_id: String,
    pub author_node: String,
    pub author_kind: ActorKind,
    pub timestamp_ms: u64,
    pub ciphertext_ref: String,
    pub preview_summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedArtifact {
    pub pin_id: String,
    pub title: String,
    pub artifact_kind: ArtifactKind,
    pub digest_blake3: String,
    pub pinned_by: String,
    pub pinned_at_ms: u64,
    pub claims: Vec<StructuredClaim>,
    pub evidence_refs: Vec<String>,
}

/// WebRTC E2EE call signaling metadata bound to the Space's active key epoch (SFrame).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct E2eeCallSignal {
    pub call_id: String,
    pub initiator_node: String,
    pub key_epoch: u32,
    pub sframe_cipher: String,
    pub started_at_ms: u64,
    pub active_participants: BTreeSet<String>,
}

/// Explicit user grant required before any Ring 1 (Personal) record can enter a shared Space.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExplicitPinGrant {
    pub grant_id: String,
    pub owner_node: String,
    pub source_record_id: String,
    pub target_space_id: String,
    pub granted_at_ms: u64,
    pub owner_sig_dual: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpaceError {
    UnauthorizedActor(String),
    RevokedMember(String),
    PersonalMemoryBoundaryViolation { record_id: String, space_id: String },
    InvalidGrant(String),
    StaleKeyEpoch { expected: u32, got: u32 },
    TaskNotFound(String),
}

/// Causal operation recorded in the Space append-only OpLog for offline-first convergence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceOp {
    pub op_id: String,
    pub space_id: String,
    pub key_epoch: u32,
    pub lamport_ts: u64,
    pub timestamp_ms: u64,
    pub actor_node: String,
    pub actor_kind: ActorKind,
    pub sig_dual: String,
    pub kind: SpaceOpKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op_type", rename_all = "snake_case")]
pub enum SpaceOpKind {
    PostMessage(SpaceMessage),
    UpsertTask(ProjectTask),
    PinArtifact(PinnedArtifact),
    RotateEpoch {
        new_epoch: u32,
        revoked_node: Option<String>,
    },
    StartCall(E2eeCallSignal),
    RecordBilateralReceipt(BilateralReceipt),
}

/// Core 1-to-N encrypted Space state machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedSpace {
    pub space_id: String,
    pub title: String,
    pub ring: TrustRing,
    pub key_epoch: u32,
    pub members: BTreeMap<String, SpaceMember>,
    pub messages: Vec<SpaceMessage>,
    pub tasks: BTreeMap<String, ProjectTask>,
    pub pins: BTreeMap<String, PinnedArtifact>,
    pub active_calls: BTreeMap<String, E2eeCallSignal>,
    pub receipts: Vec<BilateralReceipt>,
    pub op_log: Vec<SpaceOp>,
    applied_ops: BTreeSet<String>,
}

impl EncryptedSpace {
    pub fn new(
        space_id: impl Into<String>,
        title: impl Into<String>,
        ring: TrustRing,
        owner_node: impl Into<String>,
        owner_name: impl Into<String>,
    ) -> Self {
        let owner_id = owner_node.into();
        let mut members = BTreeMap::new();
        members.insert(
            owner_id.clone(),
            SpaceMember {
                node_id: owner_id,
                display_name: owner_name.into(),
                role: SpaceRole::Owner,
                joined_epoch: 1,
                active: true,
                transport_hint: "iroh_quic".into(),
            },
        );
        Self {
            space_id: space_id.into(),
            title: title.into(),
            ring,
            key_epoch: 1,
            members,
            messages: Vec::new(),
            tasks: BTreeMap::new(),
            pins: BTreeMap::new(),
            active_calls: BTreeMap::new(),
            receipts: Vec::new(),
            op_log: Vec::new(),
            applied_ops: BTreeSet::new(),
        }
    }

    pub fn add_member(&mut self, actor_node: &str, member: SpaceMember) -> Result<(), SpaceError> {
        let actor = self
            .members
            .get(actor_node)
            .ok_or_else(|| SpaceError::UnauthorizedActor(actor_node.to_string()))?;
        if !actor.active {
            return Err(SpaceError::RevokedMember(actor_node.to_string()));
        }
        if !actor.role.can_manage_members() {
            return Err(SpaceError::UnauthorizedActor(actor_node.to_string()));
        }
        self.members.insert(member.node_id.clone(), member);
        Ok(())
    }

    /// Revokes a member and advances `key_epoch` so future encrypted frames are unreadable to them.
    pub fn revoke_member(
        &mut self,
        actor_node: &str,
        target_node: &str,
        timestamp_ms: u64,
        op_id: impl Into<String>,
        sig_dual: impl Into<String>,
    ) -> Result<u32, SpaceError> {
        let actor = self
            .members
            .get(actor_node)
            .ok_or_else(|| SpaceError::UnauthorizedActor(actor_node.to_string()))?;
        if !actor.active || !actor.role.can_manage_members() {
            return Err(SpaceError::UnauthorizedActor(actor_node.to_string()));
        }
        if let Some(m) = self.members.get_mut(target_node) {
            m.active = false;
        }
        self.key_epoch += 1;
        let new_epoch = self.key_epoch;
        let op = SpaceOp {
            op_id: op_id.into(),
            space_id: self.space_id.clone(),
            key_epoch: new_epoch,
            lamport_ts: (self.op_log.len() as u64) + 1,
            timestamp_ms,
            actor_node: actor_node.to_string(),
            actor_kind: ActorKind::Human,
            sig_dual: sig_dual.into(),
            kind: SpaceOpKind::RotateEpoch {
                new_epoch,
                revoked_node: Some(target_node.to_string()),
            },
        };
        self.applied_ops.insert(op.op_id.clone());
        self.op_log.push(op);
        Ok(new_epoch)
    }

    /// Enforces the Cognitive Privacy Wall before pinning a record into this Space.
    pub fn guard_personal_pin(
        &self,
        source_ring: TrustRing,
        record_id: &str,
        grant: Option<&ExplicitPinGrant>,
    ) -> Result<(), SpaceError> {
        if source_ring != TrustRing::Personal || self.ring == TrustRing::Personal {
            return Ok(());
        }
        let g = grant.ok_or_else(|| SpaceError::PersonalMemoryBoundaryViolation {
            record_id: record_id.to_string(),
            space_id: self.space_id.clone(),
        })?;
        if g.source_record_id != record_id
            || g.target_space_id != self.space_id
            || g.owner_sig_dual.trim().is_empty()
        {
            return Err(SpaceError::InvalidGrant(g.grant_id.clone()));
        }
        Ok(())
    }

    /// Applies an operation idempotently (safe for offline-first sync and out-of-order replay).
    pub fn apply_op(&mut self, op: SpaceOp) -> Result<bool, SpaceError> {
        if self.applied_ops.contains(&op.op_id) {
            return Ok(false);
        }
        let member = self
            .members
            .get(&op.actor_node)
            .ok_or_else(|| SpaceError::UnauthorizedActor(op.actor_node.clone()))?;
        if !member.active {
            return Err(SpaceError::RevokedMember(op.actor_node.clone()));
        }
        if op.key_epoch < self.key_epoch {
            return Err(SpaceError::StaleKeyEpoch {
                expected: self.key_epoch,
                got: op.key_epoch,
            });
        }

        match &op.kind {
            SpaceOpKind::PostMessage(msg) => {
                self.messages.push(msg.clone());
            }
            SpaceOpKind::UpsertTask(task) => {
                if !member.role.can_write_tasks() {
                    return Err(SpaceError::UnauthorizedActor(op.actor_node.clone()));
                }
                let replace = match self.tasks.get(&task.task_id) {
                    None => true,
                    Some(existing) => {
                        task.version_lamport > existing.version_lamport
                            || (task.version_lamport == existing.version_lamport
                                && task.updated_at_ms >= existing.updated_at_ms)
                    }
                };
                if replace {
                    self.tasks.insert(task.task_id.clone(), task.clone());
                }
            }
            SpaceOpKind::PinArtifact(pin) => {
                if !member.role.can_write_tasks() {
                    return Err(SpaceError::UnauthorizedActor(op.actor_node.clone()));
                }
                self.pins.insert(pin.pin_id.clone(), pin.clone());
            }
            SpaceOpKind::RotateEpoch {
                new_epoch,
                revoked_node,
            } => {
                if !member.role.can_manage_members() {
                    return Err(SpaceError::UnauthorizedActor(op.actor_node.clone()));
                }
                if let Some(target) = revoked_node {
                    if let Some(m) = self.members.get_mut(target) {
                        m.active = false;
                    }
                }
                if *new_epoch > self.key_epoch {
                    self.key_epoch = *new_epoch;
                }
            }
            SpaceOpKind::StartCall(call) => {
                self.active_calls.insert(call.call_id.clone(), call.clone());
            }
            SpaceOpKind::RecordBilateralReceipt(receipt) => {
                self.receipts.push(receipt.clone());
            }
        }

        self.applied_ops.insert(op.op_id.clone());
        self.op_log.push(op);
        Ok(true)
    }

    /// Projects all tasks, pinned artifacts, and active peers into `xavier-audit` records
    /// so enterprises and teams can run live contradiction & staleness audits on the Space.
    pub fn export_for_audit(&self) -> (Vec<AuditMemoryRecord>, Vec<ConnectedPeerInfo>) {
        let audit_ring = match self.ring {
            TrustRing::Personal => RingScope::Personal,
            TrustRing::Trust => RingScope::Trust,
            TrustRing::Organization => RingScope::Organization,
            TrustRing::SwalNetwork => RingScope::SwalNetwork,
        };

        let mut records = Vec::new();
        for task in self.tasks.values() {
            let status = if task.status == TaskStatus::Completed {
                ClaimStatus::CompletedTask
            } else {
                ClaimStatus::OpenTask
            };
            records.push(AuditMemoryRecord {
                id: format!("space:{}:task:{}", self.space_id, task.task_id),
                namespace: format!("spaces/{}/tasks", self.space_id),
                ring: audit_ring,
                source_uri: format!("space://{}", self.space_id),
                created_at_ms: task.updated_at_ms,
                updated_at_ms: task.updated_at_ms,
                readable: true,
                has_embedding: false,
                content_hash: format!("task_v{}", task.version_lamport),
                title: task.title.clone(),
                body: format!(
                    "status={:?} assignee={:?} actor={:?}",
                    task.status, task.assignee, task.updated_by_kind
                ),
                explicit_kind: Some(ArtifactKind::Task),
                claims: vec![StructuredClaim {
                    subject: format!("task:{}", task.task_id),
                    predicate: "status".into(),
                    value: format!("{:?}", task.status),
                    status,
                }],
                evidence_refs: task.code_refs.clone(),
            });
        }

        for pin in self.pins.values() {
            records.push(AuditMemoryRecord {
                id: format!("space:{}:pin:{}", self.space_id, pin.pin_id),
                namespace: format!("spaces/{}/pins", self.space_id),
                ring: audit_ring,
                source_uri: format!("space://{}", self.space_id),
                created_at_ms: pin.pinned_at_ms,
                updated_at_ms: pin.pinned_at_ms,
                readable: true,
                has_embedding: false,
                content_hash: pin.digest_blake3.clone(),
                title: pin.title.clone(),
                body: format!("pinned_by={} digest={}", pin.pinned_by, pin.digest_blake3),
                explicit_kind: Some(pin.artifact_kind),
                claims: pin.claims.clone(),
                evidence_refs: pin.evidence_refs.clone(),
            });
        }

        let last_receipt = self.receipts.last().map(|r| r.receipt_id.clone());
        let peers = self
            .members
            .values()
            .filter(|m| m.active)
            .map(|m| ConnectedPeerInfo {
                node_id: m.node_id.clone(),
                label: m.display_name.clone(),
                ring: audit_ring,
                transport: m.transport_hint.clone(),
                online: true,
                last_sync_ms: self.op_log.last().map(|o| o.timestamp_ms),
                last_bilateral_receipt: last_receipt.clone(),
            })
            .collect();

        (records, peers)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xavier_audit::{run_information_audit, AuditConfig, AuditMode};

    #[test]
    fn tripro_space_enforces_privacy_wall_revocation_and_audits_cleanly() {
        let mut space = EncryptedSpace::new(
            "space_tripro_collab_v1",
            "Tripro Portal Cali-Chile",
            TrustRing::Organization,
            "did:xavier:belal_cali",
            "Belal (Cali)",
        );

        space
            .add_member(
                "did:xavier:belal_cali",
                SpaceMember {
                    node_id: "did:xavier:leonardo_chile".into(),
                    display_name: "Leonardo (Tripro Chile)".into(),
                    role: SpaceRole::Lead,
                    joined_epoch: 1,
                    active: true,
                    transport_hint: "iroh_quic".into(),
                },
            )
            .unwrap();

        // 1. Cognitive Privacy Wall blocks Ring 1 Personal memory without explicit grant
        assert_eq!(
            space.guard_personal_pin(TrustRing::Personal, "mem_personal_42", None),
            Err(SpaceError::PersonalMemoryBoundaryViolation {
                record_id: "mem_personal_42".into(),
                space_id: "space_tripro_collab_v1".into(),
            })
        );

        let grant = ExplicitPinGrant {
            grant_id: "grant_01".into(),
            owner_node: "did:xavier:belal_cali".into(),
            source_record_id: "mem_personal_42".into(),
            target_space_id: "space_tripro_collab_v1".into(),
            granted_at_ms: 1_800_000_000_000,
            owner_sig_dual: "sig_dual_ok".into(),
        };
        assert_eq!(
            space.guard_personal_pin(TrustRing::Personal, "mem_personal_42", Some(&grant)),
            Ok(())
        );

        // 2. Braid task upsert by Leonardo + idempotent replay
        let task_op = SpaceOp {
            op_id: "op_task_1".into(),
            space_id: "space_tripro_collab_v1".into(),
            key_epoch: 1,
            lamport_ts: 1,
            timestamp_ms: 1_800_000_001_000,
            actor_node: "did:xavier:leonardo_chile".into(),
            actor_kind: ActorKind::Human,
            sig_dual: "sig_leo".into(),
            kind: SpaceOpKind::UpsertTask(ProjectTask {
                task_id: "TRIPRO-101".into(),
                title: "Integrar portal de certificados".into(),
                assignee: Some("did:xavier:belal_cali".into()),
                status: TaskStatus::InProgress,
                dependencies: vec![],
                acceptance_criteria: vec!["Tests E2EE en verde".into()],
                code_refs: vec!["ast://tripro/cert.rs#L12".into()],
                updated_by: "did:xavier:leonardo_chile".into(),
                updated_by_kind: ActorKind::Human,
                updated_at_ms: 1_800_000_001_000,
                version_lamport: 1,
            }),
        };
        assert_eq!(space.apply_op(task_op.clone()), Ok(true));
        assert_eq!(space.apply_op(task_op), Ok(false));

        // 3. Bilateral receipt recorded
        let rcpt_op = SpaceOp {
            op_id: "op_rcpt_1".into(),
            space_id: "space_tripro_collab_v1".into(),
            key_epoch: 1,
            lamport_ts: 2,
            timestamp_ms: 1_800_000_002_000,
            actor_node: "did:xavier:belal_cali".into(),
            actor_kind: ActorKind::Human,
            sig_dual: "sig_belal".into(),
            kind: SpaceOpKind::RecordBilateralReceipt(BilateralReceipt {
                receipt_id: "rcpt_tripro_01".into(),
                space_id: "space_tripro_collab_v1".into(),
                timestamp_ms: 1_800_000_002_000,
                payload_digest: "blake3_deadbeef".into(),
                sender_node: "did:xavier:belal_cali".into(),
                receiver_node: "did:xavier:leonardo_chile".into(),
                sender_sig_dual: "sig_belal".into(),
                receiver_sig_dual: "sig_leo".into(),
            }),
        };
        assert_eq!(space.apply_op(rcpt_op), Ok(true));

        // 4. Export straight to xavier-audit
        let (records, peers) = space.export_for_audit();
        assert_eq!(records.len(), 1);
        assert_eq!(peers.len(), 2);

        let report = run_information_audit(
            &AuditConfig {
                mode: AuditMode::EnterpriseInternal,
                scope_label: "Tripro Space Live Audit".into(),
                generated_at_ms: 1_800_000_010_000,
                staleness_threshold_ms: 7 * 86_400_000,
                require_evidence_for_facts: true,
            },
            &records,
            &[],
            &peers,
        );
        assert!(report.findings.is_empty());

        // 5. Revocation advances key_epoch and rejects old epoch frames
        let new_epoch = space
            .revoke_member(
                "did:xavier:belal_cali",
                "did:xavier:leonardo_chile",
                1_800_000_020_000,
                "op_revoke_1",
                "sig_belal",
            )
            .unwrap();
        assert_eq!(new_epoch, 2);

        let rejected = space.apply_op(SpaceOp {
            op_id: "op_after_revoke".into(),
            space_id: "space_tripro_collab_v1".into(),
            key_epoch: 1,
            lamport_ts: 4,
            timestamp_ms: 1_800_000_025_000,
            actor_node: "did:xavier:leonardo_chile".into(),
            actor_kind: ActorKind::Human,
            sig_dual: "sig_leo".into(),
            kind: SpaceOpKind::PostMessage(SpaceMessage {
                msg_id: "m_late".into(),
                thread_id: "general".into(),
                author_node: "did:xavier:leonardo_chile".into(),
                author_kind: ActorKind::Human,
                timestamp_ms: 1_800_000_025_000,
                ciphertext_ref: "enc:00".into(),
                preview_summary: "late".into(),
            }),
        });
        assert!(matches!(rejected, Err(SpaceError::RevokedMember(_))));
    }
}
