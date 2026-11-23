//! Maloca server modules.

pub mod alignment_route;
pub mod backlog_route;
#[cfg(feature = "experimental-humanchallenge")]
pub mod challenge_routes;
pub mod data_node;
pub mod hc_analyzer_bridge;
#[cfg(feature = "experimental-humanchallenge")]
pub mod hc_cron_bridge;
#[cfg(feature = "experimental-humanchallenge")]
pub mod introspection_routes;
pub mod live_sync;
pub mod model_routes;
pub mod model_service;
pub mod registry_route;
pub mod rewards;
pub mod roadmap_route;

pub use hc_analyzer_bridge::{ChallengeEmbedder, HcAnalyzerBridge};
#[cfg(feature = "experimental-humanchallenge")]
pub use hc_cron_bridge::{HcCronBridge, HcCronBridgeConfig};

#[cfg(feature = "experimental-humanchallenge")]
pub use crate::humanchallenge::HumanChallengeStore;

#[cfg(not(feature = "experimental-humanchallenge"))]
#[derive(Debug, Clone)]
pub struct HumanChallengeStore;

use axum::Router;
use std::sync::Arc;

/// Constructs a unified Axum router aggregating all `/v1/maloca/*` endpoints.
///
/// `maloca_store`, when provided, is wired into the unified backlog service so
/// `MalocaStore::backlog()`'s hand-curated items are folded into
/// `/v1/maloca/backlog/*` alongside the scanned `.gitcore/features.json` items.
pub fn v1_maloca_router(
    challenge_store: Option<Arc<HumanChallengeStore>>,
    workspace_dir: Option<std::path::PathBuf>,
) -> Router {
    v1_maloca_router_with_maloca_store(challenge_store, workspace_dir, None)
}

/// Same as [`v1_maloca_router`], with an explicit `maloca_store` for wiring
/// `store.backlog()` items into the unified backlog response.
pub fn v1_maloca_router_with_maloca_store(
    _challenge_store: Option<Arc<HumanChallengeStore>>,
    workspace_dir: Option<std::path::PathBuf>,
    maloca_store: Option<Arc<crate::maloca::MalocaStore>>,
) -> Router {
    let registry_mgr = registry_route::AppRegistryManager::default();

    #[cfg(feature = "experimental-humanchallenge")]
    let (challenge_state, introspection_state) = {
        // Without a persistent store, both route groups must share ONE in-memory store so an
        // introspection session still finds the challenge it refers to.
        let challenge_store = _challenge_store.unwrap_or_else(|| {
            Arc::new(
                HumanChallengeStore::in_memory()
                    .expect("failed to create in-memory HumanChallengeStore"),
            )
        });
        (
            challenge_routes::ChallengeState::new(challenge_store.clone()),
            introspection_routes::IntrospectionState::new(challenge_store),
        )
    };

    let mut backlog_svc = backlog_route::UnifiedBacklogService::new();
    if let Some(dir) = workspace_dir {
        backlog_svc = backlog_svc.with_workspace_dir(dir);
    }
    if let Some(store) = maloca_store {
        backlog_svc = backlog_svc.with_maloca_store(store);
    }
    let model_svc = model_routes::ModelRouterService::new();

    let router = Router::new()
        .merge(registry_route::router(registry_mgr))
        .merge(alignment_route::router())
        .merge(roadmap_route::router(backlog_svc.clone()))
        .merge(backlog_route::router(backlog_svc))
        .merge(model_routes::router(model_svc));

    #[cfg(feature = "experimental-humanchallenge")]
    let router = router
        .merge(challenge_routes::router(challenge_state))
        .merge(introspection_routes::router(introspection_state));

    router
}
