use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::StudioError;
use crate::privacy_p3::P3AuditReport;

/// Minimal OAuth scope allowed for Xavier Training Studio: access ONLY files created by Xavier.
pub const REQUIRED_OAUTH_SCOPE: &str = "https://www.googleapis.com/auth/drive.file";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrainingTarget {
    /// LoRA / QLoRA micro-expert exported as `.gguf` (F16).
    SlmLoraGguf,
    /// Contrastive / Matryoshka custom embedder exported as `.onnx` (768d, ADR-042 compatible).
    CustomEmbeddingOnnx,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuTierProfile {
    /// Notebook auto-detects T4 / L4 / A100 allocated by user's Google AI Pro or Ultra plan.
    AutoDetect,
    T4,
    L4,
    A100,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrainingJobSpec {
    pub run_id: String,
    pub namespace: String,
    pub target: TrainingTarget,
    pub base_model: String,
    pub expert_name: String,
    pub gpu_profile: GpuTierProfile,
    pub epochs: u8,
    pub learning_rate: f64,
    pub lora_rank: u16,
    /// Required for `CustomEmbeddingOnnx` (defaults to 768 to match Xavier `memory_embeddings_768`).
    pub embedding_dim: Option<u16>,
    /// Explicit ToS attestation: user interactively clicks Run in their own Google Colab tab.
    pub interactive_user_initiated: bool,
    pub oauth_scope: String,
}

impl TrainingJobSpec {
    pub fn validate(&self) -> Result<(), StudioError> {
        if self.run_id.trim().is_empty()
            || self.run_id.contains("..")
            || self.run_id.contains('/')
            || self.run_id.contains('\\')
        {
            return Err(StudioError::InvalidSpec {
                detail: "invalid run_id (must be non-empty safe slug)".to_string(),
            });
        }
        if self.base_model.trim().is_empty() || self.expert_name.trim().is_empty() {
            return Err(StudioError::InvalidSpec {
                detail: "base_model and expert_name are required".to_string(),
            });
        }
        if self.epochs == 0 || self.epochs > 20 {
            return Err(StudioError::InvalidSpec {
                detail: "epochs must be in 1..=20".to_string(),
            });
        }
        if !self.interactive_user_initiated {
            return Err(StudioError::TosViolation {
                detail: "Google Colab runs MUST be interactively initiated by the account owner"
                    .to_string(),
            });
        }
        if self.oauth_scope != REQUIRED_OAUTH_SCOPE {
            return Err(StudioError::TosViolation {
                detail: format!(
                    "OAuth scope must be minimal '{REQUIRED_OAUTH_SCOPE}', got '{}'",
                    self.oauth_scope
                ),
            });
        }
        if self.target == TrainingTarget::CustomEmbeddingOnnx {
            let dim = self.embedding_dim.unwrap_or(0);
            if dim != 768 {
                return Err(StudioError::InvalidSpec {
                    detail: format!("CustomEmbeddingOnnx requires embedding_dim 768, got {dim}"),
                });
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColabBundleManifest {
    pub schema_version: String,
    pub job: TrainingJobSpec,
    pub p3_audit: P3AuditReport,
    pub train_jsonl_sha256: String,
    pub drive_folder_path: String,
}

impl ColabBundleManifest {
    pub fn build(
        job: TrainingJobSpec,
        p3_audit: P3AuditReport,
        train_jsonl_bytes: &[u8],
    ) -> Result<Self, StudioError> {
        job.validate()?;
        if p3_audit.privacy_level != "P3"
            || !p3_audit.passed
            || p3_audit.secrets_remaining > 0
            || p3_audit.included_records == 0
        {
            return Err(StudioError::PrivacyGateBlocked {
                detail: "cannot build Colab bundle manifest without passing P3 audit".to_string(),
            });
        }
        let hash = sha256_hex(train_jsonl_bytes);
        let drive_folder_path = format!("Xavier-Studio/{}", job.run_id);
        Ok(Self {
            schema_version: "xavier-studio-bundle/1".to_string(),
            job,
            p3_audit,
            train_jsonl_sha256: hash,
            drive_folder_path,
        })
    }
}

/// Metadata emitted by the Colab notebook alongside the exported `.gguf` or `.onnx` file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportedArtifactManifest {
    pub run_id: String,
    pub target: TrainingTarget,
    pub filename: String,
    pub sha256_hex: String,
    pub byte_size: u64,
    pub embedding_dim: Option<u16>,
    pub gpu_detected: String,
    pub final_train_loss: f64,
}

/// Fail-closed integrity & compatibility verifier before Xavier activates an imported artifact.
pub fn verify_imported_artifact(
    manifest: &ImportedArtifactManifest,
    expected_run_id: &str,
    expected_target: TrainingTarget,
    artifact_bytes: &[u8],
) -> Result<(), StudioError> {
    verify_reader(manifest, expected_run_id, expected_target, artifact_bytes)
}

/// Stream large GGUF files without allocating the entire artifact in memory.
pub fn verify_reader(
    manifest: &ImportedArtifactManifest,
    expected_run_id: &str,
    expected_target: TrainingTarget,
    mut reader: impl std::io::Read,
) -> Result<(), StudioError> {
    if manifest.run_id != expected_run_id {
        return Err(StudioError::ArtifactVerificationFailed {
            detail: "artifact run_id mismatch".to_string(),
        });
    }
    if manifest.target != expected_target {
        return Err(StudioError::ArtifactVerificationFailed {
            detail: "artifact target type mismatch".to_string(),
        });
    }
    if manifest.filename.contains("..")
        || manifest.filename.contains('/')
        || manifest.filename.contains('\\')
    {
        return Err(StudioError::ArtifactVerificationFailed {
            detail: "unsafe artifact filename".to_string(),
        });
    }
    match expected_target {
        TrainingTarget::SlmLoraGguf if !manifest.filename.ends_with(".gguf") => {
            return Err(StudioError::ArtifactVerificationFailed {
                detail: "SlmLoraGguf artifact must end with .gguf".to_string(),
            });
        }
        TrainingTarget::CustomEmbeddingOnnx => {
            if !manifest.filename.ends_with(".onnx") {
                return Err(StudioError::ArtifactVerificationFailed {
                    detail: "CustomEmbeddingOnnx artifact must end with .onnx".to_string(),
                });
            }
            if manifest.embedding_dim != Some(768) {
                return Err(StudioError::ArtifactVerificationFailed {
                    detail: "ADR-042 production table memory_embeddings_768 requires 768d ONNX"
                        .to_string(),
                });
            }
        }
        _ => {}
    }
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 65536];
    let mut total = 0u64;
    loop {
        let n = reader
            .read(&mut buffer)
            .map_err(|_| StudioError::ArtifactVerificationFailed {
                detail: "cannot read artifact".into(),
            })?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > manifest.byte_size {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    if total == 0 || total != manifest.byte_size {
        return Err(StudioError::ArtifactVerificationFailed {
            detail: "artifact size mismatch".into(),
        });
    }
    let actual_sha = hex::encode(hasher.finalize());
    if actual_sha != manifest.sha256_hex.to_ascii_lowercase() {
        return Err(StudioError::ArtifactVerificationFailed {
            detail: "artifact SHA-256 integrity mismatch (possible corruption or tampering)"
                .to_string(),
        });
    }
    Ok(())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}
