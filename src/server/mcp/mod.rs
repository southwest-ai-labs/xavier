//! MCP (Model Context Protocol) server module
//!
//! Aggregates and re-exports the sub-modules within this module,
//! providing the public API surface for module consumers.
pub mod auth;
pub mod metadata_redact;
pub mod server;
pub mod session;
pub mod telecom_tools;
#[cfg(feature = "v1-audit")]
pub mod tools_audit;
pub mod tools_context;
pub mod tools_core;
pub mod tools_expert;
pub mod tools_memory;
#[cfg(feature = "pageindex")]
pub mod tools_pageindex;
pub mod tools_query;
pub mod tools_secrets;
pub mod tools_wiki;
pub mod transport;
pub mod types;

pub use server::*;
pub use session::*;
pub use transport::*;
pub use types::*;
#[cfg(test)]
pub mod progressive;
#[cfg(test)]
pub mod regression_token_savings;
#[cfg(test)]
pub mod tests;
