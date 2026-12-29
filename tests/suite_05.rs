//! U7 test group root: several integration test crates compiled into one binary.
//! Each module is an unchanged file under tests/, included with #[path]; the module
//! name is the former [[test]] target name, so nextest test names keep that prefix.
//! Feature-gated files keep their own #![cfg(feature)] semantics via the outer #[cfg].

// Grouped files share helper modules and keep per-file helpers that a single crate may not use.
#![allow(dead_code, clippy::duplicate_mod, clippy::module_inception)]

xavier::isolate_test_process!();

#[path = "cloud_provision_and_sync_e2e.rs"]
mod cloud_provision_and_sync_e2e;

#[path = "e2e/hormer_navigation_e2e.rs"]
mod hormer_navigation_e2e;

#[path = "hormer_scale.rs"]
mod hormer_scale;

#[path = "http_auth_edge_test.rs"]
mod http_auth_edge_test;

#[path = "http_error_status_parity_e2e.rs"]
mod http_error_status_parity_e2e;

#[path = "http_pressure_wave20.rs"]
mod http_pressure_wave20;

#[path = "improve_bounded_cli_test.rs"]
mod improve_bounded_cli_test;

#[path = "ingest_cursor_d7_tests.rs"]
mod ingest_cursor_d7_tests;

#[path = "integration.rs"]
mod integration;

#[path = "issue_executor_bridge_test.rs"]
mod issue_executor_bridge_test;

#[cfg(feature = "data-commons")]
#[path = "ivn_api.rs"]
mod ivn_api;

#[cfg(feature = "data-commons")]
#[path = "ivn_karma.rs"]
mod ivn_karma;

#[cfg(feature = "data-commons")]
#[path = "ivn_marketplace_authorization.rs"]
mod ivn_marketplace_authorization;

#[cfg(feature = "data-commons")]
#[path = "ivn_storage_persistence.rs"]
mod ivn_storage_persistence;

#[cfg(feature = "data-commons")]
#[path = "ivn_verdict.rs"]
mod ivn_verdict;

#[path = "kernel_mcp_test.rs"]
mod kernel_mcp_test;

#[path = "skill_drift_audit.rs"]
mod skill_drift_audit;

#[cfg(feature = "maloca")]
#[path = "maloca_governance_wiring_e2e.rs"]
mod maloca_governance_wiring_e2e;

#[cfg(feature = "maloca")]
#[path = "maloca_roadmap_route_e2e.rs"]
mod maloca_roadmap_route_e2e;

#[cfg(feature = "maloca")]
#[path = "maloca_wiring_routes_e2e.rs"]
mod maloca_wiring_routes_e2e;

#[cfg(feature = "maloca")]
#[path = "maloca_models_unsupported_e2e.rs"]
mod maloca_models_unsupported_e2e;

#[cfg(feature = "maloca")]
#[path = "maloca_store_atomic_persist_e2e.rs"]
mod maloca_store_atomic_persist_e2e;

#[cfg(feature = "maloca")]
#[path = "maloca_governance_rules_e2e.rs"]
mod maloca_governance_rules_e2e;
