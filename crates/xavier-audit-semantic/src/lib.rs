//! `xavier-audit-semantic` — Live Semantic Audit & Controlled DB Remediation (v1.1.0 / Fase 6).
//!
//! Pure sans-IO Rust (compiles natively on PC/Android/iOS and to `wasm32-unknown-unknown`).
//! Bridges decrypted in-RAM memory payloads into `xavier-audit` for real organic classification,
//! claim extraction, contradiction detection, System 1 triage, and dry-run DB remediation plans.

use serde::{Deserialize, Serialize};
use xavier_audit::{
    run_information_audit, AuditConfig, AuditMemoryRecord, AuditReport, ClaimStatus,
    ConnectedPeerInfo, RingScope, StructuredClaim,
};
#[cfg(test)]
use xavier_audit::AuditMode;
use xavier_audit_bridge::{build_combined_audit_report, StoreHealthMetrics};
use xavier_decision_engine::{
    triage_audit_findings_batch, DeterministicLocalDecisionDriver, TriagedDecision,
};
use xavier_v1_contracts::DecisionPort;

/// Decrypted in-RAM memory row (never persisted in plaintext by this crate).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecryptedMemoryInput {
    pub id: String,
    pub namespace: String,
    pub ring: RingScope,
    pub source_uri: String,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub has_embedding: bool,
    pub content_hash: String,
    pub title: String,
    pub plaintext: Option<String>,
    pub quarantined: bool,
    pub evidence_refs: Vec<String>,
}

/// Deterministic structured claim extractor over Markdown, ADR, task, and key=value lines.
///
/// Recognizes:
/// - `key: value` / `subject::predicate = value` factual declarations
/// - Markdown checklists `- [ ] ...` (`OpenTask`) and `- [x] ...` (`CompletedTask`)
/// - Explicit version / policy / hypothesis markers
pub fn extract_structured_claims(title: &str, body: &str) -> Vec<StructuredClaim> {
    let mut claims = Vec::new();
    let default_subject = normalize_subject(title);

    for raw_line in body.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }

        // 1. Markdown tasks
        if let Some(rest) = line.strip_prefix("- [ ] ") {
            let task_text = rest.trim();
            if !task_text.is_empty() {
                claims.push(StructuredClaim {
                    subject: default_subject.clone(),
                    predicate: "open_task".into(),
                    value: task_text.to_string(),
                    status: ClaimStatus::OpenTask,
                });
            }
            continue;
        }
        if let Some(rest) = line
            .strip_prefix("- [x] ")
            .or_else(|| line.strip_prefix("- [X] "))
        {
            let task_text = rest.trim();
            if !task_text.is_empty() {
                claims.push(StructuredClaim {
                    subject: default_subject.clone(),
                    predicate: "completed_task".into(),
                    value: task_text.to_string(),
                    status: ClaimStatus::CompletedTask,
                });
            }
            continue;
        }

        // 2. Explicit `subject::predicate = value` triplets (highest precision for research/audits)
        if let Some((lhs, rhs)) = line.split_once('=') {
            if let Some((subj, pred)) = lhs.split_once("::") {
                let s = subj.trim();
                let p = pred.trim();
                let v = rhs.trim();
                if !s.is_empty() && !p.is_empty() && !v.is_empty() {
                    let status = if p.to_lowercase().contains("policy")
                        || p.to_lowercase().contains("allow_")
                    {
                        ClaimStatus::PolicyRule
                    } else if p.to_lowercase().contains("hypothesis") {
                        ClaimStatus::Hypothesis
                    } else {
                        ClaimStatus::VerifiedFact
                    };
                    claims.push(StructuredClaim {
                        subject: s.to_string(),
                        predicate: p.to_string(),
                        value: v.to_string(),
                        status,
                    });
                    continue;
                }
            }
        }

        // 3. Canonical metadata lines (`target_version: v1.0.0`, `estado: aprobado`, etc.)
        let lower = line.to_lowercase();
        for (prefix, pred, status) in [
            (
                "target_version:",
                "target_version",
                ClaimStatus::VerifiedFact,
            ),
            ("version:", "target_version", ClaimStatus::VerifiedFact),
            ("versión:", "target_version", ClaimStatus::VerifiedFact),
            ("policy:", "policy_rule", ClaimStatus::PolicyRule),
            ("política:", "policy_rule", ClaimStatus::PolicyRule),
            ("hipótesis:", "hypothesis", ClaimStatus::Hypothesis),
            ("hipotesis:", "hypothesis", ClaimStatus::Hypothesis),
        ] {
            if lower.starts_with(prefix) {
                let val = line[prefix.len()..].trim();
                if !val.is_empty() {
                    claims.push(StructuredClaim {
                        subject: default_subject.clone(),
                        predicate: pred.into(),
                        value: val.to_string(),
                        status,
                    });
                }
                break;
            }
        }
    }

    claims
}

fn normalize_subject(title: &str) -> String {
    let cleaned: String = title
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "general".into()
    } else {
        trimmed.to_string()
    }
}

/// Converts decrypted in-RAM inputs into normalized `AuditMemoryRecord`s while isolating
/// quarantined/undecryptable rows cleanly as `readable: false`.
pub fn normalize_for_semantic_audit(inputs: &[DecryptedMemoryInput]) -> Vec<AuditMemoryRecord> {
    inputs
        .iter()
        .map(|item| {
            let is_readable = !item.quarantined && item.plaintext.is_some();
            let body = if is_readable {
                item.plaintext.clone().unwrap_or_default()
            } else {
                String::new()
            };
            let claims = if is_readable {
                extract_structured_claims(&item.title, &body)
            } else {
                Vec::new()
            };
            AuditMemoryRecord {
                id: item.id.clone(),
                namespace: item.namespace.clone(),
                ring: item.ring,
                source_uri: item.source_uri.clone(),
                created_at_ms: item.created_at_ms,
                updated_at_ms: item.updated_at_ms,
                readable: is_readable,
                has_embedding: item.has_embedding,
                content_hash: item.content_hash.clone(),
                title: item.title.clone(),
                body,
                explicit_kind: None,
                claims,
                evidence_refs: item.evidence_refs.clone(),
            }
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticAuditExecution {
    pub report: AuditReport,
    pub triaged_findings: Vec<TriagedDecision>,
    pub remediation_plan: RemediationPlan,
}

/// Runs a full live semantic + structural audit over decrypted RAM records and SQLite metrics,
/// triages all findings via `DecisionPort`, and attaches a controlled remediation plan.
pub fn run_live_semantic_audit(
    config: &AuditConfig,
    metrics: &StoreHealthMetrics,
    inputs: &[DecryptedMemoryInput],
    peers: &[ConnectedPeerInfo],
    driver: Option<&dyn DecisionPort>,
    calibration_healthy: bool,
) -> SemanticAuditExecution {
    let records = normalize_for_semantic_audit(inputs);
    let report = if metrics.memory_records > 0
        || metrics.code_graph_symbols > 0
        || !metrics.orphan_empty_dbs.is_empty()
    {
        build_combined_audit_report(config, metrics, &records, peers)
    } else {
        run_information_audit(config, &records, &[], peers)
    };

    let fallback = DeterministicLocalDecisionDriver;
    let active_driver: &dyn DecisionPort = driver.unwrap_or(&fallback);
    let ctx = serde_json::to_vec(&report.inventory).unwrap_or_else(|_| b"semantic_audit".to_vec());
    let triaged_findings =
        triage_audit_findings_batch(active_driver, &ctx, &report.findings, calibration_healthy)
            .unwrap_or_default();

    let remediation_plan = build_remediation_plan(metrics);

    SemanticAuditExecution {
        report,
        triaged_findings,
        remediation_plan,
    }
}

// ---------------------------------------------------------------------------
// Controlled DB Remediation Planner (Dry-Run First, Zero Silent Mutation)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemediationPriority {
    P0Immediate,
    P1High,
    P2Medium,
    P3Hygiene,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemediationAction {
    pub action_id: String,
    pub priority: RemediationPriority,
    pub target_store: String,
    pub affected_rows: u64,
    pub safe_dry_run_first: bool,
    pub requires_backup: bool,
    pub summary: String,
    pub recommended_command: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemediationPlan {
    pub total_actions: usize,
    pub requires_pre_backup: bool,
    pub actions: Vec<RemediationAction>,
}

/// Builds a deterministic, backup-gated remediation plan for the 5 real DB gaps found in v0.2.32+.
pub fn build_remediation_plan(metrics: &StoreHealthMetrics) -> RemediationPlan {
    let mut actions = Vec::new();

    let missing_fts = metrics.missing_fts_count();
    if missing_fts > 0 {
        actions.push(RemediationAction {
            action_id: "REM-001".into(),
            priority: RemediationPriority::P0Immediate,
            target_store: "apps/xavier/data/vec-store.sqlite3".into(),
            affected_rows: missing_fts,
            safe_dry_run_first: true,
            requires_backup: true,
            summary: format!(
                "Re-sincronizar {} registros faltantes en memory_fts desde memory_records.",
                missing_fts
            ),
            recommended_command: "xavier memory reindex-fts --dry-run".into(),
        });
    }

    let missing_emb = metrics.missing_embeddings_estimate();
    if missing_emb > 0 {
        actions.push(RemediationAction {
            action_id: "REM-002".into(),
            priority: RemediationPriority::P1High,
            target_store: "apps/xavier/data/vec-store.sqlite3".into(),
            affected_rows: missing_emb,
            safe_dry_run_first: true,
            requires_backup: true,
            summary: format!(
                "Ejecutar backfill resumible de embeddings (lotes de 256) para {} memorias sin vector (cobertura actual {:.1}%).",
                missing_emb,
                metrics.embedding_coverage_pct()
            ),
            recommended_command: "xavier memory backfill-embeddings --batch-size 256 --dry-run".into(),
        });
    }

    if metrics.entities > 100 && metrics.memory_entities * 100 < metrics.entities {
        actions.push(RemediationAction {
            action_id: "REM-003".into(),
            priority: RemediationPriority::P2Medium,
            target_store: "apps/xavier/data/vec-store.sqlite3".into(),
            affected_rows: metrics.entities.saturating_sub(metrics.memory_entities),
            safe_dry_run_first: true,
            requires_backup: true,
            summary: format!(
                "Reconstruir vínculos memory_entities y relations ({} entities frente a {} enlaces actuales).",
                metrics.entities, metrics.memory_entities
            ),
            recommended_command: "xavier graph rebuild-entity-links --dry-run".into(),
        });
    }

    if metrics.code_graph_symbols > 0 && metrics.code_graph_memory_symbol_links == 0 {
        actions.push(RemediationAction {
            action_id: "REM-004".into(),
            priority: RemediationPriority::P2Medium,
            target_store: "apps/xavier/.xavier/code_graph.db".into(),
            affected_rows: metrics.code_graph_symbols,
            safe_dry_run_first: true,
            requires_backup: false,
            summary: format!(
                "Poblar memory_symbol_links cruzando memorias legibles con los {} símbolos indexados del CodeGraph.",
                metrics.code_graph_symbols
            ),
            recommended_command: "xavier code-graph link-memories --dry-run".into(),
        });
    }

    if !metrics.orphan_empty_dbs.is_empty() {
        actions.push(RemediationAction {
            action_id: "REM-005".into(),
            priority: RemediationPriority::P3Hygiene,
            target_store: "apps/xavier/data/".into(),
            affected_rows: metrics.orphan_empty_dbs.len() as u64,
            safe_dry_run_first: true,
            requires_backup: false,
            summary: format!(
                "Archivar bases vacías/legado fuera de data/: {:?}.",
                metrics.orphan_empty_dbs
            ),
            recommended_command: "move empty legacy dbs to archivo/root-triage-2026-12/".into(),
        });
    }

    let requires_pre_backup = actions.iter().any(|a| a.requires_backup);
    RemediationPlan {
        total_actions: actions.len(),
        requires_pre_backup,
        actions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xavier_audit::{ArtifactKind, FindingKind};

    #[test]
    fn extracts_claims_detects_live_contradiction_and_builds_5_step_remediation_plan() {
        let inputs = vec![
            DecryptedMemoryInput {
                id: "mem_1".into(),
                namespace: "projects/xavier/plans".into(),
                ring: RingScope::Organization,
                source_uri: "docs/PLAN_1.md".into(),
                created_at_ms: 1_799_000_000_000,
                updated_at_ms: 1_799_900_000_000,
                has_embedding: true,
                content_hash: "h1".into(),
                title: "Release Xavier".into(),
                plaintext: Some(
                    "xavier_release::target_version = v1.0.0\n- [x] Cerrar Fase 5\n".into(),
                ),
                quarantined: false,
                evidence_refs: vec!["git:47700a11b".into()],
            },
            DecryptedMemoryInput {
                id: "mem_2".into(),
                namespace: "projects/xavier/plans".into(),
                ring: RingScope::Organization,
                source_uri: "docs/OLD_NOTE.md".into(),
                created_at_ms: 1_799_000_000_000,
                updated_at_ms: 1_799_910_000_000,
                has_embedding: true,
                content_hash: "h2".into(),
                title: "Release Xavier".into(),
                plaintext: Some("xavier_release::target_version = v0.2.31\n".into()),
                quarantined: false,
                evidence_refs: vec![],
            },
            DecryptedMemoryInput {
                id: "mem_quarantined_1".into(),
                namespace: "legacy".into(),
                ring: RingScope::Personal,
                source_uri: "sqlite:vec-store".into(),
                created_at_ms: 1_780_000_000_000,
                updated_at_ms: 1_780_000_000_000,
                has_embedding: false,
                content_hash: "h3".into(),
                title: "".into(),
                plaintext: None,
                quarantined: true,
                evidence_refs: vec![],
            },
        ];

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

        let exec = run_live_semantic_audit(
            &AuditConfig {
                mode: AuditMode::EnterpriseInternal,
                scope_label: "SWAL-v1.1-Semantic-Test".into(),
                generated_at_ms: 1_800_000_000_000,
                staleness_threshold_ms: 7 * 86_400_000,
                require_evidence_for_facts: true,
            },
            &metrics,
            &inputs,
            &[],
            None,
            true,
        );

        assert_eq!(exec.report.inventory.total_records, 3);
        assert_eq!(exec.report.inventory.readable_records, 2);
        assert_eq!(exec.report.inventory.unreadable_records, 1);
        assert_eq!(
            exec.report.inventory.by_kind.get(&ArtifactKind::Unreadable),
            Some(&1)
        );
        assert!(exec
            .report
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::DirectConflict));
        assert!(exec
            .report
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::UnsupportedClaim));
        assert_eq!(exec.remediation_plan.total_actions, 5);
        assert!(exec.remediation_plan.requires_pre_backup);
    }
}
