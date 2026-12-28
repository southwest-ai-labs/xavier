xavier_test_sandbox::isolate_test_process!();

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use xavier_ports::{
    validate_dispatch_plan, CipherRegistry, CipherSuiteId, CircuitBreakerConfig,
    CryptoStrengthTier, DatasetAccessReceipt, Ed25519AccountId, EnvelopeCipherPort, FallbackChain,
    FallbackPolicy, HybridKemPublicKey, NamedAdapter, PaddedWireShare, PortError, RoutingMode,
    SealedVectorPack, SealedVectorPackHeader, SubsystemHealthState, TransportKind,
};

struct MockStoreAdapter {
    id: String,
    tier: u8,
    fail: AtomicBool,
}

impl MockStoreAdapter {
    fn new(id: &str, tier: u8, fail: bool) -> Self {
        Self {
            id: id.to_string(),
            tier,
            fail: AtomicBool::new(fail),
        }
    }
}

impl NamedAdapter for MockStoreAdapter {
    fn adapter_id(&self) -> &str {
        &self.id
    }

    fn security_tier(&self) -> u8 {
        self.tier
    }
}

struct MockCipher {
    suite: CipherSuiteId,
    tier: CryptoStrengthTier,
}

impl EnvelopeCipherPort for MockCipher {
    fn suite_id(&self) -> CipherSuiteId {
        self.suite.clone()
    }

    fn strength_tier(&self) -> CryptoStrengthTier {
        self.tier
    }

    fn seal_pack(
        &self,
        header: &SealedVectorPackHeader,
        plaintext: &[u8],
        _recipient: &HybridKemPublicKey,
    ) -> Result<SealedVectorPack, PortError> {
        Ok(SealedVectorPack {
            header: header.clone(),
            encapsulated_key_bytes: vec![1, 2, 3],
            outer_nonce: vec![0; 12],
            ciphertext: plaintext.to_vec(),
            ed25519_signature: vec![9; 64],
            ml_dsa_65_signature: vec![8; 64],
        })
    }

    fn open_pack(&self, pack: &SealedVectorPack) -> Result<Vec<u8>, PortError> {
        Ok(pack.ciphertext.clone())
    }
}

#[test]
fn fallback_chain_fails_over_trips_circuit_and_recovers_after_cooldown() {
    let primary = MockStoreAdapter::new("cloudflare-byo", 1, true);
    let secondary = MockStoreAdapter::new("cpanel-byo", 1, false);

    let chain = FallbackChain::new(
        "remote_pack_store",
        FallbackPolicy::Ordered,
        CircuitBreakerConfig {
            failure_threshold: 2,
            cooldown_ms: 5_000,
            half_open_success_threshold: 1,
        },
        vec![primary, secondary],
    );

    let t0 = Instant::now();
    // 1st failure on primary -> fails over to secondary
    let out1 = chain
        .execute_at(t0, |a| {
            if a.fail.load(Ordering::SeqCst) {
                Err(PortError::AdapterUnavailable {
                    adapter: a.adapter_id().to_string(),
                    reason: "503".to_string(),
                })
            } else {
                Ok("ok-from-secondary")
            }
        })
        .expect("secondary should succeed");
    assert_eq!(out1.adapter_id, "cpanel-byo");
    assert!(out1.degraded);
    assert_eq!(out1.attempts, 2);

    // 2nd failure trips primary circuit open
    let _ = chain
        .execute_at(t0 + Duration::from_millis(100), |a| {
            if a.fail.load(Ordering::SeqCst) {
                Err(PortError::Timeout {
                    adapter: a.adapter_id().to_string(),
                    timeout_ms: 500,
                })
            } else {
                Ok("ok-from-secondary")
            }
        })
        .expect("secondary should still succeed");

    let health = chain.health_snapshot();
    assert_eq!(health.state, SubsystemHealthState::Degraded);
    assert_eq!(health.active_adapter.as_deref(), Some("cpanel-byo"));
    assert_eq!(health.adapters[0].circuit_state, "open");

    // During cooldown, primary is skipped (only 1 attempt on secondary)
    let out3 = chain
        .execute_at(t0 + Duration::from_millis(1_000), |a| {
            a.fail.store(false, Ordering::SeqCst);
            Ok(a.adapter_id().to_string())
        })
        .expect("should hit secondary directly while primary is open");
    assert_eq!(out3.adapter_id, "cpanel-byo");
    assert_eq!(out3.attempts, 1);

    // After cooldown expires, half-open probe succeeds and restores primary to Healthy
    let out4 = chain
        .execute_at(t0 + Duration::from_secs(6), |a| {
            Ok(a.adapter_id().to_string())
        })
        .expect("primary should recover in half-open");
    assert_eq!(out4.adapter_id, "cloudflare-byo");
    assert!(!out4.degraded);
    assert_eq!(chain.health_snapshot().state, SubsystemHealthState::Healthy);
}

#[test]
fn fail_closed_policy_rejects_security_downgrade() {
    let strong = MockStoreAdapter::new("pq-hybrid-node", 3, true);
    let weak = MockStoreAdapter::new("classical-node", 1, false);

    let chain = FallbackChain::new(
        "chain_verifier",
        FallbackPolicy::FailClosedNoDowngrade,
        CircuitBreakerConfig::default(),
        vec![strong, weak],
    );

    let err = chain
        .execute(|a| {
            if a.fail.load(Ordering::SeqCst) {
                Err(PortError::AdapterUnavailable {
                    adapter: a.adapter_id().to_string(),
                    reason: "offline".to_string(),
                })
            } else {
                Ok(())
            }
        })
        .unwrap_err();

    assert!(matches!(err, PortError::DowngradeRejected { .. }));
}

#[test]
fn fail_closed_rejects_downgrade_when_strong_adapter_is_disabled() {
    let strong = MockStoreAdapter::new("pq-hybrid-node", 3, false);
    let weak = MockStoreAdapter::new("classical-node", 1, false);
    let chain = FallbackChain::new(
        "chain_verifier",
        FallbackPolicy::FailClosedNoDowngrade,
        CircuitBreakerConfig::default(),
        vec![strong, weak],
    );

    assert!(chain.set_adapter_enabled("pq-hybrid-node", false));

    let weak_called = AtomicBool::new(false);
    let err = chain
        .execute(|a| {
            if a.adapter_id() == "classical-node" {
                weak_called.store(true, Ordering::SeqCst);
            }
            Ok(())
        })
        .unwrap_err();

    assert!(matches!(err, PortError::DowngradeRejected { .. }));
    assert!(
        !weak_called.load(Ordering::SeqCst),
        "lower-tier adapter must never be called when the strong one is disabled"
    );

    // H2: /health must report FailClosed, not Degraded failing over to classical-node.
    let health = chain.health_snapshot();
    assert_eq!(health.state, SubsystemHealthState::FailClosed);
    assert_eq!(health.active_adapter, None);
    assert!(health
        .degraded_reason
        .as_deref()
        .unwrap_or_default()
        .contains("compliant"));
}

#[test]
fn fail_closed_skips_lower_tier_adapter_configured_first() {
    let weak = MockStoreAdapter::new("classical-node", 1, false);
    let strong = MockStoreAdapter::new("pq-hybrid-node", 3, false);
    let chain = FallbackChain::new(
        "chain_verifier",
        FallbackPolicy::FailClosedNoDowngrade,
        CircuitBreakerConfig::default(),
        vec![weak, strong],
    );

    let weak_called = AtomicBool::new(false);
    let out = chain
        .execute(|a| {
            if a.adapter_id() == "classical-node" {
                weak_called.store(true, Ordering::SeqCst);
            }
            Ok(a.adapter_id().to_string())
        })
        .expect("the compliant strong adapter must serve even if listed second");

    assert_eq!(out.adapter_id, "pq-hybrid-node");
    assert!(!weak_called.load(Ordering::SeqCst));

    // /health must agree with execute: the only usable adapter is the strong one.
    let health = chain.health_snapshot();
    assert_eq!(health.active_adapter.as_deref(), Some("pq-hybrid-node"));
    assert_ne!(health.state, SubsystemHealthState::FailClosed);
}

#[test]
fn fail_closed_health_is_fail_closed_when_strong_circuit_is_open() {
    let strong = MockStoreAdapter::new("pq-hybrid-node", 3, true);
    let weak = MockStoreAdapter::new("classical-node", 1, false);
    let chain = FallbackChain::new(
        "chain_verifier",
        FallbackPolicy::FailClosedNoDowngrade,
        CircuitBreakerConfig {
            failure_threshold: 1,
            cooldown_ms: 60_000,
            half_open_success_threshold: 1,
        },
        vec![strong, weak],
    );

    let err = chain
        .execute(|a| {
            if a.fail.load(Ordering::SeqCst) {
                Err(PortError::AdapterUnavailable {
                    adapter: a.adapter_id().to_string(),
                    reason: "offline".to_string(),
                })
            } else {
                Ok(())
            }
        })
        .unwrap_err();
    assert!(matches!(err, PortError::DowngradeRejected { .. }));

    let health = chain.health_snapshot();
    assert_eq!(health.state, SubsystemHealthState::FailClosed);
    assert_eq!(health.active_adapter, None);
    assert_eq!(health.adapters[0].circuit_state, "open");
}

#[test]
fn cipher_registry_blocks_downgrade_and_supports_hot_disconnect() {
    let reg = CipherRegistry::new(CryptoStrengthTier::HybridPqLevel3);

    let weak = Arc::new(MockCipher {
        suite: CipherSuiteId::new("classical-aes-only"),
        tier: CryptoStrengthTier::Classical,
    });
    assert!(matches!(
        reg.register(weak),
        Err(PortError::DowngradeRejected { .. })
    ));

    let strong_id = CipherSuiteId::new(CipherSuiteId::HYBRID_PQ2_CASCADE_V2);
    let strong = Arc::new(MockCipher {
        suite: strong_id.clone(),
        tier: CryptoStrengthTier::HybridPqLevel5Cascade,
    });
    reg.register(strong).expect("level 5 PQ suite accepted");
    assert!(reg.resolve(&strong_id).is_ok());

    // Hot disconnect
    assert!(reg.unregister(&strong_id));
    assert!(matches!(
        reg.resolve(&strong_id),
        Err(PortError::UnsupportedCipherSuite { .. })
    ));
}

#[test]
fn stealth_and_multipath_enforce_anti_correlation_invariants() {
    let share_a = PaddedWireShare {
        wire_envelope_id: "env-aaa".to_string(),
        share_index: 1,
        threshold_k: 2,
        total_shares_n: 3,
        padded_payload: vec![0u8; 4096],
    };
    let share_b_same_id = PaddedWireShare {
        wire_envelope_id: "env-aaa".to_string(),
        share_index: 2,
        threshold_k: 2,
        total_shares_n: 3,
        padded_payload: vec![1u8; 4096],
    };
    let share_b_distinct = PaddedWireShare {
        wire_envelope_id: "env-bbb".to_string(),
        share_index: 2,
        threshold_k: 2,
        total_shares_n: 3,
        padded_payload: vec![1u8; 4096],
    };

    // StealthOnly forbids clearnet HTTPS/WebRTC
    assert!(matches!(
        validate_dispatch_plan(
            RoutingMode::StealthOnly,
            &[(TransportKind::HttpsRelay, &share_a)]
        ),
        Err(PortError::PrivacyPolicyViolation { .. })
    ));
    assert!(validate_dispatch_plan(
        RoutingMode::StealthOnly,
        &[(TransportKind::TorOnionV3, &share_a)]
    )
    .is_ok());

    // SplitMultipath forbids reusing wire_envelope_id across protocols
    assert!(matches!(
        validate_dispatch_plan(
            RoutingMode::SplitMultipath {
                threshold_k: 2,
                total_shares_n: 3
            },
            &[
                (TransportKind::HttpsRelay, &share_a),
                (TransportKind::TorOnionV3, &share_b_same_id)
            ]
        ),
        Err(PortError::PrivacyPolicyViolation { .. })
    ));

    // Distinct protocols + distinct wire IDs pass
    assert!(validate_dispatch_plan(
        RoutingMode::SplitMultipath {
            threshold_k: 2,
            total_shares_n: 3
        },
        &[
            (TransportKind::HttpsRelay, &share_a),
            (TransportKind::TorOnionV3, &share_b_distinct)
        ]
    )
    .is_ok());
}

#[test]
fn ed25519_account_id_and_receipt_verification_fail_closed() {
    assert!(Ed25519AccountId::parse_hex("not-hex").is_err());
    let buyer = Ed25519AccountId::parse_hex("a".repeat(64)).expect("valid 32-byte hex");
    let receipt = DatasetAccessReceipt {
        dataset_id: "ds-1".to_string(),
        buyer: buyer.clone(),
        content_hash: "h-123".to_string(),
        price_paid_micro_swal: 500_000_000,
        purchased_at_height: 42,
        node_height: 50,
    };

    assert!(receipt
        .verify_against("ds-1", &buyer, "h-123", 500_000_000)
        .is_ok());
    // Tampered content hash must fail
    assert!(receipt
        .verify_against("ds-1", &buyer, "h-tampered", 500_000_000)
        .is_err());
}

#[test]
fn adr_019_unknown_field_tolerance_on_contract_header() {
    let future_json = r#"{
        "format_version": 2,
        "suite_id": "swal-vpack-v2-x25519-mlkem1024-xchacha20-aes256gcm-ed25519-mldsa65",
        "namespace": "app/xavier/default",
        "pack_epoch": 7,
        "record_count": 120,
        "embedding_dim": 768,
        "embedding_model_id": "embeddinggemma-2-fp32",
        "content_hash_hex": "deadbeef",
        "sender_ed25519_hex": "cafebabe",
        "future_minor_field_v2_1": "must-not-break-older-nodes"
    }"#;

    let parsed: SealedVectorPackHeader =
        serde_json::from_str(future_json).expect("ADR-019 requires tolerating unknown fields");
    assert_eq!(parsed.pack_epoch, 7);
}
