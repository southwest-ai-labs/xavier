//! Local CLI-Admin Remediation, Quarantine & Live RAM Semantic Audit (`Fase 9` / `v1.4.0`).
//!
//! SECURITY BOUNDARY:
//! This module is intentionally restricted to local CLI administration and MUST NEVER
//! be registered or dispatched from `src/server/mcp/`.

use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Args, Debug, Clone)]
pub struct RemediateArgs {
    #[command(subcommand)]
    pub command: RemediateCommand,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemediationStepArg {
    Rem001,
    Rem002,
    Rem003,
    Rem004,
    Rem005,
    /// REM-001, REM-002, REM-003 and REM-005. REM-004 must be requested explicitly.
    All,
}

#[derive(Subcommand, Debug, Clone)]
pub enum RemediateCommand {
    /// Strictly read-only pre-remediation status snapshot (FTS5, embeddings, quarantine, CodeGraph).
    Status {
        #[arg(long, default_value = "data")]
        data_dir: PathBuf,
        #[arg(long, default_value = ".xavier/code_graph.db")]
        code_graph: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Runs bounded-RAM live semantic audit (read-only) with automatic secret redaction.
    SemanticAudit {
        #[arg(long, default_value = "data")]
        data_dir: PathBuf,
        #[arg(long, default_value_t = 512)]
        batch_size: usize,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Scans unreadable memory_records into the isolated `memory_quarantine` ledger.
    /// Defaults to dry-run; passing `--apply` requires a verified `BACKUP_RECEIPT.json`.
    QuarantineScan {
        #[arg(long, default_value = "data")]
        data_dir: PathBuf,
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        backup_receipt: Option<PathBuf>,
    },
    /// Executes controlled remediation steps (`REM-001`..`REM-005`) under `BackupGate`.
    /// Defaults to `--dry-run`; mutation requires `--apply --backup-receipt <path>`.
    Apply {
        #[arg(long, value_enum)]
        step: RemediationStepArg,
        #[arg(long, default_value = "data")]
        data_dir: PathBuf,
        #[arg(long, default_value = ".xavier/code_graph.db")]
        code_graph: PathBuf,
        #[arg(long, default_value_t = 5)]
        max_links_per_memory: usize,
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        backup_receipt: Option<PathBuf>,
    },
    /// Dedicated CLI linker (`REM-004`) populating `.xavier/code_graph.db::memory_symbol_links`.
    LinkCodeGraph {
        #[arg(long, default_value = "data")]
        data_dir: PathBuf,
        #[arg(long, default_value = ".xavier/code_graph.db")]
        code_graph: PathBuf,
        #[arg(long, default_value_t = 5)]
        max_links_per_memory: usize,
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        backup_receipt: Option<PathBuf>,
    },
    /// Restores quarantined memory IDs back to pending and removes them from `memory_quarantine`.
    /// Defaults to dry-run; passing `--apply` requires a verified `BACKUP_RECEIPT.json`.
    RestoreQuarantine {
        #[arg(long = "id", required = true)]
        ids: Vec<String>,
        #[arg(long, default_value = "data")]
        data_dir: PathBuf,
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        backup_receipt: Option<PathBuf>,
    },
}

#[cfg(not(feature = "v1-audit"))]
pub fn handle_remediate(_args: RemediateArgs) -> Result<()> {
    anyhow::bail!(
        "`xavier remediate` requires compiling with `--features v1-audit` (or `release-safe`)."
    )
}

/// In-RAM adapter over `at_rest`: one read-only connection and one node key per run.
/// Never persists or prints keys or plaintext; any decrypt failure maps to quarantine.
#[cfg(feature = "v1-audit")]
struct AtRestRecordDecryptor {
    conn: rusqlite::Connection,
    node_key: [u8; 32],
}

#[cfg(feature = "v1-audit")]
impl AtRestRecordDecryptor {
    const SELECT_BY_ID: &'static str = "SELECT id, workspace_id, path, content, metadata, embedding, \
        created_at, updated_at, revision, primary_flag, parent_id, cluster_id, level, relation, \
        revisions, encrypted_dek, content_iv, metadata_iv FROM memory_records WHERE id = ?1 LIMIT 1";

    fn open(vec_store: &std::path::Path) -> Result<Self> {
        use anyhow::Context;
        let conn = rusqlite::Connection::open_with_flags(
            vec_store,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("opening {} read-only", vec_store.display()))?;
        // `peek` never generates a key file, unlike `resolve_record_key`.
        let (key, _source) =
            crate::memory::sqlite_vec_store::at_rest::peek_record_key_with_source();
        let node_key = key.context(
            "no node record key available (XAVIER_RECORD_KEY or <XAVIER_DATA_DIR>/node/record.key)",
        )?;
        Ok(Self { conn, node_key })
    }

    fn fetch(&self, id: &str) -> Result<Option<crate::memory::store::MemoryRecord>> {
        let mut stmt = self.conn.prepare_cached(Self::SELECT_BY_ID)?;
        let mut rows = stmt.query([id])?;
        match rows.next()? {
            Some(r) => Ok(Some(
                crate::memory::sqlite_vec_store::VecSqliteMemoryStore::deserialize_record(r)?,
            )),
            None => Ok(None),
        }
    }
}

#[cfg(feature = "v1-audit")]
impl xavier_remediation::RecordDecryptor for AtRestRecordDecryptor {
    fn decrypt_row(
        &self,
        row: &xavier_remediation::RawMemoryRow,
    ) -> xavier_remediation::DecryptOutcome {
        use crate::memory::sqlite_vec_store::at_rest;
        use xavier_remediation::{DecryptOutcome, QuarantineReason};
        let quarantined = || DecryptOutcome::Quarantined {
            reason: QuarantineReason::DekUnwrapFailed,
            key_fingerprint: None,
        };
        let mut record = match self.fetch(&row.id) {
            Ok(Some(r)) => r,
            _ => return quarantined(),
        };
        if record.encrypted_dek.as_ref().is_none_or(|d| d.is_empty()) {
            return DecryptOutcome::Plaintext {
                public: !at_rest::is_private_record(&record.metadata, &record.path),
                content: record.content,
                metadata: None,
            };
        }
        match at_rest::decrypt_with_resolved_key(&mut record, Some(&self.node_key)) {
            Ok(()) if !at_rest::is_locked_placeholder(&record) => DecryptOutcome::Plaintext {
                content: record.content,
                metadata: None,
                public: false,
            },
            _ => quarantined(),
        }
    }
}

/// `affected` is what `apply_quarantine_entries` returns: rows written with `apply`,
/// rows that would be written without it.
#[cfg(feature = "v1-audit")]
fn quarantine_scan_summary(
    scanned: usize,
    newly_quarantined: usize,
    affected: usize,
    apply: bool,
) -> String {
    let (written, planned) = if apply { (affected, 0) } else { (0, affected) };
    format!(
        "Quarantine scan complete: scanned={scanned} newly_quarantined={newly_quarantined} \
         applied={apply} rows_written={written} rows_planned={planned}"
    )
}

#[cfg(feature = "v1-audit")]
pub fn handle_remediate(args: RemediateArgs) -> Result<()> {
    use anyhow::Context;
    use xavier_remediation::sqlite_exec::{
        apply_quarantine_entries, apply_rem001_fts_sync, apply_rem002_embedding_reconcile,
        apply_rem003_entity_links, apply_rem004_code_graph_links,
        apply_rem005_archive_empty_stores, inspect_pre_remediation, load_quarantine_filter,
        open_readonly, open_readwrite, restore_quarantine_entries,
    };
    use xavier_remediation::{
        BackupGate, BackupReceipt, LiveSemanticAuditor, LiveSemanticConfig, RawMemoryRow,
    };

    fn load_receipt(
        path: &Option<PathBuf>,
        apply: bool,
        expected_source: &std::path::Path,
    ) -> Result<BackupReceipt> {
        if !apply {
            return Ok(BackupReceipt {
                created_at_utc: "dry-run".to_string(),
                source_path: "dry-run".to_string(),
                backup_path: "dry-run".to_string(),
                sha256: "0".repeat(64),
                bytes: 1,
                quick_check_ok: true,
                mode: "dry_run".to_string(),
            });
        }
        let receipt_path = path
            .as_ref()
            .context("--apply requires --backup-receipt <BACKUP_RECEIPT.json>")?;
        let raw = std::fs::read_to_string(receipt_path)
            .with_context(|| format!("reading backup receipt {}", receipt_path.display()))?;
        let receipt: BackupReceipt =
            serde_json::from_str(&raw).context("parsing BACKUP_RECEIPT.json")?;
        BackupGate::verify_on_disk(&receipt, expected_source, jiff::Timestamp::now())
            .map_err(|e| anyhow::anyhow!(e))?;
        Ok(receipt)
    }

    match args.command {
        RemediateCommand::Status {
            data_dir,
            code_graph,
            json,
        } => {
            let vec_store = data_dir.join("vec-store.sqlite3");
            let cg_opt = if code_graph.exists() {
                Some(code_graph.as_path())
            } else {
                None
            };
            let snap = inspect_pre_remediation(&vec_store, cg_opt, Some(&data_dir))
                .map_err(|e| anyhow::anyhow!(e))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&snap)?);
            } else {
                println!("Xavier v1.4 Pre-Remediation Status (read-only)");
                println!(
                    "  memory_records: {} | memory_fts: {} | missing_fts: {}",
                    snap.memory_records_total, snap.memory_fts_total, snap.missing_fts_count
                );
                println!(
                    "  quarantine_table: {} | quarantined_rows: {}",
                    snap.quarantine_table_exists, snap.quarantined_rows
                );
                println!(
                    "  embeddings_768: {} | reconcilable_completed: {} | true_missing_readable: {} ({} batches x 256)",
                    snap.embedding_summary.embedded_768,
                    snap.embedding_summary.reconcilable_to_completed,
                    snap.embedding_summary.true_missing_readable,
                    snap.embedding_summary.planned_batches_256
                );
                println!(
                    "  entities: {} | memory_entities: {} | code_graph symbols: {} | memory_symbol_links: {}",
                    snap.entities_total,
                    snap.memory_entities_total,
                    snap.code_graph_symbols_total,
                    snap.code_graph_memory_symbol_links_total
                );
                println!("  orphan_empty_stores: {:?}", snap.orphan_empty_stores);
            }
            Ok(())
        }
        RemediateCommand::SemanticAudit {
            data_dir,
            batch_size,
            out,
        } => {
            let vec_store = data_dir.join("vec-store.sqlite3");
            let conn = open_readonly(&vec_store).map_err(|e| anyhow::anyhow!(e))?;
            let decryptor = AtRestRecordDecryptor::open(&vec_store)?;
            let q_filter = load_quarantine_filter(&conn).map_err(|e| anyhow::anyhow!(e))?;
            let mut stmt = conn.prepare(
                "SELECT id, COALESCE(workspace_id, 'default'), COALESCE(content, '') FROM memory_records",
            )?;
            let rows: Vec<RawMemoryRow> = stmt
                .query_map([], |r| {
                    Ok(RawMemoryRow {
                        id: r.get(0)?,
                        space_id: r.get(1)?,
                        content: r.get(2)?,
                        metadata: None,
                        encrypted_dek: None,
                        created_at: None,
                    })
                })?
                .filter_map(std::result::Result::ok)
                .collect();

            let auditor = LiveSemanticAuditor::new(LiveSemanticConfig {
                batch_size,
                ..LiveSemanticConfig::default()
            });
            let (report, _newly_q) =
                auditor.audit_rows(&rows, &decryptor, &q_filter, "live-ram-readonly");
            let mut report = report;
            // Contradiction values are decrypted excerpts: persist only fingerprints.
            for c in &mut report.contradictions {
                for v in [&mut c.value_a, &mut c.value_b] {
                    *v = format!(
                        "fnv128:{}:len={}",
                        xavier_remediation::fnv1a_128_hex(v.as_bytes()),
                        v.chars().count()
                    );
                }
            }
            let json_out = serde_json::to_string_pretty(&report)?;
            if let Some(out_path) = out {
                std::fs::write(&out_path, &json_out)?;
                println!("Live semantic audit written to {}", out_path.display());
            } else {
                println!("{json_out}");
            }
            Ok(())
        }
        RemediateCommand::QuarantineScan {
            data_dir,
            apply,
            backup_receipt,
        } => {
            let vec_store = data_dir.join("vec-store.sqlite3");
            let receipt = load_receipt(&backup_receipt, apply, &vec_store)?;
            let mut conn = if apply {
                open_readwrite(&vec_store).map_err(|e| anyhow::anyhow!(e))?
            } else {
                open_readonly(&vec_store).map_err(|e| anyhow::anyhow!(e))?
            };
            let decryptor = AtRestRecordDecryptor::open(&vec_store)?;
            let q_filter = load_quarantine_filter(&conn).map_err(|e| anyhow::anyhow!(e))?;
            let rows: Vec<RawMemoryRow> = {
                let mut stmt = conn.prepare(
                    "SELECT id, COALESCE(workspace_id, 'default'), COALESCE(content, '') FROM memory_records",
                )?;
                let collected: Vec<RawMemoryRow> = stmt
                    .query_map([], |r| {
                        Ok(RawMemoryRow {
                            id: r.get(0)?,
                            space_id: r.get(1)?,
                            content: r.get(2)?,
                            metadata: None,
                            encrypted_dek: None,
                            created_at: None,
                        })
                    })?
                    .filter_map(std::result::Result::ok)
                    .collect();
                collected
            };
            let auditor = LiveSemanticAuditor::new(LiveSemanticConfig::default());
            let now_utc = jiff::Timestamp::now().to_string();
            let (report, newly_q) = auditor.audit_rows(&rows, &decryptor, &q_filter, &now_utc);
            let written = apply_quarantine_entries(&mut conn, &newly_q, &receipt, !apply)
                .map_err(|e| anyhow::anyhow!(e))?;
            println!(
                "{}",
                quarantine_scan_summary(report.total_records_seen, newly_q.len(), written, apply)
            );
            Ok(())
        }
        RemediateCommand::Apply {
            step,
            data_dir,
            code_graph,
            max_links_per_memory,
            apply,
            backup_receipt,
        } => {
            if step == RemediationStepArg::Rem004 && !code_graph.exists() {
                anyhow::bail!(
                    "code_graph database does not exist: {}",
                    code_graph.display()
                );
            }
            let vec_store = data_dir.join("vec-store.sqlite3");
            let expected_source = if step == RemediationStepArg::Rem004 {
                code_graph.as_path()
            } else {
                vec_store.as_path()
            };
            let receipt = load_receipt(&backup_receipt, apply, expected_source)?;
            let mut vec_conn = if apply && step != RemediationStepArg::Rem004 {
                open_readwrite(&vec_store).map_err(|e| anyhow::anyhow!(e))?
            } else {
                open_readonly(&vec_store).map_err(|e| anyhow::anyhow!(e))?
            };
            let dry_run = !apply;
            let decryptor = AtRestRecordDecryptor::open(&vec_store)?;
            let mut results = Vec::new();
            let run_all = step == RemediationStepArg::All;

            if run_all || step == RemediationStepArg::Rem001 {
                results.push(
                    apply_rem001_fts_sync(&mut vec_conn, &receipt, dry_run)
                        .map_err(|e| anyhow::anyhow!(e))?,
                );
            }
            if run_all || step == RemediationStepArg::Rem002 {
                results.push(
                    apply_rem002_embedding_reconcile(&mut vec_conn, &receipt, dry_run)
                        .map_err(|e| anyhow::anyhow!(e))?,
                );
            }
            if run_all || step == RemediationStepArg::Rem003 {
                results.push(
                    apply_rem003_entity_links(&mut vec_conn, &decryptor, &receipt, dry_run, 16)
                        .map_err(|e| anyhow::anyhow!(e))?,
                );
            }
            // REM-004 is excluded from `--step all` pending an anti-noise threshold;
            // it only runs when requested explicitly with `--step rem004`.
            if step == RemediationStepArg::Rem004 {
                let mut cg_conn = if apply {
                    open_readwrite(&code_graph).map_err(|e| anyhow::anyhow!(e))?
                } else {
                    open_readonly(&code_graph).map_err(|e| anyhow::anyhow!(e))?
                };
                results.push(
                    apply_rem004_code_graph_links(
                        &vec_conn,
                        &mut cg_conn,
                        &decryptor,
                        &receipt,
                        dry_run,
                        max_links_per_memory,
                    )
                    .map_err(|e| anyhow::anyhow!(e))?,
                );
            }
            if run_all || step == RemediationStepArg::Rem005 {
                let archive_dir = data_dir.join("_archive_v14");
                results.push(
                    apply_rem005_archive_empty_stores(&data_dir, &archive_dir, &receipt, dry_run)
                        .map_err(|e| anyhow::anyhow!(e))?,
                );
            }

            println!("{}", serde_json::to_string_pretty(&results)?);
            Ok(())
        }
        RemediateCommand::LinkCodeGraph {
            data_dir,
            code_graph,
            max_links_per_memory,
            apply,
            backup_receipt,
        } => {
            if !code_graph.exists() {
                anyhow::bail!(
                    "code_graph database does not exist: {}",
                    code_graph.display()
                );
            }
            let receipt = load_receipt(&backup_receipt, apply, &code_graph)?;
            let vec_store = data_dir.join("vec-store.sqlite3");
            let vec_conn = open_readonly(&vec_store).map_err(|e| anyhow::anyhow!(e))?;
            let decryptor = AtRestRecordDecryptor::open(&vec_store)?;
            let mut cg_conn = if apply {
                open_readwrite(&code_graph).map_err(|e| anyhow::anyhow!(e))?
            } else {
                open_readonly(&code_graph).map_err(|e| anyhow::anyhow!(e))?
            };
            let res = apply_rem004_code_graph_links(
                &vec_conn,
                &mut cg_conn,
                &decryptor,
                &receipt,
                !apply,
                max_links_per_memory,
            )
            .map_err(|e| anyhow::anyhow!(e))?;
            println!("{}", serde_json::to_string_pretty(&res)?);
            Ok(())
        }
        RemediateCommand::RestoreQuarantine {
            ids,
            data_dir,
            apply,
            backup_receipt,
        } => {
            let vec_store = data_dir.join("vec-store.sqlite3");
            let receipt = load_receipt(&backup_receipt, apply, &vec_store)?;
            let mut conn = if apply {
                open_readwrite(&vec_store).map_err(|e| anyhow::anyhow!(e))?
            } else {
                open_readonly(&vec_store).map_err(|e| anyhow::anyhow!(e))?
            };
            let count = restore_quarantine_entries(&mut conn, &ids, &receipt, !apply)
                .map_err(|e| anyhow::anyhow!(e))?;
            println!(
                "Restore quarantine complete: requested={} applied={} rows_affected={}",
                ids.len(),
                apply,
                count
            );
            Ok(())
        }
    }
}

#[cfg(all(test, feature = "v1-audit"))]
mod tests {
    use super::*;

    #[test]
    fn remediate_quarantine_scan_summary_reports_no_writes_on_dry_run() {
        let dry = quarantine_scan_summary(10, 3, 3, false);
        assert!(dry.contains("applied=false rows_written=0 rows_planned=3"));
        let applied = quarantine_scan_summary(10, 3, 3, true);
        assert!(applied.contains("applied=true rows_written=3 rows_planned=0"));
    }

    #[test]
    fn remediate_rem004_missing_code_graph_returns_error() {
        let temp = tempfile::tempdir().expect("tempdir");
        let missing_cg = temp.path().join("missing_code_graph.db");
        let err = handle_remediate(RemediateArgs {
            command: RemediateCommand::Apply {
                step: RemediationStepArg::Rem004,
                data_dir: temp.path().to_path_buf(),
                code_graph: missing_cg.clone(),
                max_links_per_memory: 5,
                apply: false,
                backup_receipt: None,
            },
        })
        .expect_err("expected error when code_graph is missing");
        assert!(
            err.to_string().contains(&missing_cg.display().to_string()),
            "error should include missing path, got: {err}"
        );
    }
}
