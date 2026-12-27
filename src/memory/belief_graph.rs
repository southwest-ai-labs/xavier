//! Belief Graph - conceptual graph used by the Xavier reasoning layers.

use aho_corasick::AhoCorasick;
use anyhow::Result;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, RwLock};
use tokio::sync::RwLock as AsyncRwLock;
use tracing::info;

use crate::domain::cycle_breaks::w30_06::BeliefEvaluator;
use crate::domain::memory::belief::{BeliefEdge, BeliefNode};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Confidence {
    High,
    Medium,
    Low,
}

impl Confidence {
    /// Score.
    pub fn score(self) -> f32 {
        match self {
            Self::High => 0.9,
            Self::Medium => 0.6,
            Self::Low => 0.3,
        }
    }
}

/// Backfill historical score floats onto the O1 discrete rubric (ADR-032 / REQ-053).
///
/// Converts free-form legacy belief scores into standardized O1 confidence tiers.
/// Mapping Rule Table (verbatim from ADR-032 / `code_graph::confidence::normalize_score`):
/// | Evidence / Tier    | Legacy Raw Score | Backfill O1 Tier | Tie-break Action    |
/// |--------------------|------------------|------------------|---------------------|
/// | ImportMap          | 0.95             | 0.95             | Exact match         |
/// | SameModule         | 0.90             | 0.85             | Tie goes DOWN       |
/// | ImportMapSuffix    | 0.85             | 0.85             | Exact match         |
/// | Imports            | 0.80             | 0.75             | Tie goes DOWN       |
/// | UniqueName         | 0.75             | 0.75             | Exact match         |
/// | SuffixMatch        | 0.55             | 0.55             | Exact match         |
/// | Fuzzy              | ≤0.40            | Ambiguous        | Below ceiling       |
///
/// Discarded Alternative:
/// Nearest-tier rounding (e.g. 0.90 -> 0.95) was explicitly discarded in favor of conservative
/// tie-down (0.90 -> 0.85) to prevent over-estimating confidence on inferred relationship bounds
/// per ADR-032.
pub fn o1_backfill(score: f32) -> f32 {
    let normalized = code_graph::confidence::Confidence::classify(score).value();
    debug_assert!(
        normalized == 1.0
            || code_graph::confidence::RUBRIC_RUNGS.contains(&normalized)
            || normalized < code_graph::confidence::AMBIGUOUS_CEILING,
        "o1_backfill produces valid O1 rubric score"
    );
    normalized
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Belief {
    pub subject: String,
    pub predicate: String,
    pub object: String,
    pub confidence: Confidence,
}

impl Belief {
    /// New.
    pub fn new(subject: String, predicate: String, object: String, confidence: Confidence) -> Self {
        Self {
            subject,
            predicate,
            object,
            confidence,
        }
    }
}

/// Thread-safe belief graph that exposes both sync and async-friendly helpers.
#[derive(Debug)]
pub struct BeliefGraph {
    nodes: RwLock<HashMap<String, BeliefNode>>,
    edges: RwLock<Vec<BeliefEdge>>,
    adjacency: RwLock<HashMap<String, HashSet<String>>>,
    evaluator: BeliefEvaluator,
}

impl BeliefGraph {
    /// New.
    pub fn new() -> Self {
        Self {
            nodes: RwLock::new(HashMap::new()),
            edges: RwLock::new(Vec::new()),
            adjacency: RwLock::new(HashMap::new()),
            evaluator: BeliefEvaluator::new(),
        }
    }

    /// Add node.
    pub fn add_node(&self, concept: String, confidence: f32, language_family: Option<String>) {
        use crate::memory::qmd::NormalizedId;
        use std::str::FromStr;
        let normalized = NormalizedId::from_str(&concept)
            .unwrap_or_else(|_| NormalizedId::from_str_unchecked(&concept));
        let concept_norm = normalized.to_string();

        if self.get_node(&concept_norm).is_some() {
            return;
        }

        let confidence = o1_backfill(confidence);

        let id = ulid::Ulid::new().to_string();
        let node = BeliefNode {
            id: id.clone(),
            concept: concept_norm.clone(),
            confidence,
            language_family,
            created_at: Timestamp::now(),
        };

        self.nodes
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, node);
        self.adjacency
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(concept_norm.clone())
            .or_default();

        info!("Added node: {}", concept_norm);
    }

    /// Add edge.
    pub async fn add_edge(&self, from: String, to: String, relation: String) {
        let _ = self.add_relation(from, to, relation, None, None).await;
    }

    /// Add relation with default validity (`valid_at = now`, `invalid_at = None`).
    pub async fn add_relation(
        &self,
        source: String,
        target: String,
        relation_type: String,
        provenance_id: Option<String>,
        source_type: Option<&str>,
    ) -> Result<()> {
        self.add_relation_with_validity(
            source,
            target,
            relation_type,
            provenance_id,
            source_type,
            None,
            None,
        )
        .await
    }

    /// Add relation with explicit bi-temporal validity window (`valid_at`, `invalid_at`).
    ///
    /// When a contradiction with an active edge is detected, the superseded edge is
    /// invalidated in place (`invalid_at = new_edge.valid_at`, `expired_at = now`)
    /// without deleting the historical row, and `new_edge.contradicts_edge_id` is linked.
    #[allow(clippy::too_many_arguments)]
    pub async fn add_relation_with_validity(
        &self,
        source: String,
        target: String,
        relation_type: String,
        provenance_id: Option<String>,
        source_type: Option<&str>,
        valid_at: Option<Timestamp>,
        invalid_at: Option<Timestamp>,
    ) -> Result<()> {
        use crate::memory::qmd::NormalizedId;
        use std::str::FromStr;
        let source_norm = NormalizedId::from_str(&source)
            .unwrap_or_else(|_| NormalizedId::from_str_unchecked(&source))
            .to_string();
        let target_norm = NormalizedId::from_str(&target)
            .unwrap_or_else(|_| NormalizedId::from_str_unchecked(&target))
            .to_string();

        let provenance_id = provenance_id.unwrap_or_else(|| "unknown".to_string());
        let confidence_score = self
            .evaluator
            .evaluate_confidence(source_type.unwrap_or("unknown"), &relation_type)
            .await;

        let lang_family = crate::memory::languages::get_language_family(&provenance_id);

        if self.get_node(&source_norm).is_none() {
            self.add_node(source_norm.clone(), 0.5, lang_family.clone());
        }
        if self.get_node(&target_norm).is_none() {
            self.add_node(target_norm.clone(), 0.5, lang_family.clone());
        }

        let now = Timestamp::now();
        let mut new_edge = BeliefEdge::new(
            source_norm.clone(),
            target_norm.clone(),
            relation_type,
            confidence_score,
            provenance_id,
        )
        .with_validity_window(Some(valid_at.unwrap_or(now)), invalid_at);

        if source_type == Some("inference") {
            new_edge.is_inferred = true;
        }

        if let Some(src_node) = self.get_node(&source_norm) {
            new_edge.source_language = src_node.language_family;
        }
        if let Some(tgt_node) = self.get_node(&target_norm) {
            new_edge.target_language = tgt_node.language_family;
        }

        let new_valid_at = new_edge.effective_valid_at();
        {
            let mut edges = self
                .edges
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(contradicts_id) = self.evaluator.find_contradiction(&new_edge, &edges) {
                if let Some(superseded) = edges.iter_mut().find(|e| e.id == contradicts_id) {
                    superseded.invalid_at = Some(new_valid_at);
                    superseded.expired_at = Some(now);
                    superseded.updated_at = now;
                }
                new_edge.contradicts_edge_id = Some(contradicts_id);
                info!(
                    "Contradiction detected for {} -> {} ({}). Invalidated superseded edge and added competing belief.",
                    source_norm, target_norm, new_edge.relation_type
                );
            }
            edges.push(new_edge.clone());
            self.rebuild_active_adjacency_locked(&edges, now);
        }

        info!(
            "Added relation: {} -> {} ({}) [confidence: {}]",
            source_norm, target_norm, new_edge.relation_type, confidence_score
        );

        Ok(())
    }

    fn rebuild_active_adjacency_locked(&self, edges: &[BeliefEdge], now: Timestamp) {
        let mut adjacency = self
            .adjacency
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for neighbors in adjacency.values_mut() {
            neighbors.clear();
        }
        for edge in edges {
            if !edge.is_invalidated_at(now) {
                adjacency
                    .entry(edge.source.clone())
                    .or_default()
                    .insert(edge.target.clone());
                adjacency.entry(edge.target.clone()).or_default();
            }
        }
    }

    /// Get related.
    pub fn get_related(&self, concept: &str) -> Vec<String> {
        use crate::memory::qmd::NormalizedId;
        use std::str::FromStr;
        let normalized = NormalizedId::from_str(concept)
            .unwrap_or_else(|_| NormalizedId::from_str_unchecked(concept));
        let concept_norm = normalized.as_str();

        self.adjacency
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(concept_norm)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Get node.
    pub fn get_node(&self, concept: &str) -> Option<BeliefNode> {
        use crate::memory::qmd::NormalizedId;
        use std::str::FromStr;
        let normalized = NormalizedId::from_str(concept)
            .unwrap_or_else(|_| NormalizedId::from_str_unchecked(concept));
        let concept_norm = normalized.as_str();

        self.nodes
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .find(|node| node.concept == concept_norm)
            .map(|node| {
                let mut n = node.clone();
                n.confidence = o1_backfill(n.confidence);
                n
            })
    }

    /// List nodes.
    pub fn list_nodes(&self) -> Vec<BeliefNode> {
        self.nodes
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .map(|node| {
                let mut n = node.clone();
                n.confidence = o1_backfill(n.confidence);
                n
            })
            .collect()
    }

    /// Get edges (all stored edges including invalidated history).
    pub fn get_edges(&self) -> Vec<BeliefEdge> {
        self.edges
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Get currently active edges (excluding `invalid_at <= now` or `expired_at IS NOT NULL`).
    pub fn get_active_edges(&self) -> Vec<BeliefEdge> {
        let now = Timestamp::now();
        self.edges
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|e| !e.is_invalidated_at(now))
            .cloned()
            .collect()
    }

    /// Get edges whose valid-time window `[valid_at, invalid_at)` covers `as_of`.
    pub fn get_edges_at(&self, as_of: Timestamp) -> Vec<BeliefEdge> {
        self.edges
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|e| e.is_valid_at(as_of))
            .cloned()
            .collect()
    }

    /// Get edges with explicit bi-temporal filtering options.
    pub fn get_edges_with_options(
        &self,
        as_of: Option<Timestamp>,
        include_invalidated: bool,
    ) -> Vec<BeliefEdge> {
        if let Some(at) = as_of {
            self.get_edges_at(at)
        } else if include_invalidated {
            self.get_edges()
        } else {
            self.get_active_edges()
        }
    }

    /// Get edges async.
    pub async fn get_edges_async(&self) -> Vec<BeliefEdge> {
        self.get_edges()
    }

    /// Get relations.
    pub fn get_relations(&self) -> Vec<BeliefEdge> {
        self.get_edges()
    }

    /// Replace relations.
    pub fn replace_relations(&self, edges: Vec<BeliefEdge>) {
        use crate::memory::qmd::NormalizedId;
        use std::str::FromStr;

        let now = Timestamp::now();
        let mut nodes = HashMap::new();
        let mut adjacency = HashMap::<String, HashSet<String>>::new();
        let mut normalized_edges = Vec::new();

        for mut edge in edges {
            let source_norm = NormalizedId::from_str(&edge.source)
                .unwrap_or_else(|_| NormalizedId::from_str_unchecked(&edge.source))
                .to_string();
            let target_norm = NormalizedId::from_str(&edge.target)
                .unwrap_or_else(|_| NormalizedId::from_str_unchecked(&edge.target))
                .to_string();

            edge.source = source_norm.clone();
            edge.target = target_norm.clone();

            nodes.entry(source_norm.clone()).or_insert(BeliefNode {
                id: source_norm.clone(),
                concept: source_norm.clone(),
                confidence: edge.confidence_score,
                language_family: edge.source_language.clone(),
                created_at: edge.created_at,
            });
            nodes.entry(target_norm.clone()).or_insert(BeliefNode {
                id: target_norm.clone(),
                concept: target_norm.clone(),
                confidence: edge.confidence_score,
                language_family: edge.target_language.clone(),
                created_at: edge.created_at,
            });

            if !edge.is_invalidated_at(now) {
                adjacency
                    .entry(source_norm)
                    .or_default()
                    .insert(target_norm);
            }
            adjacency.entry(edge.target.clone()).or_default();

            normalized_edges.push(edge);
        }

        *self
            .nodes
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = nodes;
        *self
            .adjacency
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = adjacency;
        *self
            .edges
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = normalized_edges;
    }

    /// Add belief.
    pub async fn add_belief(&self, belief: Belief, source_memory_id: Option<String>) -> Result<()> {
        let confidence_score = belief.confidence.score();
        let lang_family = source_memory_id
            .as_ref()
            .and_then(|id| crate::memory::languages::get_language_family(id));

        if self.get_node(&belief.subject).is_none() {
            self.add_node(
                belief.subject.clone(),
                confidence_score,
                lang_family.clone(),
            );
        }

        if self.get_node(&belief.object).is_none() {
            self.add_node(belief.object.clone(), confidence_score, lang_family.clone());
        }

        self.add_relation(
            belief.subject,
            belief.object,
            belief.predicate,
            source_memory_id,
            None,
        )
        .await
    }

    /// Returns the highest-confidence active beliefs matching `query` (excludes invalidated edges).
    pub async fn search(&self, query: &str) -> Vec<BeliefEdge> {
        self.search_with_options(query, None, false).await
    }

    /// Searches beliefs with explicit bi-temporal filtering options (`as_of`, `include_invalidated`).
    pub async fn search_with_options(
        &self,
        query: &str,
        as_of: Option<Timestamp>,
        include_invalidated: bool,
    ) -> Vec<BeliefEdge> {
        let query_lower = query.to_lowercase();
        let words: Vec<_> = query_lower
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.len() > 2)
            .collect();

        if words.is_empty() {
            return Vec::new();
        }

        let mut results = self
            .get_edges_with_options(as_of, include_invalidated)
            .into_iter()
            .filter(|edge| {
                let s = edge.source.to_lowercase();
                let t = edge.target.to_lowercase();
                let r = edge.relation_type.to_lowercase();

                words
                    .iter()
                    .any(|w| s.contains(w) || t.contains(w) || r.contains(w))
            })
            .collect::<Vec<_>>();

        results.sort_by(|a, b| {
            b.confidence_score
                .partial_cmp(&a.confidence_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        results
    }

    /// Bfs.
    pub async fn bfs(&self, start: &str) -> Vec<String> {
        use crate::memory::qmd::NormalizedId;
        use std::str::FromStr;
        let normalized = NormalizedId::from_str(start)
            .unwrap_or_else(|_| NormalizedId::from_str_unchecked(start));
        let start_norm = normalized.to_string();

        let adjacency = self
            .adjacency
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut visited = HashSet::new();
        let mut queue = VecDeque::from([start_norm]);
        let mut ordered = Vec::new();

        while let Some(current) = queue.pop_front() {
            if !visited.insert(current.clone()) {
                continue;
            }

            if current != start {
                ordered.push(current.clone());
            }

            if let Some(neighbors) = adjacency.get(&current) {
                for neighbor in neighbors {
                    if !visited.contains(neighbor) {
                        queue.push_back(neighbor.clone());
                    }
                }
            }
        }

        ordered
    }

    /// Finds the highest-confidence path between two concepts.
    pub async fn find_highest_confidence_path(&self, start: &str, end: &str) -> Vec<BeliefEdge> {
        use crate::memory::qmd::NormalizedId;
        use std::str::FromStr;
        let start_norm = NormalizedId::from_str(start)
            .unwrap_or_else(|_| NormalizedId::from_str_unchecked(start))
            .to_string();
        let end_norm = NormalizedId::from_str(end)
            .unwrap_or_else(|_| NormalizedId::from_str_unchecked(end))
            .to_string();

        let edges = self.get_active_edges();
        let mut distances = HashMap::new();
        let mut previous = HashMap::new();
        let mut queue = HashSet::new();

        distances.insert(start_norm.clone(), 0.0f32);
        queue.insert(start_norm.clone());

        // Simple Dijkstra-like approach using confidence as weight (higher is better, so we use 1.0 - confidence as cost)
        while !queue.is_empty() {
            let current = queue
                .iter()
                .min_by(|a, b| {
                    let da = distances.get(*a).unwrap_or(&f32::INFINITY);
                    let db = distances.get(*b).unwrap_or(&f32::INFINITY);
                    da.partial_cmp(db).unwrap_or(std::cmp::Ordering::Equal)
                })
                .cloned()
                .expect("belief_graph: find_highest_confidence_path had empty queue");

            queue.remove(&current);

            if current == end_norm {
                break;
            }

            for edge in edges.iter().filter(|e| e.source == current) {
                let alt = distances.get(&current).unwrap_or(&f32::INFINITY)
                    + (1.0 - edge.confidence_score);
                if alt < *distances.get(&edge.target).unwrap_or(&f32::INFINITY) {
                    distances.insert(edge.target.clone(), alt);
                    previous.insert(edge.target.clone(), edge.clone());
                    queue.insert(edge.target.clone());
                }
            }
        }

        let mut path = Vec::new();
        let mut curr = end.to_string();
        while let Some(edge) = previous.get(&curr) {
            path.push(edge.clone());
            curr = edge.source.clone();
        }
        path.reverse();
        path
    }

    /// Has supporting beliefs (checks active edges only).
    pub async fn has_supporting_beliefs(&self, memory_id: &str) -> bool {
        self.get_active_edges()
            .iter()
            .any(|e| e.provenance_id == memory_id)
    }

    /// Validates if a list of documents are grounded in the belief graph.
    /// Returns a list of (memory_id, is_grounded, explanation)
    pub async fn validate_grounding(
        &self,
        documents: &[crate::memory::qmd_memory::MemoryDocument],
        min_confidence: f32,
    ) -> Vec<(String, bool, String)> {
        let mut results = Vec::new();
        let edges = self.get_active_edges();
        let nodes = self.list_nodes();

        // Performance Optimization: Filter eligible nodes and build Aho-Corasick automaton
        let eligible_nodes: Vec<_> = nodes
            .into_iter()
            .filter(|n| n.confidence >= min_confidence)
            .collect();

        let ac = if !eligible_nodes.is_empty() {
            let patterns: Vec<String> = eligible_nodes
                .iter()
                .map(|n| n.concept.to_lowercase())
                .collect();
            AhoCorasick::new(patterns).ok()
        } else {
            None
        };

        for doc in documents {
            let memory_id = doc.id.clone().unwrap_or_else(|| doc.path.clone());

            // Check if this specific memory ID is a provenance for any belief
            let has_belief = edges.iter().any(|e| e.provenance_id == memory_id);

            if has_belief {
                results.push((
                    memory_id,
                    true,
                    "Directly grounded in belief graph".to_string(),
                ));
                continue;
            }

            // Semantic grounding: check if key terms in content match established nodes above threshold
            let mut matched_concepts = HashSet::new();
            if let Some(ref ac_idx) = ac {
                let content_lower = doc.content.to_lowercase();
                for mat in ac_idx.find_iter(&content_lower) {
                    matched_concepts
                        .insert(eligible_nodes[mat.pattern().as_usize()].concept.clone());
                }
            }

            if !matched_concepts.is_empty() {
                let mut node_names: Vec<_> = matched_concepts.into_iter().collect();
                node_names.sort();
                results.push((
                    memory_id,
                    true,
                    format!("Semantically grounded through concepts: {:?}", node_names),
                ));
            } else {
                results.push((
                    memory_id,
                    false,
                    "No supporting beliefs or nodes found in graph".to_string(),
                ));
            }
        }

        results
    }
}

impl Default for BeliefGraph {
    fn default() -> Self {
        Self::new()
    }
}

pub type SharedBeliefGraph = Arc<AsyncRwLock<BeliefGraph>>;

#[cfg(test)]
mod grounding_tests {
    use super::*;
    use crate::memory::qmd_memory::MemoryDocument;

    #[tokio::test]
    async fn test_validate_grounding_direct() {
        let graph = BeliefGraph::new();
        let memory_id = "mem-1".to_string();

        // Add a relation with provenance_id
        graph
            .add_relation(
                "Xavier".to_string(),
                "Memory".to_string(),
                "is_a".to_string(),
                Some(memory_id.clone()),
                None,
            )
            .await
            .unwrap();

        let docs = vec![MemoryDocument {
            id: Some(memory_id.clone()),
            content: "Something about Xavier".to_string(),
            ..Default::default()
        }];

        let results = graph.validate_grounding(&docs, 0.5).await;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, memory_id);
        assert!(results[0].1);
        assert!(results[0].2.contains("Directly grounded"));
    }

    #[tokio::test]
    async fn test_validate_grounding_semantic() {
        let graph = BeliefGraph::new();
        graph.add_node("Xavier".to_string(), 0.9, None);
        graph.add_node("Rust".to_string(), 0.35, None);

        let docs = vec![MemoryDocument {
            id: Some("doc-1".to_string()),
            content: "Xavier is written in Rust".to_string(),
            ..Default::default()
        }];

        // With min_confidence 0.5, only "Xavier" should match
        let results = graph.validate_grounding(&docs, 0.5).await;
        assert_eq!(results.len(), 1);
        assert!(results[0].1);
        assert!(results[0].2.contains("xavier"));
        assert!(!results[0].2.contains("rust"));

        // With min_confidence 0.3, both should match
        let results = graph.validate_grounding(&docs, 0.3).await;
        assert!(results[0].2.contains("xavier"));
        assert!(results[0].2.contains("rust"));
    }

    #[tokio::test]
    async fn test_validate_grounding_no_match() {
        let graph = BeliefGraph::new();
        graph.add_node("Xavier".to_string(), 0.9, None);

        let docs = vec![MemoryDocument {
            id: Some("doc-1".to_string()),
            content: "Something unrelated".to_string(),
            ..Default::default()
        }];

        let results = graph.validate_grounding(&docs, 0.5).await;
        assert_eq!(results.len(), 1);
        assert!(!results[0].1);
    }

    #[tokio::test]
    async fn test_node_id_normalization() {
        let graph = BeliefGraph::new();
        graph.add_node("My Concept".to_string(), 0.9, None);
        graph.add_node("my_concept".to_string(), 0.8, None);

        let nodes = graph.list_nodes();
        // Should only have 1 node due to normalization
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].concept, "my_concept");
    }
}

#[cfg(test)]
mod o1_backfill_tests {
    use super::*;

    #[test]
    fn test_o1_backfill_exact_tiers() {
        // 0.95 -> 0.95, 0.85 -> 0.85, 0.75 -> 0.75, 0.55 -> 0.55
        assert_eq!(o1_backfill(0.95), 0.95);
        assert_eq!(o1_backfill(0.85), 0.85);
        assert_eq!(o1_backfill(0.75), 0.75);
        assert_eq!(o1_backfill(0.55), 0.55);
    }

    #[test]
    fn test_o1_backfill_ties_down() {
        // SameModule 0.90 ties DOWN to 0.85 per ADR-032
        assert_eq!(o1_backfill(0.90), 0.85);
        // Imports 0.80 ties DOWN to 0.75 per ADR-032
        assert_eq!(o1_backfill(0.80), 0.75);
    }

    #[test]
    fn test_o1_backfill_ambiguous_ceiling() {
        // Scores below AMBIGUOUS_CEILING (0.40) map to raw score (< 0.40)
        let ambiguous_score = o1_backfill(0.30);
        assert!(ambiguous_score < 0.4);
        assert_eq!(ambiguous_score, 0.30);
    }

    #[test]
    fn test_o1_backfill_round_trip() {
        let graph = BeliefGraph::new();
        graph.add_node("concept_a".to_string(), 0.90, None);

        // Inbound 0.90 is normalized to 0.85 on write
        let node = graph.get_node("concept_a").expect("node should exist");
        assert_eq!(node.confidence, 0.85);

        let list = graph.list_nodes();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].confidence, 0.85);
    }
}

#[cfg(test)]
mod bitemporal_tests {
    use super::*;
    use crate::memory::graph_traversal::Pathfinder;

    #[tokio::test]
    async fn test_contradiction_invalidates_superseded_edge_and_preserves_history() {
        let graph = BeliefGraph::new();
        let t1: Timestamp = "2025-01-01T00:00:00Z".parse().unwrap();
        let t_mid: Timestamp = "2025-03-15T00:00:00Z".parse().unwrap();
        let t2: Timestamp = "2025-06-01T00:00:00Z".parse().unwrap();
        let t_after: Timestamp = "2025-07-01T00:00:00Z".parse().unwrap();

        graph
            .add_relation_with_validity(
                "auth_service".to_string(),
                "jwt".to_string(),
                "uses_auth".to_string(),
                Some("mem-jwt".to_string()),
                Some("verified_fact"),
                Some(t1),
                None,
            )
            .await
            .unwrap();

        graph
            .add_relation_with_validity(
                "auth_service".to_string(),
                "oauth".to_string(),
                "uses_auth".to_string(),
                Some("mem-oauth".to_string()),
                Some("verified_fact"),
                Some(t2),
                None,
            )
            .await
            .unwrap();

        // Both historical and active rows are retained.
        let all_edges = graph.get_edges();
        assert_eq!(all_edges.len(), 2);

        let jwt_edge = all_edges.iter().find(|e| e.target == "jwt").unwrap();
        let oauth_edge = all_edges.iter().find(|e| e.target == "oauth").unwrap();

        assert_eq!(jwt_edge.valid_at, Some(t1));
        assert_eq!(jwt_edge.invalid_at, Some(t2));
        assert!(jwt_edge.expired_at.is_some());

        assert_eq!(oauth_edge.valid_at, Some(t2));
        assert_eq!(oauth_edge.invalid_at, None);
        assert_eq!(oauth_edge.expired_at, None);
        assert_eq!(
            oauth_edge.contradicts_edge_id.as_deref(),
            Some(jwt_edge.id.as_str())
        );

        // Default retrieval & traversal exclude invalidated edges.
        let active = graph.get_active_edges();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].target, "oauth");

        let default_search = graph.search("auth_service").await;
        assert_eq!(default_search.len(), 1);
        assert_eq!(default_search[0].target, "oauth");

        let related = graph.get_related("auth_service");
        assert_eq!(related, vec!["oauth".to_string()]);

        let pathfinder = Pathfinder::new(&graph);
        assert!(pathfinder.shortest_path("auth_service", "jwt").is_empty());
        assert_eq!(pathfinder.shortest_path("auth_service", "oauth").len(), 1);

        // Point-in-time query at t_mid returns the historical JWT decision.
        let hist_search = graph
            .search_with_options("auth_service", Some(t_mid), false)
            .await;
        assert_eq!(hist_search.len(), 1);
        assert_eq!(hist_search[0].target, "jwt");

        let hist_pathfinder = Pathfinder::new_with_options(&graph, Some(t_mid), false);
        assert_eq!(
            hist_pathfinder.shortest_path("auth_service", "jwt").len(),
            1
        );

        // Point-in-time query at t_after returns OAuth.
        let after_search = graph
            .search_with_options("auth_service", Some(t_after), false)
            .await;
        assert_eq!(after_search.len(), 1);
        assert_eq!(after_search[0].target, "oauth");

        // include_invalidated=true returns full contradiction history.
        let full_history = graph.search_with_options("auth_service", None, true).await;
        assert_eq!(full_history.len(), 2);
    }

    #[tokio::test]
    async fn test_multivalued_relation_does_not_invalidate_sibling_edges() {
        let graph = BeliefGraph::new();

        graph
            .add_relation(
                "api_service".to_string(),
                "postgres".to_string(),
                "depends_on".to_string(),
                Some("mem-1".to_string()),
                Some("verified_fact"),
            )
            .await
            .unwrap();

        graph
            .add_relation(
                "api_service".to_string(),
                "redis".to_string(),
                "depends_on".to_string(),
                Some("mem-2".to_string()),
                Some("verified_fact"),
            )
            .await
            .unwrap();

        let active = graph.get_active_edges();
        assert_eq!(active.len(), 2);
        assert!(active.iter().all(|e| e.invalid_at.is_none()));
        assert!(active.iter().all(|e| e.expired_at.is_none()));
        assert!(active.iter().all(|e| e.contradicts_edge_id.is_none()));
    }
}
