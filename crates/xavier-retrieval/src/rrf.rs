use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

/// Detected query intent used to adapt RRF channel weights dynamically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryIntent {
    /// Contains code identifiers (snake_case, CamelCase, paths, error codes, PR/issue numbers).
    CodeOrIdentifier,
    /// Conceptual / natural-language question.
    SemanticConceptual,
    /// Balanced hybrid query.
    Balanced,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RrfWeights {
    pub bm25: f64,
    pub dense: f64,
    pub ast: f64,
    pub rrf_k: f64,
}

impl RrfWeights {
    pub fn for_intent(intent: QueryIntent) -> Self {
        match intent {
            QueryIntent::CodeOrIdentifier => Self {
                bm25: 1.35,
                dense: 0.75,
                ast: 1.40,
                rrf_k: 25.0,
            },
            QueryIntent::SemanticConceptual => Self {
                bm25: 0.85,
                dense: 1.45,
                ast: 0.70,
                rrf_k: 35.0,
            },
            QueryIntent::Balanced => Self {
                bm25: 1.0,
                dense: 1.15,
                ast: 1.0,
                rrf_k: 30.0,
            },
        }
    }
}

/// Lightweight deterministic query intent classifier (zero external model overhead).
pub fn classify_query_intent(query: &str) -> QueryIntent {
    let has_path_or_symbol = query.contains("::")
        || query.contains('/')
        || query.contains('_')
        || query.contains('#')
        || query.contains(".rs")
        || query.contains(".ts")
        || query.contains(".py")
        || query.contains("ADR-")
        || query.contains("PR ");

    let has_camel_case = query.split_whitespace().any(|tok| {
        // camelCase or PascalCase: a lowercase letter plus an uppercase one after
        // the first char (the first char's case does not change the outcome).
        let has_lower = tok.chars().any(|c| c.is_ascii_lowercase());
        let inner_upper = tok.chars().skip(1).any(|c| c.is_ascii_uppercase());
        has_lower && inner_upper
    });

    if has_path_or_symbol || has_camel_case {
        QueryIntent::CodeOrIdentifier
    } else if query.split_whitespace().count() >= 5 {
        QueryIntent::SemanticConceptual
    } else {
        QueryIntent::Balanced
    }
}

fn default_lifecycle_multiplier() -> f64 {
    1.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RetrievalCandidate {
    pub id: String,
    pub path: String,
    pub kind: String,
    pub content: String,
    pub dedupe_key: Option<String>,
    pub updated_at_ms: u64,
    pub symbols: Vec<String>,
    #[serde(default = "default_lifecycle_multiplier")]
    pub lifecycle_multiplier: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RankedHit {
    pub candidate: RetrievalCandidate,
    pub fused_score: f64,
    pub bm25_rank: Option<usize>,
    pub dense_rank: Option<usize>,
    pub ast_rank: Option<usize>,
}

/// Performs 3-way Adaptive Reciprocal Rank Fusion over independent ranked ID lists
/// (BM25, Dense vector search, and CodeGraph AST hits) with deduplication before top-K.
pub fn fuse_three_way_rrf(
    query: &str,
    candidates: &HashMap<String, RetrievalCandidate>,
    bm25_ranked_ids: &[String],
    dense_ranked_ids: &[String],
    ast_ranked_ids: &[String],
    top_k: usize,
) -> (QueryIntent, Vec<RankedHit>) {
    let intent = classify_query_intent(query);
    let weights = RrfWeights::for_intent(intent);

    let mut scores: HashMap<&str, f64> = HashMap::new();
    let mut bm25_pos: HashMap<&str, usize> = HashMap::new();
    let mut dense_pos: HashMap<&str, usize> = HashMap::new();
    let mut ast_pos: HashMap<&str, usize> = HashMap::new();

    for (idx, id) in bm25_ranked_ids.iter().enumerate() {
        let rank = idx + 1;
        bm25_pos.entry(id.as_str()).or_insert(rank);
        *scores.entry(id.as_str()).or_insert(0.0) += weights.bm25 / (weights.rrf_k + rank as f64);
    }

    for (idx, id) in dense_ranked_ids.iter().enumerate() {
        let rank = idx + 1;
        dense_pos.entry(id.as_str()).or_insert(rank);
        *scores.entry(id.as_str()).or_insert(0.0) += weights.dense / (weights.rrf_k + rank as f64);
    }

    for (idx, id) in ast_ranked_ids.iter().enumerate() {
        let rank = idx + 1;
        ast_pos.entry(id.as_str()).or_insert(rank);
        *scores.entry(id.as_str()).or_insert(0.0) += weights.ast / (weights.rrf_k + rank as f64);
    }

    let mut scored: Vec<(&str, f64)> = scores.into_iter().collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));

    let mut seen_dedupe: HashSet<String> = HashSet::new();
    let mut out = Vec::new();

    for (id, fused_score) in scored {
        let Some(cand) = candidates.get(id) else {
            continue;
        };
        let key = cand
            .dedupe_key
            .clone()
            .unwrap_or_else(|| format!("{}::{}", cand.path, normalize_fingerprint(&cand.content)));
        if !seen_dedupe.insert(key) {
            continue;
        }
        out.push(RankedHit {
            candidate: cand.clone(),
            fused_score,
            bm25_rank: bm25_pos.get(id).copied(),
            dense_rank: dense_pos.get(id).copied(),
            ast_rank: ast_pos.get(id).copied(),
        });
        if out.len() >= top_k {
            break;
        }
    }

    (intent, out)
}

fn normalize_fingerprint(text: &str) -> String {
    text.split_whitespace()
        .take(24)
        .map(|w| w.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(" ")
}
