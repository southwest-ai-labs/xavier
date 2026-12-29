//! Local staging only. Never infer consent from a memory's visibility.
use crate::cli::state::CliState;
use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use xavier_training_studio::{
    audit_and_sanitize_p3, manifest::verify_reader, ColabBundleManifest, ImportedArtifactManifest,
    P3SanitizationResult, RawTrainingSample, TrainingJobSpec,
};

type Reply = Result<Json<Value>, StatusCode>;
const INVALID: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
const OFFLINE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
const GENERATOR: &str = include_str!("../../scripts/training/studio_notebook_gen.py");

/// Studio routes with their authorization layer attached. The layer lives here,
/// not at the call site, so the route-level denial test exercises the exact
/// production wiring: only roles with `can_edit_config` may reach a handler.
pub(super) fn routes() -> Router<CliState> {
    Router::new()
        .route("/v1/studio/audit-p3", post(audit))
        .route("/v1/studio/prepare-bundle", post(prepare))
        .route("/v1/studio/import-verify", post(verify))
        .route_layer(axum::middleware::from_fn(
            xavier::middleware::require_permission(|r| {
                use xavier::security::auth::Permission;
                r.can_edit_config()
            }),
        ))
}

#[derive(Deserialize)]
struct Namespace {
    namespace: String,
}

fn slug(s: &str) -> bool {
    (1..=96).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn root(state: &CliState) -> PathBuf {
    state.workspace_dir.join("data/datasets/studio")
}

async fn read_staged(dir: &Path, file: &Path, limit: u64) -> Result<Vec<u8>, StatusCode> {
    use tokio::io::AsyncReadExt;
    let home = tokio::fs::canonicalize(dir).await.map_err(|_| OFFLINE)?;
    let path = tokio::fs::canonicalize(dir.join(file))
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    if !path.starts_with(home) {
        return Err(INVALID);
    }
    let input = tokio::fs::File::open(path).await.map_err(|_| OFFLINE)?;
    let meta = input.metadata().await.map_err(|_| OFFLINE)?;
    if !meta.is_file() || meta.len() > limit {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let mut bytes = Vec::new();
    input
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| OFFLINE)?;
    if bytes.len() as u64 > limit {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    Ok(bytes)
}

async fn scan(state: &CliState, namespace: &str) -> Result<P3SanitizationResult, StatusCode> {
    if namespace.len() > 180 || !namespace.split('/').all(slug) {
        return Err(INVALID);
    }
    let file = Path::new("sources").join(namespace).join("samples.jsonl");
    let data = read_staged(&root(state), &file, 8 * 1024 * 1024).await?;
    let rows = std::str::from_utf8(&data)
        .map_err(|_| INVALID)?
        .lines()
        .map(serde_json::from_str::<RawTrainingSample>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| INVALID)?;
    audit_and_sanitize_p3(&rows).map_err(|_| INVALID)
}

async fn audit(State(state): State<CliState>, Json(req): Json<Namespace>) -> Reply {
    Ok(Json(json!(scan(&state, &req.namespace).await?.report)))
}

async fn prepare(State(state): State<CliState>, Json(job): Json<TrainingJobSpec>) -> Reply {
    if !slug(&job.run_id) || !slug(&job.expert_name) {
        return Err(INVALID);
    }
    job.validate().map_err(|_| INVALID)?;
    let clean = scan(&state, &job.namespace).await?;
    let mut lines = Vec::new();
    for sample in clean.samples {
        serde_json::to_writer(&mut lines, &sample).map_err(|_| INVALID)?;
        lines.push(b'\n');
    }
    let manifest = ColabBundleManifest::build(job, clean.report, &lines).map_err(|_| INVALID)?;
    let spec = &manifest.job;
    let temp = tempfile::tempdir().map_err(|_| OFFLINE)?;
    let report = temp.path().join("p3.json");
    let notebook = temp.path().join("studio.ipynb");
    tokio::fs::write(
        &report,
        serde_json::to_vec(&manifest.p3_audit).map_err(|_| INVALID)?,
    )
    .await
    .map_err(|_| OFFLINE)?;
    let target = serde_json::to_value(spec.target).map_err(|_| INVALID)?;
    let mut cmd = tokio::process::Command::new(if cfg!(windows) {
        "python.exe"
    } else {
        "python3"
    });
    cmd.current_dir(temp.path())
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args([
            "-I",
            "-B",
            "-c",
            GENERATOR,
            "--target",
            target.as_str().ok_or(INVALID)?,
        ])
        .args([
            "--run-id",
            &spec.run_id,
            "--base-model",
            &spec.base_model,
            "--expert-name",
            &spec.expert_name,
        ])
        .arg("--epochs")
        .arg(spec.epochs.to_string())
        .arg("--lr")
        .arg(spec.learning_rate.to_string())
        .arg("--lora-rank")
        .arg(spec.lora_rank.to_string())
        .arg("--train-sha256")
        .arg(&manifest.train_jsonl_sha256)
        .arg("--audit-json")
        .arg(report)
        .arg("--output")
        .arg(&notebook);
    let status = tokio::time::timeout(Duration::from_secs(15), cmd.status())
        .await
        .map_err(|_| OFFLINE)?
        .map_err(|_| OFFLINE)?;
    if !status.success() {
        return Err(INVALID);
    }
    let ipynb = tokio::fs::read_to_string(notebook)
        .await
        .map_err(|_| OFFLINE)?;
    let run = root(&state).join("runs").join(&spec.run_id);
    tokio::fs::create_dir_all(run.parent().ok_or(INVALID)?)
        .await
        .map_err(|_| OFFLINE)?;
    tokio::fs::create_dir(&run)
        .await
        .map_err(|_| StatusCode::CONFLICT)?;
    tokio::fs::write(
        run.join("bundle.json"),
        serde_json::to_vec(&manifest).map_err(|_| INVALID)?,
    )
    .await
    .map_err(|_| OFFLINE)?;
    Ok(Json(
        json!({"manifest":manifest,"notebook":ipynb,"train_jsonl":String::from_utf8(lines).map_err(|_| INVALID)?}),
    ))
}

async fn verify(
    State(state): State<CliState>,
    Json(artifact): Json<ImportedArtifactManifest>,
) -> Reply {
    if !slug(&artifact.run_id) {
        return Err(INVALID);
    }
    let base = root(&state).join("runs");
    let run = Path::new(&artifact.run_id);
    let bundle: ColabBundleManifest =
        serde_json::from_slice(&read_staged(&base, &run.join("bundle.json"), 65536).await?)
            .map_err(|_| INVALID)?;
    let ext = match bundle.job.target {
        xavier_training_studio::TrainingTarget::SlmLoraGguf => "gguf",
        xavier_training_studio::TrainingTarget::CustomEmbeddingOnnx => "onnx",
    };
    if !slug(&bundle.job.expert_name)
        || artifact.filename != format!("{}.{ext}", bundle.job.expert_name)
    {
        return Err(INVALID);
    }
    let dir = tokio::fs::canonicalize(base.join(run))
        .await
        .map_err(|_| OFFLINE)?;
    let file = tokio::fs::canonicalize(dir.join(&artifact.filename))
        .await
        .map_err(|_| INVALID)?;
    if file.parent() != Some(dir.as_path()) || artifact.byte_size > 16 * 1024 * 1024 * 1024 {
        return Err(INVALID);
    }
    tokio::task::spawn_blocking(move || {
        let input = std::fs::File::open(file).map_err(|_| OFFLINE)?;
        if !input.metadata().map_err(|_| OFFLINE)?.is_file() {
            return Err(INVALID);
        }
        verify_reader(&artifact, &bundle.job.run_id, bundle.job.target, input).map_err(|_| INVALID)
    })
    .await
    .map_err(|_| OFFLINE)??;
    Ok(Json(
        json!({"integrity_verified":true,"benchmark":null,"promotion_allowed":false}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn studio_rejects_unsafe_components() {
        for value in ["", ".", "..", "a/b", "a\\b", "C:", "a?"] {
            assert!(!slug(value));
        }
        assert!(slug("train-01"));
    }

    /// Minimal `CliState` for router tests, copied from the
    /// `handlers::recovery` test helper (same field-for-field construction).
    async fn studio_test_state() -> CliState {
        use parking_lot::Mutex;
        use std::collections::HashMap;
        use std::sync::Arc;
        use tokio::sync::RwLock as AsyncRwLock;

        use crate::cli::state::CodeGraphState;
        use crate::codebase::conversations_db::ConversationsDb;
        use crate::coordination::{KeyLendingEngine, SimpleAgentRegistry, XavierEventBus};
        use crate::embedding::NoopEmbedder;
        use crate::memory::agent_indexer::AgentIndexer;
        use crate::memory::file_indexer::{FileIndexer, FileIndexerConfig};
        use crate::memory::openclaw_indexer::OpenClawAgentIndexer;
        use crate::memory::qmd_memory::QmdMemory;
        use crate::memory::sqlite_vec_store::{
            VecSqliteMemoryStore, VecSqliteStoreConfig, DEFAULT_EMBEDDING_DIMENSIONS,
        };
        use crate::security::sessions::SessionManager;
        use crate::tasks::store::{InMemoryTaskStore, TaskService};
        use xavier::agents::provider::router::{ProviderKind, ProviderRouter};
        use xavier::agents::rate_limit::RateLimitManager;
        use xavier::app::proxy_use_case::ProxyUseCase;
        use xavier::app::qmd_memory_adapter::QmdMemoryAdapter;
        use xavier::app::security_service::SecurityService;
        use xavier::observability::UsageCounters;
        use xavier::secrets::audit::QmdAuditLogger;

        let docs = Arc::new(AsyncRwLock::new(Vec::new()));
        let qmd_memory = Arc::new(QmdMemory::new_with_workspace(docs, "test-ws"));
        let memory_port = Arc::new(QmdMemoryAdapter::new(Arc::clone(&qmd_memory)));
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let db_path = temp_dir.path().join("vec_store.db");
        let config = VecSqliteStoreConfig {
            path: db_path,
            embedding_dimensions: DEFAULT_EMBEDDING_DIMENSIONS,
        };
        let store = Arc::new(VecSqliteMemoryStore::new(config).await.expect("store"));
        // The sqlite handle stays open for the state's lifetime; forgetting
        // the TempDir guard avoids delete-while-open failures (Windows).
        std::mem::forget(temp_dir);

        let cg_db = Arc::new(::code_graph::db::CodeGraphDB::in_memory().expect("cg_db"));
        let cg_state = Arc::new(tokio::sync::RwLock::new(CodeGraphState {
            db: cg_db.clone(),
            indexer: Arc::new(::code_graph::indexer::Indexer::new(cg_db.clone())),
            query: Arc::new(::code_graph::query::QueryEngine::new(cg_db)),
        }));
        CliState {
            xavier_token: xavier_auth_guard::CachedXavierToken::from_startup_value(None),
            memory: memory_port,
            qmd_memory,
            store: store.clone(),
            workspace_id: "test-ws".to_string(),
            workspace_dir: PathBuf::from("."),
            state_dir: PathBuf::from("."),
            auth_db: None,
            code_graph: cg_state,
            security: Arc::new(SecurityService::new()),
            security_scan: Arc::new(SecurityService::new()),
            _time_store: None,
            agent_registry: SimpleAgentRegistry::new(None),
            panel_store: Arc::new(
                ConversationsDb::open_in_memory("test-project")
                    .await
                    .expect("panel_store"),
            ),
            secrets_engine: Arc::new(KeyLendingEngine::new(Box::new(QmdAuditLogger::new()), None)),
            event_bus: XavierEventBus::new(10),
            tasks: Arc::new(TaskService::new(Arc::new(InMemoryTaskStore::new()))),
            rate_manager: Arc::new(RateLimitManager::new()),
            prompt_cache: Arc::new(Mutex::new(HashMap::new())),
            http_client: reqwest::Client::new(),
            proxy_use_case: Arc::new(ProxyUseCase::new(
                Arc::new(RateLimitManager::new()),
                Arc::new(Mutex::new(HashMap::new())),
            )),
            usage_counters: Arc::new(UsageCounters::new()),
            session_manager: Arc::new(SessionManager::new(60)),
            provider_router: Arc::new(tokio::sync::RwLock::new(ProviderRouter::new(
                ProviderKind::OpenAI,
            ))),
            embedder: Arc::new(NoopEmbedder),
            agent_indexer: Arc::new(AgentIndexer::new(FileIndexer::new(
                FileIndexerConfig::default(),
                None,
            ))),
            auth_store: None,
            openclaw_indexer: Arc::new(OpenClawAgentIndexer::new(Arc::new(NoopEmbedder))),
            multi_db: xavier::storage::multi_db::MultiDbManager::new(),
            system_scan_cache: Arc::new(tokio::sync::RwLock::new(None)),
            #[cfg(feature = "maloca")]
            maloca: xavier::maloca::MalocaStore::open(
                &std::env::temp_dir().join("xavier-maloca-test-studio"),
            ),
        }
    }

    /// POST `/v1/studio/audit-p3` through the exact production wiring from
    /// `routes()` (which carries `route_layer(require_permission(can_edit_config))`),
    /// with `Claims` inserted as an extension the way the code-index route
    /// tests do it. Returns status + body text.
    async fn studio_audit_status(
        state: CliState,
        role: Option<xavier::security::auth::UserRole>,
    ) -> (StatusCode, String) {
        use axum::body::{to_bytes, Body};
        use axum::http::Request;
        use tower::ServiceExt;
        use xavier::security::auth::{Claims, Permission};

        // Production router as-is: the permission layer is part of `routes()`.
        let app = routes().with_state(state);

        let mut builder = Request::builder()
            .method("POST")
            .uri("/v1/studio/audit-p3")
            .header("content-type", "application/json");
        if let Some(role) = role {
            let claims = Claims::new(
                "tester".to_string(),
                "tester@example.com".to_string(),
                role,
                std::time::Duration::from_secs(60),
            );
            builder = builder.extension(claims);
        }
        let body = serde_json::json!({ "namespace": "app_xavier" }).to_string();
        let request = builder.body(Body::from(body)).unwrap();

        let response = app.oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Route-level denial proof for the Studio gate (this whole module only
    /// exists under `--features experimental-training`, see the `#[cfg]` on
    /// `mod training_studio` in `src/cli/server.rs`):
    /// run with `cargo test --features experimental-training studio_routes_deny`.
    #[tokio::test]
    async fn studio_routes_deny_roles_without_can_edit_config() {
        use xavier::security::auth::UserRole;

        let state = studio_test_state().await;

        // Authenticated but lacking can_edit_config (Admin-only): 403 from
        // the gate, before the handler reads any staged samples.
        for role in [UserRole::Readonly, UserRole::User] {
            let (status, body) = studio_audit_status(state.clone(), Some(role)).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{role:?} must be denied by the Studio route gate, got {status} {body}"
            );
            assert!(
                body.contains("Forbidden: Insufficient permissions"),
                "{role:?} must be stopped by require_permission, got {body}"
            );
        }

        // No claims at all: also 403 (fail closed).
        let (status, body) = studio_audit_status(state.clone(), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "got {status} {body}");
        assert!(body.contains("Forbidden: Missing authentication claims"));

        // Positive control: Admin has can_edit_config and passes the gate
        // (the handler then answers on its own — 404/503 for the missing
        // staged samples under ".", anything but the gate's 403).
        let (status, body) = studio_audit_status(state, Some(UserRole::Admin)).await;
        assert_ne!(
            status,
            StatusCode::FORBIDDEN,
            "Admin must pass the Studio route gate, got {status} {body}"
        );
    }
}
