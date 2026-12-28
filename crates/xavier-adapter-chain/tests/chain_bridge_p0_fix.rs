xavier_test_sandbox::isolate_test_process!();

use std::sync::Arc;

use xavier_adapter_chain::{
    ChainHttpGetPort, MarketGrantRequest, SwalChainMarketGate, SwalNodeRpcAdapter,
};
use xavier_ports::{
    CircuitBreakerConfig, Ed25519AccountId, HybridKemPublicKey, PortError, SubsystemHealthState,
};

struct MockChainHttp {
    fail_primary: bool,
    buyer_ed25519_hex: String,
    dataset_id: String,
    content_hash: String,
}

impl ChainHttpGetPort for MockChainHttp {
    fn get_json(&self, url: &str) -> Result<(u16, Vec<u8>), PortError> {
        if self.fail_primary && url.starts_with("https://chain-primary.swal.network") {
            return Ok((503, b"primary offline".to_vec()));
        }

        let expected_access_suffix = format!(
            "/v1/marketplace/access/{}/{}",
            self.dataset_id, self.buyer_ed25519_hex
        );
        if url.ends_with(&expected_access_suffix) {
            let body = format!(
                r#"{{
                    "has_access": true,
                    "node_height": 120,
                    "receipt": {{
                        "dataset_id": "{}",
                        "buyer": "{}",
                        "content_hash": "{}",
                        "price_paid_swal": 500000000,
                        "purchased_at_height": 100
                    }}
                }}"#,
                self.dataset_id, self.buyer_ed25519_hex, self.content_hash
            );
            return Ok((200, body.into_bytes()));
        }

        if url.contains("/v1/karma/") {
            let acct = url.rsplit('/').next().unwrap();
            let (karma, slashed) = if acct.starts_with("1111") {
                (7500, false)
            } else if acct.starts_with("2222") {
                (9000, true) // Slashed node must be excluded!
            } else {
                (500, false) // Below threshold
            };
            let body = format!(
                r#"{{
                    "account_id": "{acct}",
                    "karma_bps": {karma},
                    "zero_fee_eligible": {},
                    "slashed": {slashed}
                }}"#,
                karma >= 1000
            );
            return Ok((200, body.into_bytes()));
        }

        Ok((404, b"{}".to_vec()))
    }
}

#[test]
fn market_gate_verifies_ed25519_receipt_fails_over_to_standby_and_never_fails_open() {
    let buyer_ed = Ed25519AccountId::parse_hex("a".repeat(64)).unwrap();
    let http = Arc::new(MockChainHttp {
        fail_primary: true,
        buyer_ed25519_hex: buyer_ed.as_hex().to_string(),
        dataset_id: "ds-latam-pos-v1".to_string(),
        content_hash: "hash-vpack-001".to_string(),
    });

    let primary = Arc::new(SwalNodeRpcAdapter::new(
        "swal-node-primary",
        "https://chain-primary.swal.network",
        http.clone(),
    ));
    let standby = Arc::new(SwalNodeRpcAdapter::new(
        "swal-node-standby",
        "https://chain-standby.swal.network",
        http.clone(),
    ));

    let gate = SwalChainMarketGate::new(
        CircuitBreakerConfig {
            failure_threshold: 1,
            cooldown_ms: 30_000,
            half_open_success_threshold: 1,
        },
        vec![primary, standby],
    );

    let req = MarketGrantRequest {
        on_chain_dataset_id: "ds-latam-pos-v1".to_string(),
        pinned_content_hash: "hash-vpack-001".to_string(),
        listing_price_micro_swal: 500_000_000,
        buyer_ed25519: buyer_ed.clone(),
        recipient_kem_key: HybridKemPublicKey {
            x25519_pubkey_hex: "b".repeat(64), // Distinct encryption key!
            ml_kem_pubkey_b64: "bWxrZW0xMDI0".to_string(),
            kem_level: "ML-KEM-1024".to_string(),
        },
    };

    // Primary 503 -> fails over cleanly to equal-tier standby replica
    let granted = gate
        .authorize_release(&req)
        .expect("standby verifies receipt");
    assert_eq!(granted.verified_by_node, "swal-node-standby");
    assert!(granted.degraded_replica);
    assert_eq!(gate.health_snapshot().state, SubsystemHealthState::Degraded);

    // Tampered content_hash MUST fail closed
    let mut bad_hash = req.clone();
    bad_hash.pinned_content_hash = "hash-tampered".to_string();
    assert!(matches!(
        gate.authorize_release(&bad_hash),
        Err(PortError::ChainVerificationFailed { .. })
    ));

    // Unpurchased dataset (404) MUST fail closed
    let mut unpurchased = req.clone();
    unpurchased.on_chain_dataset_id = "ds-never-bought".to_string();
    assert!(matches!(
        gate.authorize_release(&unpurchased),
        Err(PortError::ChainVerificationFailed { .. })
    ));
}

#[test]
fn karma_source_directory_excludes_slashed_and_low_karma_peers() {
    let http = Arc::new(MockChainHttp {
        fail_primary: false,
        buyer_ed25519_hex: "a".repeat(64),
        dataset_id: "ds-1".to_string(),
        content_hash: "h-1".to_string(),
    });
    let node = Arc::new(SwalNodeRpcAdapter::new(
        "swal-node-primary",
        "https://chain-primary.swal.network",
        http,
    ));
    let gate = SwalChainMarketGate::new(CircuitBreakerConfig::default(), vec![node]);

    let good_peer = Ed25519AccountId::parse_hex(format!("1111{}", "0".repeat(60))).unwrap();
    let slashed_peer = Ed25519AccountId::parse_hex(format!("2222{}", "0".repeat(60))).unwrap();
    let low_karma_peer = Ed25519AccountId::parse_hex(format!("3333{}", "0".repeat(60))).unwrap();

    let trusted = gate
        .filter_trusted_sources(&[low_karma_peer, slashed_peer, good_peer.clone()], 1_000)
        .expect("karma query succeeds");

    assert_eq!(trusted.len(), 1);
    assert_eq!(trusted[0].account_id, good_peer);
    assert_eq!(trusted[0].karma_bps, 7500);
    assert!(trusted[0].zero_fee_eligible);
}

/// Real `swal-node` v0.5 `/v1/marketplace/access/{dataset}/{buyer}` responses
/// carry only `has_access` + `receipt` (no top-level `node_height`). The
/// adapter fetches the authoritative height from `/v1/state/summary` on the
/// same node; it never substitutes the receipt's own height.
struct RealWireHttp;

impl ChainHttpGetPort for RealWireHttp {
    fn get_json(&self, url: &str) -> Result<(u16, Vec<u8>), PortError> {
        if url.ends_with("/v1/state/summary") {
            let body = r#"{"height": 120, "state_root": "00", "circulating_swal": 0}"#;
            return Ok((200, body.as_bytes().to_vec()));
        }
        let body = format!(
            r#"{{
                "has_access": true,
                "receipt": {{
                    "dataset_id": "{}",
                    "buyer": "{}",
                    "content_hash": "{}",
                    "price_paid_swal": 500000000,
                    "purchased_at_height": 42
                }}
            }}"#,
            "a".repeat(64),
            "b".repeat(64),
            "c".repeat(64),
        );
        Ok((200, body.into_bytes()))
    }
}

fn real_wire_request() -> MarketGrantRequest {
    MarketGrantRequest {
        on_chain_dataset_id: "a".repeat(64),
        pinned_content_hash: "c".repeat(64),
        listing_price_micro_swal: 100,
        buyer_ed25519: Ed25519AccountId::parse_hex("b".repeat(64)).unwrap(),
        recipient_kem_key: HybridKemPublicKey {
            x25519_pubkey_hex: "d".repeat(64),
            ml_kem_pubkey_b64: "bWxrZW0xMDI0".to_string(),
            kem_level: "ML-KEM-1024".to_string(),
        },
    }
}

#[test]
fn fasec_market_gate_verifies_real_swal_node_wire_without_node_height() {
    let node = Arc::new(SwalNodeRpcAdapter::new(
        "swal-node-primary",
        "http://127.0.0.1:8545",
        Arc::new(RealWireHttp),
    ));
    let gate = SwalChainMarketGate::new(CircuitBreakerConfig::default(), vec![node]);
    let req = real_wire_request();
    let granted = gate
        .authorize_release(&req)
        .expect("real swal-node wire must verify with state summary height");
    assert_eq!(granted.verified_by_node, "swal-node-primary");
    assert!(!granted.degraded_replica);
    assert_eq!(granted.receipt.node_height, 120);

    let mut wrong_buyer = req.clone();
    wrong_buyer.listing_price_micro_swal = 500_000_001;
    assert!(matches!(
        gate.authorize_release(&wrong_buyer),
        Err(PortError::ChainVerificationFailed { .. })
    ));
}

/// If the access response omits `node_height` and `/v1/state/summary` is not
/// usable, verification MUST fail closed (never fall back to purchased_at_height).
struct MissingHeightStatusFails(u16, &'static str);

impl ChainHttpGetPort for MissingHeightStatusFails {
    fn get_json(&self, url: &str) -> Result<(u16, Vec<u8>), PortError> {
        if url.ends_with("/v1/state/summary") {
            return Ok((self.0, self.1.as_bytes().to_vec()));
        }
        let body = format!(
            r#"{{
                "has_access": true,
                "receipt": {{
                    "dataset_id": "{}",
                    "buyer": "{}",
                    "content_hash": "{}",
                    "price_paid_swal": 500000000,
                    "purchased_at_height": 42
                }}
            }}"#,
            "a".repeat(64),
            "b".repeat(64),
            "c".repeat(64),
        );
        Ok((200, body.into_bytes()))
    }
}

#[test]
fn fasec_missing_node_height_is_denied_when_state_summary_fails_or_is_invalid() {
    let req = real_wire_request();
    for (status, body) in [
        (503, "{}"),
        (404, "{}"),
        (200, "not-json"),
        (200, r#"{"state_root":"00"}"#),
    ] {
        let node = Arc::new(SwalNodeRpcAdapter::new(
            "swal-node-primary",
            "http://127.0.0.1:8545",
            Arc::new(MissingHeightStatusFails(status, body)),
        ));
        let gate = SwalChainMarketGate::new(CircuitBreakerConfig::default(), vec![node]);
        let err = gate
            .authorize_release(&req)
            .expect_err("missing node height must never verify via purchased_at_height");
        assert!(
            matches!(err, PortError::ChainVerificationFailed { .. }),
            "status={status} body={body} must deny with ChainVerificationFailed, got {err:?}"
        );
    }
}
