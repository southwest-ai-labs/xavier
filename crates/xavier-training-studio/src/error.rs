use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StudioError {
    #[error("privacy level P3 gate blocked export: {detail}")]
    PrivacyGateBlocked { detail: String },

    #[error("invalid training specification: {detail}")]
    InvalidSpec { detail: String },

    #[error("ToS compliance violation: {detail}")]
    TosViolation { detail: String },

    #[error("artifact verification failed (fail-closed): {detail}")]
    ArtifactVerificationFailed { detail: String },
}
