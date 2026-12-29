//! CLI command implementation sub-modules
//!
//! This module splits the former monolithic `commands.rs` into focused
//! sub-modules:
//!
//! - [`enums`] — Command, UsageCommand, CodeCommand, TokenCommand, SecretsCommand
//! - [`http`] — HTTP-based API calls (recall, stats, export, session_save)
//! - [`code`] — Code graph queries
//! - [`spawn`] — Agent spawning, multi-spawn, swarm
//! - [`token`] — Token generation
//! - [`usage`] — Provider usage tracking
//! - [`secrets`] — Ephemeral secret management (Clavis)
//!
//! The top-level [`Command`] enum and [`Cli::run()`] dispatch remain visible
//! through re-exports so that external consumers are unaffected.

pub mod agent_access;
pub mod airgap;
pub mod audit;
pub mod benchmark_runner;
pub mod cleanup;
pub mod code;
pub mod config;
#[cfg(feature = "data-commons")]
pub mod data_commons;
pub mod encrypt_private;
pub mod encrypt_records;
pub mod enums;
#[cfg(feature = "data-commons")]
pub mod governance;
pub mod hook;
pub mod http;
pub mod improve;
pub mod installer;
pub mod license;
pub mod llm;
pub mod login;
pub mod memory;
pub mod mesh;
pub mod mirror;
pub mod navigation;
pub mod node;
pub mod nodes;
pub mod projects;
pub mod provider;
pub mod recovery;
pub mod regen;
pub mod remediate;
pub mod repo;
pub mod repo_pack;
pub mod response;
pub mod secrets;
pub mod service;
pub mod session;
pub mod space;
pub mod spawn;
pub mod tasks;
#[cfg(feature = "experimental-telecom")]
pub mod telecom;
pub mod token;
pub mod usage;
pub mod users;
pub mod verify;
#[cfg(feature = "experimental-tokenomics")]
pub mod wallet;
pub mod wiki;

// Re-export for backward compatibility
pub use enums::*;
#[allow(unused_imports)]
pub use spawn::load_spawn_memory;

use crate::cli::config::{require_xavier_token, resolve_base_url, resolve_http_port};
use crate::cli::mcp::start_mcp_stdio;
use crate::cli::server::{add_memory_hierarchical, search_memories_filtered, start_http_server};
use crate::cli::state::Cli;

use anyhow::Result;

use xavier::memory::qmd_memory::MemoryDocument;

impl Cli {
    /// Run the selected subcommand.
    pub async fn run(&self) -> Result<()> {
        use enums::Command;

        let global_json = self.json_output();

        match self.cmd.as_ref().unwrap_or(&Command::Http {
            port: None,
            mcp_port: None,
            no_ui: false,
            http: false,
            host: None,
        }) {
            Command::Http {
                port,
                mcp_port,
                no_ui,
                http: _,
                host,
            } => {
                // The bind address is read from XAVIER_HOST (cli::config); the
                // previous XAVIER_HTTP_HOST had no reader, so --host was a no-op.
                if let Some(ref h) = host {
                    std::env::set_var("XAVIER_HOST", h);
                }
                let port = port.unwrap_or_else(resolve_http_port);
                start_http_server(port, *mcp_port, *no_ui).await
            }
            Command::Backup { cmd } => {
                crate::cli::handlers::backup::handle_backup_command(cmd.clone()).await
            }
            Command::Audit(args) => {
                let data_dir = crate::settings::XavierSettings::resolve_data_dir();
                let cwd = std::env::current_dir().ok();
                audit::run_audit_command(args.clone(), &data_dir, cwd.as_deref())
            }
            Command::Remediate(args) => remediate::handle_remediate(args.clone()),
            Command::Config(args) => {
                let mut args = args.clone();
                if global_json {
                    args.json = true;
                }
                let code = config::run(&args).await;
                if code != 0 {
                    std::process::exit(code);
                }
                Ok(())
            }
            Command::Hook { cmd } => {
                hook::run(cmd).await;
                Ok(())
            }
            Command::Init(ref args) => installer::run_installer(args.clone()),
            Command::Mcp { cmd: None } => start_mcp_stdio().await,
            Command::Mcp { cmd: Some(cmd) } => crate::cli::mcp_installer::run_mcp_install(cmd).await,

            Command::Index { cmd, json } => {
                let json = global_json || *json;
                let base_url = resolve_base_url();
                let token = require_xavier_token()?;
                let client = CODE_HTTP_CLIENT.clone();
                match cmd {
                    enums::IndexCommand::Add { path } => {
                        let response = client
                            .post(format!("{}/code/scan", base_url))
                            .header("X-Xavier-Token", &token)
                            .json(&serde_json::json!({
                                // The daemon's cwd is its own workspace: send an
                                // absolute path so `index add .` means THIS cwd.
                                "path": code::abs_target(path),
                            }))
                            .send()
                            .await?;
                        let body = response::json_or_fail(response, "index add").await?;
                        if json {
                            println!("{}", serde_json::to_string_pretty(&body)?);
                        } else {
                            println!("Added path to index successfully.");
                        }
                    }
                    enums::IndexCommand::Status => {
                        // XAV-01: the index of THIS checkout, not the sidecar
                        // binary status (that is `/code/sidecar/status`).
                        let repo = xavier::codebase::repo_identity::derive_repo_identity(
                            &std::env::current_dir()
                                .unwrap_or_else(|_| std::path::PathBuf::from(".")),
                        );
                        let url = format!(
                            "{}/code/stats?project_id={}&root={}&indexed_commit={}",
                            base_url,
                            code::pct_encode(&repo.project_id),
                            code::pct_encode(&repo.root),
                            code::pct_encode(&repo.indexed_commit),
                        );
                        let response = client
                            .get(url)
                            .header("X-Xavier-Token", &token)
                            .send()
                            .await?;
                        let body = response::json_or_fail(response, "index status").await?;
                        if json {
                            println!("{}", serde_json::to_string_pretty(&body)?);
                        } else {
                            print!("{}", code::format_index_status(&body));
                        }
                        if let Some(reason) = code::index_unusable_reason(&body) {
                            anyhow::bail!(
                                "CodeGraph index for this repository is not usable ({reason}). \
Run `xavier code scan .` in the repository root."
                            );
                        }
                    }
                }
                Ok(())
            }
            Command::IndexSelf { json } => memory::run_index_self(global_json || *json).await,
            Command::Search {
                query,
                limit,
                max_results,
                cluster,
                level,
                offline_ok,
                agent_mode: _,
            } => {
                if !global_json {
                    let base_url = resolve_base_url();
                    println!("Searching memories via HTTP API on {}", base_url);
                }
                // Prefer --max-results / -n flag over positional limit
                let lim = (*max_results).or(*limit).unwrap_or(10).clamp(1, 100);
                search_memories_filtered(
                    query,
                    lim,
                    cluster.clone(),
                    level.clone(),
                    *offline_ok,
                    global_json,
                )
                .await
            }
            Command::Chat {
                prompt,
                agent,
                interactive,
                json,
                limit,
                model,
            } => {
                crate::cli::handlers::chat::handle_chat_command(
                    prompt.clone(),
                    agent.clone(),
                    *interactive,
                    global_json || *json,
                    *limit,
                    model.clone(),
                )
                .await
            }
            Command::Ask {
                prompt,
                agent,
                json,
                limit,
                model,
            } => {
                crate::cli::handlers::chat::handle_chat_command(
                    Some(prompt.clone()),
                    agent.clone(),
                    false,
                    global_json || *json,
                    *limit,
                    model.clone(),
                )
                .await
            }
            Command::Usage { cmd } => usage::handle_usage_command(cmd.clone()).await,
            Command::Add {
                content,
                title,
                kind,
                cluster,
                level,
                relation,
                path,
                agent_mode: _,
            } => {
                if !global_json {
                    println!("Adding memory...");
                }
                add_memory_hierarchical(
                    content,
                    title.as_ref().map(|s| s.as_str()),
                    kind.as_deref(),
                    cluster.as_deref(),
                    level.as_deref(),
                    relation.as_deref(),
                    path.as_deref(),
                    global_json,
                )
                .await
            }
            Command::Recall {
                query,
                limit,
                json,
                offline_ok,
            } => http::recall_memories(query, *limit, global_json || *json, *offline_ok).await,
            Command::ExportPack {
                topic,
                max_level,
                out,
            } => http::export_context_pack(topic, *max_level, out).await,
            Command::Stats {
                offline_ok,
                agent_mode: _,
            } => {
                if !global_json {
                    println!("Fetching Xavier statistics...");
                }
                http::show_stats(*offline_ok, global_json).await
            }
            Command::Reindex => {
                println!("Re-indexing memories missing embeddings...");
                http::reindex_memories().await
            }
            Command::Code { cmd } => code::handle_code_command(cmd.clone()).await,
            Command::Recovery { command } => {
                recovery::handle_recovery_command(RecoveryArgs {
                    command: command.clone(),
                })
                .await
            }
            Command::Repo { cmd } => match cmd {
                RepoCommand::Config { cmd } => repo::run_repo_config_command(cmd.clone()),
                RepoCommand::Pack { args } => repo_pack::run_repo_pack_command(args.clone()),
                RepoCommand::Unpack { args } => repo_pack::run_repo_unpack_command(args.clone()),
                RepoCommand::Adopt {
                    root,
                    global_db,
                    dry_run,
                } => {
                    if !dry_run {
                        anyhow::bail!("adopt without --dry-run is not available in this version");
                    }
                    if let Some(ref r) = root {
                        let path = std::path::Path::new(r);
                        if !path.exists() {
                            anyhow::bail!("repository root does not exist: {}", path.display());
                        }
                    }
                    let db_path = match global_db {
                        Some(ref p) => std::path::PathBuf::from(p),
                        None => {
                            let data_dir = crate::settings::XavierSettings::resolve_data_dir();
                            let c1 = data_dir.join("memory-store.sqlite3");
                            let c2 = data_dir.join("xavier_memory.db");
                            if c1.exists() {
                                c1
                            } else {
                                c2
                            }
                        }
                    };
                    let report = repo::adopt_dry_run_report(&db_path)?;
                    println!("{}", serde_json::to_string_pretty(&report)?);
                    Ok(())
                }
            },
            Command::Space { cmd } => {
                // Commands::Space
                let base_url = crate::cli::config::resolve_base_url();
                let token = crate::cli::config::require_xavier_token()?;
                space::run_space_command(cmd.clone(), &base_url, &token).await
            }
            #[cfg(feature = "experimental-telecom")]
            Command::Telecom(args) => telecom::execute_telecom_command(args.clone()).await,
            #[cfg(not(feature = "experimental-telecom"))]
            Command::Telecom(_) => anyhow::bail!("telecom is an experimental feature; recompile with --features experimental-telecom"),
            Command::Projects { cmd } => projects::run_projects_command(cmd),
            Command::Exec {
                command,
                session,
                cwd,
            } => {
                if command.is_empty() {
                    anyhow::bail!("No command specified. Usage: xavier exec <command> [args...]");
                }
                let full_cmd = command.join(" ");
                let res = crate::kernel::runner::execute_rtk_command(
                    &full_cmd,
                    cwd.as_deref(),
                    session.as_deref(),
                )
                .await?;
                println!("{}", res.output);
                eprintln!(
                    "\n[xavier-proxy] tokens: raw ≈ {}, filtered ≈ {} | saved: {} ({:.1}%) in {}ms",
                    res.estimated_raw_tokens,
                    res.estimated_filtered_tokens,
                    res.tokens_saved,
                    res.savings_percentage,
                    res.duration_ms
                );
                if res.exit_code != 0 {
                    std::process::exit(res.exit_code);
                }
                Ok(())
            }
            Command::Issue { cmd } => match cmd {
                IssueCommand::Pack { id, repo } => {
                    crate::cli::handlers::issue::handle_issue_pack(id, repo.clone()).await
                }
            },
            Command::Ls {
                path,
                agent_mode: _,
            } => navigation::handle_ls(path.clone(), global_json).await,
            Command::Cd { path } => navigation::handle_cd(path.clone()).await,
            Command::Pwd => navigation::handle_pwd().await,
            Command::Nav { cmd } => match cmd {
                NavCommand::Ls { path } => navigation::handle_ls(path.clone(), global_json).await,
                NavCommand::Cd { path } => navigation::handle_cd(path.clone()).await,
                NavCommand::Pwd => navigation::handle_pwd().await,
                NavCommand::Affected {
                    path,
                    depth,
                    format,
                    exclude_file_type,
                } => {
                    navigation::handle_affected(
                        path.clone(),
                        *depth,
                        format.clone(),
                        exclude_file_type.clone(),
                    )
                    .await
                }
                NavCommand::Visualize {
                    format,
                    hotspots,
                    tree,
                    output,
                } => {
                    navigation::handle_visualize(format.clone(), *hotspots, *tree, output.clone())
                        .await
                }
                NavCommand::Telemetry { kind } => navigation::handle_telemetry(kind.clone()).await,
            },
            Command::SessionSave {
                session_id,
                content,
            } => http::session_save(session_id, content).await,
            Command::Spawn {
                count,
                provider,
                model,
                skills,
                context,
                task,
            } => {
                spawn::spawn_agents(
                    *count,
                    provider.clone(),
                    model.clone(),
                    skills,
                    context,
                    task.as_deref(),
                )
                .await
            }
            Command::MultiSpawn {
                agents,
                batch,
                provider,
                model,
                skills,
                task,
            } => {
                spawn::multi_spawn_agents(
                    *agents,
                    *batch,
                    provider.clone(),
                    model.clone(),
                    skills.clone(),
                    task.as_deref(),
                )
                .await
            }
            Command::Swarm { config, parallel } => {
                spawn::run_swarm(config.clone(), *parallel).await
            }
            #[cfg(feature = "chronicle")]
            Command::Chronicle { cmd } => {
                xavier::chronicle::cli::handle_chronicle_command(cmd.clone()).await
            }
            Command::Token { cmd } => token::handle_token_command(cmd.clone()).await,
            Command::Users { cmd } => users::handle_users_command(cmd.clone()).await,
            Command::Provider { cmd } => provider::handle_provider_command(cmd.clone()).await,
            Command::Models { cmd } => match cmd {
                enums::ModelsCommand::Fetch { model } => {
                    crate::cli::handlers::offline_models::run_models_fetch_cli(model)
                        .await
                        .map_err(|e| anyhow::anyhow!("Failed to fetch model {}: {}", model, e))
                }
                enums::ModelsCommand::List { json } => {
                    let settings = crate::settings::XavierSettings::current();
                    if global_json || *json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "status": "ok",
                                "local_model_dirs": settings.models.local_model_dirs,
                                "auto_start_last_model": settings.models.auto_start_last_model,
                            }))?
                        );
                    } else {
                        println!(
                            "Local model directories: {:?}",
                            settings.models.local_model_dirs
                        );
                    }
                    Ok(())
                }
            },
            Command::Llm(args) => {
                let mut args = args.clone();
                if global_json {
                    args.json = true;
                }
                llm::handle(&args).await
            }
            Command::Setup {
                local,
                model,
                yes,
                json,
            } => {
                crate::cli::handlers::setup::handle_setup_options(
                    *local,
                    model.clone(),
                    *yes,
                    global_json || *json,
                )
                .await
            }
            Command::Doctor {
                format,
                verbose,
                json,
            } => {
                let format = if global_json || *json {
                    "json".to_string()
                } else {
                    format.clone()
                };
                crate::cli::handlers::doctor::handle_doctor(format, *verbose).await
            }
            #[cfg(feature = "data-commons")]
            Command::DataCommons { cmd } => {
                data_commons::handle_data_commons_command(cmd.clone()).await
            }
            #[cfg(not(feature = "data-commons"))]
            Command::DataCommons { .. } => anyhow::bail!(
                "data-commons is an opt-in feature; recompile with --features data-commons"
            ),
            #[cfg(feature = "data-commons")]
            Command::Governance { command } => governance::handle_governance(command.clone()).await,
            #[cfg(not(feature = "data-commons"))]
            Command::Governance { .. } => anyhow::bail!(
                "governance DAO is an opt-in feature; recompile with --features data-commons"
            ),
            #[cfg(feature = "experimental-tokenomics")]
            Command::Wallet { cmd } => wallet::handle_wallet_command(cmd.clone()).await,
            #[cfg(not(feature = "experimental-tokenomics"))]
            Command::Wallet { .. } => anyhow::bail!("tokenomics wallet is an experimental feature; recompile with --features experimental-tokenomics"),
            Command::Session { cmd } => session::handle_session_command(cmd.clone()).await,
            Command::Mesh { cmd } => mesh::handle_mesh_command(cmd.clone()).await,
            Command::Node { cmd } => node::handle_node_command(cmd.clone()).await,
            Command::Nodes { cmd } => nodes::handle_nodes_command(cmd.clone()).await,
            Command::Secrets { cmd } => secrets::handle_secrets_command(cmd.clone()).await,
            Command::Vault { cmd } => secrets::handle_vault_command(cmd.clone()).await,
            Command::Keys { cmd } => secrets::handle_keys_command(cmd.clone()).await,
            Command::Quota => crate::cli::handlers::quota::handle_quota_command().await,
            Command::Tasks { cmd } => tasks::handle_tasks_command(cmd.clone()).await,
            Command::Tenants { cmd } => {
                crate::cli::handlers::tenants::handle_tenants_command(cmd.clone()).await
            }
            Command::Billing { cmd } => {
                crate::cli::handlers::billing::handle_billing_command(cmd.clone()).await
            }
            Command::Task { cmd } => {
                crate::cli::handlers::tasks::handle_task_command(cmd.clone()).await
            }
            Command::Sync { cmd } => {
                crate::cli::handlers::sync::handle_sync_command(cmd.clone()).await
            }
            Command::Verify { cmd } => verify::handle_verify_command(cmd.clone()).await,
            Command::Cloud { cmd } => {
                crate::cli::handlers::cloud::handle_cloud_command(cmd.clone()).await
            }
            Command::Login(args) => {
                let mut args = args.clone();
                if global_json {
                    args.json = true;
                }
                login::handle_login_cmd(args).await
            }
            Command::Auth { cmd } => login::handle_auth_cmd(cmd.clone()).await,
            Command::Logout { json } => login::handle_logout_cmd(global_json || *json).await,
            Command::Agent { cmd } => {
                crate::cli::handlers::agent_cli::handle_agent_command(cmd.clone()).await
            }
            Command::Plugin { cmd } => match cmd {
                PluginCommand::Install { name } => {
                    crate::cli::handlers::plugins::install_plugin(name.clone()).await
                }
                PluginCommand::List { json } => {
                    crate::cli::handlers::plugins::list_plugins(global_json || *json).await
                }
            },
            Command::MiniExpert { cmd } => {
                crate::cli::handlers::mini_experts::handle_mini_expert_command(cmd.clone()).await
            }
            Command::Scan { cmd } => {
                crate::cli::handlers::system_scan_cli::handle_scan_command(cmd.clone()).await
            }
            Command::License { cmd } => {
                crate::cli::commands::license::handle_license_command(cmd.clone()).await
            }
            Command::Memory { cmd } => memory::handle_memory_command(cmd.clone()).await,
            Command::Export {
                public,
                output,
                limit,
            } => {
                let base_url = resolve_base_url();
                let token = require_xavier_token()?;
                let client = enums::CLI_HTTP_CLIENT.clone();

                let limit = limit.unwrap_or(1000).clamp(1, 10000);
                println!(
                    "Exporting memories (public_only={}, limit={})...",
                    public, limit
                );
                let resp = client
                    .get(format!(
                        "{}/memory/export?public={}&limit={}",
                        base_url, public, limit
                    ))
                    .header("X-Xavier-Token", &token)
                    .send()
                    .await?;

                if resp.status().is_success() {
                    let docs: Vec<MemoryDocument> = resp.json().await?;
                    let json = serde_json::to_string_pretty(&docs)?;

                    if let Some(path) = output {
                        std::fs::write(path, json)?;
                        println!("✅ Exported {} memories to {}", docs.len(), path.display());
                    } else {
                        println!("{}", json);
                        println!("\n✅ Exported {} memories to stdout", docs.len());
                    }
                } else {
                    println!("❌ Export failed: {}", resp.text().await?);
                }
                Ok(())
            }
            Command::Maturity { cmd } => {
                xavier::maturity::cli::handle_maturity_command(cmd.clone()).await
            }
            Command::Health { cloud } => {
                crate::cli::handlers::system::handle_health_command(*cloud).await
            }
            Command::Improve { ci, cmd } => improve::handle_improve_command(*ci, cmd.clone()).await,
            Command::Regen { cmd } => regen::handle_regen_command(cmd.clone()).await,
            Command::Cleanup {
                dry_run,
                apply,
                days,
            } => cleanup::handle_cleanup(*dry_run, *apply, *days).await,
            Command::EncryptRecords { dry_run, apply } => {
                encrypt_records::handle_encrypt_records(*dry_run, *apply).await
            }
            Command::MirrorExport { out, limit, since } => {
                mirror::handle_mirror_export(out.clone(), *limit, since.clone()).await
            }
            Command::MirrorImport { input } => mirror::handle_mirror_import(input.clone()).await,
            Command::Capsule { cmd } => handle_capsule_command(cmd.clone()).await,
            Command::Airgap(args) => airgap::handle_airgap_command(args.clone()).await,
            Command::Skills { cmd } => handle_skills_command(cmd.clone()).await,
            Command::Service { cmd } => service::run_service_cmd(cmd).await,
            Command::Logs {
                since,
                grep,
                lines,
                follow,
                json,
            } => service::run_logs_cmd(since, grep, lines, *follow, global_json || *json).await,
            Command::Wiki { cmd } => wiki::handle_wiki_command(cmd.clone()).await,
        }
    }
}

/// Handle `xavier capsule push|pull` commands.
async fn handle_capsule_command(cmd: enums::CapsuleCommand) -> Result<()> {
    match cmd {
        enums::CapsuleCommand::Push {
            capsule_id,
            file,
            data,
            json,
        } => {
            let payload: Vec<u8> = if let Some(path) = file {
                tokio::fs::read(&path).await.map_err(|e| {
                    anyhow::anyhow!("cannot read capsule file '{}': {e}", path.display())
                })?
            } else if let Some(content) = data {
                content.into_bytes()
            } else {
                // If neither --file nor --data provided, check stdin or session/capsule fallback
                anyhow::bail!("Capsule push requires --file <path> or --data <string>");
            };

            let token = crate::mesh::cloud_node::upload_capsule(&capsule_id, &payload).await?;

            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "status": "ok",
                        "capsule_id": capsule_id,
                        "reference_token": token,
                        "size_bytes": payload.len(),
                    }))?
                );
            } else {
                println!("✅ Capsule uploaded to Cloudflare R2");
                println!("Reference: {token}");
            }
            Ok(())
        }
        enums::CapsuleCommand::Pull {
            capsule_id,
            output,
            json,
        } => {
            let data = crate::mesh::cloud_node::download_capsule(&capsule_id).await?;

            if let Some(dest) = output {
                tokio::fs::write(&dest, &data).await.map_err(|e| {
                    anyhow::anyhow!("cannot write to output file '{}': {e}", dest.display())
                })?;

                if json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "status": "ok",
                            "capsule_id": capsule_id,
                            "output_file": dest.display().to_string(),
                            "size_bytes": data.len(),
                        }))?
                    );
                } else {
                    println!("✅ Capsule downloaded and decrypted to {}", dest.display());
                }
            } else {
                if json {
                    let parsed: serde_json::Value = serde_json::from_slice(&data).unwrap_or_else(
                        |_| serde_json::json!({ "raw": String::from_utf8_lossy(&data) }),
                    );
                    println!("{}", serde_json::to_string_pretty(&parsed)?);
                } else {
                    let text = String::from_utf8_lossy(&data);
                    println!("{text}");
                }
            }
            Ok(())
        }
    }
}

/// Read and parse the skill manifest at `path`; blocking IO never runs on the async worker.
async fn read_skill_manifest(path: String) -> Result<xavier::context::SkillManifest> {
    tokio::task::spawn_blocking(move || {
        let content = std::fs::read_to_string(&path)
            .map_err(|e| anyhow::anyhow!("cannot read manifest '{path}': {e}"))?;
        xavier::context::SkillManifest::from_toml(&content)
            .map_err(|e| anyhow::anyhow!("invalid manifest '{path}': {e}"))
    })
    .await
    .map_err(|e| anyhow::anyhow!("manifest read task failed: {e}"))?
}

/// The policy allowlist and resolved roots come straight from the manifest's own declared
/// source/target directories (D5), matching the HTTP skill handlers in
/// `crate::cli::handlers::skills`.
fn skill_roots_and_policy(
    manifest: &xavier::context::SkillManifest,
) -> Result<(
    xavier::context::SkillResolvedRoots,
    xavier::context::SkillFsPolicy,
)> {
    let sources: Vec<std::path::PathBuf> = manifest
        .sources
        .values()
        .map(std::path::PathBuf::from)
        .collect();
    let targets: Vec<std::path::PathBuf> = manifest
        .targets
        .iter()
        .map(|t| std::path::PathBuf::from(&t.root))
        .collect();
    let policy = xavier::context::SkillFsPolicy::new(&sources, &targets)
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    let roots = xavier::context::SkillResolvedRoots {
        sources: manifest
            .sources
            .iter()
            .map(|(id, dir)| (id.clone(), std::path::PathBuf::from(dir)))
            .collect(),
        targets: manifest
            .targets
            .iter()
            .map(|t| (t.id.clone(), std::path::PathBuf::from(&t.root)))
            .collect(),
    };
    Ok((roots, policy))
}

/// `ApplyReport`/`RollbackReport` and their per-entry outcomes intentionally do not derive
/// `Serialize` in the controller crate, so render them to JSON here (mirrors
/// `crate::cli::handlers::skills::render_apply_report`/`render_rollback_report`).
fn entry_outcome_json(outcome: &xavier::context::EntryOutcome) -> serde_json::Value {
    use xavier::context::EntryOutcome;
    match outcome {
        EntryOutcome::Created => serde_json::json!({"kind": "created"}),
        EntryOutcome::Refreshed => serde_json::json!({"kind": "refreshed"}),
        EntryOutcome::Unchanged => serde_json::json!({"kind": "unchanged"}),
        EntryOutcome::SkippedConflict => serde_json::json!({
            "kind": "conflict",
            "detail": "destination is not controller-owned; remove or rename it, then plan again",
        }),
        EntryOutcome::BlockedSecret(summary) => serde_json::json!({
            "kind": "blocked_secret",
            "detail": format!(
                "publication blocked: {summary}; remove the secret from the source package, then plan again"
            ),
        }),
    }
}

fn render_apply_report(report: &xavier::context::ApplyReport) -> serde_json::Value {
    let applied: Vec<serde_json::Value> = report
        .applied
        .iter()
        .map(|(name, target, outcome)| {
            serde_json::json!({
                "name": name,
                "target": target,
                "outcome": entry_outcome_json(outcome),
            })
        })
        .collect();
    let removed: Vec<serde_json::Value> = report
        .removed
        .iter()
        .map(|(name, target)| serde_json::json!({"name": name, "target": target}))
        .collect();
    serde_json::json!({
        "tx_id": report.tx_id,
        "dry_run": report.dry_run,
        "applied": applied,
        "removed": removed,
    })
}

fn rollback_outcome_json(outcome: &xavier::context::RollbackOutcome) -> serde_json::Value {
    use xavier::context::RollbackOutcome;
    match outcome {
        RollbackOutcome::RestoredLink { to } => {
            serde_json::json!({"kind": "restored_link", "to": to.to_string_lossy()})
        }
        RollbackOutcome::RestoredCopy => serde_json::json!({"kind": "restored_copy"}),
        RollbackOutcome::Removed => serde_json::json!({"kind": "removed"}),
        RollbackOutcome::AlreadyRolledBack => serde_json::json!({"kind": "already_rolled_back"}),
        RollbackOutcome::Conflict(detail) => serde_json::json!({
            "kind": "conflict",
            "detail": format!("{detail}; left untouched, resolve manually then roll back again"),
        }),
    }
}

fn render_rollback_report(report: &xavier::context::RollbackReport) -> serde_json::Value {
    let entries: Vec<serde_json::Value> = report
        .entries
        .iter()
        .map(|(path, outcome)| {
            serde_json::json!({
                "path": path.to_string_lossy(),
                "outcome": rollback_outcome_json(outcome),
            })
        })
        .collect();
    serde_json::json!({"tx_id": report.tx_id, "dry_run": report.dry_run, "entries": entries})
}

/// `xavier skills plan|apply|rollback`: the skill controller's only mutation surface (D4).
/// This calls the controller directly rather than the HTTP handlers in
/// `crate::cli::handlers::skills`, so no new network mutation route is added (D6).
async fn handle_skills_command(cmd: enums::SkillsCommand) -> Result<()> {
    match cmd {
        enums::SkillsCommand::Usage => {
            let summary = tokio::task::spawn_blocking(|| {
                xavier::api::skills::usage_summary_blocking(
                    &xavier::api::skills::skill_usage_db_path(),
                )
            })
            .await
            .map_err(|e| anyhow::anyhow!("skill usage task failed: {e}"))?
            .map_err(|e| anyhow::anyhow!(e))?;
            println!("{}", serde_json::to_string_pretty(&summary)?);
            Ok(())
        }
        enums::SkillsCommand::Audit { manifest } => {
            let report = tokio::task::spawn_blocking(move || {
                xavier::api::skills::audit_manifest_blocking(std::path::Path::new(&manifest))
            })
            .await
            .map_err(|e| anyhow::anyhow!("audit task failed: {e}"))?
            .map_err(|e| anyhow::anyhow!(e))?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
        enums::SkillsCommand::Plan { manifest } => {
            let manifest = read_skill_manifest(manifest).await?;
            let (roots, policy) = skill_roots_and_policy(&manifest)?;
            let plan = xavier::context::build_skill_plan(&manifest, &policy, &roots)
                .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            println!("{}", serde_json::to_string_pretty(&plan)?);
            Ok(())
        }
        enums::SkillsCommand::Apply {
            manifest,
            plan,
            apply,
        } => {
            let plan_path = plan;
            let plan: xavier::context::ProjectionPlan = tokio::task::spawn_blocking({
                let plan_path = plan_path.clone();
                move || -> Result<xavier::context::ProjectionPlan> {
                    let content = std::fs::read_to_string(&plan_path)
                        .map_err(|e| anyhow::anyhow!("no saved plan at '{plan_path}': {e}"))?;
                    serde_json::from_str(&content).map_err(|e| {
                        anyhow::anyhow!("saved plan at '{plan_path}' is not valid: {e}")
                    })
                }
            })
            .await
            .map_err(|e| anyhow::anyhow!("plan read task failed: {e}"))??;
            let manifest = read_skill_manifest(manifest).await?;
            let (roots, policy) = skill_roots_and_policy(&manifest)?;
            let journal = xavier::context::SkillJournal::from_settings()
                .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            let tx_id = uuid::Uuid::new_v4().to_string();
            let dry_run = !apply;
            let report = tokio::task::spawn_blocking(move || {
                xavier::context::apply_skill_plan(
                    &plan, &manifest, &policy, &roots, &journal, &tx_id, dry_run,
                )
            })
            .await
            .map_err(|e| anyhow::anyhow!("apply task failed: {e}"))?
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            println!(
                "{}",
                serde_json::to_string_pretty(&render_apply_report(&report))?
            );
            Ok(())
        }
        enums::SkillsCommand::Rollback {
            manifest,
            tx_id,
            apply,
        } => {
            let manifest = read_skill_manifest(manifest).await?;
            let (_roots, policy) = skill_roots_and_policy(&manifest)?;
            let journal = xavier::context::SkillJournal::from_settings()
                .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            let dry_run = !apply;
            let report = tokio::task::spawn_blocking(move || {
                xavier::context::rollback_transaction(&journal, &policy, &tx_id, dry_run)
            })
            .await
            .map_err(|e| anyhow::anyhow!("rollback task failed: {e}"))?
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            println!(
                "{}",
                serde_json::to_string_pretty(&render_rollback_report(&report))?
            );
            Ok(())
        }
        enums::SkillsCommand::Gc {
            manifest,
            worktree,
            apply,
        } => {
            let _manifest = read_skill_manifest(manifest).await?;
            let journal = xavier::context::SkillJournal::from_settings()
                .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            let now = xavier::context::skill_controller::backup::current_timestamp();
            let worktree_path = std::path::PathBuf::from(worktree);
            if apply {
                let reports = tokio::task::spawn_blocking(move || {
                    let is_active = |task_id: &str| match journal.pending_transactions() {
                        Ok(pending) => task_has_pending_tx(&pending, task_id),
                        // Fail closed: if the journal cannot be read, treat the task as active
                        // so the gc never removes a worktree it could not verify.
                        Err(_) => true,
                    };
                    xavier::context::skill_controller::lease::cleanup_stale(
                        &journal,
                        std::path::Path::new(&worktree_path),
                        now,
                        is_active,
                    )
                    .map_err(|e| anyhow::anyhow!(e.to_string()))
                })
                .await
                .map_err(|e| anyhow::anyhow!("gc cleanup task failed: {e}"))??;
                let rendered: Vec<_> = reports.iter().map(render_rollback_report).collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "dry_run": false,
                        "reports": rendered,
                    }))?
                );
            } else {
                let stale = tokio::task::spawn_blocking(move || {
                    let is_active = |task_id: &str| match journal.pending_transactions() {
                        Ok(pending) => task_has_pending_tx(&pending, task_id),
                        // Fail closed: if the journal cannot be read, treat the task as active
                        // so the gc never removes a worktree it could not verify.
                        Err(_) => true,
                    };
                    xavier::context::skill_controller::lease::list_stale(
                        &journal,
                        std::path::Path::new(&worktree_path),
                        now,
                        is_active,
                    )
                    .map_err(|e| anyhow::anyhow!(e.to_string()))
                })
                .await
                .map_err(|e| anyhow::anyhow!("gc list task failed: {e}"))??;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "dry_run": true,
                        "stale_tasks": stale,
                    }))?
                );
            }
            Ok(())
        }
    }
}

/// True when a pending journal transaction targets the task's own `eph-{task_id}`
/// path component (an exact component match, so `eph-task2` never marks `task`).
fn task_has_pending_tx(
    pending: &[xavier::context::skill_controller::state::TransactionRecord],
    task_id: &str,
) -> bool {
    xavier::context::skill_controller::lease::task_has_pending_tx(pending, task_id)
}

#[cfg(test)]
mod skills_command_tests {
    #[test]
    fn gc_task_activity_matches_the_exact_task_component() {
        use xavier::context::skill_controller::backup::BackupKind;
        use xavier::context::skill_controller::state::{
            JournalAction, JournalEntry, TransactionRecord, TransactionState,
        };
        let tx = |path: &str| TransactionRecord {
            id: "tx".into(),
            state: TransactionState::Pending,
            created_at: 0,
            updated_at: 0,
            entries: vec![JournalEntry {
                target_path: std::path::PathBuf::from(path),
                action: JournalAction::Remove,
                prior_state: BackupKind::Absent,
                owned_hash: None,
            }],
        };
        let pending = vec![tx("/wt/.skills/eph-task2/SKILL.md")];
        assert!(task_has_pending_tx(&pending, "task2"));
        assert!(!task_has_pending_tx(&pending, "task"));
        assert!(!task_has_pending_tx(&[], "task2"));
    }

    use super::*;
    use clap::CommandFactory;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    #[test]
    fn skills_help_lists_plan_apply_rollback() {
        let cli = crate::cli::state::Cli::command();
        let skills = cli
            .get_subcommands()
            .find(|c| c.get_name() == "skills")
            .expect("skills subcommand is registered");
        let names: Vec<&str> = skills.get_subcommands().map(|c| c.get_name()).collect();
        assert!(names.contains(&"usage"), "missing usage: {names:?}");
        assert!(names.contains(&"audit"), "missing audit: {names:?}");
        assert!(names.contains(&"plan"), "missing plan: {names:?}");
        assert!(names.contains(&"apply"), "missing apply: {names:?}");
        assert!(names.contains(&"rollback"), "missing rollback: {names:?}");
        assert!(names.contains(&"gc"), "missing gc: {names:?}");
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn skills_usage_reads_locally_without_creating_db() {
        let tmp = TempDir::new().unwrap();
        let previous = std::env::var_os("XAVIER_DATA_DIR");
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(value) => std::env::set_var("XAVIER_DATA_DIR", value),
                    None => std::env::remove_var("XAVIER_DATA_DIR"),
                }
            }
        }
        let _restore = Restore(previous);
        std::env::set_var("XAVIER_DATA_DIR", tmp.path());
        handle_skills_command(enums::SkillsCommand::Usage)
            .await
            .unwrap();
        assert!(!xavier::api::skills::skill_usage_db_path().exists());
    }

    fn write_package(source: &Path, name: &str) {
        let dir = source.join(name);
        fs::create_dir_all(&dir).expect("mkdir package");
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\n---\n\nBody.\n"),
        )
        .expect("write SKILL.md");
    }

    fn manifest_toml(source: &Path, target: &Path) -> String {
        format!(
            "version = 1\n[sources]\ncanonical = \"{}\"\n\
             [[targets]]\nid = \"t1\"\ntools = [\"codex\"]\nroot = \"{}\"\nmode = \"symlink\"\n\
             [[placements]]\nsource = \"canonical\"\npath = \"demo\"\nname = \"demo\"\ntargets = [\"t1\"]\n",
            source.display(),
            target.display(),
        )
    }

    #[tokio::test]
    async fn skills_audit_reports_without_writing_and_rejects_missing_manifest() {
        let tmp = TempDir::new().expect("tmp");
        let source = tmp.path().join("store");
        let target = tmp.path().join("tools/skills");
        fs::create_dir_all(&target).expect("mkdir target");
        write_package(&source, "demo");
        let manifest_path = tmp.path().join("manifest.toml");
        let manifest = manifest_toml(&source, &target);
        fs::write(&manifest_path, &manifest).expect("write manifest");
        let skill_path = source.join("demo/SKILL.md");
        let before = fs::read(&skill_path).expect("read skill");
        handle_skills_command(enums::SkillsCommand::Audit {
            manifest: manifest_path.to_string_lossy().into_owned(),
        })
        .await
        .expect("audit");
        assert_eq!(fs::read(&skill_path).expect("read skill"), before);
        assert_eq!(
            fs::read_to_string(&manifest_path).expect("read manifest"),
            manifest
        );
        assert_eq!(fs::read_dir(&target).expect("read target").count(), 0);
        assert!(handle_skills_command(enums::SkillsCommand::Audit {
            manifest: tmp
                .path()
                .join("missing.toml")
                .to_string_lossy()
                .into_owned(),
        })
        .await
        .is_err());
    }

    #[tokio::test]
    async fn skills_plan_writes_nothing() {
        let tmp = TempDir::new().expect("tmp");
        let source = tmp.path().join("store");
        let target = tmp.path().join("tools/skills");
        fs::create_dir_all(&source).expect("mkdir source");
        fs::create_dir_all(&target).expect("mkdir target");
        write_package(&source, "demo");
        let manifest_path = tmp.path().join("manifest.toml");
        fs::write(&manifest_path, manifest_toml(&source, &target)).expect("write manifest");

        handle_skills_command(enums::SkillsCommand::Plan {
            manifest: manifest_path.to_string_lossy().into_owned(),
        })
        .await
        .expect("plan succeeds");

        assert!(
            fs::read_dir(&target).expect("read target").next().is_none(),
            "plan must not write to the target root"
        );
    }

    #[tokio::test]
    async fn skills_apply_defaults_to_dry_run_then_rollback_round_trips() {
        let _guard = crate::context::skill_registry::env_lock().lock().await;
        let previous_data_dir = std::env::var("XAVIER_DATA_DIR").ok();

        let tmp = TempDir::new().expect("tmp");
        std::env::set_var("XAVIER_DATA_DIR", tmp.path().join("journal"));

        let source = tmp.path().join("store");
        let target = tmp.path().join("tools/skills");
        fs::create_dir_all(&source).expect("mkdir source");
        fs::create_dir_all(&target).expect("mkdir target");
        write_package(&source, "demo");
        let manifest_path = tmp.path().join("manifest.toml");
        fs::write(&manifest_path, manifest_toml(&source, &target)).expect("write manifest");

        let manifest_obj = read_skill_manifest(manifest_path.to_string_lossy().into_owned())
            .await
            .expect("read manifest");
        let (roots, policy) = skill_roots_and_policy(&manifest_obj).expect("roots and policy");
        let plan =
            xavier::context::build_skill_plan(&manifest_obj, &policy, &roots).expect("build plan");
        let plan_path = tmp.path().join("plan.json");
        fs::write(
            &plan_path,
            serde_json::to_string(&plan).expect("serialize plan"),
        )
        .expect("write plan");

        let dest = target.join("demo");

        handle_skills_command(enums::SkillsCommand::Apply {
            manifest: manifest_path.to_string_lossy().into_owned(),
            plan: plan_path.to_string_lossy().into_owned(),
            apply: false,
        })
        .await
        .expect("dry-run apply succeeds");
        assert!(
            fs::symlink_metadata(&dest).is_err(),
            "apply without --apply must not mutate the target (D4)"
        );

        handle_skills_command(enums::SkillsCommand::Apply {
            manifest: manifest_path.to_string_lossy().into_owned(),
            plan: plan_path.to_string_lossy().into_owned(),
            apply: true,
        })
        .await
        .expect("apply succeeds");
        assert!(
            fs::symlink_metadata(&dest)
                .expect("dest metadata")
                .file_type()
                .is_symlink(),
            "apply --apply must publish an owned symlink"
        );

        let journal = xavier::context::SkillJournal::from_settings().expect("journal");
        let tx_id = journal
            .list_transactions()
            .expect("list transactions")
            .into_iter()
            .next()
            .expect("one transaction recorded")
            .id;

        handle_skills_command(enums::SkillsCommand::Rollback {
            manifest: manifest_path.to_string_lossy().into_owned(),
            tx_id: tx_id.clone(),
            apply: false,
        })
        .await
        .expect("dry-run rollback succeeds");
        assert!(
            fs::symlink_metadata(&dest).is_ok(),
            "rollback without --apply must not mutate the target (D4)"
        );

        handle_skills_command(enums::SkillsCommand::Rollback {
            manifest: manifest_path.to_string_lossy().into_owned(),
            tx_id,
            apply: true,
        })
        .await
        .expect("apply rollback succeeds");
        assert!(
            fs::symlink_metadata(&dest).is_err(),
            "apply rollback must remove the entry created by apply (D14)"
        );

        match previous_data_dir {
            Some(v) => std::env::set_var("XAVIER_DATA_DIR", v),
            None => std::env::remove_var("XAVIER_DATA_DIR"),
        }
    }

    #[test]
    fn adopt_requires_dry_run_flag() {
        use crate::cli::Cli;
        use clap::Parser;
        let parsed = Cli::try_parse_from(["xavier", "repo", "adopt"]);
        assert!(parsed.is_ok());
        if let Ok(Cli {
            cmd:
                Some(Command::Repo {
                    cmd: RepoCommand::Adopt { dry_run, .. },
                }),
            ..
        }) = parsed
        {
            assert!(!dry_run);
        } else {
            panic!("expected RepoCommand::Adopt");
        }

        let parsed_dry = Cli::try_parse_from(["xavier", "repo", "adopt", "--dry-run"]);
        assert!(parsed_dry.is_ok());
        if let Ok(Cli {
            cmd:
                Some(Command::Repo {
                    cmd: RepoCommand::Adopt { dry_run, .. },
                }),
            ..
        }) = parsed_dry
        {
            assert!(dry_run);
        } else {
            panic!("expected RepoCommand::Adopt with dry_run=true");
        }
    }

    #[test]
    fn pack_memory_flag_defaults_to_false() {
        use crate::cli::Cli;
        use clap::Parser;
        let parsed = Cli::try_parse_from(["xavier", "repo", "pack"]);
        assert!(parsed.is_ok());
        if let Ok(Cli {
            cmd:
                Some(Command::Repo {
                    cmd: RepoCommand::Pack { args },
                }),
            ..
        }) = parsed
        {
            assert!(!args.memory);
        } else {
            panic!("expected RepoCommand::Pack");
        }

        let parsed_mem = Cli::try_parse_from(["xavier", "repo", "pack", "--memory"]);
        assert!(parsed_mem.is_ok());
        if let Ok(Cli {
            cmd:
                Some(Command::Repo {
                    cmd: RepoCommand::Pack { args },
                }),
            ..
        }) = parsed_mem
        {
            assert!(args.memory);
        } else {
            panic!("expected RepoCommand::Pack with memory=true");
        }
    }

    #[tokio::test]
    async fn adopt_without_dry_run_bails() {
        use crate::cli::Cli;
        use clap::Parser;
        let cli = Cli::try_parse_from(["xavier", "repo", "adopt"]).expect("parse");
        let result = cli.run().await;
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("without --dry-run is not available"));
    }

    #[tokio::test]
    async fn adopt_with_nonexistent_root_bails() {
        use crate::cli::Cli;
        use clap::Parser;
        let cli = Cli::try_parse_from([
            "xavier",
            "repo",
            "adopt",
            "--dry-run",
            "--root",
            "/path/that/does/not/exist/for/sure/12345",
        ])
        .expect("parse");
        let result = cli.run().await;
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("repository root does not exist"));
    }
}

#[cfg(test)]
mod index_command_tests {
    use axum::{http::StatusCode, routing::get, Router};
    use clap::Parser;

    /// `xavier index status` against a daemon answering `status`: the command
    /// must fail (non-zero exit from `main`) and say what the server said.
    async fn run_index_status(status: StatusCode, body: &'static str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = Router::new().route("/code/stats", get(move || async move { (status, body) }));
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        std::env::set_var("XAVIER_URL", format!("http://{addr}"));
        std::env::set_var("XAVIER_TOKEN", "index-status-test");
        let cli = crate::cli::Cli::try_parse_from(["xavier", "index", "status"]).expect("parse");
        cli.run().await.expect_err("non-2xx must fail").to_string()
    }

    #[tokio::test]
    async fn index_status_404_and_500_fail_with_distinct_messages() {
        let _env = crate::settings::tests::TempEnv::new();
        let nf = run_index_status(StatusCode::NOT_FOUND, "no such route").await;
        let se = run_index_status(StatusCode::INTERNAL_SERVER_ERROR, "index locked").await;
        assert!(
            nf.contains("HTTP 404") && nf.contains("no such route"),
            "{nf}"
        );
        assert!(
            se.contains("HTTP 500") && se.contains("index locked"),
            "{se}"
        );
        assert_ne!(nf.lines().next(), se.lines().next());
    }

    #[tokio::test]
    async fn index_status_fails_on_missing_index() {
        let _env = crate::settings::tests::TempEnv::new();
        let err = run_index_status(
            StatusCode::OK,
            r#"{"status":"ok","total_files":0,"total_symbols":0,"degraded":true,"degraded_reason":"missing"}"#,
        )
        .await;
        assert!(err.contains("not usable (missing)"), "{err}");
    }
}

#[cfg(test)]
mod global_json_command_tests {
    use axum::{
        http::StatusCode,
        routing::{get, post},
        Json, Router,
    };
    use clap::Parser;

    async fn spawn_mock_daemon(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn core_commands_succeed_with_global_json_before_and_after() {
        let _env = crate::settings::tests::TempEnv::new();
        let base = spawn_mock_daemon(
            Router::new()
                .route(
                    "/memory/search",
                    post(|| async {
                        Json(serde_json::json!({
                            "status": "ok",
                            "query": "rust",
                            "count": 1,
                            "results": [{"id": "m1", "content": "rust memory", "score": 0.9}]
                        }))
                    }),
                )
                .route(
                    "/memory/add",
                    post(|| async {
                        Json(serde_json::json!({
                            "status": "ok",
                            "id": "m2"
                        }))
                    }),
                )
                .route(
                    "/memory/stats",
                    get(|| async {
                        Json(serde_json::json!({
                            "status": "ok",
                            "document_count": 42
                        }))
                    }),
                )
                .route(
                    "/v1/nav/ls",
                    get(|| async {
                        Json(serde_json::json!({
                            "path": "/",
                            "entries": [{"name": "notes", "path": "/notes", "is_dir": true, "is_doc": false}]
                        }))
                    }),
                ),
        )
        .await;
        std::env::set_var("XAVIER_URL", &base);
        std::env::set_var("XAVIER_TOKEN", "global-json-test");

        for argv in [
            &["xavier", "--json", "search", "rust"][..],
            &["xavier", "search", "rust", "--agent"][..],
            &["xavier", "--json", "add", "remember this"][..],
            &["xavier", "add", "remember this", "--agent"][..],
            &["xavier", "--json", "stats"][..],
            &["xavier", "stats", "--agent"][..],
            &["xavier", "--json", "ls"][..],
            &["xavier", "ls", "--agent"][..],
        ] {
            let cli = crate::cli::Cli::try_parse_from(argv)
                .unwrap_or_else(|e| panic!("failed to parse {:?}: {e}", argv));
            assert!(cli.json_output(), "expected json_output for {:?}", argv);
            cli.run()
                .await
                .unwrap_or_else(|e| panic!("command {:?} failed: {e}", argv));
        }
    }

    #[tokio::test]
    async fn core_commands_propagate_auth_error_for_json_error_envelope() {
        let _env = crate::settings::tests::TempEnv::new();
        let base = spawn_mock_daemon(
            Router::new()
                .route(
                    "/memory/search",
                    post(|| async { (StatusCode::UNAUTHORIZED, "bad token") }),
                )
                .route(
                    "/memory/stats",
                    get(|| async { (StatusCode::UNAUTHORIZED, "bad token") }),
                )
                .route(
                    "/v1/nav/ls",
                    get(|| async { (StatusCode::UNAUTHORIZED, "bad token") }),
                ),
        )
        .await;
        std::env::set_var("XAVIER_URL", &base);
        std::env::set_var("XAVIER_TOKEN", "bad-token");

        for argv in [
            &["xavier", "--json", "search", "rust"][..],
            &["xavier", "--json", "stats"][..],
            &["xavier", "--json", "ls"][..],
        ] {
            let cli = crate::cli::Cli::try_parse_from(argv).expect("parse");
            let err = cli.run().await.expect_err("401 must fail");
            let (code, exit_code) = crate::cli::commands::response::classify_cli_error(&err);
            assert_eq!(code, "AUTH_FAILED");
            assert_eq!(exit_code, 3);
        }
    }
}
