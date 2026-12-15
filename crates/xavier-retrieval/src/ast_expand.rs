use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::rrf::RankedHit;

/// Minimal 1-hop structural relation projected from `<repo>/.xavier/code_graph.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AstNeighbor {
    pub symbol_name: String,
    pub target_doc_id: String,
    pub relation: String,
}

/// Outbound port for querying CodeGraph structural neighbors without coupling to SQLite.
pub trait CodeGraphLookupPort: Send + Sync {
    fn neighbors_for_symbols(&self, symbols: &[String], max_neighbors: usize) -> Vec<AstNeighbor>;
}

/// Boosts existing hits that are structurally linked to top seed symbols (1-hop callers/callees/imports)
/// and surfaces missing neighbor doc IDs for optional hydration.
pub fn apply_ast_structural_boost(
    hits: &mut [RankedHit],
    graph: &dyn CodeGraphLookupPort,
    seed_top_n: usize,
    max_neighbors: usize,
    boost_factor: f64,
) -> Vec<AstNeighbor> {
    if hits.is_empty() || seed_top_n == 0 || max_neighbors == 0 {
        return Vec::new();
    }

    let mut seed_symbols: Vec<String> = Vec::new();
    let mut seen_sym: HashSet<String> = HashSet::new();
    for hit in hits.iter().take(seed_top_n) {
        for sym in &hit.candidate.symbols {
            if seen_sym.insert(sym.clone()) {
                seed_symbols.push(sym.clone());
            }
        }
    }

    if seed_symbols.is_empty() {
        return Vec::new();
    }

    let neighbors = graph.neighbors_for_symbols(&seed_symbols, max_neighbors);
    let mut boost_counts: HashMap<&str, usize> = HashMap::new();
    for n in &neighbors {
        *boost_counts.entry(n.target_doc_id.as_str()).or_insert(0) += 1;
    }

    let mut existing_ids: HashSet<&str> = HashSet::new();
    for hit in hits.iter_mut() {
        existing_ids.insert(hit.candidate.id.as_str());
        if let Some(&links) = boost_counts.get(hit.candidate.id.as_str()) {
            // Bounded logarithmic structural boost so AST supports relevance without drowning exact hits
            let multiplier = 1.0 + boost_factor * (1.0 + (links as f64).ln());
            hit.fused_score *= multiplier;
        }
    }

    let unhydrated = neighbors
        .iter()
        .filter(|n| !existing_ids.contains(n.target_doc_id.as_str()))
        .cloned()
        .collect::<Vec<_>>();

    hits.sort_by(|a, b| {
        b.fused_score
            .total_cmp(&a.fused_score)
            .then_with(|| a.candidate.id.cmp(&b.candidate.id))
    });

    unhydrated
}
