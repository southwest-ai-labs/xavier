//! SQLite storage implementation for Xavier's Belief Graph.

use anyhow::Result;
use async_trait::async_trait;
use jiff::Timestamp;
use parking_lot::Mutex;
use rusqlite::{params, Connection};
use std::sync::Arc;

use crate::domain::memory::belief::{BeliefEdge, BeliefNode};
use crate::domain::memory::graph::{GraphEntity, GraphEntityType, GraphRelationship};

pub const TABLE_GRAPH_NODES: &str = "graph_nodes";
pub const TABLE_GRAPH_EDGES: &str = "graph_edges";

/// Port for Graph Storage operations.
#[async_trait]
pub trait GraphStorePort: Send + Sync {
    async fn put_node(&self, workspace_id: &str, node: BeliefNode) -> Result<()>;
    async fn get_node(&self, workspace_id: &str, concept: &str) -> Result<Option<BeliefNode>>;
    async fn list_nodes(&self, workspace_id: &str) -> Result<Vec<BeliefNode>>;

    async fn put_edge(&self, workspace_id: &str, edge: BeliefEdge) -> Result<()>;
    async fn list_edges(&self, workspace_id: &str) -> Result<Vec<BeliefEdge>>;
    async fn get_edge(&self, workspace_id: &str, edge_id: &str) -> Result<Option<BeliefEdge>>;
}

pub struct SqliteGraphStore {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteGraphStore {
    /// New.
    pub fn new(conn: Arc<Mutex<Connection>>) -> Result<Self> {
        let store = Self { conn };
        store.init_schema()?;
        Ok(store)
    }

    fn init_schema(&self) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute_batch(&format!(
            r#"
            CREATE TABLE IF NOT EXISTS {} (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                normalized_name TEXT NOT NULL,
                entity_type TEXT NOT NULL,
                aliases TEXT NOT NULL DEFAULT '[]',
                description TEXT,
                trust_score REAL NOT NULL DEFAULT 0.5,
                confirmation_count INTEGER NOT NULL DEFAULT 1,
                language_family TEXT,
                metadata TEXT NOT NULL DEFAULT '{{}}',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS {} (
                id TEXT PRIMARY KEY,
                source_id TEXT NOT NULL,
                target_id TEXT NOT NULL,
                relation_type TEXT NOT NULL,
                weight REAL NOT NULL DEFAULT 0.5,
                confirmation_count INTEGER NOT NULL DEFAULT 1,
                provenance_id TEXT NOT NULL DEFAULT 'unknown',
                contradicts_edge_id TEXT,
                is_inferred INTEGER NOT NULL DEFAULT 0,
                source_language TEXT,
                target_language TEXT,
                metadata TEXT NOT NULL DEFAULT '{{}}',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                valid_at TEXT,
                invalid_at TEXT,
                expired_at TEXT,
                FOREIGN KEY (source_id) REFERENCES {}(id) ON DELETE CASCADE,
                FOREIGN KEY (target_id) REFERENCES {}(id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_graph_nodes_normalized ON {}(normalized_name);
            CREATE INDEX IF NOT EXISTS idx_graph_edges_source ON {}(source_id);
            CREATE INDEX IF NOT EXISTS idx_graph_edges_target ON {}(target_id);
            "#,
            TABLE_GRAPH_NODES,
            TABLE_GRAPH_EDGES,
            TABLE_GRAPH_NODES,
            TABLE_GRAPH_NODES,
            TABLE_GRAPH_NODES,
            TABLE_GRAPH_EDGES,
            TABLE_GRAPH_EDGES
        ))?;

        // Idempotent migration for existing databases created before bi-temporal columns existed.
        let existing_cols: std::collections::HashSet<String> = {
            let mut stmt = conn.prepare(&format!("PRAGMA table_info({})", TABLE_GRAPH_EDGES))?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
            let mut cols = std::collections::HashSet::new();
            for col in rows {
                cols.insert(col?);
            }
            cols
        };

        let migrations = [
            ("provenance_id", "TEXT NOT NULL DEFAULT 'unknown'"),
            ("contradicts_edge_id", "TEXT"),
            ("valid_at", "TEXT"),
            ("invalid_at", "TEXT"),
            ("expired_at", "TEXT"),
        ];
        for (col, def) in migrations {
            if !existing_cols.contains(col) {
                conn.execute(
                    &format!(
                        "ALTER TABLE {} ADD COLUMN {} {}",
                        TABLE_GRAPH_EDGES, col, def
                    ),
                    [],
                )?;
            }
        }

        // Backfill valid_at from created_at for legacy rows.
        conn.execute(
            &format!(
                "UPDATE {} SET valid_at = created_at WHERE valid_at IS NULL",
                TABLE_GRAPH_EDGES
            ),
            [],
        )?;

        conn.execute_batch(&format!(
            r#"
            CREATE INDEX IF NOT EXISTS idx_graph_edges_valid_at ON {}(valid_at);
            CREATE INDEX IF NOT EXISTS idx_graph_edges_invalid_at ON {}(invalid_at);
            CREATE INDEX IF NOT EXISTS idx_graph_edges_expired_at ON {}(expired_at);
            "#,
            TABLE_GRAPH_EDGES, TABLE_GRAPH_EDGES, TABLE_GRAPH_EDGES
        ))?;
        Ok(())
    }

    /// Upsert entity.
    pub fn upsert_entity(&self, entity: GraphEntity) -> Result<String> {
        let conn = self.conn.lock();

        // Deduplication logic: check by normalized_name and entity_type
        let mut stmt = conn.prepare(&format!(
            "SELECT id FROM {} WHERE normalized_name = ?1 AND entity_type = ?2",
            TABLE_GRAPH_NODES
        ))?;

        let existing_id: Option<String> = stmt
            .query_row(
                params![entity.normalized_name, entity.entity_type.as_str()],
                |row| row.get(0),
            )
            .ok();

        if let Some(id) = existing_id {
            // Update existing entity
            conn.execute(
                &format!(
                    "UPDATE {} SET confirmation_count = confirmation_count + 1, trust_score = MIN(1.0, trust_score + 0.1), updated_at = ?2 WHERE id = ?1",
                    TABLE_GRAPH_NODES
                ),
                params![id, Timestamp::now().to_string()],
            )?;
            Ok(id)
        } else {
            // Insert new entity
            conn.execute(
                &format!(
                    "INSERT INTO {} (id, name, normalized_name, entity_type, aliases, description, trust_score, confirmation_count, metadata, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    TABLE_GRAPH_NODES
                ),
                params![
                    entity.id,
                    entity.name,
                    entity.normalized_name,
                    entity.entity_type.as_str(),
                    serde_json::to_string(&entity.aliases)?,
                    entity.description,
                    entity.trust_score,
                    entity.confirmation_count,
                    serde_json::to_string(&entity.metadata)?,
                    entity.created_at.to_string(),
                    entity.updated_at.to_string(),
                ],
            )?;
            Ok(entity.id)
        }
    }

    /// Upsert relationship.
    pub fn upsert_relationship(&self, rel: GraphRelationship) -> Result<String> {
        let conn = self.conn.lock();

        // Check if relationship already exists
        let mut stmt = conn.prepare(&format!(
            "SELECT id FROM {} WHERE source_id = ?1 AND target_id = ?2 AND relation_type = ?3",
            TABLE_GRAPH_EDGES
        ))?;

        let existing_id: Option<String> = stmt
            .query_row(
                params![rel.source_id, rel.target_id, rel.relation_type.as_str()],
                |row| row.get(0),
            )
            .ok();

        if let Some(id) = existing_id {
            // Update existing relationship
            conn.execute(
                &format!(
                    "UPDATE {} SET confirmation_count = confirmation_count + 1, weight = MIN(1.0, weight + 0.1), updated_at = ?2 WHERE id = ?1",
                    TABLE_GRAPH_EDGES
                ),
                params![id, Timestamp::now().to_string()],
            )?;
            Ok(id)
        } else {
            // Insert new relationship
            conn.execute(
                &format!(
                    "INSERT INTO {} (id, source_id, target_id, relation_type, weight, confirmation_count, metadata, created_at, updated_at, valid_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    TABLE_GRAPH_EDGES
                ),
                params![
                    rel.id,
                    rel.source_id,
                    rel.target_id,
                    rel.relation_type.as_str(),
                    rel.weight,
                    rel.confirmation_count,
                    serde_json::to_string(&rel.metadata)?,
                    rel.created_at.to_string(),
                    rel.updated_at.to_string(),
                    rel.created_at.to_string(),
                ],
            )?;
            Ok(rel.id)
        }
    }

    /// Get entity.
    pub fn get_entity(&self, id: &str) -> Result<Option<GraphEntity>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT id, name, normalized_name, entity_type, aliases, description, trust_score, confirmation_count, metadata, created_at, updated_at FROM {} WHERE id = ?",
            TABLE_GRAPH_NODES
        ))?;

        let entity = stmt
            .query_row([id], |row| {
                let entity_type_str: String = row.get(3)?;
                let aliases_str: String = row.get(4)?;
                let metadata_str: String = row.get(8)?;

                Ok(GraphEntity {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    normalized_name: row.get(2)?,
                    entity_type: GraphEntityType::parse(&entity_type_str)
                        .unwrap_or(GraphEntityType::Concept),
                    aliases: serde_json::from_str(&aliases_str).unwrap_or_default(),
                    description: row.get(5)?,
                    trust_score: row.get(6)?,
                    confirmation_count: row.get(7)?,
                    metadata: serde_json::from_str(&metadata_str).unwrap_or_default(),
                    created_at: row
                        .get::<_, String>(9)?
                        .parse::<Timestamp>()
                        .unwrap_or_else(|_| Timestamp::now()),
                    updated_at: row
                        .get::<_, String>(10)?
                        .parse::<Timestamp>()
                        .unwrap_or_else(|_| Timestamp::now()),
                })
            })
            .ok();

        Ok(entity)
    }

    /// List entities.
    pub fn list_entities(&self) -> Result<Vec<GraphEntity>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT id, name, normalized_name, entity_type, aliases, description, trust_score, confirmation_count, metadata, created_at, updated_at FROM {}",
            TABLE_GRAPH_NODES
        ))?;

        let rows = stmt.query_map([], |row| {
            let entity_type_str: String = row.get(3)?;
            let aliases_str: String = row.get(4)?;
            let metadata_str: String = row.get(8)?;

            Ok(GraphEntity {
                id: row.get(0)?,
                name: row.get(1)?,
                normalized_name: row.get(2)?,
                entity_type: GraphEntityType::parse(&entity_type_str)
                    .unwrap_or(GraphEntityType::Concept),
                aliases: serde_json::from_str(&aliases_str).unwrap_or_default(),
                description: row.get(5)?,
                trust_score: row.get(6)?,
                confirmation_count: row.get(7)?,
                metadata: serde_json::from_str(&metadata_str).unwrap_or_default(),
                created_at: row
                    .get::<_, String>(9)?
                    .parse::<Timestamp>()
                    .unwrap_or_else(|_| Timestamp::now()),
                updated_at: row
                    .get::<_, String>(10)?
                    .parse::<Timestamp>()
                    .unwrap_or_else(|_| Timestamp::now()),
            })
        })?;

        let mut entities = Vec::new();
        for entity in rows {
            entities.push(entity?);
        }
        Ok(entities)
    }
}

#[async_trait]
impl GraphStorePort for SqliteGraphStore {
    async fn put_node(&self, _workspace_id: &str, node: BeliefNode) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            &format!(
                "INSERT OR REPLACE INTO {} (id, name, normalized_name, entity_type, aliases, description, trust_score, confirmation_count, language_family, metadata, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                TABLE_GRAPH_NODES
            ),
            params![
                node.id,
                node.concept,
                GraphEntity::normalize(&node.concept),
                GraphEntityType::Concept.as_str(),
                "[]",
                None::<String>,
                node.confidence,
                1,
                node.language_family,
                "{}",
                node.created_at.to_string(),
                node.created_at.to_string(),
            ],
        )?;
        Ok(())
    }

    async fn get_node(&self, _workspace_id: &str, concept: &str) -> Result<Option<BeliefNode>> {
        let conn = self.conn.lock();
        let normalized = GraphEntity::normalize(concept);
        let mut stmt = conn.prepare(&format!(
            "SELECT id, name, trust_score, language_family, created_at FROM {} WHERE normalized_name = ?",
            TABLE_GRAPH_NODES
        ))?;

        let node = stmt
            .query_row([normalized], |row| {
                Ok(BeliefNode {
                    id: row.get(0)?,
                    concept: row.get(1)?,
                    confidence: row.get(2)?,
                    language_family: row.get(3)?,
                    created_at: row
                        .get::<_, String>(4)?
                        .parse::<jiff::Timestamp>()
                        .unwrap_or_else(|_| jiff::Timestamp::now()),
                })
            })
            .ok();

        Ok(node)
    }

    async fn list_nodes(&self, _workspace_id: &str) -> Result<Vec<BeliefNode>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT id, name, trust_score, language_family, created_at FROM {}",
            TABLE_GRAPH_NODES
        ))?;

        let rows = stmt.query_map([], |row| {
            Ok(BeliefNode {
                id: row.get(0)?,
                concept: row.get(1)?,
                confidence: row.get(2)?,
                language_family: row.get(3)?,
                created_at: row
                    .get::<_, String>(4)?
                    .parse::<jiff::Timestamp>()
                    .unwrap_or_else(|_| jiff::Timestamp::now()),
            })
        })?;

        let mut nodes = Vec::new();
        for node in rows {
            nodes.push(node?);
        }
        Ok(nodes)
    }

    async fn put_edge(&self, _workspace_id: &str, edge: BeliefEdge) -> Result<()> {
        let conn = self.conn.lock();
        let valid_at = edge.effective_valid_at().to_string();
        let invalid_at = edge.invalid_at.map(|ts| ts.to_string());
        let expired_at = edge.expired_at.map(|ts| ts.to_string());
        conn.execute(
            &format!(
                "INSERT OR REPLACE INTO {} (id, source_id, target_id, relation_type, weight, confirmation_count, provenance_id, contradicts_edge_id, is_inferred, source_language, target_language, metadata, created_at, updated_at, valid_at, invalid_at, expired_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
                TABLE_GRAPH_EDGES
            ),
            params![
                edge.id,
                edge.source,
                edge.target,
                edge.relation_type,
                edge.weight,
                1,
                edge.provenance_id,
                edge.contradicts_edge_id,
                edge.is_inferred as i32,
                edge.source_language,
                edge.target_language,
                "{}",
                edge.created_at.to_string(),
                edge.updated_at.to_string(),
                valid_at,
                invalid_at,
                expired_at,
            ],
        )?;
        Ok(())
    }

    async fn list_edges(&self, _workspace_id: &str) -> Result<Vec<BeliefEdge>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT id, source_id, target_id, relation_type, weight, provenance_id, contradicts_edge_id, is_inferred, source_language, target_language, created_at, updated_at, valid_at, invalid_at, expired_at FROM {}",
            TABLE_GRAPH_EDGES
        ))?;

        let rows = stmt.query_map([], |row| {
            let is_inferred: i32 = row.get(7)?;
            let created_at = row
                .get::<_, String>(10)?
                .parse::<jiff::Timestamp>()
                .unwrap_or_else(|_| jiff::Timestamp::now());
            let updated_at = row
                .get::<_, String>(11)?
                .parse::<jiff::Timestamp>()
                .unwrap_or_else(|_| jiff::Timestamp::now());
            let valid_at = row
                .get::<_, Option<String>>(12)?
                .and_then(|s| s.parse::<jiff::Timestamp>().ok())
                .or(Some(created_at));
            let invalid_at = row
                .get::<_, Option<String>>(13)?
                .and_then(|s| s.parse::<jiff::Timestamp>().ok());
            let expired_at = row
                .get::<_, Option<String>>(14)?
                .and_then(|s| s.parse::<jiff::Timestamp>().ok());
            Ok(BeliefEdge {
                id: row.get(0)?,
                source: row.get(1)?,
                target: row.get(2)?,
                relation_type: row.get(3)?,
                weight: row.get(4)?,
                confidence_score: row.get(4)?,
                provenance_id: row
                    .get::<_, Option<String>>(5)?
                    .unwrap_or_else(|| "unknown".to_string()),
                contradicts_edge_id: row.get(6)?,
                is_inferred: is_inferred != 0,
                source_language: row.get(8)?,
                target_language: row.get(9)?,
                created_at,
                updated_at,
                valid_at,
                invalid_at,
                expired_at,
            })
        })?;

        let mut edges = Vec::new();
        for edge in rows {
            edges.push(edge?);
        }
        Ok(edges)
    }

    async fn get_edge(&self, _workspace_id: &str, edge_id: &str) -> Result<Option<BeliefEdge>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT id, source_id, target_id, relation_type, weight, provenance_id, contradicts_edge_id, is_inferred, source_language, target_language, created_at, updated_at, valid_at, invalid_at, expired_at FROM {} WHERE id = ?",
            TABLE_GRAPH_EDGES
        ))?;

        let edge = stmt
            .query_row([edge_id], |row| {
                let is_inferred: i32 = row.get(7)?;
                let created_at = row
                    .get::<_, String>(10)?
                    .parse::<jiff::Timestamp>()
                    .unwrap_or_else(|_| jiff::Timestamp::now());
                let updated_at = row
                    .get::<_, String>(11)?
                    .parse::<jiff::Timestamp>()
                    .unwrap_or_else(|_| jiff::Timestamp::now());
                let valid_at = row
                    .get::<_, Option<String>>(12)?
                    .and_then(|s| s.parse::<jiff::Timestamp>().ok())
                    .or(Some(created_at));
                let invalid_at = row
                    .get::<_, Option<String>>(13)?
                    .and_then(|s| s.parse::<jiff::Timestamp>().ok());
                let expired_at = row
                    .get::<_, Option<String>>(14)?
                    .and_then(|s| s.parse::<jiff::Timestamp>().ok());
                Ok(BeliefEdge {
                    id: row.get(0)?,
                    source: row.get(1)?,
                    target: row.get(2)?,
                    relation_type: row.get(3)?,
                    weight: row.get(4)?,
                    confidence_score: row.get(4)?,
                    provenance_id: row
                        .get::<_, Option<String>>(5)?
                        .unwrap_or_else(|| "unknown".to_string()),
                    contradicts_edge_id: row.get(6)?,
                    is_inferred: is_inferred != 0,
                    source_language: row.get(8)?,
                    target_language: row.get(9)?,
                    created_at,
                    updated_at,
                    valid_at,
                    invalid_at,
                    expired_at,
                })
            })
            .ok();

        Ok(edge)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::memory::graph::GraphEntityType;

    #[test]
    fn test_upsert_entity_deduplication() {
        let conn = Arc::new(Mutex::new(Connection::open_in_memory().unwrap()));
        let store = SqliteGraphStore::new(conn).unwrap();

        let e1 = GraphEntity::new("Xavier".to_string(), GraphEntityType::Product);
        let id1 = store.upsert_entity(e1).unwrap();

        let e2 = GraphEntity::new("xavier".to_string(), GraphEntityType::Product);
        let id2 = store.upsert_entity(e2).unwrap();

        assert_eq!(id1, id2);

        let entity = store.get_entity(&id1).unwrap().unwrap();
        assert_eq!(entity.confirmation_count, 2);
    }

    #[tokio::test]
    async fn test_legacy_graph_edges_migration_and_backfill() {
        let conn = Arc::new(Mutex::new(Connection::open_in_memory().unwrap()));
        // Simulate a legacy database before bi-temporal columns were added.
        {
            let guard = conn.lock();
            guard
                .execute_batch(
                    r#"
                    CREATE TABLE graph_nodes (
                        id TEXT PRIMARY KEY,
                        name TEXT NOT NULL,
                        normalized_name TEXT NOT NULL,
                        entity_type TEXT NOT NULL,
                        aliases TEXT NOT NULL DEFAULT '[]',
                        description TEXT,
                        trust_score REAL NOT NULL DEFAULT 0.5,
                        confirmation_count INTEGER NOT NULL DEFAULT 1,
                        language_family TEXT,
                        metadata TEXT NOT NULL DEFAULT '{}',
                        created_at TEXT NOT NULL,
                        updated_at TEXT NOT NULL
                    );
                    CREATE TABLE graph_edges (
                        id TEXT PRIMARY KEY,
                        source_id TEXT NOT NULL,
                        target_id TEXT NOT NULL,
                        relation_type TEXT NOT NULL,
                        weight REAL NOT NULL DEFAULT 0.5,
                        confirmation_count INTEGER NOT NULL DEFAULT 1,
                        is_inferred INTEGER NOT NULL DEFAULT 0,
                        source_language TEXT,
                        target_language TEXT,
                        metadata TEXT NOT NULL DEFAULT '{}',
                        created_at TEXT NOT NULL,
                        updated_at TEXT NOT NULL
                    );
                    INSERT INTO graph_nodes (id, name, normalized_name, entity_type, created_at, updated_at)
                        VALUES ('n1', 'auth', 'auth', 'concept', '2025-01-10T00:00:00Z', '2025-01-10T00:00:00Z');
                    INSERT INTO graph_nodes (id, name, normalized_name, entity_type, created_at, updated_at)
                        VALUES ('n2', 'jwt', 'jwt', 'concept', '2025-01-10T00:00:00Z', '2025-01-10T00:00:00Z');
                    INSERT INTO graph_edges (id, source_id, target_id, relation_type, weight, created_at, updated_at)
                        VALUES ('legacy-edge-1', 'n1', 'n2', 'uses_auth', 0.9, '2025-01-10T00:00:00Z', '2025-01-10T00:00:00Z');
                    "#,
                )
                .unwrap();
        }

        // Running SqliteGraphStore::new must migrate cleanly and backfill valid_at from created_at.
        let _store = SqliteGraphStore::new(Arc::clone(&conn)).unwrap();
        // Re-running init on an already-migrated DB must be idempotent.
        let store = SqliteGraphStore::new(Arc::clone(&conn)).unwrap();

        let edge = store
            .get_edge("ws", "legacy-edge-1")
            .await
            .unwrap()
            .expect("legacy edge must survive migration");
        let expected_ts: Timestamp = "2025-01-10T00:00:00Z".parse().unwrap();
        assert_eq!(edge.created_at, expected_ts);
        assert_eq!(edge.valid_at, Some(expected_ts));
        assert_eq!(edge.invalid_at, None);
        assert_eq!(edge.expired_at, None);

        // Verify validity indexes exist.
        let guard = conn.lock();
        let mut stmt = guard
            .prepare("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='graph_edges'")
            .unwrap();
        let indexes: Vec<String> = stmt
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert!(indexes.iter().any(|n| n == "idx_graph_edges_valid_at"));
        assert!(indexes.iter().any(|n| n == "idx_graph_edges_invalid_at"));
        assert!(indexes.iter().any(|n| n == "idx_graph_edges_expired_at"));
    }

    #[tokio::test]
    async fn test_graph_store_port_persists_bitemporal_and_contradiction_fields() {
        let conn = Arc::new(Mutex::new(Connection::open_in_memory().unwrap()));
        let store = SqliteGraphStore::new(conn).unwrap();

        let t1: Timestamp = "2025-01-01T00:00:00Z".parse().unwrap();
        let t2: Timestamp = "2025-06-01T00:00:00Z".parse().unwrap();
        let tx: Timestamp = "2025-06-02T12:00:00Z".parse().unwrap();

        for id in ["service", "jwt", "oauth"] {
            store
                .put_node(
                    "ws",
                    BeliefNode {
                        id: id.to_string(),
                        concept: id.to_string(),
                        confidence: 0.9,
                        language_family: None,
                        created_at: t1,
                    },
                )
                .await
                .unwrap();
        }

        let mut old_edge = BeliefEdge::new(
            "service".to_string(),
            "jwt".to_string(),
            "uses_auth".to_string(),
            0.9,
            "mem-1".to_string(),
        );
        old_edge.valid_at = Some(t1);
        old_edge.invalid_at = Some(t2);
        old_edge.expired_at = Some(tx);

        let mut new_edge = BeliefEdge::new(
            "service".to_string(),
            "oauth".to_string(),
            "uses_auth".to_string(),
            0.95,
            "mem-2".to_string(),
        );
        new_edge.valid_at = Some(t2);
        new_edge.contradicts_edge_id = Some(old_edge.id.clone());

        store.put_edge("ws", old_edge.clone()).await.unwrap();
        store.put_edge("ws", new_edge.clone()).await.unwrap();

        let fetched_old = store.get_edge("ws", &old_edge.id).await.unwrap().unwrap();
        assert_eq!(fetched_old.provenance_id, "mem-1");
        assert_eq!(fetched_old.valid_at, Some(t1));
        assert_eq!(fetched_old.invalid_at, Some(t2));
        assert_eq!(fetched_old.expired_at, Some(tx));
        assert_eq!(fetched_old.contradicts_edge_id, None);

        let fetched_new = store.get_edge("ws", &new_edge.id).await.unwrap().unwrap();
        assert_eq!(fetched_new.provenance_id, "mem-2");
        assert_eq!(fetched_new.valid_at, Some(t2));
        assert_eq!(fetched_new.invalid_at, None);
        assert_eq!(fetched_new.expired_at, None);
        assert_eq!(
            fetched_new.contradicts_edge_id.as_deref(),
            Some(old_edge.id.as_str())
        );

        let all = store.list_edges("ws").await.unwrap();
        assert_eq!(all.len(), 2);
    }
}
