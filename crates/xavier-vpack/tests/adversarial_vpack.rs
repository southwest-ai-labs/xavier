xavier_test_sandbox::isolate_test_process!();

use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use ed25519_dalek::SigningKey;
use sha2::{Digest, Sha256};
use x25519_dalek::StaticSecret;
use xavier_ports::{
    validate_dispatch_plan, CipherRegistry, CipherSuiteId, CryptoStrengthTier, EnvelopeCipherPort,
    HybridKemPublicKey, PortError, RoutingMode, SealedVectorPackHeader, TransportKind,
};
use xavier_vpack::{
    reconstruct_multipath_shares, split_multipath_shares, HybridPqCascadeCipher, PqKemProvider,
    PqSignatureProvider, VectorPackPayload, VectorPackRecord,
};
use zeroize::Zeroizing;

/// Deterministic mock FIPS 203 ML-KEM-1024 provider for offline unit/adversarial testing
/// (swapped for native `ml-kem` when `--features pq-native` is enabled).
struct TestMlKem1024 {
    recipient_secret: [u8; 32],
}

impl TestMlKem1024 {
    fn public_key_bytes(&self) -> Vec<u8> {
        let mut h = Sha256::new();
        h.update(b"TEST_MLKEM1024_PK:");
        h.update(self.recipient_secret);
        h.finalize().to_vec()
    }
}

impl PqKemProvider for TestMlKem1024 {
    fn kem_level(&self) -> &str {
        "ML-KEM-1024"
    }

    fn encapsulate(
        &self,
        recipient_pq_pk: &[u8],
    ) -> Result<(Vec<u8>, Zeroizing<[u8; 32]>), PortError> {
        let mut ss_h = Sha256::new();
        ss_h.update(b"TEST_MLKEM1024_SS:");
        ss_h.update(recipient_pq_pk);
        let ss: [u8; 32] = ss_h.finalize().into();

        // Bind ciphertext to pk so decapsulate can derive the same secret in test harness
        let ct = recipient_pq_pk.to_vec();
        Ok((ct, Zeroizing::new(ss)))
    }

    fn decapsulate(&self, pq_ciphertext: &[u8]) -> Result<Zeroizing<[u8; 32]>, PortError> {
        let expected_pk = self.public_key_bytes();
        if pq_ciphertext != expected_pk.as_slice() {
            return Err(PortError::CryptoVerificationFailed {
                detail: "ML-KEM decapsulation ciphertext mismatch".to_string(),
            });
        }
        let mut ss_h = Sha256::new();
        ss_h.update(b"TEST_MLKEM1024_SS:");
        ss_h.update(&expected_pk);
        Ok(Zeroizing::new(ss_h.finalize().into()))
    }
}

/// Deterministic mock FIPS 204 ML-DSA-65 provider for offline contract/adversarial testing.
struct TestMlDsa65 {
    secret: [u8; 32],
}

impl TestMlDsa65 {
    fn pubkey(&self) -> Vec<u8> {
        let mut h = Sha256::new();
        h.update(b"TEST_MLDSA65_PK:");
        h.update(self.secret);
        h.finalize().to_vec()
    }
}

impl PqSignatureProvider for TestMlDsa65 {
    fn algorithm_name(&self) -> &str {
        "ML-DSA-65"
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, PortError> {
        let mut h = Sha256::new();
        h.update(b"TEST_MLDSA65_SIG:");
        h.update(self.pubkey());
        h.update(message);
        Ok(h.finalize().to_vec())
    }

    fn verify(
        &self,
        sender_pq_pk: &[u8],
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), PortError> {
        let mut h = Sha256::new();
        h.update(b"TEST_MLDSA65_SIG:");
        h.update(sender_pq_pk);
        h.update(message);
        let expected = h.finalize();
        if expected.as_slice() != signature {
            return Err(PortError::CryptoVerificationFailed {
                detail: "ML-DSA-65 signature verification failed".to_string(),
            });
        }
        Ok(())
    }
}

fn build_fixture() -> (
    CipherRegistry,
    Arc<HybridPqCascadeCipher>,
    HybridKemPublicKey,
    VectorPackPayload,
    SealedVectorPackHeader,
    Vec<u8>,
) {
    let kem = Arc::new(TestMlKem1024 {
        recipient_secret: [0x42; 32],
    });
    let sig = Arc::new(TestMlDsa65 { secret: [0x77; 32] });

    let cipher = Arc::new(HybridPqCascadeCipher::new(
        CipherSuiteId::new(CipherSuiteId::HYBRID_PQ2_CASCADE_V2),
        CryptoStrengthTier::HybridPqLevel5Cascade,
        StaticSecret::from([0x11; 32]),
        SigningKey::from_bytes(&[0x22; 32]),
        sig.pubkey(),
        kem.clone(),
        sig.clone(),
    ));

    let registry = CipherRegistry::new(CryptoStrengthTier::HybridPqLevel3);
    registry
        .register(cipher.clone())
        .expect("PQ2 cascade cipher must register cleanly");

    let recipient_kem = HybridKemPublicKey {
        x25519_pubkey_hex: cipher.local_x25519_pubkey_hex(),
        ml_kem_pubkey_b64: BASE64.encode(kem.public_key_bytes()),
        kem_level: "ML-KEM-1024".to_string(),
    };

    let payload = VectorPackPayload {
        format_version: 2,
        namespace: "app/xavier/project-swal".to_string(),
        pack_epoch: 12,
        embedding_model_id: "embeddinggemma-2-fp32".to_string(),
        embedding_dim: 4,
        records: vec![
            VectorPackRecord {
                id: "mem-001".to_string(),
                path: "docs/SWAL/ADR-033.md".to_string(),
                kind: "decision".to_string(),
                sync_scope: "project".to_string(),
                content_snippet: "Hexagonal crates + FallbackChain".to_string(),
                embedding: vec![0.12, -0.44, 0.88, 0.05],
                updated_at_ms: 1_796_000_000_000,
            },
            VectorPackRecord {
                id: "mem-002".to_string(),
                path: "cores/edge-mesh/src/transport/tor.ts".to_string(),
                kind: "code".to_string(),
                sync_scope: "public".to_string(),
                content_snippet: "Tor Onion v3 opt-in transport".to_string(),
                embedding: vec![-0.21, 0.73, 0.14, -0.62],
                updated_at_ms: 1_796_000_001_000,
            },
        ],
    };

    let (encoded, content_hash_hex) = payload.encode_and_hash().expect("valid payload");
    let header = SealedVectorPackHeader {
        format_version: 2,
        suite_id: CipherSuiteId::new(CipherSuiteId::HYBRID_PQ2_CASCADE_V2),
        namespace: payload.namespace.clone(),
        pack_epoch: payload.pack_epoch,
        record_count: payload.records.len() as u32,
        embedding_dim: payload.embedding_dim,
        embedding_model_id: payload.embedding_model_id.clone(),
        content_hash_hex,
        sender_ed25519_hex: cipher.local_ed25519_pubkey_hex(),
    };

    (registry, cipher, recipient_kem, payload, header, encoded)
}

#[test]
fn sealed_vector_pack_round_trip_and_adversarial_tamper_controls() {
    let (registry, cipher, recipient_kem, original, header, encoded) = build_fixture();
    let suite_id = CipherSuiteId::new(CipherSuiteId::HYBRID_PQ2_CASCADE_V2);

    let active = registry.resolve(&suite_id).expect("suite active");
    let pack = active
        .seal_pack(&header, &encoded, &recipient_kem)
        .expect("seal succeeds");

    // Clean round-trip
    let opened = active.open_pack(&pack).expect("open succeeds");
    let decoded = VectorPackPayload::decode_and_verify(&opened, &pack.header.content_hash_hex)
        .expect("hash & payload valid");
    assert_eq!(decoded, original);

    // Adversarial 1: flip 1 bit in outer ciphertext -> rejected
    let mut tamper_ct = pack.clone();
    tamper_ct.ciphertext[0] ^= 0x01;
    assert!(matches!(
        active.open_pack(&tamper_ct),
        Err(PortError::CryptoVerificationFailed { .. })
    ));

    // Adversarial 2: mutate AAD header field -> rejected
    let mut tamper_hdr = pack.clone();
    tamper_hdr.header.pack_epoch += 1;
    assert!(matches!(
        active.open_pack(&tamper_hdr),
        Err(PortError::CryptoVerificationFailed { .. })
    ));

    // Adversarial 3: tamper classical Ed25519 signature -> rejected
    let mut tamper_ed = pack.clone();
    tamper_ed.ed25519_signature[0] ^= 0xFF;
    assert!(matches!(
        active.open_pack(&tamper_ed),
        Err(PortError::CryptoVerificationFailed { .. })
    ));

    // Adversarial 4: tamper post-quantum ML-DSA-65 signature -> rejected
    let mut tamper_pq = pack.clone();
    tamper_pq.ml_dsa_65_signature[0] ^= 0xFF;
    assert!(matches!(
        active.open_pack(&tamper_pq),
        Err(PortError::CryptoVerificationFailed { .. })
    ));

    // Adversarial 5: secret scope record MUST be blocked before sealing
    let mut secret_payload = original.clone();
    secret_payload.records[0].sync_scope = "secret".to_string();
    assert!(matches!(
        secret_payload.encode_and_hash(),
        Err(PortError::PrivacyPolicyViolation { .. })
    ));

    // Hot disconnect via CipherRegistry -> fail-closed
    assert!(registry.unregister(&suite_id));
    assert!(matches!(
        registry.resolve(&suite_id),
        Err(PortError::UnsupportedCipherSuite { .. })
    ));
    let _ = cipher; // keep reference live through test
}

#[test]
fn gf256_split_multipath_disperse_validate_and_reconstruct() {
    let (_registry, cipher, recipient_kem, original, header, encoded) = build_fixture();
    let pack = cipher
        .seal_pack(&header, &encoded, &recipient_kem)
        .expect("seal succeeds");
    let wire_pack_bytes = serde_json::to_vec(&pack).expect("serialize sealed pack");

    let shares = split_multipath_shares(&wire_pack_bytes, 2, 3).expect("2-of-3 split");
    assert_eq!(shares.len(), 3);

    // Uniform bucket padding prevents size fingerprinting across routes
    assert_eq!(
        shares[0].padded_payload.len(),
        shares[1].padded_payload.len()
    );
    assert_eq!(
        shares[1].padded_payload.len(),
        shares[2].padded_payload.len()
    );
    assert!(shares[0].padded_payload.len() >= 4096);

    // Anti-correlation policy check passes when sent over 3 distinct protocols
    validate_dispatch_plan(
        RoutingMode::SplitMultipath {
            threshold_k: 2,
            total_shares_n: 3,
        },
        &[
            (TransportKind::P2pEdgeMesh, &shares[0]),
            (TransportKind::CloudflareByoR2, &shares[1]),
            (TransportKind::TorOnionV3, &shares[2]),
        ],
    )
    .expect("3 distinct protocols + 3 distinct wire IDs must pass");

    // Reconstruct from shares [0, 2] (simulating Cloudflare outage)
    let recovered_bytes = reconstruct_multipath_shares(&[shares[0].clone(), shares[2].clone()])
        .expect("2-of-3 reconstruction succeeds");
    assert_eq!(recovered_bytes, wire_pack_bytes);

    let recovered_pack: xavier_ports::SealedVectorPack =
        serde_json::from_slice(&recovered_bytes).expect("valid sealed pack");
    let opened = cipher
        .open_pack(&recovered_pack)
        .expect("open recovered pack");
    let decoded =
        VectorPackPayload::decode_and_verify(&opened, &recovered_pack.header.content_hash_hex)
            .expect("exact vector pack restored");
    assert_eq!(decoded, original);

    // Insufficient shares (k-1 = 1) must fail
    assert!(reconstruct_multipath_shares(&[shares[0].clone()]).is_err());
}
