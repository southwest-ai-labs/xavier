//! Xavier - Cognitive Memory System
#![deny(unsafe_code)]
#![allow(unused_imports)]
#![allow(dead_code)]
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

pub mod a2a;
pub mod agents;
pub mod api;
pub mod auth2;
pub mod auto_improvement;
pub mod billing;
pub mod checkpoint;
pub mod chronicle;
pub mod clavis;
pub mod cli;
pub mod codebase;
pub mod collections;
pub mod consistency;
pub mod consolidation;
pub mod context;
pub mod coordination;
pub mod crypto;
pub mod curation;
pub mod data_commons;
pub mod documents;
pub mod drive;
pub mod embedding;
pub mod enterprise;
pub mod error;
pub mod espacio;
pub mod explain;
pub mod governance;
pub mod health;
#[cfg(feature = "experimental-humanchallenge")]
pub mod humanchallenge;
pub mod kernel;
pub mod keystore;
pub mod maloca;
#[cfg(feature = "market-v2")]
pub mod market_v2;
pub mod maturity;
#[cfg(feature = "media-share")]
pub mod media_share;
pub mod memory;
pub mod mesh;
pub mod messaging;
pub mod middleware;
pub mod node_identity;
pub mod nodes;
pub mod notifications;
pub mod observability;
#[cfg(feature = "pageindex")]
pub mod pageindex_glue;
pub mod polygon_anchor;
pub mod rag;
pub mod recovery;
pub mod retrieval;
pub mod scheduler;
pub mod search;
pub mod secrets;
pub mod security;
pub mod self_manage;
pub mod server;
pub mod session;
pub mod settings;
pub mod storage;
pub mod sync;
pub mod system;
pub mod tasks;
#[cfg(feature = "experimental-telecom")]
pub mod telecom;
#[cfg(feature = "telegram")]
pub mod telegram;
pub mod test_support;
pub mod tgd;
pub mod tools;
#[cfg(feature = "experimental-training")]
pub mod training;
pub mod ui;
pub mod utils;
pub mod verification;
pub mod wiki;
pub mod workspace;

// Hexagonal architecture modules
pub mod adapters;
pub mod app;
pub mod domain;
pub mod ports;
pub mod time;

#[cfg(all(unix, any(test, feature = "test-utils")))]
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
