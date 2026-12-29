//! U7 test group root: several integration test crates compiled into one binary.
//! Each module is an unchanged file under tests/, included with #[path]; the module
//! name is the former [[test]] target name, so nextest test names keep that prefix.
//! Feature-gated files keep their own #![cfg(feature)] semantics via the outer #[cfg].

// Grouped files share helper modules and keep per-file helpers that a single crate may not use.
#![allow(dead_code, clippy::duplicate_mod, clippy::module_inception)]

xavier::isolate_test_process!();

#[path = "telecom_packet_fuzz_test.rs"]
mod telecom_packet_fuzz_test;

#[path = "telecom_simulation_test.rs"]
mod telecom_simulation_test;

#[cfg(feature = "telegram")]
#[path = "e2e/telegram_bot_e2e.rs"]
mod telegram_bot_e2e;

#[path = "telemetry_anonymizer_edge_test.rs"]
mod telemetry_anonymizer_edge_test;

#[path = "telemetry_anonymizer_test.rs"]
mod telemetry_anonymizer_test;

#[path = "test_cross_encoder.rs"]
mod test_cross_encoder;

#[path = "test_hc_e2e.rs"]
mod test_hc_e2e;

#[path = "test_humanchallenge.rs"]
mod test_humanchallenge;

#[cfg(feature = "maloca")]
#[path = "test_maloca_auth_gate.rs"]
mod test_maloca_auth_gate;

#[cfg(feature = "maloca")]
#[path = "test_maloca_http_e2e.rs"]
mod test_maloca_http_e2e;

#[path = "test_mesh_keystore.rs"]
mod test_mesh_keystore;

// Shim: src/notifications/db.rs (included by test_notifications_db) uses crate::storage.
mod storage {
    pub use xavier::storage::pragma::apply_pragmas;
}

#[allow(unused_imports)]
#[path = "test_notifications_db.rs"]
mod test_notifications_db;

#[path = "test_search_noise_and_get.rs"]
mod test_search_noise_and_get;

#[path = "search_filter_parity_e2e.rs"]
mod search_filter_parity_e2e;

#[path = "server_health_routes_e2e.rs"]
mod server_health_routes_e2e;

#[path = "server_system_usage_e2e.rs"]
mod server_system_usage_e2e;

#[path = "server_notifications_routes_e2e.rs"]
mod server_notifications_routes_e2e;

#[cfg(feature = "enterprise")]
#[path = "server_plugins_routes_e2e.rs"]
mod server_plugins_routes_e2e;

#[path = "codegraph_routes_e2e.rs"]
mod codegraph_routes_e2e;

#[path = "security_auth2_router_e2e.rs"]
mod security_auth2_router_e2e;

#[path = "security_clavis_router_e2e.rs"]
mod security_clavis_router_e2e;

#[path = "security_secret_mcp_router_e2e.rs"]
mod security_secret_mcp_router_e2e;

#[path = "nav_routes_e2e.rs"]
mod nav_routes_e2e;

#[path = "agents_routes_e2e.rs"]
mod agents_routes_e2e;

#[path = "sessions_context_routes_e2e.rs"]
mod sessions_context_routes_e2e;
