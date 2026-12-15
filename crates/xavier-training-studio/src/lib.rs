#![forbid(unsafe_code)]

//! `xavier-training-studio` — Privacy Level P3 audit gate, ToS-compliant Google Colab
//! bundle manifests, SHA-256 GGUF/ONNX verifier, and before/after benchmark delta engine.

pub mod benchmark_delta;
pub mod error;
pub mod manifest;
pub mod privacy_p3;

pub use benchmark_delta::{
    compare_before_after, BenchmarkDeltaReport, BenchmarkSnapshot, PromotionDecision,
};
pub use error::StudioError;
pub use manifest::{
    sha256_hex, verify_imported_artifact, ColabBundleManifest, GpuTierProfile,
    ImportedArtifactManifest, TrainingJobSpec, TrainingTarget, REQUIRED_OAUTH_SCOPE,
};
pub use privacy_p3::{
    audit_and_sanitize_p3, redact_pii_and_paths, P3AuditReport, P3SanitizationResult,
    RawTrainingSample, SanitizedTrainingSample,
};
