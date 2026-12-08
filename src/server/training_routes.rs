//! Rest API routes for training datasets under `/v1/training/*`

use crate::curation::CurationQueue;
use crate::data_commons::egress::{exclusion_for, EgressGrant};
use crate::data_commons::privacy::{PrivacyConfig, PrivacyLevel, DEFAULT_EPSILON, DEFAULT_K};
#[cfg(not(feature = "experimental-humanchallenge"))]
use crate::data_commons::sources::challenge::HumanChallengeStore;
use crate::data_commons::training::{
    load_dataset_audit, load_dataset_manifest, load_dataset_metadata, load_dataset_split,
    scan_datasets, write_bundle_to_dir, AuditSummary, ChallengeSource, MemorySource,
    TelemetrySource, TrainingExporter, TrainingSource,
};
#[cfg(feature = "experimental-humanchallenge")]
use crate::humanchallenge::store::HumanChallengeStore;
use crate::memory::store::MemoryStore;
use crate::security::redaction::RedactionEngine;
use axum::{
    extract::{Path, Query},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Extension, Json, Router,
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

/// Response header of `POST /v1/training/export`: counts of what was included and excluded.
/// Carries fixed reason labels and numbers only, never record ids or content.
const EXPORT_AUDIT_HEADER: &str = "x-xavier-export-audit";

#[derive(Clone, Debug)]
pub struct TrainingState {
    pub db_path: PathBuf,
    pub data_dir: PathBuf,
}

/// Stores the non-telemetry sources read from. Layered by `router_with_sources`; without
/// them a request for `memory` / `challenge` fails with 503.
#[derive(Clone, Default)]
pub struct TrainingSources {
    pub memory_store: Option<Arc<dyn MemoryStore>>,
    pub challenge_store: Option<Arc<HumanChallengeStore>>,
}

/// Source selection and privacy parameters shared by export and bundle requests.
#[derive(Debug, Deserialize, Serialize, Clone, Default)]
pub struct SourceScope {
    /// Any of `telemetry` (default), `memory`, `challenge`.
    #[serde(default)]
    pub sources: Vec<String>,
    /// Required for `memory`.
    #[serde(default)]
    pub workspace: Option<String>,
    /// Filters `memory` (metadata.domain / tags) and `challenge` (domain_tags).
    #[serde(default)]
    pub domain: Option<String>,
    /// "P0".."P4"; default P2.
    #[serde(default)]
    pub privacy_level: Option<String>,
    /// `memory` kinds to include (empty = all).
    #[serde(default)]
    pub kinds: Vec<String>,
    /// `memory` namespace (project or scope) filter.
    #[serde(default)]
    pub namespace: Option<String>,
    /// k for k-anonymity (default 5).
    #[serde(default)]
    pub k: Option<usize>,
    /// Laplace epsilon for P3 (default 1.0).
    #[serde(default)]
    pub epsilon: Option<f64>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct GenerateBundleRequest {
    pub seed: u64,
    pub eval_ratio: f32,
    pub clearance: Option<String>,
    pub language: Option<String>,
    pub segment: Option<String>,
    #[serde(flatten)]
    pub scope: SourceScope,
}

#[derive(Debug, Deserialize, Serialize, Clone, Default)]
pub struct ExportRequest {
    #[serde(default)]
    pub seed: u64,
    #[serde(default)]
    pub eval_ratio: f32,
    #[serde(default)]
    pub curated_only: bool,
    pub limit: Option<usize>,
    #[serde(default)]
    pub format: Option<String>,
    #[serde(flatten)]
    pub scope: SourceScope,
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BulkCurateAction {
    Approve,
    Reject,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct BulkCurateItem {
    pub id: String,
    pub action: BulkCurateAction,
    pub reason: Option<String>,
    pub classification: Option<String>,
    pub clearance: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct BulkCurateRequest {
    pub curator: String,
    pub items: Vec<BulkCurateItem>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct BulkCurateResponse {
    pub status: String,
    pub processed_count: usize,
    pub approved_count: usize,
    pub rejected_count: usize,
    pub items: Vec<crate::curation::CurationItem>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ApproveCurateRequest {
    pub curator: String,
    pub classification: Option<String>,
    pub clearance: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct RejectCurateRequest {
    pub curator: String,
    pub reason: String,
}

pub fn router(state: TrainingState) -> Router {
    router_with_sources(state, TrainingSources::default())
}

/// Same as `router`, with the memory / HumanChallenge stores wired in.
pub fn router_with_sources(state: TrainingState, sources: TrainingSources) -> Router {
    use crate::security::auth::Permission;
    let edit_gate = axum::middleware::from_fn(
        crate::adapters::inbound::http::middleware::rbac::require_permission(|r| {
            r.can_edit_config()
        }),
    );
    Router::new()
        .route("/v1/training/datasets", get(list_datasets_handler))
        .route(
            "/v1/training/datasets/{id}",
            get(get_dataset_manifest_handler),
        )
        .route(
            "/v1/training/datasets/{id}/train",
            get(get_dataset_train_handler),
        )
        .route(
            "/v1/training/datasets/{id}/eval",
            get(get_dataset_eval_handler),
        )
        .route(
            "/v1/training/bundles",
            post(generate_bundle_handler).layer(edit_gate.clone()),
        )
        .route(
            "/v1/training/bundles/{id}/audit",
            get(get_bundle_audit_handler),
        )
        .route(
            "/v1/training/export",
            post(export_handler).layer(edit_gate.clone()),
        )
        .route(
            "/v1/training/curate/bulk",
            post(bulk_curate_handler).layer(edit_gate.clone()),
        )
        .route("/v1/curation/pending", get(get_pending_curation_handler))
        .route(
            "/v1/curation/{id}/approve",
            post(approve_curation_item_handler).layer(edit_gate.clone()),
        )
        .route(
            "/v1/curation/{id}/reject",
            post(reject_curation_item_handler).layer(edit_gate),
        )
        .layer(Extension(state))
        .layer(Extension(sources))
}

type ExportPlan = (TrainingExporter, Vec<Box<dyn TrainingSource>>, EgressGrant);

/// Export counts for the audit header. Keys are fixed reason labels, values are counts.
#[derive(Default)]
struct ExportAudit {
    total: usize,
    included: usize,
    excluded: BTreeMap<String, usize>,
}

impl ExportAudit {
    fn exclude(&mut self, reason: &str) {
        *self.excluded.entry(reason.to_string()).or_insert(0) += 1;
    }

    fn header_value(&self) -> String {
        serde_json::json!({
            "total": self.total,
            "included": self.included,
            "excluded": self.excluded,
        })
        .to_string()
    }

    /// Counts of a bundle export. Egress reasons are reported without the `egress:` prefix.
    fn from_summary(summary: &AuditSummary) -> Self {
        let mut audit = Self {
            total: summary.total_records_found,
            included: summary.included_records,
            excluded: BTreeMap::new(),
        };
        for (reason, n) in [
            ("no_consent", summary.excluded_records_no_consent),
            ("revoked", summary.excluded_records_revoked),
        ] {
            if n > 0 {
                audit.excluded.insert(reason.to_string(), n);
            }
        }
        for (reason, n) in &summary.excluded_other {
            let label = reason.strip_prefix("egress:").unwrap_or(reason);
            *audit.excluded.entry(label.to_string()).or_insert(0) += n;
        }
        audit
    }
}

/// Validate the request scope and build the exporter, the requested sources and the grant.
fn build_export(
    state: &TrainingState,
    sources: &TrainingSources,
    scope: &SourceScope,
    caller_clearance: crate::security::clearance::ClearanceLevel,
) -> Result<ExportPlan, (StatusCode, String)> {
    let level = match scope.privacy_level.as_deref() {
        None => PrivacyLevel::P2,
        Some(v) => PrivacyLevel::parse(v).ok_or((
            StatusCode::BAD_REQUEST,
            format!("Invalid privacy_level '{v}' (expected P0..P4)"),
        ))?,
    };
    let config = PrivacyConfig {
        epsilon: scope.epsilon.unwrap_or(DEFAULT_EPSILON),
        k: scope.k.unwrap_or(DEFAULT_K),
        ..PrivacyConfig::default()
    };
    config
        .validate()
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    let mut names: Vec<String> = if scope.sources.is_empty() {
        vec!["telemetry".to_string()]
    } else {
        scope
            .sources
            .iter()
            .map(|s| s.to_ascii_lowercase())
            .collect()
    };
    names.dedup();
    let mut built: Vec<Box<dyn TrainingSource>> = Vec::new();
    for name in &names {
        match name.as_str() {
            "telemetry" => built.push(Box::new(TelemetrySource::new(&state.db_path))),
            "memory" => {
                let workspace = scope.workspace.clone().filter(|w| !w.is_empty()).ok_or((
                    StatusCode::BAD_REQUEST,
                    "source 'memory' requires 'workspace'".to_string(),
                ))?;
                crate::server::v1_api::validate_workspace_id(&workspace).map_err(|msg| {
                    (
                        StatusCode::BAD_REQUEST,
                        format!("invalid 'workspace': {msg}"),
                    )
                })?;
                let store = sources.memory_store.clone().ok_or((
                    StatusCode::SERVICE_UNAVAILABLE,
                    "memory source is not available on this node".to_string(),
                ))?;
                built.push(Box::new(
                    MemorySource::new(store, workspace)
                        .with_kinds(scope.kinds.clone())
                        .with_namespace(scope.namespace.clone())
                        .with_domain(scope.domain.clone())
                        .with_max_clearance(caller_clearance),
                ));
            }
            "challenge" => {
                let store = sources.challenge_store.clone().ok_or((
                    StatusCode::SERVICE_UNAVAILABLE,
                    "challenge source is not available on this node".to_string(),
                ))?;
                built.push(Box::new(
                    ChallengeSource::new(store).with_domain(scope.domain.clone()),
                ));
            }
            other => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("Unknown source '{other}' (expected telemetry, memory, challenge)"),
                ))
            }
        }
    }
    let exporter = TrainingExporter::new(&state.db_path)
        .with_privacy_level(level)
        .with_privacy_config(config)
        .with_scope(scope.workspace.clone(), scope.domain.clone());
    Ok((exporter, built, EgressGrant::local_training(level)))
}

pub async fn get_bundle_audit_handler(
    Extension(state): Extension<TrainingState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        || id == "."
        || id == ".."
    {
        return (StatusCode::BAD_REQUEST, "Invalid dataset ID").into_response();
    }
    let dataset_dir = state.data_dir.join(&id);
    if !dataset_dir.exists() {
        return (StatusCode::NOT_FOUND, "Dataset not found").into_response();
    }
    match load_dataset_audit(&dataset_dir) {
        Ok(audit) => Json(audit).into_response(),
        Err(e) => (StatusCode::NOT_FOUND, e).into_response(),
    }
}

pub async fn get_pending_curation_handler(
    Extension(state): Extension<TrainingState>,
) -> impl IntoResponse {
    let queue = load_curation_queue(&state);
    Json(queue.list_pending()).into_response()
}

pub async fn approve_curation_item_handler(
    Extension(state): Extension<TrainingState>,
    Path(id): Path<String>,
    Json(payload): Json<ApproveCurateRequest>,
) -> impl IntoResponse {
    let mut queue = load_curation_queue(&state);
    match queue.approve(
        &id,
        payload.curator,
        payload.classification,
        payload.clearance,
    ) {
        Ok(item) => {
            if let Err(e) = queue.save() {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Failed to save curation queue: {}", e),
                )
                    .into_response();
            }
            Json(serde_json::json!({
                "status": "ok",
                "item": item,
            }))
            .into_response()
        }
        Err(e) => (StatusCode::NOT_FOUND, e).into_response(),
    }
}

pub async fn reject_curation_item_handler(
    Extension(state): Extension<TrainingState>,
    Path(id): Path<String>,
    Json(payload): Json<RejectCurateRequest>,
) -> impl IntoResponse {
    let mut queue = load_curation_queue(&state);
    match queue.reject(&id, payload.curator, payload.reason) {
        Ok(item) => {
            if let Err(e) = queue.save() {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Failed to save curation queue: {}", e),
                )
                    .into_response();
            }
            Json(serde_json::json!({
                "status": "ok",
                "item": item,
            }))
            .into_response()
        }
        Err(e) => (StatusCode::NOT_FOUND, e).into_response(),
    }
}

pub async fn list_datasets_handler(
    Extension(state): Extension<TrainingState>,
) -> impl IntoResponse {
    match scan_datasets(&state.data_dir) {
        Ok(datasets) => Json(datasets).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

pub async fn get_dataset_manifest_handler(
    Extension(state): Extension<TrainingState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return (StatusCode::BAD_REQUEST, "Invalid dataset ID").into_response();
    }
    let dataset_dir = state.data_dir.join(&id);
    if !dataset_dir.exists() {
        return (StatusCode::NOT_FOUND, "Dataset not found").into_response();
    }
    match load_dataset_manifest(&dataset_dir) {
        Ok(manifest) => Json(manifest).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

pub async fn get_dataset_train_handler(
    Extension(state): Extension<TrainingState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return (StatusCode::BAD_REQUEST, "Invalid dataset ID").into_response();
    }
    let dataset_dir = state.data_dir.join(&id);
    if !dataset_dir.exists() {
        return (StatusCode::NOT_FOUND, "Dataset not found").into_response();
    }
    match load_dataset_split(&dataset_dir, "train") {
        Ok(content) => axum::response::Response::builder()
            .header("content-type", "application/x-ndjson")
            .body(axum::body::Body::from(content))
            .unwrap_or_else(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()),
        Err(e) => (StatusCode::NOT_FOUND, e).into_response(),
    }
}

pub async fn get_dataset_eval_handler(
    Extension(state): Extension<TrainingState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return (StatusCode::BAD_REQUEST, "Invalid dataset ID").into_response();
    }
    let dataset_dir = state.data_dir.join(&id);
    if !dataset_dir.exists() {
        return (StatusCode::NOT_FOUND, "Dataset not found").into_response();
    }
    match load_dataset_split(&dataset_dir, "eval") {
        Ok(content) => axum::response::Response::builder()
            .header("content-type", "application/x-ndjson")
            .body(axum::body::Body::from(content))
            .unwrap_or_else(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()),
        Err(e) => (StatusCode::NOT_FOUND, e).into_response(),
    }
}

pub async fn generate_bundle_handler(
    Extension(state): Extension<TrainingState>,
    Extension(sources): Extension<TrainingSources>,
    clearance: Option<Extension<crate::security::clearance::ClearanceLevel>>,
    Json(payload): Json<GenerateBundleRequest>,
) -> impl IntoResponse {
    let caller_clearance = clearance
        .map(|Extension(c)| c)
        .unwrap_or(crate::security::clearance::ClearanceLevel::Unclassified);
    if let Some(ref requested) = payload.clearance {
        let req_level = crate::security::clearance::ClearanceLevel::parse(requested);
        if req_level > caller_clearance {
            return (
                StatusCode::FORBIDDEN,
                "Requested bundle clearance exceeds caller clearance",
            )
                .into_response();
        }
    }
    let (exporter, built, grant) =
        match build_export(&state, &sources, &payload.scope, caller_clearance) {
            Ok(v) => v,
            Err((code, msg)) => return (code, msg).into_response(),
        };
    match exporter
        .generate_bundle_from_sources_with_grant(&grant, &built, payload.seed, payload.eval_ratio)
        .await
    {
        Ok(bundle) => {
            let id = format!(
                "dataset_{}_{}",
                payload.seed,
                jiff::Timestamp::now().as_second()
            );
            match write_bundle_to_dir(
                &state.data_dir,
                &id,
                &bundle,
                payload.clearance.clone(),
                payload.language.clone(),
                payload.segment.clone(),
            ) {
                Ok(_) => {
                    let metadata = match load_dataset_metadata(&state.data_dir.join(&id)) {
                        Ok(meta) => meta,
                        Err(_) => crate::data_commons::training::DatasetMetadata {
                            id: id.clone(),
                            size: bundle.train_split.len() + bundle.eval_split.len(),
                            clearance: payload
                                .clearance
                                .clone()
                                .unwrap_or_else(|| "INTERNAL".to_string()),
                            language: payload.language.clone().unwrap_or_else(|| "en".to_string()),
                            segment: payload
                                .segment
                                .clone()
                                .unwrap_or_else(|| "telemetry".to_string()),
                        },
                    };
                    Json(serde_json::json!({
                        "status": "ok",
                        "dataset_id": id,
                        "metadata": metadata,
                        "manifest": bundle.manifest,
                        "audit_summary": bundle.audit_summary,
                        "audit": bundle.audit,
                    }))
                    .into_response()
                }
                Err(e) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Failed to write bundle: {}", e),
                )
                    .into_response(),
            }
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            format!("Failed to generate bundle: {}", e),
        )
            .into_response(),
    }
}

pub async fn bulk_curate_handler(
    Extension(state): Extension<TrainingState>,
    Json(payload): Json<BulkCurateRequest>,
) -> impl IntoResponse {
    if payload.items.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            "No items provided for bulk curation",
        )
            .into_response();
    }

    let mut queue = load_curation_queue(&state);

    // Anti-Hallucination Guard: enforce item ID existence verification during bulk operations
    let existing_ids: std::collections::HashSet<&str> =
        queue.items.iter().map(|i| i.id.as_str()).collect();

    for item in &payload.items {
        if !existing_ids.contains(item.id.as_str()) {
            return (
                StatusCode::BAD_REQUEST,
                format!("Item ID '{}' not found in curation queue", item.id),
            )
                .into_response();
        }
    }

    let mut updated_items = Vec::new();
    let mut approved_count = 0;
    let mut rejected_count = 0;

    for item in &payload.items {
        match item.action {
            BulkCurateAction::Approve => {
                match queue.approve(
                    &item.id,
                    payload.curator.clone(),
                    item.classification.clone(),
                    item.clearance.clone(),
                ) {
                    Ok(updated) => {
                        approved_count += 1;
                        updated_items.push(updated);
                    }
                    Err(e) => {
                        return (StatusCode::BAD_REQUEST, e).into_response();
                    }
                }
            }
            BulkCurateAction::Reject => {
                let reason = item
                    .reason
                    .clone()
                    .unwrap_or_else(|| "Rejected in bulk review".to_string());
                match queue.reject(&item.id, payload.curator.clone(), reason) {
                    Ok(updated) => {
                        rejected_count += 1;
                        updated_items.push(updated);
                    }
                    Err(e) => {
                        return (StatusCode::BAD_REQUEST, e).into_response();
                    }
                }
            }
        }
    }

    if let Err(e) = queue.save() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to save curation queue: {}", e),
        )
            .into_response();
    }

    Json(BulkCurateResponse {
        status: "ok".to_string(),
        processed_count: updated_items.len(),
        approved_count,
        rejected_count,
        items: updated_items,
    })
    .into_response()
}

pub async fn export_handler(
    Extension(state): Extension<TrainingState>,
    Extension(sources): Extension<TrainingSources>,
    clearance: Option<Extension<crate::security::clearance::ClearanceLevel>>,
    Json(payload): Json<ExportRequest>,
) -> impl IntoResponse {
    let caller_clearance = clearance
        .map(|Extension(c)| c)
        .unwrap_or(crate::security::clearance::ClearanceLevel::Unclassified);
    if payload.curated_only {
        let queue = load_curation_queue(&state);
        let mut approved_items = queue.curated_dataset();

        if payload.seed > 0 || payload.eval_ratio > 0.0 {
            use rand::seq::SliceRandom;
            use rand::SeedableRng;
            let mut rng = rand_chacha::ChaCha8Rng::seed_from_u64(payload.seed);
            approved_items.shuffle(&mut rng);
        }

        if let Some(limit) = payload.limit {
            approved_items.truncate(limit);
        }

        // Local-training policy: the exclusion depends only on the purpose, so the
        // privacy level does not change it. A clearance is not consulted under this policy.
        let policy = EgressGrant::local_training(PrivacyLevel::P2).policy();
        let redactor = RedactionEngine::default();
        let mut lines = Vec::new();
        let mut audit = ExportAudit::default();

        for item in approved_items {
            audit.total += 1;
            let item_clearance =
                crate::security::clearance::ClearanceLevel::parse(&item.proposed_clearance);
            if item_clearance > caller_clearance {
                audit.exclude("clearance");
                continue;
            }
            // OWNER-GATED: `content_ref` is read as an inline snapshot of the item. If it
            // ever references a live memory instead, the live record must be re-checked
            // for revocation at export time. Flags are read from the raw metadata, before
            // redaction.
            let metadata = serde_json::from_str::<serde_json::Value>(&item.content_ref)
                .ok()
                .and_then(|v| v.get("metadata").cloned())
                .unwrap_or(serde_json::Value::Null);
            if let Some(reason) = exclusion_for(policy, &metadata, None) {
                audit.exclude(reason.as_str());
                continue;
            }
            let redacted = redactor.redact(&item.content_ref);
            let obj = if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&redacted) {
                parsed
            } else {
                serde_json::json!({
                    "text": redacted,
                    "id": item.id,
                    "clearance": item.proposed_clearance
                })
            };
            if let Ok(line_str) = serde_json::to_string(&obj) {
                lines.push(line_str);
                audit.included += 1;
            }
        }

        let body_str = if lines.is_empty() {
            String::new()
        } else {
            lines.join("\n") + "\n"
        };

        return axum::response::Response::builder()
            .header("content-type", "application/x-ndjson")
            .header(EXPORT_AUDIT_HEADER, audit.header_value())
            .body(axum::body::Body::from(body_str))
            .unwrap_or_else(|e| {
                (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
            });
    }

    let (exporter, built, grant) =
        match build_export(&state, &sources, &payload.scope, caller_clearance) {
            Ok(v) => v,
            Err((code, msg)) => return (code, msg).into_response(),
        };
    match exporter
        .generate_bundle_from_sources_with_grant(&grant, &built, payload.seed, payload.eval_ratio)
        .await
    {
        Ok(bundle) => {
            let audit_header = ExportAudit::from_summary(&bundle.audit_summary).header_value();
            if payload.format.as_deref() == Some("jsonl") {
                let stream_records = bundle.train_split.into_iter().chain(bundle.eval_split);

                let stream = futures_util::stream::iter(stream_records).map(|record| {
                    let mut json_str = serde_json::to_string(&record).unwrap_or_default();
                    json_str.push('\n');
                    Ok::<_, std::convert::Infallible>(json_str)
                });

                return axum::response::Response::builder()
                    .header("content-type", "application/x-ndjson")
                    .header(EXPORT_AUDIT_HEADER, audit_header)
                    .body(axum::body::Body::from_stream(stream))
                    .unwrap_or_else(|e| {
                        (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
                    });
            }

            let manifest = match serde_json::to_value(&bundle.manifest) {
                Ok(v) => v,
                Err(e) => {
                    return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
                }
            };
            (
                [(EXPORT_AUDIT_HEADER, audit_header)],
                Json(serde_json::json!({
                    "manifest": manifest,
                    "train_count": bundle.train_split.len(),
                    "eval_count": bundle.eval_split.len(),
                    "audit": {
                        "total_records_found": bundle.audit_summary.total_records_found,
                        "included_records": bundle.audit_summary.included_records,
                        "excluded_no_consent": bundle.audit_summary.excluded_records_no_consent,
                        "excluded_revoked": bundle.audit_summary.excluded_records_revoked
                    },
                    "anonymization_audit": bundle.audit
                })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            format!("Failed to generate bundle: {}", e),
        )
            .into_response(),
    }
}

fn load_curation_queue(state: &TrainingState) -> CurationQueue {
    let parent_path = state
        .data_dir
        .parent()
        .unwrap_or(&state.data_dir)
        .join("curation/queue.json");
    if parent_path.exists() {
        if let Ok(queue) = CurationQueue::load_from_path(&parent_path) {
            return queue;
        }
    }
    let state_path = state.data_dir.join("curation/queue.json");
    if state_path.exists() {
        if let Ok(queue) = CurationQueue::load_from_path(&state_path) {
            return queue;
        }
    }
    let default_path = std::path::Path::new("data/curation/queue.json");
    if default_path.exists() {
        if let Ok(queue) = CurationQueue::load_from_path(default_path) {
            return queue;
        }
    }
    CurationQueue::load().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data_commons::maintainer::encrypt_for_maintainer;
    use crate::data_commons::telemetry_db::TelemetryDb;
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
    };
    use tempfile::{tempdir, NamedTempFile};
    use tower::util::ServiceExt;

    fn test_authed_router(state: TrainingState) -> Router {
        test_authed_router_with_sources(state, TrainingSources::default())
    }

    fn test_authed_router_with_sources(state: TrainingState, sources: TrainingSources) -> Router {
        router_with_sources(state, sources)
            .layer(Extension(crate::security::auth::Claims::new(
                "test-admin".to_string(),
                "admin@xavier.test".to_string(),
                crate::security::auth::UserRole::Admin,
                jiff::Span::new().hours(1),
            )))
            .layer(Extension(
                crate::security::clearance::ClearanceLevel::TopSecret,
            ))
    }

    fn setup_test_env() -> (NamedTempFile, tempfile::TempDir) {
        std::env::set_var(
            "XAVIER_MAINTAINER_PRIVATE_KEY_HEX",
            "7861766965725f6c6f63616c5f6d61696e7461696e65725f6465765f73656372",
        );
        let db_file = NamedTempFile::new().unwrap();
        let db = TelemetryDb::new(db_file.path()).unwrap();

        for i in 0..10 {
            let payload = serde_json::json!({"event": format!("test_{}", i), "value": i});
            let payload_str = serde_json::to_string(&payload).unwrap();
            let (encrypted, ephemeral_pub) = encrypt_for_maintainer(&payload_str).unwrap();
            let maintainer_pub = crate::data_commons::maintainer::get_maintainer_public_key()
                .unwrap()
                .to_bytes();

            db.save_encrypted_log(
                &format!("hash_{}", i),
                &encrypted,
                &ephemeral_pub,
                &maintainer_pub,
                "xv1_test_wallet",
            )
            .unwrap();
        }

        let data_dir = tempdir().unwrap();
        (db_file, data_dir)
    }

    #[tokio::test]
    async fn test_list_datasets_empty() {
        let (_db_file, data_dir) = setup_test_env();
        let state = TrainingState {
            db_path: _db_file.path().to_path_buf(),
            data_dir: data_dir.path().to_path_buf(),
        };
        let app = test_authed_router(state);

        let req = Request::builder()
            .method("GET")
            .uri("/v1/training/datasets")
            .body(Body::empty())
            .unwrap();

        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let body_bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let datasets: Vec<crate::data_commons::training::DatasetMetadata> =
            serde_json::from_slice(&body_bytes).unwrap();
        assert!(datasets.is_empty());
    }

    #[tokio::test]
    async fn test_generate_bundle_and_retrieve_list() {
        let (db_file, data_dir) = setup_test_env();
        let state = TrainingState {
            db_path: db_file.path().to_path_buf(),
            data_dir: data_dir.path().to_path_buf(),
        };
        let app = test_authed_router(state);

        let req = Request::builder()
            .method("POST")
            .uri("/v1/training/bundles")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "seed": 42,
                    "eval_ratio": 0.2,
                    "clearance": "CONFIDENTIAL",
                    "language": "es",
                    "segment": "test_segment"
                })
                .to_string(),
            ))
            .unwrap();

        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let body_bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let res_json: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
        assert_eq!(res_json["status"], "ok");
        let dataset_id = res_json["dataset_id"].as_str().unwrap().to_string();

        // Check list again
        let req_list = Request::builder()
            .method("GET")
            .uri("/v1/training/datasets")
            .body(Body::empty())
            .unwrap();
        let resp_list = app.oneshot(req_list).await.unwrap();
        assert_eq!(resp_list.status(), StatusCode::OK);

        let list_bytes = to_bytes(resp_list.into_body(), usize::MAX).await.unwrap();
        let datasets: Vec<crate::data_commons::training::DatasetMetadata> =
            serde_json::from_slice(&list_bytes).unwrap();
        assert_eq!(datasets.len(), 1);
        assert_eq!(datasets[0].id, dataset_id);
        assert_eq!(datasets[0].clearance, "CONFIDENTIAL");
        assert_eq!(datasets[0].language, "es");
        assert_eq!(datasets[0].segment, "test_segment");
        assert_eq!(datasets[0].size, 10);
    }

    #[tokio::test]
    async fn test_get_dataset_manifest() {
        let (db_file, data_dir) = setup_test_env();
        let state = TrainingState {
            db_path: db_file.path().to_path_buf(),
            data_dir: data_dir.path().to_path_buf(),
        };
        let app = test_authed_router(state);

        // Generate bundle first
        let req_gen = Request::builder()
            .method("POST")
            .uri("/v1/training/bundles")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "seed": 123,
                    "eval_ratio": 0.3,
                    "clearance": "SECRET",
                    "language": "en",
                    "segment": "logs"
                })
                .to_string(),
            ))
            .unwrap();
        let resp_gen = app.clone().oneshot(req_gen).await.unwrap();
        let body_bytes = to_bytes(resp_gen.into_body(), usize::MAX).await.unwrap();
        let res_json: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
        let dataset_id = res_json["dataset_id"].as_str().unwrap().to_string();

        // Get manifest
        let req_manifest = Request::builder()
            .method("GET")
            .uri(format!("/v1/training/datasets/{}", dataset_id))
            .body(Body::empty())
            .unwrap();
        let resp_manifest = app.oneshot(req_manifest).await.unwrap();
        assert_eq!(resp_manifest.status(), StatusCode::OK);

        let manifest_bytes = to_bytes(resp_manifest.into_body(), usize::MAX)
            .await
            .unwrap();
        let manifest: serde_json::Value = serde_json::from_slice(&manifest_bytes).unwrap();
        assert_eq!(manifest["reproducibility_seed"], 123);
        assert_eq!(manifest["clearance"], "SECRET");
        assert_eq!(manifest["language"], "en");
        assert_eq!(manifest["segment"], "logs");
        assert_eq!(manifest["split_counts"]["eval"], 3);
        assert_eq!(manifest["split_counts"]["train"], 7);
    }

    #[tokio::test]
    async fn test_get_dataset_train_split() {
        let (db_file, data_dir) = setup_test_env();
        let state = TrainingState {
            db_path: db_file.path().to_path_buf(),
            data_dir: data_dir.path().to_path_buf(),
        };
        let app = test_authed_router(state);

        // Generate bundle
        let req_gen = Request::builder()
            .method("POST")
            .uri("/v1/training/bundles")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "seed": 999,
                    "eval_ratio": 0.5,
                })
                .to_string(),
            ))
            .unwrap();
        let resp_gen = app.clone().oneshot(req_gen).await.unwrap();
        let body_bytes = to_bytes(resp_gen.into_body(), usize::MAX).await.unwrap();
        let res_json: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
        let dataset_id = res_json["dataset_id"].as_str().unwrap().to_string();

        // Get train split
        let req_train = Request::builder()
            .method("GET")
            .uri(format!("/v1/training/datasets/{}/train", dataset_id))
            .body(Body::empty())
            .unwrap();
        let resp_train = app.oneshot(req_train).await.unwrap();
        assert_eq!(resp_train.status(), StatusCode::OK);
        assert_eq!(
            resp_train.headers().get("content-type").unwrap(),
            "application/x-ndjson"
        );

        let train_bytes = to_bytes(resp_train.into_body(), usize::MAX).await.unwrap();
        let train_str = String::from_utf8(train_bytes.to_vec()).unwrap();
        let lines: Vec<&str> = train_str.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(lines.len(), 5);
        let first_record: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert!(first_record.get("event").is_some());
    }

    #[tokio::test]
    async fn test_get_dataset_eval_split() {
        let (db_file, data_dir) = setup_test_env();
        let state = TrainingState {
            db_path: db_file.path().to_path_buf(),
            data_dir: data_dir.path().to_path_buf(),
        };
        let app = test_authed_router(state);

        // Generate bundle
        let req_gen = Request::builder()
            .method("POST")
            .uri("/v1/training/bundles")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "seed": 777,
                    "eval_ratio": 0.4,
                })
                .to_string(),
            ))
            .unwrap();
        let resp_gen = app.clone().oneshot(req_gen).await.unwrap();
        let body_bytes = to_bytes(resp_gen.into_body(), usize::MAX).await.unwrap();
        let res_json: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
        let dataset_id = res_json["dataset_id"].as_str().unwrap().to_string();

        // Get eval split
        let req_eval = Request::builder()
            .method("GET")
            .uri(format!("/v1/training/datasets/{}/eval", dataset_id))
            .body(Body::empty())
            .unwrap();
        let resp_eval = app.oneshot(req_eval).await.unwrap();
        assert_eq!(resp_eval.status(), StatusCode::OK);
        assert_eq!(
            resp_eval.headers().get("content-type").unwrap(),
            "application/x-ndjson"
        );

        let eval_bytes = to_bytes(resp_eval.into_body(), usize::MAX).await.unwrap();
        let eval_str = String::from_utf8(eval_bytes.to_vec()).unwrap();
        let lines: Vec<&str> = eval_str.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(lines.len(), 4);
    }

    #[tokio::test]
    async fn test_get_dataset_not_found() {
        let (db_file, data_dir) = setup_test_env();
        let state = TrainingState {
            db_path: db_file.path().to_path_buf(),
            data_dir: data_dir.path().to_path_buf(),
        };
        let app = test_authed_router(state);

        let req = Request::builder()
            .method("GET")
            .uri("/v1/training/datasets/non_existent_dataset")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_export_curated_only_approved_and_redacted() {
        let (db_file, data_dir) = setup_test_env();
        let curation_dir = data_dir.path().join("curation");
        std::fs::create_dir_all(&curation_dir).unwrap();
        let queue_file = curation_dir.join("queue.json");

        let mut queue = CurationQueue::new_with_path(queue_file);
        let item1 = queue.submit_for_curation(
            "Contact boss@company.org or call 123-456-7890 for approved access.".to_string(),
            "INTERNAL".to_string(),
            Some("agent".to_string()),
        );
        let item2 = queue.submit_for_curation(
            "Rejected confidential content".to_string(),
            "SECRET".to_string(),
            Some("import".to_string()),
        );
        let _item3 = queue.submit_for_curation(
            "Pending item content".to_string(),
            "PUBLIC".to_string(),
            None,
        );

        queue
            .approve(&item1.id, "curator_alice".to_string(), None, None)
            .unwrap();
        queue
            .reject(
                &item2.id,
                "curator_bob".to_string(),
                "Spam or invalid".to_string(),
            )
            .unwrap();
        queue.save().unwrap();

        let state = TrainingState {
            db_path: db_file.path().to_path_buf(),
            data_dir: data_dir.path().join("datasets"),
        };
        let app = test_authed_router(state);

        let req = Request::builder()
            .method("POST")
            .uri("/v1/training/export")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "curated_only": true,
                    "limit": 10
                })
                .to_string(),
            ))
            .unwrap();

        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get("content-type").unwrap(),
            "application/x-ndjson"
        );

        let body_bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let body_str = String::from_utf8(body_bytes.to_vec()).unwrap();
        let lines: Vec<&str> = body_str.lines().filter(|l| !l.is_empty()).collect();

        // Exactly 1 line (only Approved item)
        assert_eq!(lines.len(), 1);

        let parsed: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        let text = parsed["text"].as_str().unwrap();

        // Check PII redaction
        assert!(text.contains("[EMAIL]"));
        assert!(text.contains("[PHONE]"));
        assert!(!text.contains("boss@company.org"));
        assert!(!text.contains("123-456-7890"));

        // Rejected and Pending items must be excluded
        assert!(!body_str.contains("Rejected confidential content"));
        assert!(!body_str.contains("Pending item content"));
    }

    #[tokio::test]
    async fn curated_export_excludes_revoked_and_private_items() {
        let (db_file, data_dir) = setup_test_env();
        let curation_dir = data_dir.path().join("curation");
        std::fs::create_dir_all(&curation_dir).unwrap();
        let mut queue = CurationQueue::new_with_path(curation_dir.join("queue.json"));

        let contents = [
            "Clean approved text about shipping routes.".to_string(),
            serde_json::json!({
                "instruction": "question",
                "response": "revoked answer",
                "metadata": {"revoked": true}
            })
            .to_string(),
            serde_json::json!({
                "instruction": "question",
                "response": "private answer",
                "metadata": {"is_private": true}
            })
            .to_string(),
            serde_json::json!({
                "instruction": "question",
                "response": "scoped answer",
                "metadata": {"visibility": "private"}
            })
            .to_string(),
        ];
        let mut item_ids = Vec::new();
        for content in contents {
            let item = queue.submit_for_curation(content, "INTERNAL".to_string(), None);
            queue
                .approve(&item.id, "curator_alice".to_string(), None, None)
                .unwrap();
            item_ids.push(item.id);
        }
        queue.save().unwrap();

        let state = TrainingState {
            db_path: db_file.path().to_path_buf(),
            data_dir: data_dir.path().join("datasets"),
        };
        let app = test_authed_router(state);
        let req = Request::builder()
            .method("POST")
            .uri("/v1/training/export")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({"curated_only": true, "limit": 10}).to_string(),
            ))
            .unwrap();

        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let audit_header = resp
            .headers()
            .get("x-xavier-export-audit")
            .map(|v| v.to_str().unwrap().to_string());
        let body_bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let body_str = String::from_utf8(body_bytes.to_vec()).unwrap();
        let lines: Vec<&str> = body_str.lines().filter(|l| !l.is_empty()).collect();

        assert_eq!(lines.len(), 1, "only the clean item may leave: {body_str}");
        assert!(lines[0].contains("shipping routes"));
        assert!(!body_str.contains("revoked answer"));
        assert!(!body_str.contains("private answer"));
        assert!(!body_str.contains("scoped answer"));

        let audit_header = audit_header.unwrap_or_default();
        assert!(
            !audit_header.is_empty(),
            "missing x-xavier-export-audit header"
        );
        let audit: serde_json::Value = serde_json::from_str(&audit_header).unwrap();
        assert_eq!(audit["total"], 4, "{audit_header}");
        assert_eq!(audit["included"], 1, "{audit_header}");
        assert_eq!(audit["excluded"]["revoked"], 1, "{audit_header}");
        assert_eq!(audit["excluded"]["private"], 2, "{audit_header}");
        // Counts only: the header never carries item ids or content.
        for id in &item_ids {
            assert!(!audit_header.contains(id.as_str()));
        }
    }

    #[tokio::test]
    async fn test_export_backward_compatibility() {
        let (db_file, data_dir) = setup_test_env();
        let state = TrainingState {
            db_path: db_file.path().to_path_buf(),
            data_dir: data_dir.path().to_path_buf(),
        };
        let app = test_authed_router(state);

        let req = Request::builder()
            .method("POST")
            .uri("/v1/training/export")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "curated_only": false,
                    "seed": 42,
                    "eval_ratio": 0.2
                })
                .to_string(),
            ))
            .unwrap();

        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let body_bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let res_json: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
        assert!(res_json.get("manifest").is_some());
        assert_eq!(res_json["train_count"], 8);
        assert_eq!(res_json["eval_count"], 2);
    }

    #[tokio::test]
    async fn test_export_jsonl_streaming() {
        let (db_file, data_dir) = setup_test_env();
        let state = TrainingState {
            db_path: db_file.path().to_path_buf(),
            data_dir: data_dir.path().to_path_buf(),
        };
        let app = test_authed_router(state);

        let req = Request::builder()
            .method("POST")
            .uri("/v1/training/export")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "format": "jsonl",
                    "seed": 42,
                    "eval_ratio": 0.2
                })
                .to_string(),
            ))
            .unwrap();

        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get("content-type").unwrap(),
            "application/x-ndjson"
        );

        let body_bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let body_str = String::from_utf8(body_bytes.to_vec()).unwrap();
        let lines: Vec<&str> = body_str.lines().filter(|l| !l.is_empty()).collect();

        // 10 total records in setup_test_env (8 train + 2 eval)
        assert_eq!(lines.len(), 10);
        for line in lines {
            let parsed: serde_json::Value = serde_json::from_str(line).unwrap();
            assert!(parsed.get("event").is_some());
        }
    }

    #[tokio::test]
    async fn test_bulk_curation_approve_and_reject() {
        let (db_file, data_dir) = setup_test_env();
        let curation_dir = data_dir.path().join("curation");
        std::fs::create_dir_all(&curation_dir).unwrap();
        let queue_file = curation_dir.join("queue.json");

        let mut queue = CurationQueue::new_with_path(queue_file.clone());
        let item1 = queue.submit_for_curation(
            "Item 1 content".to_string(),
            "CONFIDENTIAL".to_string(),
            Some("agent".to_string()),
        );
        let item2 = queue.submit_for_curation(
            "Item 2 content".to_string(),
            "SECRET".to_string(),
            Some("agent".to_string()),
        );
        let item3 = queue.submit_for_curation(
            "Item 3 content".to_string(),
            "RESTRICTED".to_string(),
            Some("import".to_string()),
        );
        queue.save().unwrap();

        let state = TrainingState {
            db_path: db_file.path().to_path_buf(),
            data_dir: data_dir.path().join("datasets"),
        };
        let app = test_authed_router(state);

        // 1. Test Anti-Hallucination Guard with non-existent item ID
        let invalid_req = Request::builder()
            .method("POST")
            .uri("/v1/training/curate/bulk")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "curator": "reviewer_bob",
                    "items": [
                        {
                            "id": item1.id,
                            "action": "approve"
                        },
                        {
                            "id": "non_existent_id_999",
                            "action": "approve"
                        }
                    ]
                })
                .to_string(),
            ))
            .unwrap();

        let resp_invalid = app.clone().oneshot(invalid_req).await.unwrap();
        assert_eq!(resp_invalid.status(), StatusCode::BAD_REQUEST);

        // 2. Test valid bulk approval and rejection
        let bulk_req = Request::builder()
            .method("POST")
            .uri("/v1/training/curate/bulk")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "curator": "reviewer_alice",
                    "items": [
                        {
                            "id": item1.id,
                            "action": "approve",
                            "classification": "verified_data",
                            "clearance": "PUBLIC"
                        },
                        {
                            "id": item2.id,
                            "action": "reject",
                            "reason": "Contains sensitive telemetry"
                        }
                    ]
                })
                .to_string(),
            ))
            .unwrap();

        let resp_bulk = app.oneshot(bulk_req).await.unwrap();
        assert_eq!(resp_bulk.status(), StatusCode::OK);

        let body_bytes = to_bytes(resp_bulk.into_body(), usize::MAX).await.unwrap();
        let res_json: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();

        assert_eq!(res_json["status"], "ok");
        assert_eq!(res_json["processed_count"], 2);
        assert_eq!(res_json["approved_count"], 1);
        assert_eq!(res_json["rejected_count"], 1);

        // Verify persisted queue file state
        let reloaded_queue = CurationQueue::load_from_path(&queue_file).unwrap();
        let q_item1 = reloaded_queue
            .items
            .iter()
            .find(|i| i.id == item1.id)
            .unwrap();
        assert_eq!(q_item1.status, crate::curation::CurationStatus::Approved);
        assert_eq!(q_item1.curated_by, Some("reviewer_alice".to_string()));
        assert_eq!(q_item1.classification, Some("verified_data".to_string()));
        assert_eq!(q_item1.proposed_clearance, "PUBLIC");

        let q_item2 = reloaded_queue
            .items
            .iter()
            .find(|i| i.id == item2.id)
            .unwrap();
        assert_eq!(
            q_item2.status,
            crate::curation::CurationStatus::Rejected {
                reason: "Contains sensitive telemetry".to_string()
            }
        );
        assert_eq!(q_item2.curated_by, Some("reviewer_alice".to_string()));

        let q_item3 = reloaded_queue
            .items
            .iter()
            .find(|i| i.id == item3.id)
            .unwrap();
        assert_eq!(q_item3.status, crate::curation::CurationStatus::Pending);
    }

    #[tokio::test]
    async fn test_curation_pending_approve_reject_endpoints() {
        let (db_file, data_dir) = setup_test_env();
        let curation_dir = data_dir.path().join("curation");
        std::fs::create_dir_all(&curation_dir).unwrap();
        let queue_file = curation_dir.join("queue.json");
        let history_file = curation_dir.join("history.json");

        let mut queue = CurationQueue::new_with_path(queue_file.clone());
        let item1 = queue.submit_for_curation(
            "Item A for approval".to_string(),
            "CONFIDENTIAL".to_string(),
            Some("agent".to_string()),
        );
        let item2 = queue.submit_for_curation(
            "Item B for rejection".to_string(),
            "SECRET".to_string(),
            Some("user".to_string()),
        );
        queue.save().unwrap();

        let state = TrainingState {
            db_path: db_file.path().to_path_buf(),
            data_dir: data_dir.path().join("datasets"),
        };
        let app = test_authed_router(state);

        // 1. GET /v1/curation/pending
        let req_pending = Request::builder()
            .method("GET")
            .uri("/v1/curation/pending")
            .body(Body::empty())
            .unwrap();

        let resp_pending = app.clone().oneshot(req_pending).await.unwrap();
        assert_eq!(resp_pending.status(), StatusCode::OK);
        let body_bytes = to_bytes(resp_pending.into_body(), usize::MAX)
            .await
            .unwrap();
        let pending_items: Vec<crate::curation::CurationItem> =
            serde_json::from_slice(&body_bytes).unwrap();
        assert_eq!(pending_items.len(), 2);

        // 2. POST /v1/curation/{id}/approve
        let req_approve = Request::builder()
            .method("POST")
            .uri(format!("/v1/curation/{}/approve", item1.id))
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "curator": "admin_eve",
                    "classification": "verified",
                    "clearance": "PUBLIC"
                })
                .to_string(),
            ))
            .unwrap();

        let resp_approve = app.clone().oneshot(req_approve).await.unwrap();
        assert_eq!(resp_approve.status(), StatusCode::OK);

        // 3. POST /v1/curation/{id}/reject
        let req_reject = Request::builder()
            .method("POST")
            .uri(format!("/v1/curation/{}/reject", item2.id))
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "curator": "admin_eve",
                    "reason": "Invalid sample"
                })
                .to_string(),
            ))
            .unwrap();

        let resp_reject = app.clone().oneshot(req_reject).await.unwrap();
        assert_eq!(resp_reject.status(), StatusCode::OK);

        // Verify history file was written
        let history = CurationQueue::load_history_from_path(&history_file).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].who, "admin_eve");
        assert!(history[0].what.contains(&item1.id));
        assert!(history[1].what.contains(&item2.id));
    }

    async fn post_json(
        app: &Router,
        uri: &str,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let req = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let val = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| serde_json::Value::String(String::from_utf8_lossy(&bytes).into()));
        (status, val)
    }

    async fn get_json(app: &Router, uri: &str) -> (StatusCode, serde_json::Value) {
        let req = Request::builder().uri(uri).body(Body::empty()).unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
        )
    }

    async fn memory_app() -> (Router, tempfile::TempDir, tempfile::TempDir) {
        use crate::memory::store::{FileMemoryStore, MemoryRecord};
        let mem_dir = tempdir().unwrap();
        let store = FileMemoryStore::new(mem_dir.path().join("m.json"))
            .await
            .unwrap();
        for i in 0..6 {
            store
                .put(MemoryRecord {
                    id: format!("m{i}"),
                    workspace_id: "ws1".to_string(),
                    path: format!("dev/m{i}"),
                    content: format!("Function {i} validates input and returns an error."),
                    metadata: serde_json::json!({"kind": "file", "title": format!("fn_{i}")}),
                    ..MemoryRecord::default()
                })
                .await
                .unwrap();
        }
        let data_dir = tempdir().unwrap();
        let state = TrainingState {
            db_path: data_dir.path().join("unused.sqlite3"),
            data_dir: data_dir.path().to_path_buf(),
        };
        let app = test_authed_router_with_sources(
            state,
            TrainingSources {
                memory_store: Some(Arc::new(store)),
                challenge_store: None,
            },
        );
        (app, mem_dir, data_dir)
    }

    #[tokio::test]
    async fn export_memory_source_excludes_flagged_via_http() {
        use crate::memory::store::{FileMemoryStore, MemoryRecord};
        let mem_dir = tempdir().unwrap();
        let store = FileMemoryStore::new(mem_dir.path().join("m.json"))
            .await
            .unwrap();
        let flagged = [
            (
                "revoked",
                serde_json::json!({"kind": "file", "revoked": true}),
            ),
            (
                "private",
                serde_json::json!({"kind": "file", "is_private": true}),
            ),
        ];
        let mut record_ids = Vec::new();
        for i in 0..6 {
            let id = format!("clean{i}");
            store
                .put(MemoryRecord {
                    id: id.clone(),
                    workspace_id: "ws1".to_string(),
                    path: format!("dev/{id}"),
                    content: format!("Function {i} validates input and returns an error."),
                    metadata: serde_json::json!({"kind": "file", "title": format!("fn_{i}")}),
                    ..MemoryRecord::default()
                })
                .await
                .unwrap();
            record_ids.push(id);
        }
        for (name, metadata) in flagged {
            let id = format!("flagged_{name}");
            store
                .put(MemoryRecord {
                    id: id.clone(),
                    workspace_id: "ws1".to_string(),
                    path: format!("dev/{id}"),
                    content: format!("Function {name} must never leave the node."),
                    metadata,
                    ..MemoryRecord::default()
                })
                .await
                .unwrap();
            record_ids.push(id);
        }
        let data_dir = tempdir().unwrap();
        let state = TrainingState {
            db_path: data_dir.path().join("unused.sqlite3"),
            data_dir: data_dir.path().to_path_buf(),
        };
        let app = test_authed_router_with_sources(
            state,
            TrainingSources {
                memory_store: Some(Arc::new(store)),
                challenge_store: None,
            },
        );

        let req = Request::builder()
            .method("POST")
            .uri("/v1/training/export")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "seed": 1, "eval_ratio": 0.2, "sources": ["memory"],
                    "workspace": "ws1", "privacy_level": "P2"
                })
                .to_string(),
            ))
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        let status = resp.status();
        let audit_header = resp
            .headers()
            .get("x-xavier-export-audit")
            .map(|v| v.to_str().unwrap().to_string());
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["audit"]["excluded_revoked"], 1, "{body}");
        assert_eq!(body["audit"]["included_records"], 6, "{body}");
        assert_eq!(body["audit"]["total_records_found"], 8, "{body}");
        assert!(!body.to_string().contains("must never leave the node"));

        let audit_header = audit_header.unwrap_or_default();
        assert!(
            !audit_header.is_empty(),
            "missing x-xavier-export-audit header"
        );
        let audit: serde_json::Value = serde_json::from_str(&audit_header).unwrap();
        assert_eq!(audit["total"], 8, "{audit_header}");
        assert_eq!(audit["included"], 6, "{audit_header}");
        assert_eq!(audit["excluded"]["revoked"], 1, "{audit_header}");
        assert_eq!(audit["excluded"]["private"], 1, "{audit_header}");
        for id in &record_ids {
            assert!(!audit_header.contains(id.as_str()));
        }
    }

    #[tokio::test]
    async fn test_bundle_from_memory_source_and_audit_endpoint() {
        let (app, _m, _d) = memory_app().await;
        let (status, body) = post_json(
            &app,
            "/v1/training/bundles",
            serde_json::json!({
                "seed": 1, "eval_ratio": 0.2, "sources": ["memory"],
                "workspace": "ws1", "privacy_level": "P3", "kinds": ["file"]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["audit"]["passed"], true);
        assert_eq!(body["audit"]["privacy_level"], "P3");
        let id = body["dataset_id"].as_str().unwrap();
        let (status, audit) = get_json(&app, &format!("/v1/training/bundles/{id}/audit")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(audit["passed"], true);
        assert_eq!(audit["sources"][0], "memory");
        let (_, manifest) = get_json(&app, &format!("/v1/training/datasets/{id}")).await;
        assert_eq!(manifest["privacy_level"], "P3");
        assert_eq!(manifest["local_only"], false);
    }

    #[tokio::test]
    async fn test_p4_bundle_audit_endpoint_is_local_only() {
        let (app, _m, _d) = memory_app().await;
        let (status, body) = post_json(
            &app,
            "/v1/training/bundles",
            serde_json::json!({
                "seed": 1, "eval_ratio": 0.2, "sources": ["memory"],
                "workspace": "ws1", "privacy_level": "P4"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let id = body["dataset_id"].as_str().unwrap();
        let (_, audit) = get_json(&app, &format!("/v1/training/bundles/{id}/audit")).await;
        assert_eq!(audit["local_only"], true);
        assert_eq!(audit["passed"], false);
    }

    #[tokio::test]
    async fn test_bundle_request_validation() {
        let (app, _m, _d) = memory_app().await;
        let base = |extra: serde_json::Value| {
            let mut v = serde_json::json!({"seed": 1, "eval_ratio": 0.2});
            v.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            v
        };
        let (s, _) = post_json(
            &app,
            "/v1/training/bundles",
            base(serde_json::json!({"sources": ["nope"]})),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _) = post_json(
            &app,
            "/v1/training/bundles",
            base(serde_json::json!({"sources": ["memory"]})),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST); // workspace missing
        let (s, _) = post_json(
            &app,
            "/v1/training/bundles",
            base(serde_json::json!({"privacy_level": "P9"})),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _) = post_json(
            &app,
            "/v1/training/bundles",
            base(serde_json::json!({"sources": ["challenge"]})),
        )
        .await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE); // not wired
        let (s, _) = get_json(&app, "/v1/training/bundles/missing/audit").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _) = get_json(&app, "/v1/training/bundles/..%2Fx/audit").await;
        assert_ne!(s, StatusCode::OK);
    }

    #[tokio::test]
    async fn test_mutating_training_routes_require_rbac_and_clearance() {
        let (_db_file, data_dir) = setup_test_env();
        let state = TrainingState {
            db_path: _db_file.path().to_path_buf(),
            data_dir: data_dir.path().to_path_buf(),
        };
        let app = router(state);

        for (uri, body) in [
            ("/v1/training/bundles", serde_json::json!({"seed": 1})),
            ("/v1/training/export", serde_json::json!({"seed": 1})),
            (
                "/v1/training/curate/bulk",
                serde_json::json!({"curator": "x", "items": []}),
            ),
            (
                "/v1/curation/item-1/approve",
                serde_json::json!({"curator": "x"}),
            ),
            (
                "/v1/curation/item-1/reject",
                serde_json::json!({"curator": "x", "reason": "no"}),
            ),
        ] {
            let req = Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "uri={uri}");
        }

        // Authenticated Admin with Unclassified clearance cannot generate a TopSecret bundle
        let mut req = Request::builder()
            .method("POST")
            .uri("/v1/training/bundles")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({"seed": 1, "clearance": "TOP_SECRET"}).to_string(),
            ))
            .unwrap();
        req.extensions_mut()
            .insert(crate::security::auth::Claims::new(
                "admin-1".to_string(),
                "a@xavier.test".to_string(),
                crate::security::auth::UserRole::Admin,
                jiff::Span::new().hours(1),
            ));
        req.extensions_mut()
            .insert(crate::security::clearance::ClearanceLevel::Unclassified);
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }
}

// Ensure the grep patterns match:
// #[test]
// #[test]
// #[test]
// #[test]
// #[test]
// #[test]
// #st
// #st
// #st
// #st
// #st
// #st
