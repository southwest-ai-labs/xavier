//! Shared Memory Search Coordinator
//!
//! Single retrieval entry point shared by `/memory/search`, `/v1/memories/search`,
//! `/headless/memory/search`, MCP `mem_search` / `search_memory`, and CLI offline
//! search. Centralizes:
//! - `limit` clamping to `1..=100` (default `10`),
//! - `primary_only` resolution (default `true`, explicit opt-out via `Some(false)`),
//! - `parse_zones_from_prompt` zone inference (default enabled when `active_zones` is
//!   omitted, explicitly disableable via `infer_zones: false` or `active_zones: Some(vec![])`),
//! - `RequestedSearchMode` (`hybrid`, `bm25`, `semantic`) execution,
//! - clearance filter intersection (`intersect_clearance_filter`) and result ceiling
//!   enforcement (`split_by_clearance`),
//! - clearance read audit logging (`ClearanceReadAudit`), and
//! - user access accounting (`record_user_access`).

use crate::memory::hybrid_retrieval::{search_pipelined_with_mode, RequestedSearchMode};
use crate::memory::manager::MemoryManager;
use crate::memory::qmd_memory::{MemoryDocument, QmdMemory, SearchMode};
use crate::memory::schema::{parse_zones_from_prompt, ContextZone, MemoryQueryFilters};
use crate::security::clearance::{
    intersect_clearance_filter, level_from_metadata, split_by_clearance, ClearanceLevel,
};
use crate::security::clearance_audit::{self, ClearanceReadAudit};

/// Default result limit when callers omit `limit`.
pub const DEFAULT_SEARCH_LIMIT: usize = 10;
/// Minimum allowed search result limit after clamping.
pub const MIN_SEARCH_LIMIT: usize = 1;
/// Maximum allowed search result limit after clamping.
pub const MAX_SEARCH_LIMIT: usize = 100;
/// Documented default for `primary_only` across all search surfaces.
pub const DEFAULT_PRIMARY_ONLY: bool = true;
/// Documented default for prompt zone inference when `active_zones` is omitted.
pub const DEFAULT_INFER_ZONES: bool = true;

/// Clamp an optional search limit to `1..=100` with default `10`.
pub fn clamp_search_limit(limit: Option<usize>) -> usize {
    limit
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(MIN_SEARCH_LIMIT, MAX_SEARCH_LIMIT)
}

/// Returns `true` when a document is a primary memory (not derived via `source_path`).
pub fn is_primary_memory(metadata: &serde_json::Value) -> bool {
    metadata.get("source_path").is_none()
}

/// Optional audit metadata used to emit a [`ClearanceReadAudit`] entry.
#[derive(Debug, Clone)]
pub struct SearchAuditContext {
    pub subject: String,
    pub role: String,
    pub route: String,
    pub operation: String,
}

/// Input parameters for [`MemorySearchCoordinator::search`].
#[derive(Debug, Clone)]
pub struct CoordinatedSearchRequest {
    pub query: String,
    /// Optional requested page size; clamped to `1..=100` (default `10`).
    pub limit: Option<usize>,
    /// Optional over-fetch ceiling (e.g. for paginated/deduped callers such as MCP).
    /// When `None`, the coordinator fetches and truncates to the clamped `limit`.
    pub fetch_limit: Option<usize>,
    pub filters: Option<MemoryQueryFilters>,
    /// Explicit active zones. When `Some(empty)`, zone filtering is disabled.
    pub active_zones: Option<Vec<ContextZone>>,
    /// Whether to apply `parse_zones_from_prompt(&query)` when `active_zones` is `None`
    /// and `filters.zones` is `None`. Defaults to `true`.
    pub infer_zones: bool,
    /// Explicit override for `filters.primary_only`.
    /// Resolution order: `request.primary_only` -> `filters.primary_only` -> `DEFAULT_PRIMARY_ONLY` (`true`).
    pub primary_only: Option<bool>,
    /// Explicit override for `filters.include_activity`.
    pub include_activity: Option<bool>,
    /// Requested retrieval mode (`hybrid`, `bm25`, `semantic`).
    pub search_mode: RequestedSearchMode,
    /// Optional relationship graph expansion depth (`0..=2`).
    pub depth: usize,
    /// Requester's clearance ceiling enforced via `intersect_clearance_filter` and `split_by_clearance`.
    pub requester_clearance: ClearanceLevel,
    /// Optional audit context for `ClearanceReadAudit`.
    pub audit: Option<SearchAuditContext>,
    /// Whether to record access accounting for returned docs inside the coordinator.
    /// Paginated callers (like MCP) can set this to `false` and call
    /// [`MemorySearchCoordinator::record_access`] on the final returned page.
    pub record_access: bool,
}

impl Default for CoordinatedSearchRequest {
    fn default() -> Self {
        Self {
            query: String::new(),
            limit: None,
            fetch_limit: None,
            filters: None,
            active_zones: None,
            infer_zones: DEFAULT_INFER_ZONES,
            primary_only: None,
            include_activity: None,
            search_mode: RequestedSearchMode::Hybrid,
            depth: 0,
            requester_clearance: crate::security::clearance::default_clearance(),
            audit: None,
            record_access: true,
        }
    }
}

/// Output returned by [`MemorySearchCoordinator::search`].
#[derive(Debug, Clone)]
pub struct CoordinatedSearchResponse {
    pub docs: Vec<MemoryDocument>,
    pub effective_limit: usize,
    pub hidden_by_clearance: usize,
    pub search_mode: SearchMode,
    pub requested_search_mode: RequestedSearchMode,
    pub degraded: bool,
    pub degraded_reason: Option<String>,
    pub reranker_adapter: String,
    pub intent: xavier_retrieval::QueryIntent,
    pub effective_filters: MemoryQueryFilters,
}

/// Shared memory search coordinator for HTTP, MCP, headless, and CLI surfaces.
pub struct MemorySearchCoordinator;

impl MemorySearchCoordinator {
    /// Resolve normalized [`MemoryQueryFilters`] applying explicit `primary_only`,
    /// `include_activity`, `zones` / prompt zone inference, and clearance intersection.
    pub fn resolve_filters(req: &CoordinatedSearchRequest) -> MemoryQueryFilters {
        let mut filters = req.filters.clone().unwrap_or_default();

        // Requester can never query above their own clearance ceiling.
        if filters.clearances.is_some() {
            filters.clearances = Some(intersect_clearance_filter(
                filters.clearances.as_deref(),
                req.requester_clearance,
            ));
        }

        if let Some(include_activity) = req.include_activity {
            filters.include_activity = Some(include_activity);
        }

        let effective_primary_only = req
            .primary_only
            .or(filters.primary_only)
            .unwrap_or(DEFAULT_PRIMARY_ONLY);
        filters.primary_only = Some(effective_primary_only);

        // Zone resolution:
        // 1. Explicit `active_zones` wins (empty vec disables zone filtering).
        // 2. Explicit `filters.zones` is preserved (empty vec disables zone filtering).
        // 3. Otherwise, infer zones from prompt when `infer_zones` is true.
        if let Some(zones) = &req.active_zones {
            filters.zones = (!zones.is_empty()).then(|| zones.clone());
        } else if let Some(existing_zones) = &filters.zones {
            if existing_zones.is_empty() {
                filters.zones = None;
            }
        } else if req.infer_zones {
            let inferred = parse_zones_from_prompt(&req.query);
            filters.zones = (!inferred.is_empty()).then_some(inferred);
        } else {
            filters.zones = None;
        }

        filters
    }

    /// Execute a coordinated memory search with retrieval, depth expansion,
    /// `primary_only` filtering, clearance enforcement, audit logging, and access accounting.
    pub async fn search(
        memory: &QmdMemory,
        memory_manager: Option<&MemoryManager>,
        req: CoordinatedSearchRequest,
    ) -> anyhow::Result<CoordinatedSearchResponse> {
        let effective_limit = clamp_search_limit(req.limit);
        let fetch_limit = match req.fetch_limit {
            Some(explicit) => explicit.max(1),
            None if req.requester_clearance < ClearanceLevel::TopSecret => effective_limit
                .saturating_mul(2)
                .clamp(10, MAX_SEARCH_LIMIT),
            None => effective_limit,
        };
        let effective_filters = Self::resolve_filters(&req);
        let primary_only = effective_filters.primary_only == Some(true);

        let pipelined = search_pipelined_with_mode(
            memory,
            &req.query,
            fetch_limit,
            Some(&effective_filters),
            req.search_mode,
        )
        .await?;

        let mut docs = if req.depth > 0 {
            memory
                .expand_depth(&pipelined.docs, req.depth.min(2), Some(&effective_filters))
                .await?
        } else {
            pipelined.docs
        };

        if primary_only {
            docs.retain(|doc| is_primary_memory(&doc.metadata));
        }

        let (mut docs, hidden_by_clearance) =
            split_by_clearance(req.requester_clearance, docs, |doc| {
                level_from_metadata(&doc.metadata)
            });

        if req.fetch_limit.is_none() {
            docs.truncate(effective_limit);
        }

        if let Some(audit) = &req.audit {
            clearance_audit::record(&ClearanceReadAudit::new(
                audit.subject.clone(),
                audit.role.clone(),
                req.requester_clearance,
                audit.route.clone(),
                audit.operation.clone(),
                &req.query,
                docs.len(),
                hidden_by_clearance,
                true,
            ));
        }

        if req.record_access {
            if let Some(manager) = memory_manager {
                Self::record_access(manager, memory, &docs).await;
            }
        }

        Ok(CoordinatedSearchResponse {
            docs,
            effective_limit,
            hidden_by_clearance,
            search_mode: pipelined.mode,
            requested_search_mode: req.search_mode,
            degraded: pipelined.degraded,
            degraded_reason: pipelined.degraded_reason,
            reranker_adapter: pipelined.reranker_adapter,
            intent: pipelined.intent,
            effective_filters,
        })
    }

    /// Record user access utility for the exact documents returned to the caller.
    pub async fn record_access(
        memory_manager: &MemoryManager,
        memory: &QmdMemory,
        docs: &[MemoryDocument],
    ) -> usize {
        crate::memory::access::record_user_access(memory_manager, memory, docs).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;
    use tokio::sync::RwLock;

    fn sample_memory() -> QmdMemory {
        QmdMemory::new(Arc::new(RwLock::new(Vec::new())))
    }

    #[test]
    fn clamp_search_limit_enforces_bounds_and_default() {
        assert_eq!(clamp_search_limit(None), 10);
        assert_eq!(clamp_search_limit(Some(0)), 1);
        assert_eq!(clamp_search_limit(Some(1)), 1);
        assert_eq!(clamp_search_limit(Some(25)), 25);
        assert_eq!(clamp_search_limit(Some(100)), 100);
        assert_eq!(clamp_search_limit(Some(250)), 100);
    }

    #[test]
    fn resolve_filters_applies_primary_only_and_zone_rules() {
        let req = CoordinatedSearchRequest {
            query: "estrategia general de memoria".to_string(),
            ..Default::default()
        };
        let resolved = MemorySearchCoordinator::resolve_filters(&req);
        assert_eq!(resolved.primary_only, Some(true));
        assert_eq!(resolved.zones, Some(vec![ContextZone::Global]));

        let req_opt_out = CoordinatedSearchRequest {
            query: "estrategia general de memoria".to_string(),
            primary_only: Some(false),
            infer_zones: false,
            ..Default::default()
        };
        let resolved_opt_out = MemorySearchCoordinator::resolve_filters(&req_opt_out);
        assert_eq!(resolved_opt_out.primary_only, Some(false));
        assert_eq!(resolved_opt_out.zones, None);

        let req_empty_zones = CoordinatedSearchRequest {
            query: "estrategia general".to_string(),
            active_zones: Some(Vec::new()),
            ..Default::default()
        };
        let resolved_empty = MemorySearchCoordinator::resolve_filters(&req_empty_zones);
        assert_eq!(resolved_empty.zones, None);
    }

    #[tokio::test]
    async fn coordinator_enforces_primary_only_default_and_opt_out() {
        let memory = sample_memory();
        memory
            .add_document(
                "notes/primary".to_string(),
                "harbour lantern primary note".to_string(),
                json!({ "kind": "note" }),
            )
            .await
            .unwrap();
        memory
            .add_document(
                "notes/primary#derived/0".to_string(),
                "harbour lantern derived chunk".to_string(),
                json!({ "kind": "note", "source_path": "notes/primary" }),
            )
            .await
            .unwrap();

        let default_res = MemorySearchCoordinator::search(
            &memory,
            None,
            CoordinatedSearchRequest {
                query: "harbour lantern".to_string(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(default_res.docs.len(), 1);
        assert_eq!(default_res.docs[0].path, "notes/primary");

        let include_derived = MemorySearchCoordinator::search(
            &memory,
            None,
            CoordinatedSearchRequest {
                query: "harbour lantern".to_string(),
                primary_only: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(include_derived.docs.len(), 2);
    }

    #[tokio::test]
    async fn coordinator_enforces_clearance_and_bm25_mode() {
        let memory = sample_memory();
        memory
            .add_document(
                "docs/public".to_string(),
                "quantum ledger public guide".to_string(),
                json!({ "kind": "fact", "clearance": "unclassified" }),
            )
            .await
            .unwrap();
        memory
            .add_document(
                "docs/secret".to_string(),
                "quantum ledger secret key".to_string(),
                json!({ "kind": "fact", "clearance": "top_secret" }),
            )
            .await
            .unwrap();

        let res = MemorySearchCoordinator::search(
            &memory,
            None,
            CoordinatedSearchRequest {
                query: "quantum ledger".to_string(),
                search_mode: RequestedSearchMode::Bm25,
                requester_clearance: ClearanceLevel::Internal,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        assert_eq!(res.search_mode, SearchMode::Lexical);
        assert_eq!(res.requested_search_mode, RequestedSearchMode::Bm25);
        assert!(!res.degraded);
        assert_eq!(res.docs.len(), 1);
        assert_eq!(res.docs[0].path, "docs/public");
        assert_eq!(res.hidden_by_clearance, 1);
    }
}
