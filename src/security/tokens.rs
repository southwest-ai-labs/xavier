//! API Token Management for Xavier
//!
//! Provides secure storage and validation of API tokens using SHA-256 hashing
//! and SQLite for persistence.

use crate::codebase::connection_manager::ConnectionManager;
use crate::crypto::password::{hash, verify, DEFAULT_COST};
use anyhow::Result;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Metadata for an API token, excluding the hash.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ApiTokenMetadata {
    pub id: String,
    pub name: String,
    pub partial_hash: String,
    pub scopes: Vec<String>,
    pub expires_at: Option<jiff::Timestamp>,
    pub created_at: jiff::Timestamp,
    pub last_used_at: Option<jiff::Timestamp>,
    #[serde(default)]
    pub paused: bool,
}

/// Store for managing API tokens in a persistent SQLite database.
pub struct TokenStore {
    project_id: String,
}

impl Default for TokenStore {
    fn default() -> Self {
        Self::new()
    }
}

impl TokenStore {
    /// New.
    pub fn new() -> Self {
        Self {
            project_id: "security".to_string(),
        }
    }

    /// With project id.
    pub fn with_project_id(project_id: impl Into<String>) -> Self {
        Self {
            project_id: project_id.into(),
        }
    }

    /// Initializes the database schema for API tokens.
    pub async fn init_schema_async(&self) -> Result<()> {
        ConnectionManager::global()
            .with_conn(&self.project_id, move |conn| {
                conn.execute_batch(
                    r#"
                CREATE TABLE IF NOT EXISTS api_tokens (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    hash TEXT NOT NULL,
                    partial_hash TEXT NOT NULL,
                    scopes TEXT NOT NULL,
                    expires_at TEXT,
                    created_at TEXT NOT NULL,
                    last_used_at TEXT,
                    paused INTEGER NOT NULL DEFAULT 0
                );
                CREATE INDEX IF NOT EXISTS idx_api_tokens_partial_hash ON api_tokens(partial_hash);
                "#,
                )?;
                let mut has_paused = false;
                {
                    let mut stmt = conn.prepare("PRAGMA table_info(api_tokens)")?;
                    let cols = stmt.query_map([], |row| row.get::<_, String>(1))?;
                    for col in cols {
                        if col? == "paused" {
                            has_paused = true;
                            break;
                        }
                    }
                }
                if !has_paused {
                    conn.execute(
                        "ALTER TABLE api_tokens ADD COLUMN paused INTEGER NOT NULL DEFAULT 0",
                        [],
                    )?;
                }
                Ok(())
            })
            .await
    }

    /// Creates a new API token.
    /// Returns the plaintext token (only once) and its metadata.
    pub async fn create_token(
        &self,
        name: String,
        scopes: Vec<String>,
        expires_at: Option<jiff::Timestamp>,
    ) -> Result<(String, ApiTokenMetadata)> {
        let plaintext = format!("xav_{}", Uuid::new_v4().to_string().replace("-", ""));
        let hashed = hash(&plaintext, DEFAULT_COST)?;

        let mut hasher = Sha256::new();
        hasher.update(plaintext.as_bytes());
        let full_hash = crate::crypto::hex_encode(hasher.finalize());
        let partial_hash = format!("{}...", &full_hash[0..12]);

        let id = Uuid::new_v4().to_string();
        let now = jiff::Timestamp::now();
        let scopes_json = serde_json::to_string(&scopes)?;
        let expires_at_str = expires_at.map(|dt| dt.to_string());

        let metadata = ApiTokenMetadata {
            id: id.clone(),
            name,
            partial_hash: partial_hash.clone(),
            scopes,
            expires_at,
            created_at: now,
            last_used_at: None,
            paused: false,
        };

        ConnectionManager::global().with_conn(&self.project_id, {
            let id = id.clone();
            let name = metadata.name.clone();
            let partial_hash = partial_hash.clone();
            let now_str = now.to_string();
            move |conn| {
                conn.execute(
                    "INSERT INTO api_tokens (id, name, hash, partial_hash, scopes, expires_at, created_at, paused)
                     VALUES (?, ?, ?, ?, ?, ?, ?, 0)",
                    params![id, name, hashed, partial_hash, scopes_json, expires_at_str, now_str],
                )?;
                Ok(())
            }
        }).await?;

        Ok((plaintext, metadata))
    }

    /// Lists all tokens (metadata only).
    pub async fn list_tokens(&self) -> Result<Vec<ApiTokenMetadata>> {
        ConnectionManager::global().with_conn(&self.project_id, |conn| {
            let mut stmt = conn.prepare(
                "SELECT id, name, partial_hash, scopes, expires_at, created_at, last_used_at, paused FROM api_tokens"
            )?;
            let rows = stmt.query_map([], |row| {
                let expires_at_str: Option<String> = row.get(4)?;
                let created_at_str: String = row.get(5)?;
                let last_used_at_str: Option<String> = row.get(6)?;
                let scopes_json: String = row.get(3)?;
                let paused_int: i64 = row.get(7).unwrap_or(0);

                Ok(ApiTokenMetadata {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    partial_hash: row.get(2)?,
                    scopes: serde_json::from_str(&scopes_json).unwrap_or_default(),
                    expires_at: expires_at_str.and_then(|s| s.parse::<jiff::Timestamp>().ok()),
                    created_at: created_at_str.parse::<jiff::Timestamp>().unwrap_or_else(|_| jiff::Timestamp::now()),
                    last_used_at: last_used_at_str.and_then(|s| s.parse::<jiff::Timestamp>().ok()),
                    paused: paused_int != 0,
                })
            })?;

            let mut tokens = Vec::new();
            for row in rows {
                tokens.push(row?);
            }
            Ok(tokens)
        }).await
    }

    /// Pauses or resumes a token without deleting it.
    /// Returns the updated metadata, or `None` if no token with `id` exists.
    pub async fn set_token_paused(
        &self,
        id: &str,
        paused: bool,
    ) -> Result<Option<ApiTokenMetadata>> {
        let id = id.to_string();
        let paused_int: i64 = i64::from(paused);
        ConnectionManager::global()
            .with_conn(&self.project_id, move |conn| {
                let updated = conn.execute(
                    "UPDATE api_tokens SET paused = ? WHERE id = ?",
                    params![paused_int, id],
                )?;
                if updated == 0 {
                    return Ok(None);
                }
                let mut stmt = conn.prepare(
                    "SELECT id, name, partial_hash, scopes, expires_at, created_at, last_used_at, paused FROM api_tokens WHERE id = ?",
                )?;
                let mut rows = stmt.query_map(params![id], |row| {
                    let expires_at_str: Option<String> = row.get(4)?;
                    let created_at_str: String = row.get(5)?;
                    let last_used_at_str: Option<String> = row.get(6)?;
                    let scopes_json: String = row.get(3)?;
                    let paused_val: i64 = row.get(7).unwrap_or(0);
                    Ok(ApiTokenMetadata {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        partial_hash: row.get(2)?,
                        scopes: serde_json::from_str(&scopes_json).unwrap_or_default(),
                        expires_at: expires_at_str.and_then(|s| s.parse::<jiff::Timestamp>().ok()),
                        created_at: created_at_str
                            .parse::<jiff::Timestamp>()
                            .unwrap_or_else(|_| jiff::Timestamp::now()),
                        last_used_at: last_used_at_str
                            .and_then(|s| s.parse::<jiff::Timestamp>().ok()),
                        paused: paused_val != 0,
                    })
                })?;
                match rows.next() {
                    Some(row) => Ok(Some(row?)),
                    None => Ok(None),
                }
            })
            .await
    }

    /// Revokes (deletes) a token.
    pub async fn revoke_token(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        ConnectionManager::global()
            .with_conn(&self.project_id, move |conn| {
                conn.execute("DELETE FROM api_tokens WHERE id = ?", params![id])?;
                Ok(())
            })
            .await
    }

    /// Validates a plaintext token.
    /// If valid, returns its metadata and updates last_used_at.
    pub async fn validate_token(&self, plaintext: &str) -> Result<Option<ApiTokenMetadata>> {
        if !plaintext.starts_with("xav_") {
            return Ok(None);
        }

        let mut hasher = Sha256::new();
        hasher.update(plaintext.as_bytes());
        let full_hash = crate::crypto::hex_encode(hasher.finalize());
        let partial_hash = format!("{}...", &full_hash[0..12]);

        let matches = self.get_by_partial_hash(&partial_hash).await?;
        for (meta, hashed) in matches {
            if verify(plaintext, &hashed).unwrap_or(false) {
                // Reject paused tokens until re-enabled.
                if meta.paused {
                    return Ok(None);
                }
                // Check expiry
                if let Some(expiry) = meta.expires_at {
                    if jiff::Timestamp::now() > expiry {
                        return Ok(None);
                    }
                }

                // Update last used
                let _ = self.update_last_used(&meta.id).await;

                return Ok(Some(meta));
            }
        }

        Ok(None)
    }

    async fn get_by_partial_hash(&self, partial: &str) -> Result<Vec<(ApiTokenMetadata, String)>> {
        let partial = partial.to_string();
        ConnectionManager::global().with_conn(&self.project_id, move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id, name, partial_hash, scopes, expires_at, created_at, last_used_at, hash, paused FROM api_tokens WHERE partial_hash = ?"
            )?;
            let rows = stmt.query_map(params![partial], |row| {
                let expires_at_str: Option<String> = row.get(4)?;
                let created_at_str: String = row.get(5)?;
                let last_used_at_str: Option<String> = row.get(6)?;
                let scopes_json: String = row.get(3)?;
                let paused_int: i64 = row.get(8).unwrap_or(0);

                let meta = ApiTokenMetadata {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    partial_hash: row.get(2)?,
                    scopes: serde_json::from_str(&scopes_json).unwrap_or_default(),
                    expires_at: expires_at_str.and_then(|s| s.parse::<jiff::Timestamp>().ok()),
                    created_at: created_at_str.parse::<jiff::Timestamp>().unwrap_or_else(|_| jiff::Timestamp::now()),
                    last_used_at: last_used_at_str.and_then(|s| s.parse::<jiff::Timestamp>().ok()),
                    paused: paused_int != 0,
                };
                let hashed: String = row.get(7)?;
                Ok((meta, hashed))
            })?;

            let mut results = Vec::new();
            for row in rows {
                results.push(row?);
            }
            Ok(results)
        }).await
    }

    async fn update_last_used(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        let now = jiff::Timestamp::now().to_string();
        ConnectionManager::global()
            .with_conn(&self.project_id, move |conn| {
                conn.execute(
                    "UPDATE api_tokens SET last_used_at = ? WHERE id = ?",
                    params![now, id],
                )?;
                Ok(())
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_token_lifecycle() {
        let temp = tempfile::tempdir().unwrap();
        let project_id = format!("test_security_tokens_{}", Uuid::new_v4().simple());
        let root = temp.path().to_string_lossy().to_string();

        ConnectionManager::global()
            .connect(&project_id, &root)
            .unwrap();
        let store = TokenStore::with_project_id(project_id.clone());
        store.init_schema_async().await.unwrap();

        // 1. Create
        let (plaintext, meta) = store
            .create_token("test-token".to_string(), vec!["read".to_string()], None)
            .await
            .unwrap();

        assert!(plaintext.starts_with("xav_"));
        assert_eq!(meta.name, "test-token");
        assert_eq!(meta.scopes, vec!["read"]);

        // 2. Validate
        let validated = store.validate_token(&plaintext).await.unwrap();
        assert!(validated.is_some());
        let validated = validated.unwrap();
        assert_eq!(validated.id, meta.id);

        // 3. List
        let tokens = store.list_tokens().await.unwrap();
        assert!(tokens.iter().any(|t| t.id == meta.id && !t.paused));

        // 3b. Pause and resume
        let paused_meta = store
            .set_token_paused(&meta.id, true)
            .await
            .unwrap()
            .unwrap();
        assert!(paused_meta.paused);
        assert!(store.validate_token(&plaintext).await.unwrap().is_none());

        let resumed_meta = store
            .set_token_paused(&meta.id, false)
            .await
            .unwrap()
            .unwrap();
        assert!(!resumed_meta.paused);
        assert!(store.validate_token(&plaintext).await.unwrap().is_some());

        // 4. Revoke
        store.revoke_token(&meta.id).await.unwrap();
        let validated_after = store.validate_token(&plaintext).await.unwrap();
        assert!(validated_after.is_none());

        ConnectionManager::global().disconnect(&project_id);
    }
}
