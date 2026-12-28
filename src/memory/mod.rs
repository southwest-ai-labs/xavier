//! Core memory module for cognitive storage
//!
//! Aggregates and re-exports the sub-modules within this module,
//! providing the public API surface for module consumers.
pub mod access;
pub mod agent_indexer;
pub mod agent_scanner;
pub mod antigravity_importer;
pub mod belief_graph;
pub mod bridge;
pub mod checkpoint_summary;
pub mod cloud_sync;
pub mod codex_importer;
pub mod compression;
pub mod connection_provider;
pub mod decay;
pub mod embedder;
pub mod entities;
pub mod entity_graph;
pub mod episodic;
pub mod fallback_store;
pub mod file_indexer;
pub mod graph_store;
pub mod graph_traversal;
pub mod hermes_importer;
pub mod hierarchy;
pub mod hybrid_retrieval;
pub mod ingest_cursor;
pub mod languages;
pub mod layers_config;
pub mod manager;
pub mod multimodal_vec_store;
pub mod openclaw_indexer;
pub mod openclaw_scanner;
pub mod opencode_importer;
pub mod pack;
#[cfg(feature = "postgres")]
pub mod postgres_store;
pub mod qmd;
pub mod qmd_memory;
pub mod query_engine;
pub mod repo_memory_store_path;
pub mod repo_retention;
pub mod repo_store_registry;
pub mod sanitizer;
pub mod schema;
pub mod search_coordinator;
pub mod segments;
pub mod semantic;
pub mod semantic_cache;
pub mod simple_index;
pub mod snippet;
pub mod snippet_writethrough;
pub mod sqlite_store;
pub mod sqlite_vec_store;
pub mod store;
pub mod supabase_store;
pub mod sync;
pub mod sync_scheduler;
pub mod telemetry;
pub mod tgd;
pub mod virtual_memory;
pub mod working;
pub use connection_provider::*;
pub use fallback_store::*;
pub use query_engine::*;
pub use store::*;
pub use sync_scheduler::*;
pub use tgd::*;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_multimodal_vec;
