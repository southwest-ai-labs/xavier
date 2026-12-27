//! Entity graph for memory relationships
//!
//! Provides the implementation and data structures for this module's
//! responsibilities within the Xavier cognitive memory system.
//!
//! ## Persistence Mechanism
//!
//! To avoid expensive full-document reindexing on boot, the `EntityGraph`'s
//! in-memory state can be serialized to a JSON snapshot and persisted to
//! the active `MemoryStore` backend.
//!
//! - **Saves**: When a document is indexed via `index_memory_entities` or removed via
//!   `remove_memory_entities` in `WorkspaceState`, the latest state of the `EntityGraph`
//!   is exported using `export_json` and immediately persisted in the database table
//!   `entity_graph_snapshots` (or via `entity_graph_snapshot` in workspace state files/memory).
//! - **Loads**: On startup, `WorkspaceState::new` attempts to load a snapshot via
//!   `store.load_entity_graph_snapshot` and imports it with `import_json`. If successful,
//!   the boot process skips the background document reindexing, significantly optimizing startup time.

pub mod extraction;
pub mod inference;
pub mod storage;
pub mod types;

pub use types::*;

use anyhow::{anyhow, Result};
use jiff::Timestamp;
use std::collections::{HashSet, VecDeque};
use tokio::sync::RwLock;

use storage::GraphData;
use storage::RelationUpsert;

#[derive(Debug, Default)]
pub struct EntityGraph {
    inner: RwLock<GraphData>,
}

pub type SharedEntityGraph = std::sync::Arc<EntityGraph>;

impl EntityGraph {
    /// New.
    pub fn new() -> Self {
        Self::default()
    }

    /// Upsert memory.
    pub async fn upsert_memory(
        &self,
        memory_id: &str,
        content: &str,
        metadata: Option<&serde_json::Value>,
    ) -> Result<GraphRelationsView> {
        let (extracted, relation_candidates) = extraction::extract_entities_and_relations(content);
        self.index_memory(memory_id, metadata, extracted, relation_candidates)
            .await
    }

    /// Remove memory.
    pub async fn remove_memory(&self, memory_id: &str) -> Result<()> {
        let mut data = self.inner.write().await;
        if let Some(entities) = data.memory_entities.remove(memory_id) {
            for entity_id in entities {
                if let Some(entity) = data.entities.get_mut(&entity_id) {
                    entity.memory_count = entity.memory_count.saturating_sub(1);
                    entity.last_seen = jiff::Timestamp::now();
                }
            }
        }

        data.relations.retain(|_, relation| {
            !relation
                .provenance
                .iter()
                .any(|provenance| provenance == memory_id)
        });
        data.rebuild_indexes();
        Ok(())
    }

    /// Entity.
    pub async fn entity(&self, entity_id_or_name: &str) -> Option<EntityRecord> {
        let data = self.inner.read().await;
        data.resolve_entity_id(entity_id_or_name)
            .and_then(|id| data.entities.get(&id).cloned())
    }

    /// All entities.
    pub async fn all_entities(&self) -> Vec<EntityRecord> {
        self.inner.read().await.entities.values().cloned().collect()
    }

    /// All relations (returns active relations by default; use `all_relations_with_options` for history).
    pub async fn all_relations(&self) -> Vec<EntityRelationRecord> {
        let now = Timestamp::now();
        self.inner
            .read()
            .await
            .relations
            .values()
            .filter(|r| !r.is_invalidated_at(now))
            .cloned()
            .collect()
    }

    /// All relations with explicit bi-temporal filtering options.
    pub async fn all_relations_with_options(
        &self,
        as_of: Option<Timestamp>,
        include_invalidated: bool,
    ) -> Vec<EntityRelationRecord> {
        let now = Timestamp::now();
        self.inner
            .read()
            .await
            .relations
            .values()
            .filter(|r| Self::relation_matches_temporal(r, as_of, include_invalidated, now))
            .cloned()
            .collect()
    }

    /// Relations for entity (active relations only by default).
    pub async fn relations_for_entity(
        &self,
        entity_id_or_name: &str,
        max_depth: usize,
        relation_types: Option<&[String]>,
        direction: GraphDirection,
    ) -> Result<GraphRelationsView> {
        self.relations_for_entity_with_options(
            entity_id_or_name,
            max_depth,
            relation_types,
            direction,
            None,
            false,
        )
        .await
    }

    /// Relations for entity with explicit bi-temporal filtering options.
    pub async fn relations_for_entity_with_options(
        &self,
        entity_id_or_name: &str,
        max_depth: usize,
        relation_types: Option<&[String]>,
        direction: GraphDirection,
        as_of: Option<Timestamp>,
        include_invalidated: bool,
    ) -> Result<GraphRelationsView> {
        let now = Timestamp::now();
        let data = self.inner.read().await;
        let entity_id = data
            .resolve_entity_id(entity_id_or_name)
            .ok_or_else(|| anyhow!("entity not found: {entity_id_or_name}"))?;
        let traversal = Self::traverse_locked(
            &data,
            &entity_id,
            max_depth,
            relation_types,
            direction,
            as_of,
            include_invalidated,
            now,
        );
        let relations = Self::relations_from_locked(
            &data,
            &entity_id,
            relation_types,
            direction,
            as_of,
            include_invalidated,
            now,
        );

        Ok(GraphRelationsView {
            entity_id: Some(entity_id),
            direction,
            max_depth,
            total_relations: relations.len(),
            relations,
            traversal,
        })
    }

    /// Entity neighbors (active relations only by default).
    pub async fn entity_neighbors(
        &self,
        entity_id_or_name: &str,
        max_depth: usize,
        relation_types: Option<&[String]>,
        direction: GraphDirection,
    ) -> Result<EntityNeighbors> {
        let now = Timestamp::now();
        let data = self.inner.read().await;
        let entity_id = data
            .resolve_entity_id(entity_id_or_name)
            .ok_or_else(|| anyhow!("entity not found: {entity_id_or_name}"))?;
        let entity = data
            .entities
            .get(&entity_id)
            .cloned()
            .ok_or_else(|| anyhow!("entity not found: {entity_id}"))?;
        let traversal = Self::traverse_locked(
            &data,
            &entity_id,
            max_depth,
            relation_types,
            direction,
            None,
            false,
            now,
        );
        let incoming = Self::relations_from_ids_locked(
            &data,
            &entity_id,
            relation_types,
            true,
            None,
            false,
            now,
        );
        let outgoing = Self::relations_from_ids_locked(
            &data,
            &entity_id,
            relation_types,
            false,
            None,
            false,
            now,
        );

        Ok(EntityNeighbors {
            entity,
            incoming,
            outgoing,
            traversal,
        })
    }

    /// Export json.
    pub async fn export_json(&self) -> Result<String> {
        let data = self.inner.read().await;
        serde_json::to_string(&*data).map_err(|e| anyhow!("failed to export json: {e}"))
    }

    /// Import json.
    pub async fn import_json(&self, json: &str) -> Result<()> {
        let mut data = self.inner.write().await;
        let imported: GraphData =
            serde_json::from_str(json).map_err(|e| anyhow!("failed to import json: {e}"))?;
        *data = imported;
        data.rebuild_indexes();
        Ok(())
    }

    /// Export bincode (v2 serde-compat encoding).
    pub async fn export_bincode(&self) -> Result<Vec<u8>> {
        let data = self.inner.read().await;
        bincode::serde::encode_to_vec(&*data, bincode::config::standard())
            .map_err(|e| anyhow!("failed to export bincode: {e}"))
    }

    /// Import bincode (v2 serde-compat encoding).
    pub async fn import_bincode(&self, bytes: &[u8]) -> Result<()> {
        let mut data = self.inner.write().await;
        let (imported, _len): (GraphData, usize) =
            bincode::serde::borrow_decode_from_slice(bytes, bincode::config::standard())
                .map_err(|e| anyhow!("failed to import bincode: {e}"))?;
        *data = imported;
        data.rebuild_indexes();
        Ok(())
    }

    /// Apply decay.
    pub async fn apply_decay(&self, factor: f32) -> Result<()> {
        let mut data = self.inner.write().await;
        data.apply_decay(factor, Timestamp::now());
        Ok(())
    }

    /// Run inference.
    pub async fn run_inference(&self) -> Result<Vec<EntityRelationRecord>> {
        let mut data = self.inner.write().await;
        let inferred = inference::InferenceEngine::run(&mut data);
        if !inferred.is_empty() {
            data.rebuild_indexes();
        }
        Ok(inferred)
    }

    /// Merge entities.
    pub async fn merge_entities(
        &self,
        primary_id: &str,
        secondary_id: &str,
    ) -> Result<EntityRecord> {
        let mut data = self.inner.write().await;
        let primary_id = data
            .resolve_entity_id(primary_id)
            .ok_or_else(|| anyhow!("primary entity not found: {primary_id}"))?;
        let secondary_id = data
            .resolve_entity_id(secondary_id)
            .ok_or_else(|| anyhow!("secondary entity not found: {secondary_id}"))?;
        if primary_id == secondary_id {
            return data
                .entities
                .get(&primary_id)
                .cloned()
                .ok_or_else(|| anyhow!("entity not found: {primary_id}"));
        }

        let Some(mut secondary) = data.entities.remove(&secondary_id) else {
            return Err(anyhow!("secondary entity not found: {secondary_id}"));
        };
        let merged = {
            let Some(primary) = data.entities.get_mut(&primary_id) else {
                return Err(anyhow!("primary entity not found: {primary_id}"));
            };

            primary.aliases.push(secondary.name.clone());
            primary.aliases.append(&mut secondary.aliases);
            primary.aliases.sort();
            primary.aliases.dedup();
            primary.occurrence_count += secondary.occurrence_count;
            primary.memory_count += secondary.memory_count;
            primary.merged_from.push(secondary.id.clone());
            primary.merged_from.append(&mut secondary.merged_from);
            primary.merged_from.sort();
            primary.merged_from.dedup();
            primary.last_seen = primary.last_seen.max(secondary.last_seen);
            if primary.description.is_none() {
                primary.description = secondary.description.take();
            }

            primary.clone()
        };

        let neighbor_ids: Vec<String> = data
            .relation_neighbors(&secondary_id)
            .iter()
            .cloned()
            .collect();
        for entity_id in neighbor_ids {
            if entity_id == primary_id {
                continue;
            }
            data.relink_relation_neighbor(&secondary_id, &primary_id, &entity_id);
        }
        data.remove_relations_for_entity(&secondary_id);
        data.rebuild_indexes();
        Ok(merged)
    }

    /// Shims for backward compatibility
    pub fn extract_entities(text: &str) -> Vec<ExtractedEntity> {
        extraction::extract_entities(text)
    }

    /// Extract relation candidates.
    pub fn extract_relation_candidates(text: &str) -> Vec<RawRelation> {
        extraction::extract_relation_candidates(text)
    }

    async fn index_memory(
        &self,
        memory_id: &str,
        metadata: Option<&serde_json::Value>,
        extracted: Vec<ExtractedEntity>,
        relation_candidates: Vec<RawRelation>,
    ) -> Result<GraphRelationsView> {
        let now = Timestamp::now();
        let mut data = self.inner.write().await;
        let memory_key = memory_id.to_string();
        let mut entity_ids = Vec::new();
        let mut seen_entities = HashSet::new();

        let is_overwrite = if let Some(existing_entities) = data.memory_entities.remove(&memory_key)
        {
            for entity_id in existing_entities {
                if let Some(entity) = data.entities.get_mut(&entity_id) {
                    entity.memory_count = entity.memory_count.saturating_sub(1);
                }
            }
            true
        } else {
            false
        };

        if is_overwrite {
            let before_relations = data.relations.len();
            data.relations.retain(|_, relation| {
                !relation
                    .provenance
                    .iter()
                    .any(|provenance| provenance == memory_id)
            });
            if data.relations.len() < before_relations {
                data.rebuild_indexes();
            }
        }

        for entity in extracted {
            let entity_id = data.upsert_entity(entity, &memory_key, metadata, now);
            if seen_entities.insert(entity_id.clone()) {
                entity_ids.push(entity_id);
            }
        }

        let meta_valid_at = metadata
            .and_then(|m| {
                m.get("valid_at")
                    .or_else(|| m.get("reference_time"))
                    .and_then(|v| v.as_str())
            })
            .and_then(|s| s.parse::<Timestamp>().ok())
            .or(Some(now));
        let meta_invalid_at = metadata
            .and_then(|m| m.get("invalid_at").and_then(|v| v.as_str()))
            .and_then(|s| s.parse::<Timestamp>().ok());

        let mut created_relations = Vec::new();
        let co_occurrence_score = extraction::co_occurrence_score(entity_ids.len());
        for i in 0..entity_ids.len() {
            for j in (i + 1)..entity_ids.len() {
                let source = entity_ids[i].clone();
                let target = entity_ids[j].clone();
                let relation = data.upsert_relation(RelationUpsert {
                    source: &source,
                    target: &target,
                    relation_type: "co_occurs_with",
                    weight: co_occurrence_score,
                    co_occurrence_score,
                    memory_id: Some(memory_id),
                    now,
                    valid_at: meta_valid_at,
                    invalid_at: meta_invalid_at,
                });
                created_relations.push(relation.clone());
                created_relations.push(data.upsert_relation(RelationUpsert {
                    source: &target,
                    target: &source,
                    relation_type: "co_occurs_with",
                    weight: co_occurrence_score,
                    co_occurrence_score,
                    memory_id: Some(memory_id),
                    now,
                    valid_at: meta_valid_at,
                    invalid_at: meta_invalid_at,
                }));
            }
        }

        for raw_relation in relation_candidates {
            let Some(source_id) = data.resolve_entity_id(&raw_relation.source) else {
                continue;
            };
            let Some(target_id) = data.resolve_entity_id(&raw_relation.target) else {
                continue;
            };
            let relation = data.upsert_relation(RelationUpsert {
                source: &source_id,
                target: &target_id,
                relation_type: &raw_relation.relation_type,
                weight: raw_relation.score,
                co_occurrence_score: 0.0,
                memory_id: Some(memory_id),
                now,
                valid_at: meta_valid_at,
                invalid_at: meta_invalid_at,
            });
            created_relations.push(relation);
        }

        if let Some(metadata) = metadata {
            if let Some(description) = metadata.get("description").and_then(|value| value.as_str())
            {
                if let Some(first_id) = entity_ids.first() {
                    if let Some(entity) = data.entities.get_mut(first_id) {
                        if entity.description.is_none() {
                            entity.description = Some(description.to_string());
                        }
                    }
                }
            }
        }

        data.memory_entities
            .insert(memory_key.clone(), entity_ids.iter().cloned().collect());

        let relations: Vec<_> = created_relations
            .into_iter()
            .filter(|relation| relation.provenance.iter().any(|item| item == memory_id))
            .collect();
        Ok(GraphRelationsView {
            entity_id: data
                .memory_entities
                .get(&memory_key)
                .and_then(|set| set.iter().next().cloned()),
            direction: GraphDirection::Both,
            max_depth: 1,
            total_relations: relations.len(),
            relations,
            traversal: Vec::new(),
        })
    }

    fn relation_matches_temporal(
        relation: &EntityRelationRecord,
        as_of: Option<Timestamp>,
        include_invalidated: bool,
        now: Timestamp,
    ) -> bool {
        if let Some(at) = as_of {
            relation.is_valid_at(at)
        } else if include_invalidated {
            true
        } else {
            !relation.is_invalidated_at(now)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn traverse_locked(
        data: &GraphData,
        start_entity: &str,
        max_depth: usize,
        relation_types: Option<&[String]>,
        direction: GraphDirection,
        as_of: Option<Timestamp>,
        include_invalidated: bool,
        now: Timestamp,
    ) -> Vec<TraversalStep> {
        let mut visited = HashSet::new();
        let mut queue = VecDeque::from([(
            start_entity.to_string(),
            0usize,
            vec![start_entity.to_string()],
        )]);
        let mut steps = Vec::new();

        while let Some((entity_id, depth, path)) = queue.pop_front() {
            if depth >= max_depth || !visited.insert((entity_id.clone(), depth)) {
                continue;
            }

            for relation in Self::relations_from_locked(
                data,
                &entity_id,
                relation_types,
                direction,
                as_of,
                include_invalidated,
                now,
            ) {
                let next = if relation.source == entity_id {
                    relation.target.clone()
                } else {
                    relation.source.clone()
                };
                let mut next_path = path.clone();
                next_path.push(next.clone());
                steps.push(TraversalStep {
                    from: relation.source.clone(),
                    to: relation.target.clone(),
                    relation_type: relation.relation_type.clone(),
                    depth,
                    weight: relation.weight,
                    path: next_path.clone(),
                });
                queue.push_back((next, depth + 1, next_path));
            }
        }

        steps
    }

    fn relations_from_locked(
        data: &GraphData,
        entity_id: &str,
        relation_types: Option<&[String]>,
        direction: GraphDirection,
        as_of: Option<Timestamp>,
        include_invalidated: bool,
        now: Timestamp,
    ) -> Vec<EntityRelationRecord> {
        match direction {
            GraphDirection::Outgoing => Self::relations_from_ids_locked(
                data,
                entity_id,
                relation_types,
                false,
                as_of,
                include_invalidated,
                now,
            ),
            GraphDirection::Incoming => Self::relations_from_ids_locked(
                data,
                entity_id,
                relation_types,
                true,
                as_of,
                include_invalidated,
                now,
            ),
            GraphDirection::Both => {
                let mut relations = Self::relations_from_ids_locked(
                    data,
                    entity_id,
                    relation_types,
                    false,
                    as_of,
                    include_invalidated,
                    now,
                );
                relations.extend(Self::relations_from_ids_locked(
                    data,
                    entity_id,
                    relation_types,
                    true,
                    as_of,
                    include_invalidated,
                    now,
                ));
                relations
            }
        }
    }

    fn relations_from_ids_locked(
        data: &GraphData,
        entity_id: &str,
        relation_types: Option<&[String]>,
        incoming: bool,
        as_of: Option<Timestamp>,
        include_invalidated: bool,
        now: Timestamp,
    ) -> Vec<EntityRelationRecord> {
        let keys = if incoming {
            data.incoming.get(entity_id)
        } else {
            data.outgoing.get(entity_id)
        };
        let Some(keys) = keys else {
            return Vec::new();
        };

        keys.iter()
            .filter_map(|other_id| {
                data.relations.values().find(|relation| {
                    let endpoints_match = if incoming {
                        relation.source == *other_id && relation.target == entity_id
                    } else {
                        relation.source == entity_id && relation.target == *other_id
                    };
                    endpoints_match
                        && Self::relation_matches_temporal(
                            relation,
                            as_of,
                            include_invalidated,
                            now,
                        )
                })
            })
            .filter(|relation| {
                relation_types
                    .map(|allowed| allowed.iter().any(|item| item == &relation.relation_type))
                    .unwrap_or(true)
            })
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn indexes_entities_relations_and_traversal() {
        let graph = EntityGraph::new();
        let view = graph
            .upsert_memory(
                "memory-1",
                "BELA works at SWAL and knows Alex in Bogota.",
                None,
            )
            .await
            .expect("test assertion");

        assert!(view.total_relations > 0);
        let bela = graph.entity("BELA").await.expect("entity should exist");
        let neighbors = graph
            .entity_neighbors(&bela.id, 2, None, GraphDirection::Both)
            .await
            .expect("test assertion");
        assert_eq!(neighbors.entity.id, bela.id);
        assert!(!neighbors.traversal.is_empty());
    }

    #[tokio::test]
    async fn merges_entities_and_preserves_aliases() {
        let graph = EntityGraph::new();
        graph
            .upsert_memory("memory-1", "Alice works at Acme", None)
            .await
            .expect("test assertion");
        graph
            .upsert_memory("memory-2", "Alicia knows Bob", None)
            .await
            .expect("test assertion");

        let entities = graph.all_entities().await;
        assert!(!entities.is_empty());
        let primary = graph
            .merge_entities("Alice", "Alicia")
            .await
            .expect("test assertion");
        assert!(primary
            .aliases
            .iter()
            .any(|alias| alias.eq_ignore_ascii_case("Alicia")));
    }

    #[tokio::test]
    async fn serialization_roundtrip() {
        let graph = EntityGraph::new();
        graph
            .upsert_memory("memory-1", "Alice works at Acme", None)
            .await
            .unwrap();

        // JSON
        let json = graph.export_json().await.unwrap();
        let graph2 = EntityGraph::new();
        graph2.import_json(&json).await.unwrap();
        assert_eq!(graph2.all_entities().await.len(), 2);

        // Bincode
        let bytes = graph.export_bincode().await.unwrap();
        let graph3 = EntityGraph::new();
        graph3.import_bincode(&bytes).await.unwrap();
        assert_eq!(graph3.all_entities().await.len(), 2);
    }

    #[tokio::test]
    async fn test_decay() {
        let graph = EntityGraph::new();
        graph
            .upsert_memory("memory-1", "Alice works at Acme", None)
            .await
            .unwrap();

        let initial_relations = graph.all_relations().await;
        assert!(!initial_relations.is_empty());
        let initial_weight = initial_relations[0].weight;

        // Manually adjust updated_at back in time
        {
            let mut data = graph.inner.write().await;
            for r in data.relations.values_mut() {
                r.updated_at = jiff::Timestamp::now()
                    .checked_sub(jiff::Span::new().hours(24))
                    .unwrap();
            }
            for e in data.entities.values_mut() {
                e.last_seen = jiff::Timestamp::now()
                    .checked_sub(jiff::Span::new().hours(24))
                    .unwrap();
            }
        }

        // Apply 10% hourly decay
        graph.apply_decay(0.1).await.unwrap();

        let decayed_relations = graph.all_relations().await;
        assert!(decayed_relations[0].weight < initial_weight);
    }

    #[tokio::test]
    async fn test_decay_extensive() {
        let graph = EntityGraph::new();
        graph
            .upsert_memory("memory-1", "Alice works at Acme", None)
            .await
            .unwrap();

        let initial_relations = graph.all_relations().await;
        let initial_entities = graph.all_entities().await;
        assert!(!initial_relations.is_empty());
        assert!(!initial_entities.is_empty());

        let initial_weight = initial_relations[0].weight;
        let initial_trust = initial_entities[0].trust_score;

        // 1. Zero factor decay (no decay should happen)
        {
            let mut data = graph.inner.write().await;
            for r in data.relations.values_mut() {
                r.updated_at = jiff::Timestamp::now()
                    .checked_sub(jiff::Span::new().hours(12))
                    .unwrap();
            }
            for e in data.entities.values_mut() {
                e.last_seen = jiff::Timestamp::now()
                    .checked_sub(jiff::Span::new().hours(12))
                    .unwrap();
            }
        }
        graph.apply_decay(0.0).await.unwrap();
        assert_eq!(graph.all_relations().await[0].weight, initial_weight);
        assert_eq!(graph.all_entities().await[0].trust_score, initial_trust);

        // 2. Clamp factor > 1.0 down to 1.0 (complete decay)
        // Manually adjust updated_at back in time again
        {
            let mut data = graph.inner.write().await;
            for r in data.relations.values_mut() {
                r.updated_at = jiff::Timestamp::now()
                    .checked_sub(jiff::Span::new().hours(12))
                    .unwrap();
            }
            for e in data.entities.values_mut() {
                e.last_seen = jiff::Timestamp::now()
                    .checked_sub(jiff::Span::new().hours(12))
                    .unwrap();
            }
        }
        graph.apply_decay(1.5).await.unwrap();
        assert_eq!(graph.all_relations().await[0].weight, 0.0);
        assert_eq!(graph.all_entities().await[0].trust_score, 0.0);

        // Restore initial values
        {
            let mut data = graph.inner.write().await;
            for r in data.relations.values_mut() {
                r.weight = initial_weight;
                r.confidence_score = 1.0;
                r.updated_at = jiff::Timestamp::now()
                    .checked_sub(jiff::Span::new().hours(24))
                    .unwrap();
            }
            for e in data.entities.values_mut() {
                e.trust_score = initial_trust;
                e.last_seen = jiff::Timestamp::now()
                    .checked_sub(jiff::Span::new().hours(24))
                    .unwrap();
            }
        }

        // 3. Normal decay of 5% hourly over 24 hours
        graph.apply_decay(0.05).await.unwrap();
        let decayed_relations = graph.all_relations().await;
        let decayed_entities = graph.all_entities().await;
        assert!(decayed_relations[0].weight < initial_weight);
        assert!(decayed_entities[0].trust_score < initial_trust);

        // 4. Clamp negative factor to 0.0 (no decay)
        let before_negative_weight = decayed_relations[0].weight;
        {
            let mut data = graph.inner.write().await;
            for r in data.relations.values_mut() {
                r.updated_at = jiff::Timestamp::now()
                    .checked_sub(jiff::Span::new().hours(10))
                    .unwrap();
            }
        }
        graph.apply_decay(-0.2).await.unwrap();
        assert_eq!(
            graph.all_relations().await[0].weight,
            before_negative_weight
        );
    }

    #[test]
    fn test_semantic_extraction_large_text() {
        use std::time::Instant;

        // Construct a large 60KB text with various repeating sentences, punctuation, and entities
        let base_paragraphs = [
            "BELA works at SWAL and knows Alex in Bogota.",
            "Alice works at Acme Corporation in New York and uses Rust with Python.",
            "Bob is a SoftwareEngineer and part of the CoreTeam.",
            "Acme Corp is located in London near the Thames River.",
            "This is a paragraph with no special entities, just common words like the, of, that, these, those, and so on.",
            "The model Qwen2.5-Coder-7B is a state of the art LLM used by developers globally.",
        ];

        let mut large_text = String::new();
        for i in 0..150 {
            for (p_idx, p) in base_paragraphs.iter().enumerate() {
                large_text.push_str(p);
                large_text.push_str(&format!(" [Marker-{}-{}] ", i, p_idx));
                large_text.push('\n');
            }
        }

        assert!(
            large_text.len() >= 60 * 1024,
            "Text should be at least 60KB, got {} bytes",
            large_text.len()
        );

        let start = Instant::now();
        let entities = EntityGraph::extract_entities(&large_text);
        let duration_entities = start.elapsed();

        let start_relations = Instant::now();
        let relations = EntityGraph::extract_relation_candidates(&large_text);
        let duration_relations = start_relations.elapsed();

        println!(
            "Large text semantic extraction completed: {} bytes, {} entities (took {:?}), {} relations (took {:?})",
            large_text.len(),
            entities.len(),
            duration_entities,
            relations.len(),
            duration_relations
        );

        // Verify that extraction completes very quickly (under 2000ms in debug mode, typically <20ms in release) and doesn't saturate or hang
        assert!(
            duration_entities.as_millis() < 2000,
            "Entity extraction took too long: {:?}",
            duration_entities
        );
        assert!(
            duration_relations.as_millis() < 2000,
            "Relation extraction took too long: {:?}",
            duration_relations
        );

        // Ensure we successfully parsed the expected entities
        assert!(entities.iter().any(|e| e.name == "BELA"));
        assert!(entities.iter().any(|e| e.name.contains("Acme")));
        assert!(relations.iter().any(|r| r.relation_type == "works_at"));
    }

    #[tokio::test]
    async fn test_inference() {
        let graph = EntityGraph::new();

        // (Alice works_at Acme) AND (Acme located_in London) => (Alice located_in London)
        graph
            .upsert_memory("m1", "Alice works at Acme", None)
            .await
            .unwrap();
        graph
            .upsert_memory("m2", "Acme located in London", None)
            .await
            .unwrap();

        let inferred = graph.run_inference().await.unwrap();
        assert!(!inferred.is_empty());

        let data = graph.inner.read().await;
        let alice_london = inferred
            .iter()
            .find(|r| r.source_name(&data) == "alice" && r.target_name(&data) == "london");
        assert!(alice_london.is_some());
    }

    #[tokio::test]
    async fn test_concurrent_graph_operations() {
        use std::sync::Arc;

        let graph = Arc::new(EntityGraph::new());
        let mut tasks = Vec::new();

        // Spawn concurrent tasks that read, write, decay, and export snapshots of the same EntityGraph
        for i in 0..20 {
            let g = Arc::clone(&graph);
            tasks.push(tokio::spawn(async move {
                let memory_id = format!("mem-{}", i);

                // Concurrent Upsert
                let content = format!(
                    "User{} works at Company{} and knows User{} who lives in City{}.",
                    i,
                    i,
                    i + 1,
                    i
                );
                g.upsert_memory(&memory_id, &content, None).await.unwrap();

                // Concurrent Export
                let _json = g.export_json().await.unwrap();

                // Concurrent Decay and Inference
                if i % 3 == 0 {
                    g.apply_decay(0.05).await.unwrap();
                }
                if i % 5 == 0 {
                    let _ = g.run_inference().await.unwrap();
                }

                // Concurrent Read / Neighbors lookup
                let _entities = g.all_entities().await;

                // Concurrent Removal
                if i % 2 == 0 {
                    g.remove_memory(&memory_id).await.unwrap();
                }
            }));
        }

        // Wait for all concurrent tasks to finish to ensure no deadlocks or lock poisoning
        for task in tasks {
            let res = task.await;
            assert!(
                res.is_ok(),
                "Concurrent graph operation task failed/panicked"
            );
        }

        // Verify the final graph can be exported and imported perfectly
        let final_json = graph
            .export_json()
            .await
            .expect("Can export after concurrent access");
        let new_graph = EntityGraph::new();
        new_graph
            .import_json(&final_json)
            .await
            .expect("Can import the exported concurrent graph state");

        println!(
            "Concurrent stress test complete. Entities in graph: {}, Relations: {}",
            graph.all_entities().await.len(),
            graph.all_relations().await.len()
        );
    }

    #[tokio::test]
    async fn test_concurrent_graph_operations_heavy() {
        use std::sync::Arc;
        use std::time::Duration;

        let graph = Arc::new(EntityGraph::new());
        let mut tasks = Vec::new();

        // Spawn 60 concurrent Tokio tasks performing heavy read/write operations
        for i in 0..60 {
            let g = Arc::clone(&graph);
            tasks.push(tokio::spawn(async move {
                let memory_id = format!("heavy-mem-{}", i);

                // Perform writes
                let content = format!(
                    "Node{} links to Node{} and relates to Node{}.",
                    i,
                    i + 1,
                    i + 2
                );
                let _ = g.upsert_memory(&memory_id, &content, None).await.unwrap();

                // Perform reads & queries
                let _entities = g.all_entities().await;
                let _relations = g.all_relations().await;

                if i % 3 == 0 {
                    let _ = g.entity(&format!("Node{}", i)).await;
                    let _ = g
                        .entity_neighbors(&format!("Node{}", i), 2, None, GraphDirection::Both)
                        .await;
                }

                // Apply decay and inference under load
                if i % 5 == 0 {
                    let _ = g.apply_decay(0.02).await;
                }
                if i % 7 == 0 {
                    let _ = g.run_inference().await;
                }

                // Some tasks perform removals
                if i % 4 == 0 {
                    let _ = g.remove_memory(&memory_id).await;
                }
            }));
        }

        // Set a strict timeout of 10 seconds to ensure it does not deadlock
        let timeout_res = tokio::time::timeout(Duration::from_secs(10), async move {
            for task in tasks {
                task.await.expect("Task panicked or failed");
            }
        })
        .await;

        assert!(
            timeout_res.is_ok(),
            "EntityGraph concurrent operations deadlocked or timed out under heavy load"
        );

        // Verify state is consistent
        let entities = graph.all_entities().await;
        let relations = graph.all_relations().await;
        println!(
            "Heavy concurrent stress test completed successfully. Entities: {}, Relations: {}",
            entities.len(),
            relations.len()
        );
    }

    async fn bench_ingest_batch(count: usize) -> std::time::Duration {
        let graph = EntityGraph::new();
        let start = std::time::Instant::now();
        for i in 0..count {
            let memory_id = format!("bench-mem-{i}");
            let content = format!("Alice{i} works at Acme{i} and uses Rust{i} in City{i}.");
            graph
                .upsert_memory(&memory_id, &content, None)
                .await
                .expect("batch upsert should succeed");
        }
        start.elapsed()
    }

    #[tokio::test]
    async fn test_incremental_index_equivalence_and_overwrite_behavior() {
        let assert_indexes_match_rebuild = |data: &GraphData| {
            let mut rebuilt = data.clone();
            rebuilt.rebuild_indexes();

            assert_eq!(data.relation_lookup, rebuilt.relation_lookup);
            for (k, v) in &rebuilt.entity_lookup {
                assert_eq!(
                    data.entity_lookup.get(k),
                    Some(v),
                    "entity_lookup mismatch for key {k}"
                );
            }
            assert_eq!(data.entity_lookup.len(), rebuilt.entity_lookup.len());

            let all_outgoing_keys: HashSet<&String> = data
                .outgoing
                .keys()
                .chain(rebuilt.outgoing.keys())
                .collect();
            for key in all_outgoing_keys {
                let inc = data.outgoing.get(key).cloned().unwrap_or_default();
                let reb = rebuilt.outgoing.get(key).cloned().unwrap_or_default();
                assert_eq!(inc, reb, "outgoing mismatch for entity {key}");
            }

            let all_incoming_keys: HashSet<&String> = data
                .incoming
                .keys()
                .chain(rebuilt.incoming.keys())
                .collect();
            for key in all_incoming_keys {
                let inc = data.incoming.get(key).cloned().unwrap_or_default();
                let reb = rebuilt.incoming.get(key).cloned().unwrap_or_default();
                assert_eq!(inc, reb, "incoming mismatch for entity {key}");
            }
        };

        let graph = EntityGraph::new();
        storage::reset_rebuild_indexes_count();

        // 1. Insert new memories (including one with no entities and overlapping entities).
        graph
            .upsert_memory("mem-1", "Alice works at Acme in London.", None)
            .await
            .unwrap();
        graph
            .upsert_memory("mem-2", "Bob knows Alice and uses Rust.", None)
            .await
            .unwrap();
        graph
            .upsert_memory("mem-empty", "the and or with from", None)
            .await
            .unwrap();

        assert_eq!(
            storage::rebuild_indexes_count(),
            0,
            "new memory inserts must not trigger rebuild_indexes"
        );
        {
            let data = graph.inner.read().await;
            assert_indexes_match_rebuild(&data);
        }

        // 2. Overwriting an existing memory that had zero relations must not trigger rebuild_indexes.
        storage::reset_rebuild_indexes_count();
        graph
            .upsert_memory("mem-empty", "Carol works at Globex.", None)
            .await
            .unwrap();
        assert_eq!(
            storage::rebuild_indexes_count(),
            0,
            "overwrite removing zero relations must not trigger rebuild_indexes"
        );
        {
            let data = graph.inner.read().await;
            assert_indexes_match_rebuild(&data);
        }

        // 3. Overwriting an existing memory with relations removes stale provenance and rebuilds once.
        storage::reset_rebuild_indexes_count();
        graph
            .upsert_memory("mem-1", "Alice works at Initech.", None)
            .await
            .unwrap();
        assert_eq!(
            storage::rebuild_indexes_count(),
            1,
            "overwrite removing stale relations should rebuild indexes once"
        );
        {
            let data = graph.inner.read().await;
            assert_indexes_match_rebuild(&data);
        }

        // Verify stale relation (Alice works_at Acme from mem-1) is gone and new relation exists.
        let alice = graph.entity("Alice").await.expect("Alice should exist");
        let neighbors = graph
            .entity_neighbors(&alice.id, 1, None, GraphDirection::Outgoing)
            .await
            .unwrap();
        let all_relations = graph.all_relations().await;
        let data = graph.inner.read().await;
        assert!(
            all_relations.iter().any(|r| {
                r.source == alice.id
                    && r.relation_type == "works_at"
                    && r.target_name(&data) == "initech"
            }),
            "new works_at relation to Initech should exist"
        );
        assert!(
            neighbors
                .outgoing
                .iter()
                .any(|r| r.target_name(&data) == "initech"),
            "Initech should be an outgoing neighbor of Alice"
        );
        assert!(
            !neighbors
                .outgoing
                .iter()
                .any(|r| r.target_name(&data) == "acme"),
            "stale relations to Acme from overwritten mem-1 should be removed"
        );
        assert!(
            !all_relations
                .iter()
                .any(|r| r.source == alice.id && r.target_name(&data) == "acme"),
            "no stale relations from Alice to Acme should remain"
        );
        drop(data);

        // Verify JSON and bincode snapshots remain valid and equivalent after import.
        let json = graph.export_json().await.unwrap();
        let from_json = EntityGraph::new();
        from_json.import_json(&json).await.unwrap();
        assert_eq!(
            graph.all_entities().await.len(),
            from_json.all_entities().await.len()
        );
        assert_eq!(
            graph.all_relations().await.len(),
            from_json.all_relations().await.len()
        );

        let bytes = graph.export_bincode().await.unwrap();
        let from_bincode = EntityGraph::new();
        from_bincode.import_bincode(&bytes).await.unwrap();
        assert_eq!(
            graph.all_entities().await.len(),
            from_bincode.all_entities().await.len()
        );
        assert_eq!(
            graph.all_relations().await.len(),
            from_bincode.all_relations().await.len()
        );
    }

    #[tokio::test]
    async fn test_batch_ingestion_linear_scaling() {
        // Warm up LazyLock regexes before timing.
        let _ = bench_ingest_batch(5).await;

        storage::reset_rebuild_indexes_count();
        let dur_250 = bench_ingest_batch(250).await;
        let dur_500 = bench_ingest_batch(500).await;
        assert_eq!(
            storage::rebuild_indexes_count(),
            0,
            "batch ingestion of new memories must perform zero full-graph rebuilds"
        );

        let ratio = dur_500.as_secs_f64() / dur_250.as_secs_f64().max(1e-9);
        println!(
            "Batch ingestion latency: 250 memories = {:?}, 500 memories = {:?}, ratio (500/250) = {:.2}x",
            dur_250, dur_500, ratio
        );

        assert!(
            ratio < 3.2,
            "expected linear scaling for 500 vs 250 memories (got {:.2}x: {:?} vs {:?})",
            ratio,
            dur_500,
            dur_250
        );
        assert!(
            dur_500.as_secs() < 15,
            "500-memory ingestion took too long: {:?}",
            dur_500
        );
    }
}

// ── WAVE-3.08 Knowledge graph consolidation + belief decay + 4-tier Context Zone + dedup ──

/// Knowledge graph consolidation helper (WAVE-3.08)
/// Consolidates duplicate entities, applies belief decay, and maps to 4-tier ContextZone.
#[derive(Debug, Clone)]
pub struct KnowledgeConsolidator {
    pub dedup_threshold: f32,
    pub decay_rate: f32,
    pub zone_weights: [f32; 4],
}

impl Default for KnowledgeConsolidator {
    fn default() -> Self {
        Self {
            dedup_threshold: 0.85,
            decay_rate: 0.02,
            zone_weights: [1.0, 0.8, 0.6, 0.4], // Atomic, Cluster, Global, Relational
        }
    }
}

impl KnowledgeConsolidator {
    pub fn new(dedup_threshold: f32, decay_rate: f32) -> Self {
        Self {
            dedup_threshold,
            decay_rate,
            zone_weights: [1.0, 0.8, 0.6, 0.4],
        }
    }

    /// Deduplicate entities by name similarity (stub: exact + case-insensitive)
    pub fn dedup_entities(&self, names: Vec<String>) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for n in names {
            let key = n.to_lowercase();
            if seen.insert(key) {
                out.push(n);
            }
        }
        out
    }

    /// Apply belief decay to a score
    pub fn apply_decay(&self, score: f32, age_days: f32) -> f32 {
        score * (-self.decay_rate * age_days).exp()
    }

    /// Map to 4-tier ContextZone weight
    pub fn zone_weight(&self, zone: &str) -> f32 {
        match zone {
            "atomic" => self.zone_weights[0],
            "cluster" => self.zone_weights[1],
            "global" => self.zone_weights[2],
            "relational" => self.zone_weights[3],
            _ => 0.5,
        }
    }

    /// Consolidation: returns summary of Knowledge graph state
    pub fn consolidation_summary(&self, entity_count: usize, relation_count: usize) -> String {
        format!(
            "Knowledge graph: {} entities, {} relations, dedup_threshold={}, decay_rate={}, zones=Atomic/Cluster/Global/Relational",
            entity_count, relation_count, self.dedup_threshold, self.decay_rate
        )
    }

    /// Executes knowledge graph entity deduplication and memory belief decay on the store.
    pub async fn run_consolidation(
        &self,
        store: &dyn crate::memory::store::MemoryStore,
        workspace_id: &str,
    ) -> Result<ConsolidationReport> {
        let records = store.list(workspace_id).await?;
        let total_processed = records.len();

        let mut all_entity_names = Vec::new();
        for rec in &records {
            let extracted = extraction::extract_entities(&rec.content);
            for e in extracted {
                all_entity_names.push(e.name);
            }
        }

        let raw_count = all_entity_names.len();
        let deduped = self.dedup_entities(all_entity_names);
        let consolidated_entities = raw_count.saturating_sub(deduped.len());

        // Offline consolidate never hard-deletes by age: decay only ranks here,
        // and the evidence-gated utility pruner below is the only deleter.
        let decay_config = crate::memory::decay::DecayConfig {
            prune_threshold: None,
            ..Default::default()
        };
        let decay_mgr = crate::memory::decay::DecayManager::new(decay_config);
        let decay_report = decay_mgr
            .decay_workspace_memories(store, workspace_id)
            .await?;

        let summary = self.consolidation_summary(deduped.len(), 0);

        Ok(ConsolidationReport {
            total_processed,
            consolidated_entities,
            decayed_count: decay_report.decayed_count,
            pruned_count: decay_report.pruned_count,
            reclaimed_bytes: 0,
            summary,
        })
    }
}

/// Consolidation report structure produced by KnowledgeConsolidator.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct ConsolidationReport {
    pub total_processed: usize,
    pub consolidated_entities: usize,
    pub decayed_count: usize,
    pub pruned_count: usize,
    pub reclaimed_bytes: u64,
    pub summary: String,
}

#[cfg(test)]
mod knowledge_tests {
    use super::KnowledgeConsolidator;

    #[test]
    fn test_knowledge_dedup() {
        let k = KnowledgeConsolidator::default();
        let names = vec![
            "Alice".into(),
            "alice".into(),
            "Bob".into(),
            "BOB".into(),
            "Carol".into(),
        ];
        let deduped = k.dedup_entities(names);
        assert_eq!(deduped.len(), 3);
    }

    #[test]
    fn test_knowledge_decay() {
        let k = KnowledgeConsolidator::default();
        let decayed = k.apply_decay(1.0, 10.0);
        assert!(decayed < 1.0 && decayed > 0.0);
        assert!(k.apply_decay(1.0, 0.0) == 1.0);
    }

    #[test]
    fn test_knowledge_zone_weights() {
        let k = KnowledgeConsolidator::default();
        assert!(k.zone_weight("atomic") > k.zone_weight("relational"));
        assert!(k.consolidation_summary(10, 5).contains("Knowledge graph"));
    }

    #[tokio::test]
    async fn test_knowledge_run_consolidation() {
        use crate::memory::store::InMemoryMemoryStore;
        use crate::memory::store::MemoryRecord;
        use crate::memory::store::MemoryStore;

        let store = InMemoryMemoryStore::new();
        let ws = "ws-test";

        store
            .put(MemoryRecord {
                id: "m1".into(),
                workspace_id: ws.into(),
                content: "Alice works at Acme Corporation".into(),
                ..Default::default()
            })
            .await
            .unwrap();

        store
            .put(MemoryRecord {
                id: "m2".into(),
                workspace_id: ws.into(),
                content: "alice works at Acme Corporation in New York".into(),
                ..Default::default()
            })
            .await
            .unwrap();

        let k = KnowledgeConsolidator::default();
        let report = k.run_consolidation(&store, ws).await.unwrap();

        assert_eq!(report.total_processed, 2);
        assert!(report.summary.contains("Knowledge graph"));
    }

    #[tokio::test]
    async fn offline_decay_keeps_old_low_priority_record() {
        use crate::memory::store::InMemoryMemoryStore;
        use crate::memory::store::MemoryRecord;
        use crate::memory::store::MemoryStore;
        let store = InMemoryMemoryStore::new();
        let ws = "ws-test";
        let old_time = jiff::Timestamp::now()
            .checked_sub(jiff::Span::new().hours(40 * 24))
            .unwrap();
        let old_record = MemoryRecord {
            id: "rec-old-low".into(),
            workspace_id: ws.into(),
            content: "Low priority old memory".into(),
            score: 0.15,
            created_at: old_time,
            updated_at: old_time,
            metadata: serde_json::json!({
                "priority": "low"
            }),
            ..Default::default()
        };
        store.put(old_record).await.unwrap();

        let ancient_time = jiff::Timestamp::now()
            .checked_sub(jiff::Span::new().hours(3650 * 24))
            .unwrap();
        let ancient_record = MemoryRecord {
            id: "rec-ancient-ephemeral".into(),
            workspace_id: ws.into(),
            content: "Ephemeral memory far beyond any age limit".into(),
            score: 0.05,
            created_at: ancient_time,
            updated_at: ancient_time,
            metadata: serde_json::json!({
                "memory_priority": "ephemeral"
            }),
            ..Default::default()
        };
        store.put(ancient_record).await.unwrap();

        let k = KnowledgeConsolidator::default();
        let report = k.run_consolidation(&store, ws).await.unwrap();

        assert_eq!(
            report.pruned_count, 0,
            "offline consolidate must not prune decayed records"
        );
        let retrieved = store.get(ws, "rec-old-low").await.unwrap();
        assert!(
            retrieved.is_some(),
            "old low-priority record must survive offline consolidate"
        );
        assert!(
            store
                .get(ws, "rec-ancient-ephemeral")
                .await
                .unwrap()
                .is_some(),
            "a record past its hard age limit must survive offline consolidate"
        );
    }
}
