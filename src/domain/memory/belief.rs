//! Memory-belief integration
//!
//! Provides the implementation and data structures for this module's
//! responsibilities within the Xavier cognitive memory system.
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BeliefNode {
    pub id: String,
    pub concept: String,
    pub confidence: f32,
    pub language_family: Option<String>,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BeliefEdge {
    pub id: String,
    pub source: String,
    pub target: String,
    pub relation_type: String,
    pub weight: f32,
    pub confidence_score: f32,
    pub provenance_id: String,
    pub contradicts_edge_id: Option<String>,
    pub is_inferred: bool,
    pub source_language: Option<String>,
    pub target_language: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[serde(default)]
    pub valid_at: Option<Timestamp>,
    #[serde(default)]
    pub invalid_at: Option<Timestamp>,
    #[serde(default)]
    pub expired_at: Option<Timestamp>,
}

impl BeliefEdge {
    /// New.
    pub fn new(
        source: String,
        target: String,
        relation_type: String,
        confidence_score: f32,
        provenance_id: String,
    ) -> Self {
        let now = Timestamp::now();
        Self {
            id: ulid::Ulid::new().to_string(),
            source,
            target,
            relation_type,
            weight: confidence_score,
            confidence_score,
            provenance_id,
            contradicts_edge_id: None,
            is_inferred: false,
            source_language: None,
            target_language: None,
            created_at: now,
            updated_at: now,
            valid_at: Some(now),
            invalid_at: None,
            expired_at: None,
        }
    }

    /// Sets explicit validity window timestamps on this edge.
    pub fn with_validity_window(
        mut self,
        valid_at: Option<Timestamp>,
        invalid_at: Option<Timestamp>,
    ) -> Self {
        if let Some(valid_at) = valid_at {
            self.valid_at = Some(valid_at);
        }
        self.invalid_at = invalid_at;
        self
    }

    /// Returns the effective validity start timestamp, falling back to `created_at`.
    pub fn effective_valid_at(&self) -> Timestamp {
        self.valid_at.unwrap_or(self.created_at)
    }

    /// Returns `true` when the edge has been expired or invalidated at or before `at`.
    pub fn is_invalidated_at(&self, at: Timestamp) -> bool {
        self.expired_at.is_some() || self.invalid_at.is_some_and(|inv| inv <= at)
    }

    /// Returns `true` when the edge is currently active (neither expired nor invalidated).
    pub fn is_active(&self) -> bool {
        !self.is_invalidated_at(Timestamp::now())
    }

    /// Returns `true` when the edge's valid-time window `[valid_at, invalid_at)` covers `as_of`.
    pub fn is_valid_at(&self, as_of: Timestamp) -> bool {
        self.effective_valid_at() <= as_of && self.invalid_at.is_none_or(|inv| inv > as_of)
    }
}
