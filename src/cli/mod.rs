//! Command-line interface module
//!
//! Aggregates and re-exports the sub-modules within this module,
//! providing the public API surface for module consumers.
pub mod code_dump;
pub mod codegraph_sync;
pub mod codegraph_watch;
pub mod commands;
pub(crate) mod config;
pub mod handlers;
pub mod http_setup;
pub mod maloca_wiring;
pub(crate) mod mcp;
pub mod mcp_installer;
pub mod onboarding;
pub mod proxy;
pub(crate) mod security;
pub mod server;
pub mod state;
#[cfg(test)]
mod tests;
pub mod types;
pub(crate) mod utils;
pub mod websocket;

pub use commands::Command;
pub use config::validate_xavier_data_dir_env;
pub use state::Cli;
