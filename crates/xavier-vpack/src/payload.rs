use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use xavier_ports::PortError;

/// Single vector + curated context record packed inside a SealedVectorPack v2.
/// Preserves ADR-019 forward compatibility (no `deny_unknown_fields`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VectorPackRecord {
    pub id: String,
    pub path: String,
    pub kind: String,
    pub sync_scope: String,
    pub content_snippet: String,
    pub embedding: Vec<f32>,
    pub updated_at_ms: u64,
}

/// Partitioned batch of embeddings + metadata sealed as one atomic pack.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VectorPackPayload {
    pub format_version: u16,
    pub namespace: String,
    pub pack_epoch: u64,
    pub embedding_model_id: String,
    pub embedding_dim: u16,
    pub records: Vec<VectorPackRecord>,
}

impl VectorPackPayload {
    /// Validates structural and privacy invariants before sealing:
    /// - Rejects `sync_scope == "secret"` (secrets NEVER leave Clavis into vector packs).
    /// - Ensures every embedding matches declared `embedding_dim` and contains no NaN/Inf.
    pub fn validate(&self) -> Result<(), PortError> {
        if self.namespace.trim().is_empty() {
            return Err(PortError::InvalidInput {
                detail: "vector pack namespace cannot be empty".to_string(),
            });
        }
        if self.embedding_dim == 0 {
            return Err(PortError::InvalidInput {
                detail: "embedding_dim must be > 0".to_string(),
            });
        }
        for rec in &self.records {
            if rec.sync_scope.eq_ignore_ascii_case("secret") {
                return Err(PortError::PrivacyPolicyViolation {
                    mode: "vpack_egress_guard".to_string(),
                    detail: format!(
                        "record '{}' has sync_scope='secret' and is forbidden in vector packs",
                        rec.id
                    ),
                });
            }
            if rec.embedding.len() != usize::from(self.embedding_dim) {
                return Err(PortError::InvalidInput {
                    detail: format!(
                        "record '{}' embedding dim {} != declared {}",
                        rec.id,
                        rec.embedding.len(),
                        self.embedding_dim
                    ),
                });
            }
            if rec.embedding.iter().any(|v| !v.is_finite()) {
                return Err(PortError::InvalidInput {
                    detail: format!("record '{}' contains non-finite float in embedding", rec.id),
                });
            }
        }
        Ok(())
    }

    /// Serializes deterministically and computes the domain-separated SHA-256 content hash.
    pub fn encode_and_hash(&self) -> Result<(Vec<u8>, String), PortError> {
        self.validate()?;
        let bytes = serde_json::to_vec(self).map_err(|e| PortError::InvalidInput {
            detail: format!("failed to serialize VectorPackPayload: {e}"),
        })?;
        let hash = compute_pack_content_hash(&bytes);
        Ok((bytes, hash))
    }

    pub fn decode_and_verify(bytes: &[u8], expected_hash_hex: &str) -> Result<Self, PortError> {
        let actual_hash = compute_pack_content_hash(bytes);
        if actual_hash != expected_hash_hex {
            return Err(PortError::CryptoVerificationFailed {
                detail: "decrypted vector pack content_hash mismatch".to_string(),
            });
        }
        let payload: Self =
            serde_json::from_slice(bytes).map_err(|e| PortError::CryptoVerificationFailed {
                detail: format!("invalid VectorPackPayload JSON after decryption: {e}"),
            })?;
        payload.validate()?;
        Ok(payload)
    }
}

/// Domain-separated SHA-256 over raw encoded payload bytes.
pub fn compute_pack_content_hash(encoded_bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"SWAL_VPACK_V2_CONTENT:");
    hasher.update(encoded_bytes);
    hex::encode(hasher.finalize())
}
