//! Live Read-Only CLI Subcommand `xavier audit` (SPEC-003 §4).
//!
//! Compiles cleanly both with `--features v1-audit` (full read-only SQLite audit execution)
//! and under default features (returns an actionable message without breaking v0.2.32).

use clap::{Args, Subcommand, ValueEnum};
use std::path::{Path, PathBuf};

#[derive(Args, Debug, Clone)]
pub struct AuditArgs {
    #[command(subcommand)]
    pub cmd: AuditSubcommand,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditModeArg {
    Enterprise,
    Research,
    Personal,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditFormatArg {
    Md,
    Json,
    Both,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditSeverityArg {
    Critical,
    High,
    Medium,
    Low,
    All,
}

#[derive(Subcommand, Debug, Clone)]
pub enum AuditSubcommand {
    /// Ejecuta una Auditoría de la Información completa en modo estrictamente solo lectura.
    Run {
        #[arg(long, default_value = "all")]
        scope: String,
        #[arg(long, value_enum, default_value_t = AuditModeArg::Enterprise)]
        mode: AuditModeArg,
        #[arg(long, value_enum, default_value_t = AuditFormatArg::Md)]
        format: AuditFormatArg,
        /// Prefijo o archivo de salida (si se omite, imprime en stdout).
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long)]
        code_graph: Option<PathBuf>,
    },
    /// Lista contradicciones, staleness y brechas estructurales detectadas.
    Contradictions {
        #[arg(long, value_enum, default_value_t = AuditSeverityArg::All)]
        severity: AuditSeverityArg,
        #[arg(long, default_value_t = false)]
        json: bool,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long)]
        code_graph: Option<PathBuf>,
    },
    /// Muestra el mapa de topología de fuentes locales y nodos Xavier conectados.
    Topology {
        #[arg(long, default_value_t = false)]
        json: bool,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long)]
        code_graph: Option<PathBuf>,
    },
    /// Consulta la matriz de corroboración Claim -> Evidence para un sujeto.
    VerifyClaim {
        #[arg(long)]
        subject: String,
        #[arg(long, default_value_t = false)]
        json: bool,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long)]
        code_graph: Option<PathBuf>,
    },
}

#[cfg(feature = "v1-audit")]
pub fn run_audit_command(
    args: AuditArgs,
    default_data_dir: &Path,
    workspace_dir: Option<&Path>,
) -> anyhow::Result<()> {
    use std::time::{SystemTime, UNIX_EPOCH};
    use xavier_audit::{render_markdown_report, AuditMode, Severity};
    use xavier_audit_bridge::{
        dispatch_mcp_audit_query, sqlite_reader::run_live_audit_from_disk, McpAuditRequest,
    };

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);

    match args.cmd {
        AuditSubcommand::Run {
            scope,
            mode,
            format,
            out,
            data_dir,
            code_graph,
        } => {
            let eff_data = data_dir.as_deref().unwrap_or(default_data_dir);
            let audit_mode = match mode {
                AuditModeArg::Enterprise => AuditMode::EnterpriseInternal,
                AuditModeArg::Research => AuditMode::DataResearch,
                AuditModeArg::Personal => AuditMode::PersonalWorkspace,
            };
            let (_metrics, report) = run_live_audit_from_disk(
                eff_data,
                code_graph.as_deref(),
                workspace_dir,
                &scope,
                audit_mode,
                now_ms,
            )
            .map_err(|e| anyhow::anyhow!(e))?;

            let md = render_markdown_report(&report);
            let js = serde_json::to_string_pretty(&report)?;

            if let Some(out_base) = out {
                if let Some(parent) = out_base.parent() {
                    if !parent.as_os_str().is_empty() {
                        std::fs::create_dir_all(parent)?;
                    }
                }
                match format {
                    AuditFormatArg::Md => {
                        let p = out_base.with_extension("md");
                        std::fs::write(&p, &md)?;
                        println!("Informe Markdown escrito en {}", p.display());
                    }
                    AuditFormatArg::Json => {
                        let p = out_base.with_extension("json");
                        std::fs::write(&p, &js)?;
                        println!("Informe JSON escrito en {}", p.display());
                    }
                    AuditFormatArg::Both => {
                        let p_md = out_base.with_extension("md");
                        let p_js = out_base.with_extension("json");
                        std::fs::write(&p_md, &md)?;
                        std::fs::write(&p_js, &js)?;
                        println!(
                            "Informes escritos en {} y {}",
                            p_md.display(),
                            p_js.display()
                        );
                    }
                }
            } else {
                match format {
                    AuditFormatArg::Md => println!("{}", md),
                    AuditFormatArg::Json => println!("{}", js),
                    AuditFormatArg::Both => {
                        println!("{}", md);
                        println!("\n---\n```json\n{}\n```", js);
                    }
                }
            }
            Ok(())
        }
        AuditSubcommand::Contradictions {
            severity,
            json,
            data_dir,
            code_graph,
        } => {
            let eff_data = data_dir.as_deref().unwrap_or(default_data_dir);
            let (_metrics, report) = run_live_audit_from_disk(
                eff_data,
                code_graph.as_deref(),
                workspace_dir,
                "contradictions",
                AuditMode::EnterpriseInternal,
                now_ms,
            )
            .map_err(|e| anyhow::anyhow!(e))?;

            let sev_filter = match severity {
                AuditSeverityArg::Critical => Some(Severity::Critical),
                AuditSeverityArg::High => Some(Severity::High),
                AuditSeverityArg::Medium => Some(Severity::Medium),
                AuditSeverityArg::Low => Some(Severity::Low),
                AuditSeverityArg::All => None,
            };
            let val = dispatch_mcp_audit_query(
                &McpAuditRequest {
                    tool: "audit_list_contradictions".into(),
                    scope: None,
                    mode: None,
                    severity_filter: sev_filter,
                    subject_filter: None,
                },
                &report,
            )
            .map_err(|e| anyhow::anyhow!(e))?;

            if json {
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                println!("Hallazgos filtrados ({:?}):", severity);
                for f in &report.findings {
                    if sev_filter.is_none_or(|max_s| f.severity <= max_s) {
                        println!(
                            "- [{} | {:?}] {} — {}",
                            f.finding_id, f.severity, f.subject, f.summary
                        );
                    }
                }
            }
            Ok(())
        }
        AuditSubcommand::Topology {
            json,
            data_dir,
            code_graph,
        } => {
            let eff_data = data_dir.as_deref().unwrap_or(default_data_dir);
            let (_metrics, report) = run_live_audit_from_disk(
                eff_data,
                code_graph.as_deref(),
                workspace_dir,
                "topology",
                AuditMode::EnterpriseInternal,
                now_ms,
            )
            .map_err(|e| anyhow::anyhow!(e))?;

            if json {
                println!("{}", serde_json::to_string_pretty(&report.topology)?);
            } else {
                println!("Fuentes conectadas: {}", report.topology.sources.len());
                for s in &report.topology.sources {
                    println!(
                        "- [{}] {} ({} items, stale={})",
                        s.kind, s.location, s.item_count, s.stale
                    );
                }
                println!("Nodos Xavier conectados: {}", report.topology.peers.len());
            }
            Ok(())
        }
        AuditSubcommand::VerifyClaim {
            subject,
            json,
            data_dir,
            code_graph,
        } => {
            let eff_data = data_dir.as_deref().unwrap_or(default_data_dir);
            let (_metrics, report) = run_live_audit_from_disk(
                eff_data,
                code_graph.as_deref(),
                workspace_dir,
                "verify-claim",
                AuditMode::DataResearch,
                now_ms,
            )
            .map_err(|e| anyhow::anyhow!(e))?;

            let val = dispatch_mcp_audit_query(
                &McpAuditRequest {
                    tool: "audit_research_evidence_chain".into(),
                    scope: None,
                    mode: None,
                    severity_filter: None,
                    subject_filter: Some(subject.clone()),
                },
                &report,
            )
            .map_err(|e| anyhow::anyhow!(e))?;

            if json {
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                println!("Cadena de evidencia para '{}': {}", subject, val);
            }
            Ok(())
        }
    }
}

#[cfg(not(feature = "v1-audit"))]
pub fn run_audit_command(
    _args: AuditArgs,
    _default_data_dir: &Path,
    _workspace_dir: Option<&Path>,
) -> anyhow::Result<()> {
    anyhow::bail!(
        "El módulo core `xavier audit` no fue habilitado en este binario. Compila con `--features v1-audit` o `--features v1-all`."
    )
}
