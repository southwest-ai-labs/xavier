//! `xavier-audit` — Core Information Audit & Data Research Engine (SPEC-003).
//!
//! Operates 100% deterministically in pure Rust for inventory, topology, organic
//! classification, contradiction detection, corroboration matrices, and claim-to-evidence
//! lineage — without requiring any external LLM.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditMode {
    EnterpriseInternal,
    DataResearch,
    PersonalWorkspace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Task,
    Plan,
    Decision,
    Fact,
    Policy,
    Hypothesis,
    Evidence,
    Connection,
    Unreadable,
    Uncategorized,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RingScope {
    Personal,
    Trust,
    Organization,
    SwalNetwork,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Critical,
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    DirectConflict,
    TemporalStaleness,
    UnsupportedClaim,
    IntegrityGap,
    RingBoundaryRisk,
}

/// Normalized input record extracted from SQLite memories, PageIndex docs, CodeGraph, or Space OpLogs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditMemoryRecord {
    pub id: String,
    pub namespace: String,
    pub ring: RingScope,
    pub source_uri: String,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub readable: bool,
    pub has_embedding: bool,
    pub content_hash: String,
    pub title: String,
    pub body: String,
    pub explicit_kind: Option<ArtifactKind>,
    /// Optional structured claim triplet for exact contradiction & corroboration checks.
    pub claims: Vec<StructuredClaim>,
    pub evidence_refs: Vec<String>,
}

/// Verifiable claim attached to a memory or extracted deterministically from structured data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuredClaim {
    pub subject: String,
    pub predicate: String,
    pub value: String,
    pub status: ClaimStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimStatus {
    VerifiedFact,
    Hypothesis,
    PolicyRule,
    OpenTask,
    CompletedTask,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectedPeerInfo {
    pub node_id: String,
    pub label: String,
    pub ring: RingScope,
    pub transport: String,
    pub online: bool,
    pub last_sync_ms: Option<u64>,
    pub last_bilateral_receipt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectedSourceInfo {
    pub source_id: String,
    pub kind: String, // "code_graph" | "pageindex" | "mcp_client" | "sqlite_store" | "space_crdt"
    pub location: String,
    pub item_count: u64,
    pub stale: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditConfig {
    pub mode: AuditMode,
    pub scope_label: String,
    pub generated_at_ms: u64,
    /// Threshold after which an open task or active plan without updates is flagged as stale.
    pub staleness_threshold_ms: u64,
    /// Require every VerifiedFact / PolicyRule to cite at least one evidence_ref in research/enterprise mode.
    pub require_evidence_for_facts: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestionInventory {
    pub total_records: usize,
    pub readable_records: usize,
    pub unreadable_records: usize,
    pub records_with_embedding: usize,
    pub exact_duplicate_groups: usize,
    pub by_namespace: BTreeMap<String, usize>,
    pub by_ring: BTreeMap<RingScope, usize>,
    pub by_kind: BTreeMap<ArtifactKind, usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopologySummary {
    pub sources: Vec<ConnectedSourceInfo>,
    pub peers: Vec<ConnectedPeerInfo>,
    pub total_peers_by_ring: BTreeMap<RingScope, usize>,
    pub stale_sources_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditFinding {
    pub finding_id: String,
    pub kind: FindingKind,
    pub severity: Severity,
    pub subject: String,
    pub summary: String,
    pub record_ids: Vec<String>,
    pub evidence_refs: Vec<String>,
    pub confidence: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CorroborationEntry {
    pub subject_predicate: String,
    pub consensus_value: Option<String>,
    pub supporting_sources: usize,
    pub conflicting_values: Vec<String>,
    pub corroboration_ratio: f32,
    pub record_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditReport {
    pub report_version: String,
    pub mode: AuditMode,
    pub scope_label: String,
    pub generated_at_ms: u64,
    pub inventory: IngestionInventory,
    pub topology: TopologySummary,
    pub classified_buckets: BTreeMap<ArtifactKind, Vec<String>>,
    pub findings: Vec<AuditFinding>,
    pub corroboration_matrix: Vec<CorroborationEntry>,
    pub deterministic_fingerprint: String,
}

/// Deterministic organic classifier that separates ingested records into typed artifacts
/// using explicit metadata, namespace hints, and linguistic/structural markers.
pub fn classify_record_organically(record: &AuditMemoryRecord) -> ArtifactKind {
    if !record.readable {
        return ArtifactKind::Unreadable;
    }
    if let Some(kind) = record.explicit_kind {
        return kind;
    }

    // Check structured claims first
    if record
        .claims
        .iter()
        .any(|c| matches!(c.status, ClaimStatus::OpenTask | ClaimStatus::CompletedTask))
    {
        return ArtifactKind::Task;
    }
    if record
        .claims
        .iter()
        .any(|c| c.status == ClaimStatus::PolicyRule)
    {
        return ArtifactKind::Policy;
    }
    if record
        .claims
        .iter()
        .any(|c| c.status == ClaimStatus::Hypothesis)
    {
        return ArtifactKind::Hypothesis;
    }

    let ns = record.namespace.to_lowercase();
    let text = format!("{} {}", record.title, record.body).to_lowercase();

    if ns.contains("adr")
        || text.contains("adr-")
        || text.contains("decisión:")
        || text.contains("decision:")
    {
        ArtifactKind::Decision
    } else if ns.contains("policy")
        || ns.contains("seguridad")
        || text.contains("ley 1581")
        || text.contains("prohibido")
        || text.contains("must not")
    {
        ArtifactKind::Policy
    } else if ns.contains("plan")
        || ns.contains("roadmap")
        || text.contains("hoja de ruta")
        || text.contains("fase ")
        || text.contains("milestone")
    {
        ArtifactKind::Plan
    } else if ns.contains("task")
        || ns.contains("issue")
        || text.contains("- [ ]")
        || text.contains("- [x]")
        || text.contains("todo:")
        || text.contains("tarea")
    {
        ArtifactKind::Task
    } else if ns.contains("hypothesis")
        || text.contains("hipótesis")
        || text.contains("hipotesis")
        || text.contains("por validar")
    {
        ArtifactKind::Hypothesis
    } else if ns.contains("evidence")
        || ns.contains("audit")
        || text.contains("sha-256")
        || text.contains("exit code 0")
        || !record.evidence_refs.is_empty()
    {
        ArtifactKind::Evidence
    } else if ns.contains("mesh") || ns.contains("peer") || text.contains("did:xavier:") {
        ArtifactKind::Connection
    } else if !record.claims.is_empty() {
        ArtifactKind::Fact
    } else {
        ArtifactKind::Uncategorized
    }
}

/// Runs a complete Information Audit over ingested records, connected sources, and peer topology.
pub fn run_information_audit(
    config: &AuditConfig,
    records: &[AuditMemoryRecord],
    sources: &[ConnectedSourceInfo],
    peers: &[ConnectedPeerInfo],
) -> AuditReport {
    let mut by_namespace: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_ring: BTreeMap<RingScope, usize> = BTreeMap::new();
    let mut by_kind: BTreeMap<ArtifactKind, usize> = BTreeMap::new();
    let mut classified_buckets: BTreeMap<ArtifactKind, Vec<String>> = BTreeMap::new();
    let mut hash_counts: BTreeMap<String, usize> = BTreeMap::new();

    let mut readable_records = 0usize;
    let mut unreadable_records = 0usize;
    let mut records_with_embedding = 0usize;

    let mut findings: Vec<AuditFinding> = Vec::new();
    let mut finding_seq = 1usize;

    // Group structured claims by (subject, predicate) for contradiction & corroboration analysis
    let mut claim_groups: BTreeMap<(String, String), Vec<(&AuditMemoryRecord, &StructuredClaim)>> =
        BTreeMap::new();

    for rec in records {
        *by_namespace.entry(rec.namespace.clone()).or_insert(0) += 1;
        *by_ring.entry(rec.ring).or_insert(0) += 1;
        if rec.readable {
            readable_records += 1;
            *hash_counts.entry(rec.content_hash.clone()).or_insert(0) += 1;
        } else {
            unreadable_records += 1;
        }
        if rec.has_embedding {
            records_with_embedding += 1;
        }

        let kind = classify_record_organically(rec);
        *by_kind.entry(kind).or_insert(0) += 1;
        classified_buckets
            .entry(kind)
            .or_default()
            .push(rec.id.clone());

        // Check staleness for open tasks or plans
        if matches!(kind, ArtifactKind::Task | ArtifactKind::Plan) && rec.readable {
            let is_completed = rec
                .claims
                .iter()
                .any(|c| c.status == ClaimStatus::CompletedTask);
            if !is_completed
                && config.generated_at_ms.saturating_sub(rec.updated_at_ms)
                    > config.staleness_threshold_ms
            {
                findings.push(AuditFinding {
                    finding_id: format!("AUD-{:04}", finding_seq),
                    kind: FindingKind::TemporalStaleness,
                    severity: Severity::Medium,
                    subject: rec.title.clone(),
                    summary: format!(
                        "Registro '{}' ({:?}) supera umbral de frescura sin actualización.",
                        rec.id, kind
                    ),
                    record_ids: vec![rec.id.clone()],
                    evidence_refs: rec.evidence_refs.clone(),
                    confidence: 0.95,
                });
                finding_seq += 1;
            }
        }

        // Collect claims and check evidence discipline
        for claim in &rec.claims {
            claim_groups
                .entry((claim.subject.to_lowercase(), claim.predicate.to_lowercase()))
                .or_default()
                .push((rec, claim));

            if config.require_evidence_for_facts
                && matches!(
                    claim.status,
                    ClaimStatus::VerifiedFact | ClaimStatus::PolicyRule
                )
                && rec.evidence_refs.is_empty()
            {
                findings.push(AuditFinding {
                    finding_id: format!("AUD-{:04}", finding_seq),
                    kind: FindingKind::UnsupportedClaim,
                    severity: Severity::Medium,
                    subject: format!("{}::{}", claim.subject, claim.predicate),
                    summary: format!(
                        "Afirmación '{}'='{}' en '{}' carece de referencia a evidencia primaria.",
                        claim.predicate, claim.value, rec.id
                    ),
                    record_ids: vec![rec.id.clone()],
                    evidence_refs: vec![],
                    confidence: 0.92,
                });
                finding_seq += 1;
            }
        }
    }

    // Integrity gap for unreadable records (e.g. legacy undecryptable rows)
    if unreadable_records > 0 {
        let unreadable_ids: Vec<String> = classified_buckets
            .get(&ArtifactKind::Unreadable)
            .cloned()
            .unwrap_or_default();
        findings.push(AuditFinding {
            finding_id: format!("AUD-{:04}", finding_seq),
            kind: FindingKind::IntegrityGap,
            severity: Severity::High,
            subject: "store_integrity::unreadable_records".into(),
            summary: format!(
                "Existen {} memorias ilegibles o sin clave válida que deben aislarse en cuarentena.",
                unreadable_records
            ),
            record_ids: unreadable_ids,
            evidence_refs: vec![],
            confidence: 1.0,
        });
        finding_seq += 1;
    }

    // Contradiction detection & corroboration matrix
    let mut corroboration_matrix: Vec<CorroborationEntry> = Vec::new();
    for ((subj, pred), items) in claim_groups {
        let mut values_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut distinct_sources: BTreeSet<String> = BTreeSet::new();
        let mut all_ids: Vec<String> = Vec::new();
        let mut all_ev: Vec<String> = Vec::new();

        for (rec, claim) in &items {
            let norm_val = claim.value.trim().to_lowercase();
            values_map.entry(norm_val).or_default().push(rec.id.clone());
            distinct_sources.insert(rec.source_uri.clone());
            all_ids.push(rec.id.clone());
            all_ev.extend(rec.evidence_refs.iter().cloned());
        }

        let key = format!("{}::{}", subj, pred);
        if values_map.len() > 1 {
            let conflicting: Vec<String> = values_map.keys().cloned().collect();
            let max_support = values_map.values().map(|v| v.len()).max().unwrap_or(1);
            let ratio = max_support as f32 / items.len() as f32;

            findings.push(AuditFinding {
                finding_id: format!("AUD-{:04}", finding_seq),
                kind: FindingKind::DirectConflict,
                severity: Severity::Critical,
                subject: key.clone(),
                summary: format!(
                    "Contradicción directa en '{}': valores en conflicto {:?} a través de {} registros.",
                    key,
                    conflicting,
                    all_ids.len()
                ),
                record_ids: all_ids.clone(),
                evidence_refs: all_ev,
                confidence: 0.98,
            });
            finding_seq += 1;

            corroboration_matrix.push(CorroborationEntry {
                subject_predicate: key,
                consensus_value: None,
                supporting_sources: distinct_sources.len(),
                conflicting_values: conflicting,
                corroboration_ratio: ratio,
                record_ids: all_ids,
            });
        } else if let Some((only_val, _)) = values_map.into_iter().next() {
            corroboration_matrix.push(CorroborationEntry {
                subject_predicate: key,
                consensus_value: Some(only_val),
                supporting_sources: distinct_sources.len(),
                conflicting_values: vec![],
                corroboration_ratio: 1.0,
                record_ids: all_ids,
            });
        }
    }

    // Topology summary
    let mut total_peers_by_ring: BTreeMap<RingScope, usize> = BTreeMap::new();
    for p in peers {
        *total_peers_by_ring.entry(p.ring).or_insert(0) += 1;
    }
    let stale_sources_count = sources.iter().filter(|s| s.stale).count();

    let exact_duplicate_groups = hash_counts.values().filter(|&&c| c > 1).count();

    let inventory = IngestionInventory {
        total_records: records.len(),
        readable_records,
        unreadable_records,
        records_with_embedding,
        exact_duplicate_groups,
        by_namespace,
        by_ring,
        by_kind,
    };

    let topology = TopologySummary {
        sources: sources.to_vec(),
        peers: peers.to_vec(),
        total_peers_by_ring,
        stale_sources_count,
    };

    let mut report = AuditReport {
        report_version: "1.0.0".into(),
        mode: config.mode,
        scope_label: config.scope_label.clone(),
        generated_at_ms: config.generated_at_ms,
        inventory,
        topology,
        classified_buckets,
        findings,
        corroboration_matrix,
        deterministic_fingerprint: String::new(),
    };

    report.deterministic_fingerprint = compute_deterministic_fingerprint(&report);
    report
}

/// Pure deterministic FNV-1a 128-bit hex fingerprint over canonical JSON (no external crypto dep required
/// for unit tests; in production wrapped with BLAKE3 / SHA-256 from `mesh-crypto`).
fn compute_deterministic_fingerprint(report: &AuditReport) -> String {
    let serialized = serde_json::to_string(report).unwrap_or_default();
    let mut hash: u128 = 0x6c62272e07bb014262b821756295c58d;
    for byte in serialized.as_bytes() {
        hash ^= *byte as u128;
        hash = hash.wrapping_mul(0x0000000001000000000000000000013b);
    }
    format!("fnv1a128:{:032x}", hash)
}

/// Renders an executive Markdown report ready for enterprise audits or data research dossiers.
pub fn render_markdown_report(report: &AuditReport) -> String {
    let mut md = String::new();
    md.push_str(&format!(
        "# Informe de Auditoría de la Información — {}\n\n",
        report.scope_label
    ));
    md.push_str(&format!("- **Modo:** `{:?}`\n", report.mode));
    md.push_str(&format!(
        "- **Timestamp (ms):** `{}`\n",
        report.generated_at_ms
    ));
    md.push_str(&format!(
        "- **Huella determinista:** `{}`\n\n",
        report.deterministic_fingerprint
    ));

    md.push_str("## 1. Inventario de Ingesta y Salud\n\n");
    md.push_str(&format!(
        "- Total registros auditados: **{}**\n",
        report.inventory.total_records
    ));
    md.push_str(&format!(
        "- Legibles: **{}** | Ilegibles/Cuarentena: **{}**\n",
        report.inventory.readable_records, report.inventory.unreadable_records
    ));
    md.push_str(&format!(
        "- Con embedding vectorial: **{}** | Grupos duplicados exactos: **{}**\n\n",
        report.inventory.records_with_embedding, report.inventory.exact_duplicate_groups
    ));

    md.push_str("### Clasificación Orgánica\n");
    for (kind, count) in &report.inventory.by_kind {
        md.push_str(&format!("- `{:?}`: {}\n", kind, count));
    }

    md.push_str("\n## 2. Topología de Fuentes y Nodos Conectados\n\n");
    md.push_str(&format!(
        "- Fuentes conectadas: **{}** (desactualizadas: **{}**)\n",
        report.topology.sources.len(),
        report.topology.stale_sources_count
    ));
    md.push_str(&format!(
        "- Nodos Xavier conectados: **{}**\n\n",
        report.topology.peers.len()
    ));

    md.push_str("## 3. Hallazgos, Contradicciones y Riesgos\n\n");
    if report.findings.is_empty() {
        md.push_str("Sin hallazgos críticos ni contradicciones activas.\n");
    } else {
        for f in &report.findings {
            md.push_str(&format!(
                "- **[{} | {:?} | {:?}]** `{}` — {} (confianza: {:.2}, registros: {:?})\n",
                f.finding_id, f.severity, f.kind, f.subject, f.summary, f.confidence, f.record_ids
            ));
        }
    }

    md.push_str("\n## 4. Matriz de Corroboración (Investigación con Datos)\n\n");
    for c in &report.corroboration_matrix {
        md.push_str(&format!(
            "- `{}`: consenso=`{:?}`, fuentes={}, ratio={:.2}, conflictos={:?}\n",
            c.subject_predicate,
            c.consensus_value,
            c.supporting_sources,
            c.corroboration_ratio,
            c.conflicting_values
        ));
    }
    md
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_config() -> AuditConfig {
        AuditConfig {
            mode: AuditMode::EnterpriseInternal,
            scope_label: "SWAL-Tripro-Audit".into(),
            generated_at_ms: 1_800_000_000_000,
            staleness_threshold_ms: 7 * 86_400_000,
            require_evidence_for_facts: true,
        }
    }

    #[test]
    fn detects_contradictions_staleness_unreadable_and_corroboration() {
        let records = vec![
            AuditMemoryRecord {
                id: "mem_plan_a".into(),
                namespace: "projects/xavier/plans".into(),
                ring: RingScope::Organization,
                source_uri: "docs/PLAN_A.md".into(),
                created_at_ms: 1_799_000_000_000,
                updated_at_ms: 1_799_900_000_000,
                readable: true,
                has_embedding: true,
                content_hash: "h1".into(),
                title: "Plan A".into(),
                body: "Hoja de ruta Fase 1".into(),
                explicit_kind: None,
                claims: vec![StructuredClaim {
                    subject: "xavier_release".into(),
                    predicate: "target_version".into(),
                    value: "v0.3.0".into(),
                    status: ClaimStatus::VerifiedFact,
                }],
                evidence_refs: vec!["git:86a52144".into()],
            },
            AuditMemoryRecord {
                id: "mem_plan_b".into(),
                namespace: "projects/xavier/plans".into(),
                ring: RingScope::Organization,
                source_uri: "docs/PLAN_B.md".into(),
                created_at_ms: 1_799_000_000_000,
                updated_at_ms: 1_799_950_000_000,
                readable: true,
                has_embedding: true,
                content_hash: "h2".into(),
                title: "Plan B".into(),
                body: "Hoja de ruta alterna".into(),
                explicit_kind: None,
                claims: vec![StructuredClaim {
                    subject: "xavier_release".into(),
                    predicate: "target_version".into(),
                    value: "v2.0.0".into(),
                    status: ClaimStatus::VerifiedFact,
                }],
                evidence_refs: vec![], // Missing evidence -> UnsupportedClaim
            },
            AuditMemoryRecord {
                id: "mem_stale_task".into(),
                namespace: "projects/tripro/tasks".into(),
                ring: RingScope::Organization,
                source_uri: "space:tripro".into(),
                created_at_ms: 1_790_000_000_000,
                updated_at_ms: 1_790_000_000_000,
                readable: true,
                has_embedding: true,
                content_hash: "h3".into(),
                title: "Tarea vieja".into(),
                body: "- [ ] Migrar certificado".into(),
                explicit_kind: None,
                claims: vec![],
                evidence_refs: vec![],
            },
            AuditMemoryRecord {
                id: "mem_legacy_corrupt".into(),
                namespace: "legacy".into(),
                ring: RingScope::Personal,
                source_uri: "sqlite:apps/xavier/data".into(),
                created_at_ms: 1_780_000_000_000,
                updated_at_ms: 1_780_000_000_000,
                readable: false,
                has_embedding: false,
                content_hash: "h4".into(),
                title: "".into(),
                body: "".into(),
                explicit_kind: None,
                claims: vec![],
                evidence_refs: vec![],
            },
        ];

        let sources = vec![ConnectedSourceInfo {
            source_id: "cg_xavier".into(),
            kind: "code_graph".into(),
            location: "apps/xavier/.xavier/code_graph.db".into(),
            item_count: 106_360,
            stale: false,
        }];
        let peers = vec![ConnectedPeerInfo {
            node_id: "did:xavier:leo_tripro_cl".into(),
            label: "Leonardo (Tripro Chile)".into(),
            ring: RingScope::Organization,
            transport: "iroh_quic".into(),
            online: true,
            last_sync_ms: Some(1_799_990_000_000),
            last_bilateral_receipt: Some("rcpt_991".into()),
        }];

        let report_1 = run_information_audit(&base_config(), &records, &sources, &peers);
        let report_2 = run_information_audit(&base_config(), &records, &sources, &peers);

        assert_eq!(
            report_1.deterministic_fingerprint,
            report_2.deterministic_fingerprint
        );
        assert_eq!(report_1.inventory.unreadable_records, 1);
        assert!(report_1
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::DirectConflict));
        assert!(report_1
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::UnsupportedClaim));
        assert!(report_1
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::TemporalStaleness));
        assert!(report_1
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::IntegrityGap));

        let md = render_markdown_report(&report_1);
        assert!(md.contains("Contradicción directa"));
        assert!(md.contains("Informe de Auditoría de la Información"));
    }
}
