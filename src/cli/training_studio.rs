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

pub(super) fn routes() -> Router<CliState> {
    Router::new()
        .route("/v1/studio/audit-p3", post(audit))
        .route("/v1/studio/prepare-bundle", post(prepare))
        .route("/v1/studio/import-verify", post(verify))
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
}
