use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce as AesNonce};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use rand_core::{OsRng, RngCore};
use sha2::Sha256;
use xavier_ports::{PortError, SealedVectorPackHeader};
use zeroize::Zeroizing;

const INNER_NONCE_LEN: usize = 24;
const OUTER_NONCE_LEN: usize = 12;

/// Derives two cryptographically independent 256-bit keys (K1 for XChaCha20-Poly1305,
/// K2 for AES-256-GCM) from the hybrid KEM master secret using HKDF-SHA256 domain separation.
pub fn derive_cascade_keys(
    hybrid_shared_secret: &[u8; 32],
    aad: &[u8],
) -> Result<(Zeroizing<[u8; 32]>, Zeroizing<[u8; 32]>), PortError> {
    let hk = Hkdf::<Sha256>::new(Some(aad), hybrid_shared_secret);

    let mut k1 = Zeroizing::new([0u8; 32]);
    hk.expand(b"swal-vpack-v2/inner-xchacha20poly1305", k1.as_mut())
        .map_err(|_| PortError::CryptoVerificationFailed {
            detail: "HKDF expansion failed for inner key".to_string(),
        })?;

    let mut k2 = Zeroizing::new([0u8; 32]);
    hk.expand(b"swal-vpack-v2/outer-aes256gcm", k2.as_mut())
        .map_err(|_| PortError::CryptoVerificationFailed {
            detail: "HKDF expansion failed for outer key".to_string(),
        })?;

    Ok((k1, k2))
}

/// Canonical AAD serialization binding suite_id, namespace, epoch, model, content_hash, and sender.
pub fn canonical_header_aad(header: &SealedVectorPackHeader) -> Result<Vec<u8>, PortError> {
    let canonical = format!(
        "SWAL_VPACK_AAD_V2|{}|{}|{}|{}|{}|{}|{}|{}|{}",
        header.format_version,
        header.suite_id.as_str(),
        header.namespace,
        header.pack_epoch,
        header.record_count,
        header.embedding_dim,
        header.embedding_model_id,
        header.content_hash_hex,
        header.sender_ed25519_hex,
    );
    Ok(canonical.into_bytes())
}

/// Encrypts plaintext using dual-layer AEAD cascade:
///   inner_ct = XChaCha20-Poly1305(K1, inner_nonce_24, plaintext, aad || "inner")
///   outer_ct = AES-256-GCM(K2, outer_nonce_12, inner_nonce_24 || inner_ct, aad || "outer")
pub fn cascade_encrypt(
    hybrid_shared_secret: &[u8; 32],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<(Vec<u8>, Vec<u8>), PortError> {
    let (k1, k2) = derive_cascade_keys(hybrid_shared_secret, aad)?;

    let mut inner_nonce_bytes = [0u8; INNER_NONCE_LEN];
    OsRng.fill_bytes(&mut inner_nonce_bytes);
    let mut outer_nonce_bytes = [0u8; OUTER_NONCE_LEN];
    OsRng.fill_bytes(&mut outer_nonce_bytes);

    let mut inner_aad = Vec::with_capacity(aad.len() + 6);
    inner_aad.extend_from_slice(aad);
    inner_aad.extend_from_slice(b"|inner");

    let inner_cipher = XChaCha20Poly1305::new(k1.as_slice().into());
    let inner_ct = inner_cipher
        .encrypt(
            XNonce::from_slice(&inner_nonce_bytes),
            Payload {
                msg: plaintext,
                aad: &inner_aad,
            },
        )
        .map_err(|_| PortError::CryptoVerificationFailed {
            detail: "inner XChaCha20-Poly1305 encryption failed".to_string(),
        })?;

    let mut inner_bundle = Vec::with_capacity(INNER_NONCE_LEN + inner_ct.len());
    inner_bundle.extend_from_slice(&inner_nonce_bytes);
    inner_bundle.extend_from_slice(&inner_ct);

    let mut outer_aad = Vec::with_capacity(aad.len() + 6);
    outer_aad.extend_from_slice(aad);
    outer_aad.extend_from_slice(b"|outer");

    let outer_cipher = Aes256Gcm::new(k2.as_slice().into());
    let outer_ct = outer_cipher
        .encrypt(
            AesNonce::from_slice(&outer_nonce_bytes),
            Payload {
                msg: &inner_bundle,
                aad: &outer_aad,
            },
        )
        .map_err(|_| PortError::CryptoVerificationFailed {
            detail: "outer AES-256-GCM encryption failed".to_string(),
        })?;

    Ok((outer_nonce_bytes.to_vec(), outer_ct))
}

/// Decrypts and authenticates both layers in reverse order (AES-256-GCM -> XChaCha20-Poly1305).
pub fn cascade_decrypt(
    hybrid_shared_secret: &[u8; 32],
    aad: &[u8],
    outer_nonce: &[u8],
    outer_ciphertext: &[u8],
) -> Result<Vec<u8>, PortError> {
    if outer_nonce.len() != OUTER_NONCE_LEN {
        return Err(PortError::CryptoVerificationFailed {
            detail: format!("invalid outer nonce length: {}", outer_nonce.len()),
        });
    }

    let (k1, k2) = derive_cascade_keys(hybrid_shared_secret, aad)?;

    let mut outer_aad = Vec::with_capacity(aad.len() + 6);
    outer_aad.extend_from_slice(aad);
    outer_aad.extend_from_slice(b"|outer");

    let outer_cipher = Aes256Gcm::new(k2.as_slice().into());
    let inner_bundle = outer_cipher
        .decrypt(
            AesNonce::from_slice(outer_nonce),
            Payload {
                msg: outer_ciphertext,
                aad: &outer_aad,
            },
        )
        .map_err(|_| PortError::CryptoVerificationFailed {
            detail: "outer AES-256-GCM authentication failed".to_string(),
        })?;

    if inner_bundle.len() <= INNER_NONCE_LEN {
        return Err(PortError::CryptoVerificationFailed {
            detail: "inner ciphertext bundle truncated".to_string(),
        });
    }

    let (inner_nonce_bytes, inner_ct) = inner_bundle.split_at(INNER_NONCE_LEN);

    let mut inner_aad = Vec::with_capacity(aad.len() + 6);
    inner_aad.extend_from_slice(aad);
    inner_aad.extend_from_slice(b"|inner");

    let inner_cipher = XChaCha20Poly1305::new(k1.as_slice().into());
    inner_cipher
        .decrypt(
            XNonce::from_slice(inner_nonce_bytes),
            Payload {
                msg: inner_ct,
                aad: &inner_aad,
            },
        )
        .map_err(|_| PortError::CryptoVerificationFailed {
            detail: "inner XChaCha20-Poly1305 authentication failed".to_string(),
        })
}
