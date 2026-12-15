use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

use crate::error::PortError;

/// Canonical identifiers for pluggable cryptographic suites (crypto-agility).
/// Designed to stay ahead of post-quantum standards via dual-layer hybrid encryption.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CipherSuiteId(pub String);

impl CipherSuiteId {
    /// Recommended default: X25519 + ML-KEM-1024 hybrid KEM, cascade XChaCha20-Poly1305 -> AES-256-GCM,
    /// signed with Ed25519 + ML-DSA-65.
    pub const HYBRID_PQ2_CASCADE_V2: &'static str =
        "swal-vpack-v2-x25519-mlkem1024-xchacha20-aes256gcm-ed25519-mldsa65";

    /// Lighter hybrid profile for constrained mobile/WASM targets (ML-KEM-768 + cascade AEAD).
    pub const HYBRID_PQ1_CASCADE_V2: &'static str =
        "swal-vpack-v2-x25519-mlkem768-xchacha20-aes256gcm-ed25519-mldsa65";

    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Strength classification enforced by `CipherRegistry` to block downgrade attacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CryptoStrengthTier {
    /// Classical only (rejected for new vector packs unless explicitly opted in for legacy reads).
    Classical = 1,
    /// Hybrid classical + NIST Level 3 PQ (ML-KEM-768 + ML-DSA-65).
    HybridPqLevel3 = 2,
    /// Hybrid classical + NIST Level 5 PQ + dual symmetric cascade (ML-KEM-1024 + XChaCha20 + AES-256-GCM).
    HybridPqLevel5Cascade = 3,
}

/// Distinct nominal type for KEM encapsulation keys (X25519 + ML-KEM).
/// Intentionally incompatible with [`crate::chain::Ed25519AccountId`] at compile time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HybridKemPublicKey {
    pub x25519_pubkey_hex: String,
    pub ml_kem_pubkey_b64: String,
    pub kem_level: String,
}

/// Authenticated header attached as AAD to every `SealedVectorPack v2`.
/// Never uses `deny_unknown_fields` (ADR-019 forward compatibility).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedVectorPackHeader {
    pub format_version: u16,
    pub suite_id: CipherSuiteId,
    pub namespace: String,
    pub pack_epoch: u64,
    pub record_count: u32,
    pub embedding_dim: u16,
    pub embedding_model_id: String,
    pub content_hash_hex: String,
    pub sender_ed25519_hex: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedVectorPack {
    pub header: SealedVectorPackHeader,
    pub encapsulated_key_bytes: Vec<u8>,
    pub outer_nonce: Vec<u8>,
    pub ciphertext: Vec<u8>,
    pub ed25519_signature: Vec<u8>,
    pub ml_dsa_65_signature: Vec<u8>,
}

/// Outbound port implemented by cryptographic adapters (`crates/xavier-crypto`).
pub trait EnvelopeCipherPort: Send + Sync {
    fn suite_id(&self) -> CipherSuiteId;
    fn strength_tier(&self) -> CryptoStrengthTier;

    fn seal_pack(
        &self,
        header: &SealedVectorPackHeader,
        plaintext_cbor_zstd: &[u8],
        recipient_kem_key: &HybridKemPublicKey,
    ) -> Result<SealedVectorPack, PortError>;

    fn open_pack(&self, pack: &SealedVectorPack) -> Result<Vec<u8>, PortError>;
}

/// Dynamic plug-and-play cryptographic registry supporting hot connect/disconnect of suites
/// while strictly enforcing minimum strength (no-downgrade).
pub struct CipherRegistry {
    min_strength: CryptoStrengthTier,
    suites: RwLock<BTreeMap<CipherSuiteId, Arc<dyn EnvelopeCipherPort>>>,
}

impl CipherRegistry {
    pub fn new(min_strength: CryptoStrengthTier) -> Self {
        Self {
            min_strength,
            suites: RwLock::new(BTreeMap::new()),
        }
    }

    pub fn register(&self, cipher: Arc<dyn EnvelopeCipherPort>) -> Result<(), PortError> {
        if cipher.strength_tier() < self.min_strength {
            return Err(PortError::DowngradeRejected {
                required: format!("{:?}", self.min_strength),
                offered: format!(
                    "{:?} ({})",
                    cipher.strength_tier(),
                    cipher.suite_id().as_str()
                ),
            });
        }
        let mut guard = self.suites.write().expect("cipher registry poisoned");
        guard.insert(cipher.suite_id(), cipher);
        Ok(())
    }

    /// Disconnects a cipher suite at runtime (e.g. emergency revocation of a broken algorithm).
    pub fn unregister(&self, suite_id: &CipherSuiteId) -> bool {
        let mut guard = self.suites.write().expect("cipher registry poisoned");
        guard.remove(suite_id).is_some()
    }

    pub fn resolve(
        &self,
        suite_id: &CipherSuiteId,
    ) -> Result<Arc<dyn EnvelopeCipherPort>, PortError> {
        let guard = self.suites.read().expect("cipher registry poisoned");
        guard
            .get(suite_id)
            .cloned()
            .ok_or_else(|| PortError::UnsupportedCipherSuite {
                suite_id: suite_id.0.clone(),
            })
    }

    pub fn enabled_suites(&self) -> Vec<CipherSuiteId> {
        let guard = self.suites.read().expect("cipher registry poisoned");
        guard.keys().cloned().collect()
    }
}
