//! `xavier-audit-bridge` — Live Read-Only Data Bridge & MCP Audit Contracts (SPEC-003).
//!
//! Translates Xavier's real SQLite metrics (`vec-store.sqlite3`, `pageindex.sqlite3`,
//! `.xavier/code_graph.db`, orphan stores) into `xavier-audit` findings and defines the
//! 4 read-only MCP tool schemas wired into `apps/xavier/src/server/mcp/tools_audit.rs`.

use serde::{Deserialize, Serialize};
use xavier_audit::{
    run_information_audit, AuditConfig, AuditFinding, AuditMemoryRecord, AuditMode, AuditReport,
    ConnectedPeerInfo, ConnectedSourceInfo, FindingKind, Severity,
};

/// Real health snapshot measured from Xavier's local stores (v0.2.32+ schema).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreHealthMetrics {
    pub memory_records: u64,
    pub memory_fts: u64,
    pub memory_embeddings_768: u64,
    pub memory_embeddings_legacy: u64,
    pub entities: u64,
    pub memory_entities: u64,
    pub relations: u64,
    pub memory_chain: u64,
    pub timeline_events: u64,
    pub pageindex_documents: u64,
    pub pageindex_nodes: u64,
    pub code_graph_symbols: u64,
    pub code_graph_edges: u64,
    pub code_graph_files: u64,
    pub code_graph_memory_symbol_links: u64,
    pub unreadable_quarantined: u64,
    pub orphan_empty_dbs: Vec<String>,
}

impl StoreHealthMetrics {
    pub fn missing_fts_count(&self) -> u64 {
        self.memory_records.saturating_sub(self.memory_fts)
    }

    pub fn missing_embeddings_estimate(&self) -> u64 {
        let embedded = self
            .memory_embeddings_768
            .saturating_add(self.memory_embeddings_legacy);
        self.memory_records.saturating_sub(embedded)
    }

    pub fn embedding_coverage_pct(&self) -> f32 {
        if self.memory_records == 0 {
            return 100.0;
        }
        let embedded = self
            .memory_embeddings_768
            .saturating_add(self.memory_embeddings_legacy)
            .min(self.memory_records);
        (embedded as f32 / self.memory_records as f32) * 100.0
    }

    /// Converts quantitative database anomalies into auditable `xavier-audit` findings.
    pub fn evaluate_structural_findings(&self) -> Vec<AuditFinding> {
        let mut out = Vec::new();
        let mut idx = 1usize;

        let missing_emb = self.missing_embeddings_estimate();
        if missing_emb > 0 {
            let cov = self.embedding_coverage_pct();
            let sev = if cov < 80.0 {
                Severity::High
            } else {
                Severity::Medium
            };
            out.push(AuditFinding {
                finding_id: format!("DB-AUD-{:03}", idx),
                kind: FindingKind::IntegrityGap,
                severity: sev,
                subject: "vec_store::embedding_coverage".into(),
                summary: format!(
                    "{} de {} memorias carecen de embedding vectorial (cobertura {:.1}%).",
                    missing_emb, self.memory_records, cov
                ),
                record_ids: vec!["vec-store.sqlite3".into()],
                evidence_refs: vec![
                    "table:memory_records".into(),
                    "table:memory_embeddings_768".into(),
                ],
                confidence: 1.0,
            });
            idx += 1;
        }

        let missing_fts = self.missing_fts_count();
        if missing_fts > 0 {
            out.push(AuditFinding {
                finding_id: format!("DB-AUD-{:03}", idx),
                kind: FindingKind::IntegrityGap,
                severity: Severity::Medium,
                subject: "vec_store::fts5_sync".into(),
                summary: format!(
                    "{} memorias en memory_records no figuran en memory_fts.",
                    missing_fts
                ),
                record_ids: vec!["vec-store.sqlite3".into()],
                evidence_refs: vec!["table:memory_fts".into()],
                confidence: 1.0,
            });
            idx += 1;
        }

        if self.entities > 100 && self.memory_entities * 100 < self.entities {
            out.push(AuditFinding {
                finding_id: format!("DB-AUD-{:03}", idx),
                kind: FindingKind::IntegrityGap,
                severity: Severity::Medium,
                subject: "vec_store::entity_graph_disconnect".into(),
                summary: format!(
                    "Grafo de entidades casi desconectado: {} entities frente a {} memory_entities y {} relations.",
                    self.entities, self.memory_entities, self.relations
                ),
                record_ids: vec!["vec-store.sqlite3".into()],
                evidence_refs: vec!["table:entities".into(), "table:memory_entities".into()],
                confidence: 1.0,
            });
            idx += 1;
        }

        if self.code_graph_symbols > 0 && self.code_graph_memory_symbol_links == 0 {
            out.push(AuditFinding {
                finding_id: format!("DB-AUD-{:03}", idx),
                kind: FindingKind::IntegrityGap,
                severity: Severity::Low,
                subject: "code_graph::memory_symbol_links".into(),
                summary: format!(
                    "CodeGraph indexa {} símbolos en {} archivos, pero memory_symbol_links tiene 0 enlaces con memoria.",
                    self.code_graph_symbols, self.code_graph_files
                ),
                record_ids: vec![".xavier/code_graph.db".into()],
                evidence_refs: vec!["table:memory_symbol_links".into()],
                confidence: 1.0,
            });
            idx += 1;
        }

        if !self.orphan_empty_dbs.is_empty() {
            out.push(AuditFinding {
                finding_id: format!("DB-AUD-{:03}", idx),
                kind: FindingKind::IntegrityGap,
                severity: Severity::Low,
                subject: "data_dir::orphan_empty_stores".into(),
                summary: format!(
                    "Bases vacías/legado detectadas en data_dir: {:?}.",
                    self.orphan_empty_dbs
                ),
                record_ids: self.orphan_empty_dbs.clone(),
                evidence_refs: vec![],
                confidence: 1.0,
            });
        }

        out
    }

    pub fn to_connected_sources(&self) -> Vec<ConnectedSourceInfo> {
        vec![
            ConnectedSourceInfo {
                source_id: "vec_store_primary".into(),
                kind: "sqlite_store".into(),
                location: "apps/xavier/data/vec-store.sqlite3".into(),
                item_count: self.memory_records,
                stale: false,
            },
            ConnectedSourceInfo {
                source_id: "pageindex_store".into(),
                kind: "pageindex".into(),
                location: "apps/xavier/data/pageindex.sqlite3".into(),
                item_count: self.pageindex_documents,
                stale: false,
            },
            ConnectedSourceInfo {
                source_id: "code_graph_canonical".into(),
                kind: "code_graph".into(),
                location: "apps/xavier/.xavier/code_graph.db".into(),
                item_count: self.code_graph_symbols,
                stale: self.code_graph_symbols == 0,
            },
        ]
    }
}

/// Combines structural SQLite store diagnostics with organic record/space audit into one report.
pub fn build_combined_audit_report(
    config: &AuditConfig,
    metrics: &StoreHealthMetrics,
    records: &[AuditMemoryRecord],
    peers: &[ConnectedPeerInfo],
) -> AuditReport {
    let sources = metrics.to_connected_sources();
    let mut report = run_information_audit(config, records, &sources, peers);
    let mut structural = metrics.evaluate_structural_findings();
    report.findings.append(&mut structural);
    report
}

// ---------------------------------------------------------------------------
// MCP Read-Only Tool Contracts (wired in apps/xavier/src/server/mcp/tools_audit.rs)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAuditToolDescriptor {
    pub name: String,
    pub description: String,
    pub read_only: bool,
    pub required_params: Vec<String>,
}

/// Canonical list of the 4 read-only MCP tools defined in SPEC-003 §4.
pub fn mcp_audit_tool_descriptors() -> Vec<McpAuditToolDescriptor> {
    vec![
        McpAuditToolDescriptor {
            name: "audit_information_synthesis".into(),
            description: "Genera el informe determinista de síntesis orgánica, inventario de salud y hallazgos de Xavier.".into(),
            read_only: true,
            required_params: vec!["scope".into(), "mode".into()],
        },
        McpAuditToolDescriptor {
            name: "audit_list_contradictions".into(),
            description: "Lista contradicciones directas, staleness temporal y afirmaciones sin evidencia primaria.".into(),
            read_only: true,
            required_params: vec!["severity".into()],
        },
        McpAuditToolDescriptor {
            name: "audit_topology_map".into(),
            description: "Devuelve el mapa de fuentes conectadas, índices locales y nodos Xavier externos por Anillo.".into(),
            read_only: true,
            required_params: vec![],
        },
        McpAuditToolDescriptor {
            name: "audit_research_evidence_chain".into(),
            description: "Construye la matriz de corroboración multi-fuente y cadena Claim -> Evidence para investigación con datos.".into(),
            read_only: true,
            required_params: vec!["subject".into()],
        },
    ]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAuditRequest {
    pub tool: String,
    pub scope: Option<String>,
    pub mode: Option<AuditMode>,
    pub severity_filter: Option<Severity>,
    pub subject_filter: Option<String>,
}

/// Dispatches any of the 4 MCP audit tools over an already computed `AuditReport`.
pub fn dispatch_mcp_audit_query(
    req: &McpAuditRequest,
    report: &AuditReport,
) -> Result<serde_json::Value, String> {
    match req.tool.as_str() {
        "audit_information_synthesis" => serde_json::to_value(report).map_err(|e| e.to_string()),
        "audit_list_contradictions" => {
            let filtered: Vec<&AuditFinding> = report
                .findings
                .iter()
                .filter(|f| match req.severity_filter {
                    None => true,
                    Some(max_sev) => f.severity <= max_sev,
                })
                .collect();
            serde_json::to_value(filtered).map_err(|e| e.to_string())
        }
        "audit_topology_map" => serde_json::to_value(&report.topology).map_err(|e| e.to_string()),
        "audit_research_evidence_chain" => {
            let subj = req.subject_filter.as_deref().unwrap_or("").to_lowercase();
            let filtered: Vec<_> = report
                .corroboration_matrix
                .iter()
                .filter(|c| subj.is_empty() || c.subject_predicate.to_lowercase().contains(&subj))
                .collect();
            serde_json::to_value(filtered).map_err(|e| e.to_string())
        }
        other => Err(format!("Unknown MCP audit tool: {}", other)),
    }
}

#[cfg(feature = "sqlite")]
pub mod sqlite_reader {
    use super::{build_combined_audit_report, StoreHealthMetrics};
    use rusqlite::{Connection, OpenFlags};
    use std::path::{Path, PathBuf};
    use xavier_audit::{AuditConfig, AuditMode, AuditReport};

    fn count_table(conn: &Connection, table: &str) -> u64 {
        let sql = format!("SELECT COUNT(*) FROM \"{}\"", table);
        conn.query_row(&sql, [], |row| row.get::<_, i64>(0))
            .map(|v| v.max(0) as u64)
            .unwrap_or(0)
    }

    /// Resolves `code_graph.db` following FASE5_WIRING_MAP §4.2 precedence:
    /// 1. Explicit CLI/MCP override
    /// 2. `XAVIER_CODE_GRAPH_DB_PATH` environment variable
    /// 3. `<workspace>/.xavier/code_graph.db` (canonical live graph)
    /// 4. `<data_dir>/code_graph.db` (fallback)
    pub fn resolve_code_graph_path(
        explicit: Option<&Path>,
        workspace_dir: Option<&Path>,
        data_dir: &Path,
    ) -> Option<PathBuf> {
        if let Some(p) = explicit {
            if p.exists() {
                return Some(p.to_path_buf());
            }
        }
        if let Ok(env_path) = std::env::var("XAVIER_CODE_GRAPH_DB_PATH") {
            let trimmed = env_path.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                if p.exists() {
                    return Some(p);
                }
            }
        }
        if let Some(ws) = workspace_dir {
            let ws_cg = ws.join(".xavier").join("code_graph.db");
            if ws_cg.exists() {
                return Some(ws_cg);
            }
        }
        let data_cg = data_dir.join("code_graph.db");
        if data_cg.exists() {
            return Some(data_cg);
        }
        None
    }

    /// Reads real baseline health metrics from Xavier's SQLite stores strictly in READ-ONLY mode.
    pub fn read_store_health_readonly(
        data_dir: &Path,
        code_graph_path: Option<&Path>,
    ) -> Result<StoreHealthMetrics, String> {
        let mut m = StoreHealthMetrics {
            memory_records: 0,
            memory_fts: 0,
            memory_embeddings_768: 0,
            memory_embeddings_legacy: 0,
            entities: 0,
            memory_entities: 0,
            relations: 0,
            memory_chain: 0,
            timeline_events: 0,
            pageindex_documents: 0,
            pageindex_nodes: 0,
            code_graph_symbols: 0,
            code_graph_edges: 0,
            code_graph_files: 0,
            code_graph_memory_symbol_links: 0,
            unreadable_quarantined: 0,
            orphan_empty_dbs: Vec::new(),
        };

        let vec_path = data_dir.join("vec-store.sqlite3");
        if vec_path.exists() {
            let conn = Connection::open_with_flags(&vec_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(|e| format!("Failed to open vec-store.sqlite3 read-only: {}", e))?;
            m.memory_records = count_table(&conn, "memory_records");
            m.memory_fts = count_table(&conn, "memory_fts");
            m.memory_embeddings_768 = count_table(&conn, "memory_embeddings_768");
            m.memory_embeddings_legacy = count_table(&conn, "memory_embeddings");
            m.entities = count_table(&conn, "entities");
            m.memory_entities = count_table(&conn, "memory_entities");
            m.relations = count_table(&conn, "relations");
            m.memory_chain = count_table(&conn, "memory_chain");
            m.timeline_events = count_table(&conn, "timeline_events");
        }

        let pi_path = data_dir.join("pageindex.sqlite3");
        if pi_path.exists() {
            let conn = Connection::open_with_flags(&pi_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(|e| format!("Failed to open pageindex.sqlite3 read-only: {}", e))?;
            m.pageindex_documents = count_table(&conn, "pi_documents");
            m.pageindex_nodes = count_table(&conn, "pi_nodes");
        }

        for candidate in ["code_graph.db", "memory-store.sqlite3"] {
            let p = data_dir.join(candidate);
            if p.exists() {
                if let Ok(conn) = Connection::open_with_flags(&p, OpenFlags::SQLITE_OPEN_READ_ONLY)
                {
                    let rows = count_table(&conn, "memory_records") + count_table(&conn, "symbols");
                    if rows == 0 {
                        m.orphan_empty_dbs.push(candidate.to_string());
                    }
                }
            }
        }

        if let Some(cg_path) = code_graph_path {
            if cg_path.exists() {
                let conn = Connection::open_with_flags(cg_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .map_err(|e| format!("Failed to open code_graph.db read-only: {}", e))?;
                m.code_graph_symbols = count_table(&conn, "symbols");
                m.code_graph_edges = count_table(&conn, "edges");
                m.code_graph_files = count_table(&conn, "file_metadata");
                m.code_graph_memory_symbol_links = count_table(&conn, "memory_symbol_links");
            }
        }

        Ok(m)
    }

    /// Executes a complete live read-only Information Audit directly from Xavier's disk stores.
    pub fn run_live_audit_from_disk(
        data_dir: &Path,
        explicit_code_graph: Option<&Path>,
        workspace_dir: Option<&Path>,
        scope_label: &str,
        mode: AuditMode,
        now_ms: u64,
    ) -> Result<(StoreHealthMetrics, AuditReport), String> {
        let resolved_cg = resolve_code_graph_path(explicit_code_graph, workspace_dir, data_dir);
        let metrics = read_store_health_readonly(data_dir, resolved_cg.as_deref())?;
        let config = AuditConfig {
            mode,
            scope_label: scope_label.to_string(),
            generated_at_ms: now_ms,
            staleness_threshold_ms: 7 * 86_400_000,
            require_evidence_for_facts: true,
        };
        let report = build_combined_audit_report(&config, &metrics, &[], &[]);
        Ok((metrics, report))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::{dispatch_mcp_audit_query, McpAuditRequest};

        #[test]
        fn reads_real_sqlite_fixture_readonly_and_dispatches_mcp() {
            let base = std::env::temp_dir()
                .join(format!("xavier_audit_bridge_test_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&base);
            let ws_xavier = base.join(".xavier");
            std::fs::create_dir_all(&ws_xavier).unwrap();

            // Create minimal vec-store.sqlite3 matching real schema
            {
                let conn = Connection::open(base.join("vec-store.sqlite3")).unwrap();
                conn.execute_batch(
                    "CREATE TABLE memory_records (id TEXT PRIMARY KEY);
                     CREATE TABLE memory_fts (id TEXT);
                     CREATE TABLE memory_embeddings_768 (id TEXT);
                     CREATE TABLE memory_embeddings (id TEXT);
                     CREATE TABLE entities (id TEXT);
                     CREATE TABLE memory_entities (id TEXT);
                     CREATE TABLE relations (id TEXT);
                     CREATE TABLE memory_chain (id TEXT);
                     CREATE TABLE timeline_events (id TEXT);
                     INSERT INTO memory_records VALUES ('m1'), ('m2'), ('m3');
                     INSERT INTO memory_fts VALUES ('m1'), ('m2');
                     INSERT INTO memory_embeddings_768 VALUES ('m1');",
                )
                .unwrap();
            }

            // Create minimal pageindex.sqlite3
            {
                let conn = Connection::open(base.join("pageindex.sqlite3")).unwrap();
                conn.execute_batch(
                    "CREATE TABLE pi_documents (id TEXT);
                     CREATE TABLE pi_nodes (id TEXT);
                     INSERT INTO pi_documents VALUES ('d1');
                     INSERT INTO pi_nodes VALUES ('n1'), ('n2');",
                )
                .unwrap();
            }

            // Create canonical <workspace>/.xavier/code_graph.db
            {
                let conn = Connection::open(ws_xavier.join("code_graph.db")).unwrap();
                conn.execute_batch(
                    "CREATE TABLE symbols (id TEXT);
                     CREATE TABLE edges (id TEXT);
                     CREATE TABLE file_metadata (id TEXT);
                     CREATE TABLE memory_symbol_links (id TEXT);
                     INSERT INTO symbols VALUES ('s1'), ('s2');
                     INSERT INTO edges VALUES ('e1');
                     INSERT INTO file_metadata VALUES ('f1');",
                )
                .unwrap();
            }

            let (metrics, report) = run_live_audit_from_disk(
                &base,
                None,
                Some(&base),
                "Fixture-Live-Test",
                AuditMode::EnterpriseInternal,
                1_800_000_000_000,
            )
            .unwrap();

            assert_eq!(metrics.memory_records, 3);
            assert_eq!(metrics.missing_fts_count(), 1);
            assert_eq!(metrics.missing_embeddings_estimate(), 2);
            assert_eq!(metrics.pageindex_documents, 1);
            assert_eq!(metrics.code_graph_symbols, 2);
            assert_eq!(metrics.code_graph_memory_symbol_links, 0);
            assert!(report.findings.len() >= 3);

            let topo = dispatch_mcp_audit_query(
                &McpAuditRequest {
                    tool: "audit_topology_map".into(),
                    scope: None,
                    mode: None,
                    severity_filter: None,
                    subject_filter: None,
                },
                &report,
            )
            .unwrap();
            assert!(topo.get("sources").is_some());

            let _ = std::fs::remove_dir_all(&base);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_real_v0232_baseline_gaps_and_dispatches_all_mcp_tools() {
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

        assert_eq!(metrics.missing_fts_count(), 4);
        assert_eq!(metrics.missing_embeddings_estimate(), 11_521);

        let report = build_combined_audit_report(
            &AuditConfig {
                mode: AuditMode::EnterpriseInternal,
                scope_label: "Xavier-Baseline-v0.2.32".into(),
                generated_at_ms: 1_800_000_000_000,
                staleness_threshold_ms: 7 * 86_400_000,
                require_evidence_for_facts: true,
            },
            &metrics,
            &[],
            &[],
        );

        assert_eq!(report.findings.len(), 5);
        assert_eq!(report.topology.sources.len(), 3);
        assert_eq!(mcp_audit_tool_descriptors().len(), 4);

        for tool in [
            "audit_information_synthesis",
            "audit_list_contradictions",
            "audit_topology_map",
            "audit_research_evidence_chain",
        ] {
            let res = dispatch_mcp_audit_query(
                &McpAuditRequest {
                    tool: tool.into(),
                    scope: Some("all".into()),
                    mode: Some(AuditMode::EnterpriseInternal),
                    severity_filter: None,
                    subject_filter: None,
                },
                &report,
            );
            assert!(res.is_ok(), "MCP tool {} failed", tool);
        }
    }
}
