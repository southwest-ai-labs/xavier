//! U7 test group root: several integration test crates compiled into one binary.
//! Each module is an unchanged file under tests/, included with #[path]; the module
//! name is the former [[test]] target name, so nextest test names keep that prefix.
//! Feature-gated files keep their own #![cfg(feature)] semantics via the outer #[cfg].

// Grouped files share helper modules and keep per-file helpers that a single crate may not use.
#![allow(dead_code, clippy::duplicate_mod, clippy::module_inception)]

xavier::isolate_test_process!();

#[path = "memory_fts_check_e2e.rs"]
mod memory_fts_check_e2e;
#[path = "memory_fts_rebuild_e2e.rs"]
mod memory_fts_rebuild_e2e;

#[path = "espacio_isolation_e2e.rs"]
mod espacio_isolation_e2e;

#[path = "espacio_isolation_memory.rs"]
mod espacio_isolation_memory;

#[path = "espacio_links.rs"]
mod espacio_links;

#[path = "espacio_memory_encryption.rs"]
mod espacio_memory_encryption;

#[path = "espacio_production_router.rs"]
mod espacio_production_router;

#[path = "espacio_space_paths.rs"]
mod espacio_space_paths;

#[path = "fsearch_port_metrics.rs"]
mod fsearch_port_metrics;

#[cfg(feature = "data-commons")]
#[path = "e2e/governance_e2e.rs"]
mod governance_e2e;

#[path = "guardian_truth_test.rs"]
mod guardian_truth_test;

#[path = "headless_api_test.rs"]
mod headless_api_test;

#[path = "headless_chat_test.rs"]
mod headless_chat_test;

#[path = "headless_unsupported_contract_e2e.rs"]
mod headless_unsupported_contract_e2e;

#[path = "health_test.rs"]
mod health_test;

#[path = "hormer_e2e.rs"]
mod hormer_e2e;

#[path = "hormer_integration.rs"]
mod hormer_integration;

#[path = "skill_ephemeral_lifecycle.rs"]
mod skill_ephemeral_lifecycle;

#[path = "skill_drift_audit_e2e.rs"]
mod skill_drift_audit_e2e;

#[path = "skill_store_config_e2e.rs"]
mod skill_store_config_e2e;

#[path = "skill_usage_telemetry_e2e.rs"]
mod skill_usage_telemetry_e2e;

#[path = "skill_registry_unify_parity_e2e.rs"]
mod skill_registry_unify_parity_e2e;

#[path = "skill_production_routes_e2e.rs"]
mod skill_production_routes_e2e;

#[path = "skill_cli_e2e.rs"]
mod skill_cli_e2e;

pub static SUITE_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[path = "cli_add_path_e2e.rs"]
mod cli_add_path_e2e;

#[path = "core_smoke_cli_e2e.rs"]
mod core_smoke_cli_e2e;

#[path = "skill_dispatch_ephemeral_e2e.rs"]
mod skill_dispatch_ephemeral_e2e;
