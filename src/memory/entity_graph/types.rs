//! Entity graph type definitions.
//!
//! Defines the core data structures for the entity graph, including
//! entities, relationships, property types, and serialization formats
//! used throughout the knowledge graph layer.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

pub use xavier_core_logic::{EntityRecord, EntityType};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedEntity {
    pub name: String,
    pub entity_type: EntityType,
    pub span: (usize, usize),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntityRelationRecord {
    pub id: String,
    pub source: String,
    pub target: String,
    pub relation_type: String,
    pub weight: f32,
    pub co_occurrence_score: f32,
    pub support_count: usize,
    #[serde(default)]
    pub provenance: Vec<String>,
    pub confidence_score: f32,
    pub contradicts_edge_id: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[serde(default)]
    pub valid_at: Option<Timestamp>,
    #[serde(default)]
    pub invalid_at: Option<Timestamp>,
    #[serde(default)]
    pub expired_at: Option<Timestamp>,
}

impl EntityRelationRecord {
    /// Returns the effective validity start timestamp, falling back to `created_at`.
    pub fn effective_valid_at(&self) -> Timestamp {
        self.valid_at.unwrap_or(self.created_at)
    }

    /// Returns `true` when the relation has been expired or invalidated at or before `at`.
    pub fn is_invalidated_at(&self, at: Timestamp) -> bool {
        self.expired_at.is_some() || self.invalid_at.is_some_and(|inv| inv <= at)
    }

    /// Returns `true` when the relation is currently active.
    pub fn is_active(&self) -> bool {
        !self.is_invalidated_at(Timestamp::now())
    }

    /// Returns `true` when the relation's valid-time window `[valid_at, invalid_at)` covers `as_of`.
    pub fn is_valid_at(&self, as_of: Timestamp) -> bool {
        self.effective_valid_at() <= as_of && self.invalid_at.is_none_or(|inv| inv > as_of)
    }

    /// Source name.
    pub fn source_name(&self, data: &super::storage::GraphData) -> String {
        data.entities
            .get(&self.source)
            .map(|e| e.normalized_name.clone())
            .unwrap_or_else(|| self.source.clone())
    }

    /// Target name.
    pub fn target_name(&self, data: &super::storage::GraphData) -> String {
        data.entities
            .get(&self.target)
            .map(|e| e.normalized_name.clone())
            .unwrap_or_else(|| self.target.clone())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum GraphDirection {
    #[default]
    Outgoing,
    Incoming,
    Both,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraversalStep {
    pub from: String,
    pub to: String,
    pub relation_type: String,
    pub depth: usize,
    pub weight: f32,
    #[serde(default)]
    pub path: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntityNeighbors {
    pub entity: EntityRecord,
    pub incoming: Vec<EntityRelationRecord>,
    pub outgoing: Vec<EntityRelationRecord>,
    pub traversal: Vec<TraversalStep>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphRelationsView {
    pub entity_id: Option<String>,
    pub direction: GraphDirection,
    pub max_depth: usize,
    pub total_relations: usize,
    pub relations: Vec<EntityRelationRecord>,
    #[serde(default)]
    pub traversal: Vec<TraversalStep>,
}

#[derive(Debug, Clone)]
pub struct RawRelation {
    pub source: String,
    pub target: String,
    pub relation_type: String,
    pub score: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entity_relation_validity_window_and_serde_defaults() {
        let t1: Timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
        let t2: Timestamp = "2026-06-01T00:00:00Z".parse().unwrap();
        let t3: Timestamp = "2026-09-01T00:00:00Z".parse().unwrap();

        let rel = EntityRelationRecord {
            id: "r1".into(),
            source: "e1".into(),
            target: "e2".into(),
            relation_type: "uses".into(),
            weight: 1.0,
            co_occurrence_score: 0.5,
            support_count: 1,
            provenance: vec![],
            confidence_score: 0.9,
            contradicts_edge_id: None,
            created_at: t1,
            updated_at: t1,
            valid_at: Some(t1),
            invalid_at: Some(t3),
            expired_at: None,
        };
        assert_eq!(rel.effective_valid_at(), t1);
        assert!(rel.is_valid_at(t2));
        assert!(!rel.is_valid_at(t3));
        assert!(rel.is_invalidated_at(t3));

        let mut legacy = serde_json::to_value(&rel).unwrap();
        legacy.as_object_mut().unwrap().remove("valid_at");
        legacy.as_object_mut().unwrap().remove("invalid_at");
        legacy.as_object_mut().unwrap().remove("expired_at");
        let parsed: EntityRelationRecord = serde_json::from_value(legacy).unwrap();
        assert_eq!(parsed.effective_valid_at(), t1);
        assert!(parsed.is_active());
    }
}
