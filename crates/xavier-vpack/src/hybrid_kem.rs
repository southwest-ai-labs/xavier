use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use hkdf::Hkdf;
use rand_core::OsRng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use x25519_dalek::{EphemeralSecret, PublicKey as X25519PublicKey, StaticSecret};
use xavier_ports::{
    CipherSuiteId, CryptoStrengthTier, EnvelopeCipherPort, HybridKemPublicKey, PortError,
    SealedVectorPack, SealedVectorPackHeader,
};
use zeroize::Zeroizing;

use crate::cascade::{canonical_header_aad, cascade_decrypt, cascade_encrypt};

/// Pluggable Post-Quantum KEM provider trait (FIPS 203 ML-KEM-768 / ML-KEM-1024 / HQC).
/// Keeps `xavier-vpack` crypto-agile and 100% buildable offline without forcing a single PQ crate.
pub trait PqKemProvider: Send + Sync {
    fn kem_level(&self) -> &str;
    fn encapsulate(
        &self,
        recipient_pq_pk: &[u8],
    ) -> Result<(Vec<u8>, Zeroizing<[u8; 32]>), PortError>;
    fn decapsulate(&self, pq_ciphertext: &[u8]) -> Result<Zeroizing<[u8; 32]>, PortError>;
}

/// Pluggable Post-Quantum signature provider trait (FIPS 204 ML-DSA-65 / SLH-DSA).
pub trait PqSignatureProvider: Send + Sync {
    fn algorithm_name(&self) -> &str;
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, PortError>;
    fn verify(
        &self,
        sender_pq_pk: &[u8],
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), PortError>;
}

/// Serialized hybrid KEM encapsulation payload stored in `SealedVectorPack.encapsulated_key_bytes`.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct HybridEncapsulationWire {
    ephemeral_x25519_pk: [u8; 32],
    pq_kem_ciphertext: Vec<u8>,
    kem_level: String,
}

/// X-Wing-style hybrid secret combiner:
///   IKM = ss_x25519 || ss_pq || ct_pq || pk_x25519_eph || pk_x25519_rec
/// Guarantees security as long as AT LEAST ONE of X25519 or ML-KEM remains unbroken.
pub fn combine_hybrid_secrets(
    x25519_ss: &[u8; 32],
    pq_ss: &[u8; 32],
    pq_ct: &[u8],
    ephemeral_x25519_pk: &[u8; 32],
    recipient_x25519_pk: &[u8; 32],
) -> Result<Zeroizing<[u8; 32]>, PortError> {
    let mut ikm = Zeroizing::new(Vec::with_capacity(64 + pq_ct.len() + 64));
    ikm.extend_from_slice(x25519_ss);
    ikm.extend_from_slice(pq_ss);
    ikm.extend_from_slice(pq_ct);
    ikm.extend_from_slice(ephemeral_x25519_pk);
    ikm.extend_from_slice(recipient_x25519_pk);

    let hk = Hkdf::<Sha256>::new(Some(b"SWAL-XWING-COMBINER-V2"), &ikm);
    let mut out = Zeroizing::new([0u8; 32]);
    hk.expand(b"swal-vpack-v2/hybrid-master-key", out.as_mut())
        .map_err(|_| PortError::CryptoVerificationFailed {
            detail: "hybrid secret combiner HKDF failed".to_string(),
        })?;
    Ok(out)
}

/// Computes the canonical signing transcript bound to header, KEM ciphertext, nonce, and outer ciphertext.
fn signing_transcript(
    aad: &[u8],
    encapsulated_key_bytes: &[u8],
    outer_nonce: &[u8],
    ciphertext: &[u8],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"SWAL_VPACK_V2_SIG:");
    hasher.update((aad.len() as u64).to_be_bytes());
    hasher.update(aad);
    hasher.update((encapsulated_key_bytes.len() as u64).to_be_bytes());
    hasher.update(encapsulated_key_bytes);
    hasher.update((outer_nonce.len() as u64).to_be_bytes());
    hasher.update(outer_nonce);
    hasher.update((ciphertext.len() as u64).to_be_bytes());
    hasher.update(ciphertext);
    hasher.finalize().into()
}

/// Hexagonal adapter implementing `EnvelopeCipherPort` with:
/// - Hybrid KEM (`X25519` + pluggable `PqKemProvider`)
/// - Dual AEAD cascade (`XChaCha20-Poly1305` -> `AES-256-GCM`)
/// - Dual signatures (`Ed25519` + pluggable `PqSignatureProvider`)
pub struct HybridPqCascadeCipher {
    suite_id: CipherSuiteId,
    tier: CryptoStrengthTier,
    local_x25519_secret: StaticSecret,
    local_ed25519_signing: SigningKey,
    expected_sender_pq_pk: Vec<u8>,
    pq_kem: Arc<dyn PqKemProvider>,
    pq_sig: Arc<dyn PqSignatureProvider>,
}

impl HybridPqCascadeCipher {
    pub fn new(
        suite_id: CipherSuiteId,
        tier: CryptoStrengthTier,
        local_x25519_secret: StaticSecret,
        local_ed25519_signing: SigningKey,
        expected_sender_pq_pk: Vec<u8>,
        pq_kem: Arc<dyn PqKemProvider>,
        pq_sig: Arc<dyn PqSignatureProvider>,
    ) -> Self {
        Self {
            suite_id,
            tier,
            local_x25519_secret,
            local_ed25519_signing,
            expected_sender_pq_pk,
            pq_kem,
            pq_sig,
        }
    }

    pub fn local_x25519_pubkey_hex(&self) -> String {
        hex::encode(X25519PublicKey::from(&self.local_x25519_secret).as_bytes())
    }

    pub fn local_ed25519_pubkey_hex(&self) -> String {
        hex::encode(self.local_ed25519_signing.verifying_key().as_bytes())
    }
}

impl EnvelopeCipherPort for HybridPqCascadeCipher {
    fn suite_id(&self) -> CipherSuiteId {
        self.suite_id.clone()
    }

    fn strength_tier(&self) -> CryptoStrengthTier {
        self.tier
    }

    fn seal_pack(
        &self,
        header: &SealedVectorPackHeader,
        plaintext_cbor_zstd: &[u8],
        recipient_kem_key: &HybridKemPublicKey,
    ) -> Result<SealedVectorPack, PortError> {
        if header.suite_id != self.suite_id {
            return Err(PortError::DowngradeRejected {
                required: self.suite_id.0.clone(),
                offered: header.suite_id.0.clone(),
            });
        }
        if recipient_kem_key.kem_level != self.pq_kem.kem_level() {
            return Err(PortError::DowngradeRejected {
                required: self.pq_kem.kem_level().to_string(),
                offered: recipient_kem_key.kem_level.clone(),
            });
        }

        let rec_x_bytes = hex::decode(&recipient_kem_key.x25519_pubkey_hex).map_err(|e| {
            PortError::InvalidInput {
                detail: format!("invalid recipient x25519 hex: {e}"),
            }
        })?;
        let rec_x_arr: [u8; 32] = rec_x_bytes
            .try_into()
            .map_err(|_| PortError::InvalidInput {
                detail: "recipient x25519 key must be 32 bytes".to_string(),
            })?;
        let rec_x_pk = X25519PublicKey::from(rec_x_arr);

        let rec_pq_pk = BASE64
            .decode(&recipient_kem_key.ml_kem_pubkey_b64)
            .map_err(|e| PortError::InvalidInput {
                detail: format!("invalid recipient ML-KEM base64: {e}"),
            })?;

        // 1. Classical X25519 ECDH
        let eph_secret = EphemeralSecret::random_from_rng(OsRng);
        let eph_pk = X25519PublicKey::from(&eph_secret);
        let x25519_ss = Zeroizing::new(*eph_secret.diffie_hellman(&rec_x_pk).as_bytes());

        // 2. Post-Quantum KEM encapsulation
        let (pq_ct, pq_ss) = self.pq_kem.encapsulate(&rec_pq_pk)?;

        // 3. Hybrid X-Wing-style combiner
        let master_secret = combine_hybrid_secrets(
            &x25519_ss,
            &pq_ss,
            &pq_ct,
            eph_pk.as_bytes(),
            rec_x_pk.as_bytes(),
        )?;

        let encap_wire = HybridEncapsulationWire {
            ephemeral_x25519_pk: *eph_pk.as_bytes(),
            pq_kem_ciphertext: pq_ct,
            kem_level: self.pq_kem.kem_level().to_string(),
        };
        let encapsulated_key_bytes =
            serde_json::to_vec(&encap_wire).map_err(|e| PortError::InvalidInput {
                detail: format!("failed to serialize KEM wire: {e}"),
            })?;

        // 4. Dual AEAD cascade (XChaCha20-Poly1305 -> AES-256-GCM)
        let aad = canonical_header_aad(header)?;
        let (outer_nonce, ciphertext) = cascade_encrypt(&master_secret, &aad, plaintext_cbor_zstd)?;

        // 5. Dual signatures (Ed25519 + ML-DSA-65)
        let transcript =
            signing_transcript(&aad, &encapsulated_key_bytes, &outer_nonce, &ciphertext);
        let ed_sig = self
            .local_ed25519_signing
            .sign(&transcript)
            .to_bytes()
            .to_vec();
        let pq_sig = self.pq_sig.sign(&transcript)?;

        Ok(SealedVectorPack {
            header: header.clone(),
            encapsulated_key_bytes,
            outer_nonce,
            ciphertext,
            ed25519_signature: ed_sig,
            ml_dsa_65_signature: pq_sig,
        })
    }

    fn open_pack(&self, pack: &SealedVectorPack) -> Result<Vec<u8>, PortError> {
        if pack.header.suite_id != self.suite_id {
            return Err(PortError::DowngradeRejected {
                required: self.suite_id.0.clone(),
                offered: pack.header.suite_id.0.clone(),
            });
        }

        let aad = canonical_header_aad(&pack.header)?;
        let transcript = signing_transcript(
            &aad,
            &pack.encapsulated_key_bytes,
            &pack.outer_nonce,
            &pack.ciphertext,
        );

        // 1. Verify classical Ed25519 signature FIRST (fail-closed before decryption)
        let sender_ed_bytes = hex::decode(&pack.header.sender_ed25519_hex).map_err(|_| {
            PortError::CryptoVerificationFailed {
                detail: "invalid sender_ed25519_hex".to_string(),
            }
        })?;
        let sender_ed_arr: [u8; 32] =
            sender_ed_bytes
                .try_into()
                .map_err(|_| PortError::CryptoVerificationFailed {
                    detail: "sender Ed25519 pubkey must be 32 bytes".to_string(),
                })?;
        let verifying_key = VerifyingKey::from_bytes(&sender_ed_arr).map_err(|_| {
            PortError::CryptoVerificationFailed {
                detail: "invalid Ed25519 verifying key".to_string(),
            }
        })?;
        let sig_arr: [u8; 64] = pack.ed25519_signature.clone().try_into().map_err(|_| {
            PortError::CryptoVerificationFailed {
                detail: "Ed25519 signature must be 64 bytes".to_string(),
            }
        })?;
        verifying_key
            .verify(&transcript, &Signature::from_bytes(&sig_arr))
            .map_err(|_| PortError::CryptoVerificationFailed {
                detail: "Ed25519 signature verification failed".to_string(),
            })?;

        // 2. Verify Post-Quantum ML-DSA-65 signature (BOTH signatures mandatory)
        self.pq_sig.verify(
            &self.expected_sender_pq_pk,
            &transcript,
            &pack.ml_dsa_65_signature,
        )?;

        // 3. Hybrid KEM decapsulation
        let encap_wire: HybridEncapsulationWire =
            serde_json::from_slice(&pack.encapsulated_key_bytes).map_err(|_| {
                PortError::CryptoVerificationFailed {
                    detail: "malformed hybrid KEM wire bytes".to_string(),
                }
            })?;
        if encap_wire.kem_level != self.pq_kem.kem_level() {
            return Err(PortError::DowngradeRejected {
                required: self.pq_kem.kem_level().to_string(),
                offered: encap_wire.kem_level,
            });
        }

        let eph_pk = X25519PublicKey::from(encap_wire.ephemeral_x25519_pk);
        let local_pk = X25519PublicKey::from(&self.local_x25519_secret);
        let x25519_ss =
            Zeroizing::new(*self.local_x25519_secret.diffie_hellman(&eph_pk).as_bytes());
        let pq_ss = self.pq_kem.decapsulate(&encap_wire.pq_kem_ciphertext)?;

        let master_secret = combine_hybrid_secrets(
            &x25519_ss,
            &pq_ss,
            &encap_wire.pq_kem_ciphertext,
            eph_pk.as_bytes(),
            local_pk.as_bytes(),
        )?;

        // 4. Dual AEAD cascade decryption
        cascade_decrypt(&master_secret, &aad, &pack.outer_nonce, &pack.ciphertext)
    }
}
