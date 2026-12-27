//! Bulk JSON memory import (Xavier `MemoryDocument` and Mem0 formats).
//!
//! Shared between the HTTP endpoint `POST /v1/memories/import` and the CLI
//! `xavier import <file>` command so both enforce identical upfront validation,
//! format detection, deduplication, and metadata preservation.

use std::collections::{HashMap, HashSet};

use axum::{extract::Extension, response::IntoResponse, Json};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::memory::qmd_memory::MemoryDocument;
use crate::workspace::WorkspaceContext;

/// Supported JSON import formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum V1ImportFormat {
    #[default]
    Auto,
    Xavier,
    Mem0,
}

impl V1ImportFormat {
    /// Parse a format flag string (`auto`, `xavier`, `mem0`).
    pub fn parse_flag(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "xavier" => Ok(Self::Xavier),
            "mem0" => Ok(Self::Mem0),
            other => Err(format!(
                "unsupported import format '{other}' (expected: auto, xavier, mem0)"
            )),
        }
    }

    /// Canonical lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Xavier => "xavier",
            Self::Mem0 => "mem0",
        }
    }
}

/// Request body for `POST /v1/memories/import`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct V1ImportRequest {
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub dry_run: Option<bool>,
    pub records: Vec<serde_json::Value>,
}

/// Response body for `POST /v1/memories/import`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct V1ImportResponse {
    pub status: String,
    pub format: String,
    pub dry_run: bool,
    pub total: usize,
    pub created: usize,
    pub updated: usize,
    pub skipped: usize,
}

/// Validated import batch ready to be applied or previewed.
#[derive(Debug, Clone)]
pub struct ParsedImportBatch {
    pub detected_format: V1ImportFormat,
    pub documents: Vec<MemoryDocument>,
}

/// SHA-256 hex digest of memory content used for deduplication.
pub fn content_sha256(content: &str) -> String {
    crate::utils::crypto::hex_encode(&Sha256::digest(content.as_bytes()))
}

/// Parse a raw JSON string into a validated import batch.
///
/// Rejects syntax errors with line/column information and rejects malformed
/// records with 1-based record numbers before any store mutation occurs.
pub fn parse_import_json(
    raw: &str,
    requested_format: V1ImportFormat,
) -> Result<(ParsedImportBatch, Vec<serde_json::Value>), String> {
    let parsed: serde_json::Value = serde_json::from_str(raw).map_err(|err| {
        format!(
            "Invalid JSON at line {}, column {}: {}",
            err.line(),
            err.column(),
            err
        )
    })?;

    let records = match parsed {
        serde_json::Value::Array(items) => items,
        serde_json::Value::Object(mut map) if requested_format != V1ImportFormat::Xavier => {
            if let Some(serde_json::Value::Array(items)) = map.remove("results") {
                items
            } else if let Some(serde_json::Value::Array(items)) = map.remove("memories") {
                items
            } else {
                return Err(
                    "Invalid import payload: expected a JSON array of records (or a Mem0 object with a 'results' or 'memories' array)".to_string(),
                );
            }
        }
        _ => {
            return Err(
                "Invalid import payload: expected a JSON array of memory records".to_string(),
            );
        }
    };

    let batch = parse_import_records(&records, requested_format)?;
    Ok((batch, records))
}

/// Detect format and validate every record in `records` upfront.
pub fn parse_import_records(
    records: &[serde_json::Value],
    requested_format: V1ImportFormat,
) -> Result<ParsedImportBatch, String> {
    if records.is_empty() {
        let detected = match requested_format {
            V1ImportFormat::Auto => V1ImportFormat::Xavier,
            other => other,
        };
        return Ok(ParsedImportBatch {
            detected_format: detected,
            documents: Vec::new(),
        });
    }

    let detected_format = match requested_format {
        V1ImportFormat::Auto => detect_format(&records[0])?,
        explicit => explicit,
    };

    let mut documents = Vec::with_capacity(records.len());
    for (idx, value) in records.iter().enumerate() {
        let record_num = idx + 1;
        let doc = match detected_format {
            V1ImportFormat::Xavier => parse_xavier_record(value, record_num)?,
            V1ImportFormat::Mem0 => parse_mem0_record(value, record_num)?,
            V1ImportFormat::Auto => unreachable!("auto format already resolved"),
        };
        documents.push(doc);
    }

    Ok(ParsedImportBatch {
        detected_format,
        documents,
    })
}

fn detect_format(first: &serde_json::Value) -> Result<V1ImportFormat, String> {
    let Some(obj) = first.as_object() else {
        return Err("record #1: expected a JSON object".to_string());
    };
    if obj.contains_key("path") && obj.contains_key("content") {
        return Ok(V1ImportFormat::Xavier);
    }
    if obj.contains_key("memory") || obj.contains_key("text") {
        return Ok(V1ImportFormat::Mem0);
    }
    if obj.contains_key("content") {
        return Ok(V1ImportFormat::Xavier);
    }
    Err(
        "record #1: cannot auto-detect import format (expected Xavier 'path'+'content' or Mem0 'memory' field); specify --format xavier|mem0"
            .to_string(),
    )
}

fn parse_xavier_record(
    value: &serde_json::Value,
    record_num: usize,
) -> Result<MemoryDocument, String> {
    let Some(obj) = value.as_object() else {
        return Err(format!("record #{record_num}: expected a JSON object"));
    };

    let path = obj
        .get("path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("record #{record_num}: missing or empty 'path' field"))?;

    let content = obj
        .get("content")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("record #{record_num}: missing or empty 'content' field"))?;

    let mut normalized_obj = obj.clone();
    if !normalized_obj.contains_key("embedding") {
        normalized_obj.insert("embedding".to_string(), serde_json::json!([]));
    }
    if !normalized_obj.contains_key("metadata") {
        normalized_obj.insert("metadata".to_string(), serde_json::json!({}));
    }

    let mut doc: MemoryDocument = serde_json::from_value(serde_json::Value::Object(normalized_obj))
        .map_err(|err| format!("record #{record_num}: invalid Xavier MemoryDocument: {err}"))?;

    doc.path = path.to_string();
    doc.content = content.to_string();
    if let Some(ref id) = doc.id {
        if id.trim().is_empty() {
            doc.id = None;
        }
    }
    // Synchronize clearance from metadata if metadata carries an explicit clearance.
    let meta_clearance = crate::security::clearance::level_from_metadata(&doc.metadata);
    if meta_clearance > doc.clearance {
        doc.clearance = meta_clearance;
    }

    Ok(doc)
}

fn sanitize_path_segment(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed.to_string()
    }
}

fn parse_mem0_record(
    value: &serde_json::Value,
    record_num: usize,
) -> Result<MemoryDocument, String> {
    let Some(obj) = value.as_object() else {
        return Err(format!("record #{record_num}: expected a JSON object"));
    };

    let content = obj
        .get("memory")
        .or_else(|| obj.get("text"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("record #{record_num}: missing or empty 'memory' field"))?
        .to_string();

    let id = obj
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut metadata_map = match obj.get("metadata") {
        None | Some(serde_json::Value::Null) => serde_json::Map::new(),
        Some(serde_json::Value::Object(map)) => map.clone(),
        Some(_) => {
            return Err(format!(
                "record #{record_num}: 'metadata' must be a JSON object"
            ));
        }
    };

    metadata_map
        .entry("imported_from".to_string())
        .or_insert_with(|| serde_json::json!("mem0"));

    let user_id = obj
        .get("user_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let agent_id = obj
        .get("agent_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let run_id = obj
        .get("run_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if let Some(ref uid) = user_id {
        metadata_map
            .entry("user_id".to_string())
            .or_insert_with(|| serde_json::json!(uid));
    }
    if let Some(ref aid) = agent_id {
        metadata_map
            .entry("agent_id".to_string())
            .or_insert_with(|| serde_json::json!(aid));
    }
    if let Some(ref rid) = run_id {
        metadata_map
            .entry("run_id".to_string())
            .or_insert_with(|| serde_json::json!(rid));
    }
    if let Some(categories) = obj.get("categories") {
        if !categories.is_null() {
            metadata_map
                .entry("categories".to_string())
                .or_insert_with(|| categories.clone());
        }
    }
    if let Some(hash) = obj.get("hash").and_then(|v| v.as_str()) {
        metadata_map
            .entry("mem0_hash".to_string())
            .or_insert_with(|| serde_json::json!(hash));
    }
    if let Some(created_at) = obj.get("created_at").and_then(|v| v.as_str()) {
        metadata_map
            .entry("created_at".to_string())
            .or_insert_with(|| serde_json::json!(created_at));
    }
    if let Some(updated_at) = obj.get("updated_at").and_then(|v| v.as_str()) {
        metadata_map
            .entry("updated_at".to_string())
            .or_insert_with(|| serde_json::json!(updated_at));
    }

    let path = obj
        .get("path")
        .and_then(|v| v.as_str())
        .or_else(|| metadata_map.get("path").and_then(|v| v.as_str()))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let suffix = id
                .as_deref()
                .map(sanitize_path_segment)
                .unwrap_or_else(|| content_sha256(&content)[..16].to_string());
            if let Some(ref uid) = user_id {
                format!("mem0/{}/{}", sanitize_path_segment(uid), suffix)
            } else if let Some(ref aid) = agent_id {
                format!("mem0/{}/{}", sanitize_path_segment(aid), suffix)
            } else {
                format!("mem0/{suffix}")
            }
        });

    let metadata = serde_json::Value::Object(metadata_map);
    let clearance = crate::security::clearance::level_from_metadata(&metadata);

    Ok(MemoryDocument {
        id,
        path,
        content,
        metadata,
        clearance,
        ..Default::default()
    })
}

/// Compare incoming metadata against existing metadata, ignoring auto-stamped
/// server fields (`integrity`) when absent from the incoming payload.
fn metadata_matches_incoming(existing: &serde_json::Value, incoming: &serde_json::Value) -> bool {
    match (existing.as_object(), incoming.as_object()) {
        (Some(ex_map), Some(in_map)) => in_map
            .iter()
            .all(|(k, v)| ex_map.get(k).is_some_and(|ev| ev == v)),
        _ => existing == incoming,
    }
}

/// `POST /v1/memories/import`
///
/// Validates all incoming records before mutating the store, enforces caller
/// classification clearance, deduplicates by ID or content hash, and supports
/// `dry_run` preview.
pub async fn v1_memories_import(
    Extension(workspace): Extension<WorkspaceContext>,
    requester: Option<Extension<crate::security::clearance::ClearanceLevel>>,
    Json(payload): Json<V1ImportRequest>,
) -> impl IntoResponse {
    let requested_format = match payload.format.as_deref() {
        None => V1ImportFormat::Auto,
        Some(raw) => match V1ImportFormat::parse_flag(raw) {
            Ok(fmt) => fmt,
            Err(msg) => return crate::error::ApiError::bad_request(msg).into_response(),
        },
    };
    let dry_run = payload.dry_run.unwrap_or(false);

    let batch = match parse_import_records(&payload.records, requested_format) {
        Ok(batch) => batch,
        Err(msg) => return crate::error::ApiError::bad_request(msg).into_response(),
    };

    let caller_clearance = requester
        .map(|Extension(c)| c)
        .unwrap_or(crate::security::clearance::ClearanceLevel::Unclassified);

    // Fail closed before mutating if any record exceeds caller clearance.
    for (idx, doc) in batch.documents.iter().enumerate() {
        let required = doc
            .clearance
            .max(crate::security::clearance::level_from_metadata(
                &doc.metadata,
            ));
        if !crate::security::clearance::can_access(caller_clearance, required) {
            return crate::error::ApiError::forbidden(format!(
                "record #{}: classification clearance exceeds caller clearance",
                idx + 1
            ))
            .into_response();
        }
    }

    let (existing_by_id, existing_hashes) = workspace
        .workspace
        .memory
        .with_documents(|docs| {
            let mut by_id: HashMap<String, (String, String, serde_json::Value)> =
                HashMap::with_capacity(docs.len());
            let mut hashes: HashSet<String> = HashSet::with_capacity(docs.len());
            for doc in docs {
                let hash = content_sha256(&doc.content);
                hashes.insert(hash.clone());
                if let Some(ref id) = doc.id {
                    by_id.insert(id.clone(), (hash, doc.path.clone(), doc.metadata.clone()));
                }
            }
            (by_id, hashes)
        })
        .await;

    let total = batch.documents.len();
    let mut created = 0usize;
    let mut updated = 0usize;
    let mut skipped = 0usize;
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut seen_hashes: HashSet<String> = HashSet::new();

    for mut doc in batch.documents {
        let hash = content_sha256(&doc.content);

        if let Some(ref id) = doc.id {
            if seen_ids.contains(id) {
                skipped += 1;
                continue;
            }
            if let Some((ex_hash, ex_path, ex_meta)) = existing_by_id.get(id) {
                if ex_hash == &hash
                    && ex_path == &doc.path
                    && metadata_matches_incoming(ex_meta, &doc.metadata)
                {
                    skipped += 1;
                    seen_ids.insert(id.clone());
                    seen_hashes.insert(hash);
                    continue;
                }
                if !dry_run {
                    if let Err(err) = workspace.workspace.memory.update(doc.clone()).await {
                        return crate::error::ApiError::internal(format!(
                            "failed to update imported memory '{id}': {err}"
                        ))
                        .into_response();
                    }
                }
                updated += 1;
                seen_ids.insert(id.clone());
                seen_hashes.insert(hash);
                continue;
            }
        }

        if existing_hashes.contains(&hash) || seen_hashes.contains(&hash) {
            skipped += 1;
            continue;
        }

        let assigned_id = doc
            .id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        doc.id = Some(assigned_id.clone());

        if !dry_run {
            if let Err(err) = workspace.workspace.memory.update(doc).await {
                return crate::error::ApiError::internal(format!(
                    "failed to persist imported memory '{assigned_id}': {err}"
                ))
                .into_response();
            }
        }

        created += 1;
        seen_ids.insert(assigned_id);
        seen_hashes.insert(hash);
    }

    Json(V1ImportResponse {
        status: "ok".to_string(),
        format: batch.detected_format.as_str().to_string(),
        dry_run,
        total,
        created,
        updated,
        skipped,
    })
    .into_response()
}
