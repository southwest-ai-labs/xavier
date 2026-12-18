//! `xavier-cortex` — Cortex Enterprise Organization, UCAN Delegation & Bidirectional DLP (SPEC-002 Módulo C).
//!
//! Pure sans-IO Rust (compiles natively on PC/Android/iOS and to `wasm32-unknown-unknown`).
//! Implements:
//! - Corporate hierarchy: Organization -> Area -> Project/Space -> Employee.
//! - Scoped UCAN capability delegation preventing privilege escalation and cross-area leaks.
//! - Isolated encrypted work-partition leases (`WorkPartitionLease`) with short TTLs.
//! - Instant online & offline offboarding via group key-epoch rotation (BeeKEM model).
//! - Fail-closed Bidirectional DLP Gate (secret patterns, Ley 1581 PII markers, Shannon entropy).

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use xavier_audit::{
    ArtifactKind, AuditFinding, AuditMemoryRecord, ClaimStatus, FindingKind, RingScope, Severity,
    StructuredClaim,
};
use xavier_v1_contracts::TrustRing;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CortexRole {
    Owner,
    AreaAdmin,
    Manager,
    Employee,
    Auditor,
    Guest,
}

impl CortexRole {
    /// Numeric privilege rank used to strictly forbid privilege escalation during delegation.
    pub fn privilege_rank(self) -> u8 {
        match self {
            CortexRole::Owner => 5,
            CortexRole::AreaAdmin => 4,
            CortexRole::Manager => 3,
            CortexRole::Employee => 2,
            CortexRole::Auditor => 1,
            CortexRole::Guest => 0,
        }
    }

    pub fn max_delegation_depth(self) -> u8 {
        match self {
            CortexRole::Owner => 3,
            CortexRole::AreaAdmin => 2,
            CortexRole::Manager => 1,
            CortexRole::Employee | CortexRole::Auditor | CortexRole::Guest => 0,
        }
    }

    pub fn can_write(self) -> bool {
        matches!(
            self,
            CortexRole::Owner | CortexRole::AreaAdmin | CortexRole::Manager | CortexRole::Employee
        )
    }
}

/// Scoped UCAN-style delegable capability bound to a corporate namespace prefix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UcanCapability {
    pub cap_id: String,
    pub org_id: String,
    pub issuer_node: String,
    pub subject_node: String,
    pub role: CortexRole,
    /// Namespace prefix such as `org/tripro` or `org/tripro/area/ing/project/portal`.
    pub scope_prefix: String,
    pub remaining_depth: u8,
    pub issued_at_ms: u64,
    pub expires_at_ms: u64,
    pub sig_dual: String,
}

/// Ephemeral encrypted work-partition lease on an employee's device (`KeyLendingEngine` model).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkPartitionLease {
    pub lease_id: String,
    pub org_id: String,
    pub employee_node: String,
    pub partition_namespace: String,
    pub key_epoch: u32,
    pub issued_at_ms: u64,
    pub expires_at_ms: u64,
    pub revoked: bool,
}

impl WorkPartitionLease {
    pub fn is_valid_at(&self, current_epoch: u32, now_ms: u64) -> bool {
        !self.revoked && self.key_epoch == current_epoch && now_ms <= self.expires_at_ms
    }
}

/// Purge order issued during employee offboarding (leaves Ring 1 Personal memory untouched).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkPartitionPurgeOrder {
    pub order_id: String,
    pub org_id: String,
    pub target_employee_node: String,
    pub affected_spaces: Vec<String>,
    pub new_key_epoch: u32,
    pub preserve_personal_ring: bool,
    pub issued_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CortexError {
    CapabilityExpired(String),
    CapabilityRevoked(String),
    PrivilegeEscalationDenied {
        issuer_role: CortexRole,
        requested_role: CortexRole,
    },
    DelegationDepthExhausted(String),
    ScopeViolation {
        issuer_scope: String,
        requested_scope: String,
    },
    InvalidSignature(String),
    UnauthorizedAccess(String),
    LeaseExpiredOrRevoked(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrgSpaceBinding {
    pub space_id: String,
    pub area_id: String,
    pub namespace: String,
    pub key_epoch: u32,
    pub members: BTreeSet<String>,
}

/// Input parameters for delegating a scoped capability to a subordinate or contractor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegationRequest {
    pub new_cap_id: String,
    pub target_node: String,
    pub target_role: CortexRole,
    pub target_scope_prefix: String,
    pub ttl_ms: u64,
    pub now_ms: u64,
    pub sig_dual: String,
}

/// Stateful Cortex Enterprise Organization manager (Ring 3).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CortexOrganization {
    pub org_id: String,
    pub display_name: String,
    pub root_owner_node: String,
    pub compliance_profile: String, // e.g. "CO-LEY-1581-2012"
    pub allow_external_frontier: bool,
    pub spaces: BTreeMap<String, OrgSpaceBinding>,
    pub capabilities: BTreeMap<String, UcanCapability>,
    pub revoked_caps: BTreeSet<String>,
    pub leases: BTreeMap<String, WorkPartitionLease>,
    pub purge_orders: Vec<WorkPartitionPurgeOrder>,
}

impl CortexOrganization {
    pub fn new(
        org_id: impl Into<String>,
        display_name: impl Into<String>,
        root_owner_node: impl Into<String>,
        now_ms: u64,
        root_ttl_ms: u64,
    ) -> (Self, UcanCapability) {
        let oid = org_id.into();
        let owner = root_owner_node.into();
        let root_scope = format!("org/{}", oid);
        let root_cap = UcanCapability {
            cap_id: format!("ucan_root_{}", oid),
            org_id: oid.clone(),
            issuer_node: owner.clone(),
            subject_node: owner.clone(),
            role: CortexRole::Owner,
            scope_prefix: root_scope,
            remaining_depth: CortexRole::Owner.max_delegation_depth(),
            issued_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(root_ttl_ms),
            sig_dual: "root_self_sig_mldsa65".into(),
        };
        let mut capabilities = BTreeMap::new();
        capabilities.insert(root_cap.cap_id.clone(), root_cap.clone());
        let org = Self {
            org_id: oid,
            display_name: display_name.into(),
            root_owner_node: owner,
            compliance_profile: "CO-LEY-1581-2012".into(),
            allow_external_frontier: false,
            spaces: BTreeMap::new(),
            capabilities,
            revoked_caps: BTreeSet::new(),
            leases: BTreeMap::new(),
            purge_orders: Vec::new(),
        };
        (org, root_cap)
    }

    pub fn register_space(&mut self, space_id: &str, area_id: &str) -> String {
        let ns = format!("org/{}/area/{}/space/{}", self.org_id, area_id, space_id);
        let mut members = BTreeSet::new();
        members.insert(self.root_owner_node.clone());
        self.spaces.insert(
            space_id.to_string(),
            OrgSpaceBinding {
                space_id: space_id.to_string(),
                area_id: area_id.to_string(),
                namespace: ns.clone(),
                key_epoch: 1,
                members,
            },
        );
        ns
    }

    /// Delegates a scoped capability enforcing strict hierarchy, scope containment, and TTL bounds.
    pub fn delegate_capability(
        &mut self,
        issuer_cap_id: &str,
        req: DelegationRequest,
    ) -> Result<UcanCapability, CortexError> {
        if req.sig_dual.trim().is_empty() {
            return Err(CortexError::InvalidSignature(req.new_cap_id));
        }
        if self.revoked_caps.contains(issuer_cap_id) {
            return Err(CortexError::CapabilityRevoked(issuer_cap_id.to_string()));
        }
        let issuer = self
            .capabilities
            .get(issuer_cap_id)
            .cloned()
            .ok_or_else(|| CortexError::UnauthorizedAccess(issuer_cap_id.to_string()))?;

        if req.now_ms > issuer.expires_at_ms {
            return Err(CortexError::CapabilityExpired(issuer.cap_id));
        }
        if issuer.remaining_depth == 0 {
            return Err(CortexError::DelegationDepthExhausted(issuer.cap_id));
        }
        if req.target_role.privilege_rank() >= issuer.role.privilege_rank() {
            return Err(CortexError::PrivilegeEscalationDenied {
                issuer_role: issuer.role,
                requested_role: req.target_role,
            });
        }
        if !scope_is_contained(&issuer.scope_prefix, &req.target_scope_prefix) {
            return Err(CortexError::ScopeViolation {
                issuer_scope: issuer.scope_prefix,
                requested_scope: req.target_scope_prefix,
            });
        }

        let bounded_expiry = req
            .now_ms
            .saturating_add(req.ttl_ms)
            .min(issuer.expires_at_ms);
        let next_depth = issuer
            .remaining_depth
            .saturating_sub(1)
            .min(req.target_role.max_delegation_depth());

        let delegated = UcanCapability {
            cap_id: req.new_cap_id,
            org_id: self.org_id.clone(),
            issuer_node: issuer.subject_node,
            subject_node: req.target_node,
            role: req.target_role,
            scope_prefix: req.target_scope_prefix,
            remaining_depth: next_depth,
            issued_at_ms: req.now_ms,
            expires_at_ms: bounded_expiry,
            sig_dual: req.sig_dual,
        };
        self.capabilities
            .insert(delegated.cap_id.clone(), delegated.clone());
        Ok(delegated)
    }

    /// Issues an isolated encrypted work-partition lease bound to the space's current key epoch.
    pub fn issue_work_lease(
        &mut self,
        cap_id: &str,
        space_id: &str,
        lease_id: impl Into<String>,
        ttl_ms: u64,
        now_ms: u64,
    ) -> Result<WorkPartitionLease, CortexError> {
        if self.revoked_caps.contains(cap_id) {
            return Err(CortexError::CapabilityRevoked(cap_id.to_string()));
        }
        let cap = self
            .capabilities
            .get(cap_id)
            .ok_or_else(|| CortexError::UnauthorizedAccess(cap_id.to_string()))?;
        if now_ms > cap.expires_at_ms {
            return Err(CortexError::CapabilityExpired(cap.cap_id.clone()));
        }
        let space = self
            .spaces
            .get_mut(space_id)
            .ok_or_else(|| CortexError::UnauthorizedAccess(space_id.to_string()))?;
        if !scope_is_contained(&cap.scope_prefix, &space.namespace) {
            return Err(CortexError::ScopeViolation {
                issuer_scope: cap.scope_prefix.clone(),
                requested_scope: space.namespace.clone(),
            });
        }

        space.members.insert(cap.subject_node.clone());
        let lease = WorkPartitionLease {
            lease_id: lease_id.into(),
            org_id: self.org_id.clone(),
            employee_node: cap.subject_node.clone(),
            partition_namespace: space.namespace.clone(),
            key_epoch: space.key_epoch,
            issued_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(ttl_ms).min(cap.expires_at_ms),
            revoked: false,
        };
        self.leases.insert(lease.lease_id.clone(), lease.clone());
        Ok(lease)
    }

    /// Verifies whether a device lease can access a given corporate space at `now_ms`.
    pub fn verify_lease_access(
        &self,
        lease_id: &str,
        space_id: &str,
        now_ms: u64,
    ) -> Result<(), CortexError> {
        let lease = self
            .leases
            .get(lease_id)
            .ok_or_else(|| CortexError::LeaseExpiredOrRevoked(lease_id.to_string()))?;
        let space = self
            .spaces
            .get(space_id)
            .ok_or_else(|| CortexError::UnauthorizedAccess(space_id.to_string()))?;
        if !space.members.contains(&lease.employee_node)
            || !lease.is_valid_at(space.key_epoch, now_ms)
        {
            return Err(CortexError::LeaseExpiredOrRevoked(lease_id.to_string()));
        }
        Ok(())
    }

    /// Executes immediate online + offline offboarding: revokes all employee UCANs and leases,
    /// rotates BeeKEM key_epoch on every affected corporate space, and emits a purge order
    /// preserving the ex-employee's Ring 1 Personal memory.
    pub fn offboard_employee(
        &mut self,
        admin_cap_id: &str,
        target_employee_node: &str,
        order_id: impl Into<String>,
        now_ms: u64,
    ) -> Result<WorkPartitionPurgeOrder, CortexError> {
        if self.revoked_caps.contains(admin_cap_id) {
            return Err(CortexError::CapabilityRevoked(admin_cap_id.to_string()));
        }
        let admin = self
            .capabilities
            .get(admin_cap_id)
            .ok_or_else(|| CortexError::UnauthorizedAccess(admin_cap_id.to_string()))?;
        if now_ms > admin.expires_at_ms {
            return Err(CortexError::CapabilityExpired(admin.cap_id.clone()));
        }
        if admin.role.privilege_rank() < CortexRole::AreaAdmin.privilege_rank() {
            return Err(CortexError::UnauthorizedAccess(admin.subject_node.clone()));
        }

        for (cid, cap) in &self.capabilities {
            if cap.subject_node == target_employee_node {
                self.revoked_caps.insert(cid.clone());
            }
        }
        for lease in self.leases.values_mut() {
            if lease.employee_node == target_employee_node {
                lease.revoked = true;
            }
        }

        let mut affected_spaces = Vec::new();
        let mut max_new_epoch = 1u32;
        for space in self.spaces.values_mut() {
            if space.members.remove(target_employee_node) {
                space.key_epoch += 1;
                max_new_epoch = max_new_epoch.max(space.key_epoch);
                affected_spaces.push(space.space_id.clone());
            }
        }

        let order = WorkPartitionPurgeOrder {
            order_id: order_id.into(),
            org_id: self.org_id.clone(),
            target_employee_node: target_employee_node.to_string(),
            affected_spaces,
            new_key_epoch: max_new_epoch,
            preserve_personal_ring: true,
            issued_at_ms: now_ms,
        };
        self.purge_orders.push(order.clone());
        Ok(order)
    }

    /// Exports active organization policies and offboarding records to `xavier-audit`.
    pub fn export_compliance_records(&self, now_ms: u64) -> Vec<AuditMemoryRecord> {
        let mut out = vec![AuditMemoryRecord {
            id: format!("cortex:{}:policy:compliance", self.org_id),
            namespace: format!("org/{}/policy", self.org_id),
            ring: RingScope::Organization,
            source_uri: format!("cortex://{}", self.org_id),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            readable: true,
            has_embedding: false,
            content_hash: format!("policy_{}", self.compliance_profile),
            title: format!("Política DLP y Cumplimiento {}", self.display_name),
            body: format!(
                "Cumplimiento {} | allow_external_frontier={}",
                self.compliance_profile, self.allow_external_frontier
            ),
            explicit_kind: Some(ArtifactKind::Policy),
            claims: vec![StructuredClaim {
                subject: format!("org:{}", self.org_id),
                predicate: "allow_external_frontier".into(),
                value: self.allow_external_frontier.to_string(),
                status: ClaimStatus::PolicyRule,
            }],
            evidence_refs: vec![format!("cortex_policy:{}", self.compliance_profile)],
        }];

        for order in &self.purge_orders {
            out.push(AuditMemoryRecord {
                id: format!("cortex:{}:offboard:{}", self.org_id, order.order_id),
                namespace: format!("org/{}/audit/offboarding", self.org_id),
                ring: RingScope::Organization,
                source_uri: format!("cortex://{}", self.org_id),
                created_at_ms: order.issued_at_ms,
                updated_at_ms: order.issued_at_ms,
                readable: true,
                has_embedding: false,
                content_hash: format!("epoch_{}", order.new_key_epoch),
                title: format!("Offboarding {}", order.target_employee_node),
                body: format!(
                    "Revocado y rotado a epoch {} (personal_ring_preserved={})",
                    order.new_key_epoch, order.preserve_personal_ring
                ),
                explicit_kind: Some(ArtifactKind::Evidence),
                claims: vec![],
                evidence_refs: vec![format!("purge_order:{}", order.order_id)],
            });
        }
        out
    }
}

fn scope_is_contained(parent: &str, child: &str) -> bool {
    if parent == child {
        return true;
    }
    child
        .strip_prefix(parent)
        .is_some_and(|rest| rest.starts_with('/'))
}

// ---------------------------------------------------------------------------
// Bidirectional DLP Gate (Secret Markers + Ley 1581 PII + Shannon Entropy)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EgressDestination {
    SameOrganizationSpace,
    PersonalRing1,
    SwalPublicNetwork,
    ExternalFrontierApi,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DlpInspectionResult {
    pub allowed: bool,
    pub triggered_rules: Vec<String>,
    pub max_token_entropy_x100: u32,
    pub audit_finding: Option<AuditFinding>,
}

/// Computes Shannon entropy (bits per byte) of a token to detect high-entropy secrets.
pub fn shannon_entropy_bits(token: &str) -> f64 {
    let bytes = token.as_bytes();
    if bytes.is_empty() {
        return 0.0;
    }
    let mut freq = [0usize; 256];
    for &b in bytes {
        freq[usize::from(b)] += 1;
    }
    let len = bytes.len() as f64;
    let mut entropy = 0.0f64;
    for &count in &freq {
        if count > 0 {
            let p = count as f64 / len;
            entropy -= p * p.log2();
        }
    }
    entropy
}

/// Fail-closed Bidirectional DLP Gate protecting corporate Ring 3 boundaries and Ley 1581 PII.
pub fn inspect_egress_dlp(
    source_ring: TrustRing,
    destination: EgressDestination,
    payload: &str,
    org_allows_frontier: bool,
) -> DlpInspectionResult {
    let mut rules = Vec::new();
    let lower = payload.to_lowercase();

    // 1. Secret / credential patterns (Aho-Corasick / deterministic multi-pattern baseline)
    for (label, marker) in [
        ("secret:api_key_sk", "sk-"),
        ("secret:github_pat", "ghp_"),
        ("secret:private_key_pem", "begin private key"),
        ("secret:bearer_token", "bearer "),
        ("secret:xavier_record_key", "record.key"),
        ("secret:android_keystore", ".jks"),
    ] {
        if lower.contains(marker) {
            rules.push(label.to_string());
        }
    }

    // 2. Ley 1581 de 2012 (Colombia) PII & sensitive data markers
    for (label, marker) in [
        ("ley1581:cedula", "c.c."),
        ("ley1581:cedula_label", "cedula"),
        ("ley1581:nit", "nit "),
        ("ley1581:historia_clinica", "historia clinica"),
        ("ley1581:confidencial", "confidencial"),
    ] {
        if lower.contains(marker) {
            rules.push(label.to_string());
        }
    }

    // 3. High-entropy secret token scan (tokens >= 20 chars with Shannon entropy >= 4.2 bits)
    let mut max_entropy = 0.0f64;
    for raw_tok in payload.split_whitespace() {
        let tok = raw_tok
            .trim_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != '-' && c != '.');
        if tok.len() >= 20 {
            let ent = shannon_entropy_bits(tok);
            if ent > max_entropy {
                max_entropy = ent;
            }
            if ent >= 4.2 && !rules.iter().any(|r| r == "secret:high_entropy_token") {
                rules.push("secret:high_entropy_token".into());
            }
        }
    }

    // 4. Hard Ring 3 (Organization) egress boundary enforcement
    let crosses_org_boundary = source_ring == TrustRing::Organization
        && !matches!(destination, EgressDestination::SameOrganizationSpace);

    if crosses_org_boundary
        && destination == EgressDestination::ExternalFrontierApi
        && !org_allows_frontier
    {
        rules.push("cortex:external_frontier_forbidden".into());
    }
    if crosses_org_boundary && destination == EgressDestination::SwalPublicNetwork {
        rules.push("cortex:ring3_to_public_forbidden".into());
    }

    let blocked = !rules.is_empty()
        && (crosses_org_boundary
            || destination == EgressDestination::ExternalFrontierApi
            || destination == EgressDestination::SwalPublicNetwork);

    let audit_finding = if blocked {
        Some(AuditFinding {
            finding_id: "DLP-BLOCK-001".into(),
            kind: FindingKind::RingBoundaryRisk,
            severity: Severity::Critical,
            subject: format!("{:?}->{:?}", source_ring, destination),
            summary: format!(
                "Aduana DLP bloqueó salida con {} reglas activadas: {:?}.",
                rules.len(),
                rules
            ),
            record_ids: vec!["dlp_gate".into()],
            evidence_refs: rules.clone(),
            confidence: 1.0,
        })
    } else {
        None
    };

    DlpInspectionResult {
        allowed: !blocked,
        triggered_rules: rules,
        max_token_entropy_x100: (max_entropy * 100.0).round() as u32,
        audit_finding,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ucan_hierarchy_prevents_escalation_and_cross_area_delegation() {
        let (mut org, root_cap) = CortexOrganization::new(
            "tripro_spa",
            "Tripro Ingeniería Eléctrica",
            "did:xavier:leonardo_cl",
            1_800_000_000_000,
            30 * 86_400_000,
        );
        org.register_space("portal_cert", "ingenieria");
        org.register_space("nomina", "finanzas");

        // Owner delegates AreaAdmin for ingenieria
        let ing_admin = org
            .delegate_capability(
                &root_cap.cap_id,
                DelegationRequest {
                    new_cap_id: "cap_ing_admin".into(),
                    target_node: "did:xavier:belal_cali".into(),
                    target_role: CortexRole::AreaAdmin,
                    target_scope_prefix: "org/tripro_spa/area/ingenieria".into(),
                    ttl_ms: 14 * 86_400_000,
                    now_ms: 1_800_000_001_000,
                    sig_dual: "sig_owner".into(),
                },
            )
            .unwrap();

        // AreaAdmin CANNOT escalate to Owner
        assert!(matches!(
            org.delegate_capability(
                &ing_admin.cap_id,
                DelegationRequest {
                    new_cap_id: "cap_bad_esc".into(),
                    target_node: "did:xavier:dev_1".into(),
                    target_role: CortexRole::Owner,
                    target_scope_prefix: "org/tripro_spa/area/ingenieria".into(),
                    ttl_ms: 86_400_000,
                    now_ms: 1_800_000_002_000,
                    sig_dual: "sig_admin".into(),
                }
            ),
            Err(CortexError::PrivilegeEscalationDenied { .. })
        ));

        // AreaAdmin of ingenieria CANNOT delegate access to finanzas
        assert!(matches!(
            org.delegate_capability(
                &ing_admin.cap_id,
                DelegationRequest {
                    new_cap_id: "cap_bad_area".into(),
                    target_node: "did:xavier:dev_1".into(),
                    target_role: CortexRole::Employee,
                    target_scope_prefix: "org/tripro_spa/area/finanzas".into(),
                    ttl_ms: 86_400_000,
                    now_ms: 1_800_000_002_000,
                    sig_dual: "sig_admin".into(),
                }
            ),
            Err(CortexError::ScopeViolation { .. })
        ));

        // Valid delegation inside ingenieria + work lease + offline offboarding
        let dev_cap = org
            .delegate_capability(
                &ing_admin.cap_id,
                DelegationRequest {
                    new_cap_id: "cap_dev_1".into(),
                    target_node: "did:xavier:dev_1".into(),
                    target_role: CortexRole::Employee,
                    target_scope_prefix: "org/tripro_spa/area/ingenieria/space/portal_cert".into(),
                    ttl_ms: 7 * 86_400_000,
                    now_ms: 1_800_000_003_000,
                    sig_dual: "sig_admin".into(),
                },
            )
            .unwrap();

        let lease = org
            .issue_work_lease(
                &dev_cap.cap_id,
                "portal_cert",
                "lease_dev_1",
                86_400_000,
                1_800_000_004_000,
            )
            .unwrap();
        assert!(org
            .verify_lease_access(&lease.lease_id, "portal_cert", 1_800_000_010_000)
            .is_ok());

        // Offboarding rotates BeeKEM key_epoch to 2, invalidates lease, preserves Ring 1 Personal
        let purge = org
            .offboard_employee(
                &root_cap.cap_id,
                "did:xavier:dev_1",
                "purge_001",
                1_800_000_020_000,
            )
            .unwrap();
        assert_eq!(purge.new_key_epoch, 2);
        assert!(purge.preserve_personal_ring);
        assert!(matches!(
            org.verify_lease_access(&lease.lease_id, "portal_cert", 1_800_000_021_000),
            Err(CortexError::LeaseExpiredOrRevoked(_))
        ));
    }

    #[test]
    fn bidirectional_dlp_blocks_secrets_ley1581_and_high_entropy_leaks() {
        // High-entropy token + Ley 1581 leaking from Organization to External Frontier -> BLOCKED
        let res = inspect_egress_dlp(
            TrustRing::Organization,
            EgressDestination::ExternalFrontierApi,
            "Cliente C.C. 1144029182 token k9X2mP8qR4vW7zB1nL5tY0cF3hJ6dS9a",
            false,
        );
        assert!(!res.allowed);
        assert!(res.audit_finding.is_some());
        assert!(res.triggered_rules.iter().any(|r| r == "ley1581:cedula"));
        assert!(res
            .triggered_rules
            .iter()
            .any(|r| r == "secret:high_entropy_token"));

        // Safe technical summary staying inside same organization space -> ALLOWED
        let safe = inspect_egress_dlp(
            TrustRing::Organization,
            EgressDestination::SameOrganizationSpace,
            "Sprint semanal completado con pruebas unitarias en verde",
            false,
        );
        assert!(safe.allowed);
        assert!(safe.audit_finding.is_none());
    }
}
