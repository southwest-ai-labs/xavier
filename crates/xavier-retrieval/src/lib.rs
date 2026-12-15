#![forbid(unsafe_code)]

//! `xavier-retrieval` — 3-way Adaptive RRF + CodeGraph AST expansion + FallbackChain Reranker.

pub mod ast_expand;
pub mod pipeline;
pub mod reranker;
pub mod rrf;

pub use ast_expand::{apply_ast_structural_boost, AstNeighbor, CodeGraphLookupPort};
pub use pipeline::{
    HybridRetrievalPipeline, PackedContextItem, RetrievalConfig, RetrievalResponse,
};
pub use reranker::{extract_query_window, LexicalWindowReranker, RerankerPort};
pub use rrf::{
    classify_query_intent, fuse_three_way_rrf, QueryIntent, RankedHit, RetrievalCandidate,
    RrfWeights,
};
