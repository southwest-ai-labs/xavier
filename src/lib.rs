//! Xavier - Cognitive Memory System
#![deny(unsafe_code)]
#![allow(clippy::vec_init_then_push)]
#![allow(clippy::useless_format)]
#![allow(clippy::needless_borrow)]
#![allow(clippy::manual_clamp)]
#![allow(clippy::new_without_default)]
#![allow(clippy::redundant_clone)]
//!
//! A cognitive memory system with agent runtime, task management, and native UI.

extern crate self as xavier;
extern crate self as xavier_lib;

pub mod agents;
pub mod api;
pub mod auth2;
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod auto_improvement;
pub mod billing;
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod checkpoint;
#[cfg(feature = "chronicle")]
pub mod chronicle;
pub mod clavis;
#[allow(dead_code, reason = "legacy module pending dead-code cleanup")]
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod cli;
#[allow(dead_code, reason = "legacy module pending dead-code cleanup")]
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod codebase;
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod collections;
pub mod consistency;
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod consolidation;
#[allow(dead_code, reason = "legacy module pending dead-code cleanup")]
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod context;
#[allow(dead_code, reason = "legacy module pending dead-code cleanup")]
pub mod coordination;
pub mod crypto;
pub mod curation;
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
#[cfg(feature = "data-commons")]
pub mod data_commons;
#[allow(dead_code, reason = "legacy module pending dead-code cleanup")]
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod documents;
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod drive;
#[allow(dead_code, reason = "legacy module pending dead-code cleanup")]
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod embedding;
pub mod enterprise;
pub mod error;
#[allow(dead_code, reason = "legacy module pending dead-code cleanup")]
pub mod espacio;
pub mod explain;
#[cfg(feature = "data-commons")]
pub mod governance;
pub mod health;
#[cfg(feature = "experimental-humanchallenge")]
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod humanchallenge;
pub mod kernel;
pub mod keystore;
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
#[cfg(feature = "maloca")]
pub mod maloca;
#[cfg(feature = "market-v2")]
#[allow(dead_code, reason = "legacy module pending dead-code cleanup")]
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod market_v2;
#[allow(dead_code, reason = "legacy module pending dead-code cleanup")]
pub mod maturity;
#[allow(dead_code, reason = "legacy module pending dead-code cleanup")]
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod memory;
#[allow(dead_code, reason = "legacy module pending dead-code cleanup")]
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod mesh;
pub mod messaging;
pub mod middleware;
pub mod node_identity;
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod nodes;
pub mod notifications;
pub mod observability;
#[cfg(feature = "pageindex")]
pub mod pageindex_glue;
#[cfg(any(feature = "data-commons", feature = "market-v2"))]
pub mod polygon_anchor;
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod rag;
pub mod recovery;
pub mod retrieval;
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod scheduler;
pub mod search;
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod secrets;
#[allow(dead_code, reason = "legacy module pending dead-code cleanup")]
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod security;
pub mod self_manage;
#[allow(dead_code, reason = "legacy module pending dead-code cleanup")]
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod server;
pub mod session;
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod settings;
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod storage;
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod sync;
pub mod system;
#[allow(dead_code, reason = "legacy module pending dead-code cleanup")]
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod tasks;
#[cfg(feature = "experimental-telecom")]
#[allow(dead_code, reason = "legacy module pending dead-code cleanup")]
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod telecom;
#[cfg(feature = "telegram")]
pub mod telegram;
pub mod test_support;
pub use xavier_test_sandbox::isolate_test_process;
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod tgd;
pub mod tools;
#[cfg(feature = "experimental-training")]
pub mod training;
pub mod ui;
pub mod utils;
#[allow(dead_code, reason = "legacy module pending dead-code cleanup")]
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod verification;
#[allow(dead_code, reason = "legacy module pending dead-code cleanup")]
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod wiki;
pub mod workspace;

// Hexagonal architecture modules
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod adapters;
pub mod app;
#[allow(
    unused_imports,
    reason = "legacy module pending unused-imports cleanup"
)]
pub mod domain;
pub mod ports;
pub mod time;

#[cfg(all(unix, any(test, feature = "test-utils")))]
#[allow(dead_code, reason = "legacy module pending dead-code cleanup")]
pub mod packaging_contract;

use std::sync::Arc;

use memory::file_indexer::FileIndexer;
use workspace::WorkspaceRegistry;

use crate::app::security_service::SecurityService;

/// Application state for HTTP server
#[derive(Clone)]
pub struct AppState {
    pub workspace_registry: Arc<WorkspaceRegistry>,
    pub code_indexer: Arc<code_graph::indexer::Indexer>,
    pub code_query: Arc<code_graph::query::QueryEngine>,
    pub code_db: Arc<code_graph::db::CodeGraphDB>,
    pub indexer: FileIndexer,
    pub agent_indexer: crate::memory::agent_indexer::AgentIndexer,
    pub security_service: Arc<SecurityService>,
    pub code_graph_dump_path: Option<std::path::PathBuf>,
    /// Telecom MCP backend; `None` when the daemon could not open its telecom store.
    #[cfg(feature = "experimental-telecom")]
    pub telecom: Option<Arc<tokio::sync::RwLock<telecom::mcp_tools::TelecomMcpRegistry>>>,
    #[cfg(not(feature = "experimental-telecom"))]
    pub telecom: Option<()>,
}

impl AppState {
    /// Returns true if telecom subsystem is available and configured on this state.
    pub fn has_telecom(&self) -> bool {
        #[cfg(feature = "experimental-telecom")]
        {
            self.telecom.is_some()
        }
        #[cfg(not(feature = "experimental-telecom"))]
        {
            false
        }
    }
}
