use crate::cli::handlers::memory::scoped_memory;
use crate::cli::state::CliState;
use axum::{
    extract::{Extension, Json, Path, Query, State},
    response::IntoResponse,
};
use xavier_lib::espacio::tokens::SpaceContext;
use xavier_lib::server::headless;
use xavier_lib::workspace::WorkspaceContext;

/// Health.
pub async fn health() -> impl IntoResponse {
    headless::routes::health().await
}

/// Context.
pub async fn context(
    State(state): State<CliState>,
    Query(params): Query<headless::routes::ContextParams>,
) -> impl IntoResponse {
    headless::routes::context(state.memory.as_ref(), params).await
}

/// Memory search.
pub async fn memory_search(
    State(state): State<CliState>,
    requester: Option<Extension<xavier_lib::security::clearance::ClearanceLevel>>,
    identity: Option<
        Extension<xavier_lib::adapters::inbound::http::middleware::clearance::RequesterIdentity>,
    >,
    space: Option<Extension<SpaceContext>>,
    workspace: Option<Extension<WorkspaceContext>>,
    Json(req): Json<headless::routes::SearchRequest>,
) -> impl IntoResponse {
    let scoped = match scoped_memory(
        &state,
        space.as_ref().map(|e| &e.0),
        workspace.as_ref().map(|e| &e.0),
    ) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let requester_clearance = requester
        .map(|Extension(level)| level)
        .unwrap_or_else(xavier_lib::security::clearance::default_clearance);
    let (subject, role) = identity
        .map(|Extension(id)| (id.subject, id.role))
        .unwrap_or_else(|| ("anonymous".to_string(), "none".to_string()));
    let memory_manager = scoped
        .space
        .as_ref()
        .or_else(|| workspace.as_ref().map(|e| &e.0))
        .map(|ws| ws.workspace.memory_manager.as_ref());
    headless::routes::memory_search_coordinated(
        &scoped.qmd,
        memory_manager,
        req,
        requester_clearance,
        Some(xavier_lib::memory::search_coordinator::SearchAuditContext {
            subject,
            role,
            route: "/headless/memory/search".to_string(),
            operation: "search".to_string(),
        }),
    )
    .await
}

/// Tools.
pub async fn tools() -> impl IntoResponse {
    headless::routes::tools().await
}

/// Execute tool.
pub async fn execute_tool(
    Path(name): Path<String>,
    Json(req): Json<headless::routes::ToolExecuteRequest>,
) -> impl IntoResponse {
    headless::routes::execute_tool(name, req).await
}

/// Provider status.
pub async fn provider_status(State(state): State<CliState>) -> impl IntoResponse {
    let router = state.provider_router.read().await;
    let active = router.current_provider().as_str().to_string();
    headless::routes::provider_status(active).await
}
