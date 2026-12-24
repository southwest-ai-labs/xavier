//! E2E against a real ephemeral `swal-node` devnet (no chain stub).
//!
//! The pilot in `client_pilot_tests` proves the Xavier client flow against a
//! loopback stub that echoes a receipt. This test proves the same flow against
//! the real node binary from `cores/swal-chain`:
//!
//! 1. spawn `swal-node --devnet` on 127.0.0.1 with an ephemeral port (never
//!    8545) and a fresh temporary data dir; the child is signalled and reaped
//!    on drop, including on panic;
//! 2. a devnet genesis creator lists the dataset on-chain (`ListDataset`,
//!    canonical `SWAL_TX_V2` bytes signed here in Rust, mirroring
//!    `cores/swal-chain/src/crypto.rs`) and access is denied (404) before a
//!    purchase;
//! 3. Xavier publishes the pack fixture bound to that dataset/hash, and the
//!    seller's grant attempt for the buyer is denied (403, no on-chain
//!    receipt) while the buyer still has no purchase on the node — the
//!    negative control that proves the gate is `Ready`, not `Disabled`
//!    (a disabled gate returns `Ok` from `authorize()` and would store the
//!    grant, failing this step);
//! 4. a second devnet genesis account buys it (`BuyDatasetAccess`) and the
//!    receipt read back from the node carries the dataset, buyer, the pack
//!    content hash computed by Xavier, the price and the purchase height;
//! 5. only then does the Xavier gate release the wrapped DEK: record the
//!    receipt, create the grant (the gate queries the real node), read it
//!    back, recompute the content hash over the downloaded bytes against
//!    the node receipt, and decrypt.
//!
//! The devnet genesis seeds are the public deterministic fixtures of
//! `cores/swal-chain/tests/ephemeral_swal_node_test.py` (creator/buyer
//! operators funded at genesis); no real funds, accounts or secrets exist.
//! Nothing leaves loopback. Panic output is not redacted: `assert_eq!`
//! failures print the compared values, which in this test are only those
//! public fixtures (genesis-derived account hex ids, the fixed fixture DEK
//! and the payload it seals); no non-fixture account identifier or key
//! material is ever in scope.
//!
//! The test is `#[ignore]`d because it needs the sibling `swal-node` binary,
//! which a plain Xavier checkout does not build. Build it offline once:
//!
//! ```text
//! xavier exec --cwd ../../cores/swal-chain -- cargo build --offline --bin swal-node
//! ```
//!
//! (path relative to this repo), or point `SWAL_NODE_BIN` at a built binary,
//! then run explicitly in the foreground. Opt-in requires all of: the
//! `market-v2` feature (the `market_v2` module is cfg-gated, so `ci-safe`
//! alone selects zero tests), the `--ignored` flag, and a built `swal-node`
//! binary. A run reporting 0 passed is not a pass:
//!
//! ```text
//! nix-shell --run 'scripts/cargo-agent.sh test --features market-v2 publish_buy_receipt_grant_decrypt_against_real_ephemeral_devnet -- --ignored'
//! ```

use std::fs::File;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use axum::{routing::get, Router};
use ed25519_dalek::{Signer as _, SigningKey};
use serde_json::{json, Value};
use xavier_market::{write_pack, License, PackEntry, Signer};

use crate::market_v2::client::{
    fetch_access_receipt, pack_content_hash, pilot_dataset_id,
    verify_and_open_pack_against_receipt, BuyerIdentity, ClientError, GrantOffer, MarketClient,
    PackListing,
};
use crate::market_v2::swal_chain_gate;
use crate::market_v2::{mount, now_ms};

use super::*;

const META: &str = r#"{"v":1,"app":"xavier-market-ephemeral-devnet"}"#;
/// `cores/swal-chain` devnet chain id (`DEVNET_CHAIN_ID` in `swal-node.rs`).
const CHAIN_ID: u64 = 202_603;
/// Env var that overrides the `swal-node` binary location.
const NODE_BIN_ENV: &str = "SWAL_NODE_BIN";
/// Genesis operator funded to list datasets on the devnet.
const CREATOR_SEED: [u8; 32] = [10u8; 32];
/// Genesis operator funded to buy datasets on the devnet.
const BUYER_SEED: [u8; 32] = [11u8; 32];
/// 500 SWAL in micro-SWAL; both genesis operators hold far more than this.
const PRICE_MICRO: u128 = 500_000_000;
const RESOURCE_KIND: &str = "embeddings";

fn swal_node_binary() -> PathBuf {
    if let Some(raw) = std::env::var_os(NODE_BIN_ENV) {
        return PathBuf::from(raw);
    }
    // apps/xavier -> proyectosSWAL -> cores/swal-chain/target/debug/swal-node
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("cores/swal-chain/target/debug/swal-node")
}

fn free_loopback_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = listener.local_addr().expect("ephemeral addr").port();
    assert_ne!(port, 8545, "refusing the host service port");
    port
}

fn hex32(hex: &str) -> [u8; 32] {
    let bytes = crate::crypto::hex_decode(hex).expect("fixture hex");
    bytes.try_into().expect("32-byte fixture hash")
}

/// A spawned devnet node. SIGTERM on drop (its own child only), SIGKILL if it
/// does not exit promptly; the temp data dir is removed with the guard.
pub(super) struct EphemeralNode {
    child: Option<Child>,
    pub(super) base_url: String,
    _data_dir: tempfile::TempDir,
}

impl EphemeralNode {
    pub(super) async fn spawn() -> Self {
        let binary = swal_node_binary();
        assert!(
            binary.is_file(),
            "swal-node binary not found; build it offline in cores/swal-chain \
             or set {NODE_BIN_ENV} (see module docs)"
        );
        let data_dir = tempfile::tempdir().expect("temp data dir");
        let log_path = data_dir.path().join("swal-node.log");
        let log = File::create(&log_path).expect("node log file");
        let log_err = log.try_clone().expect("node log clone");
        let port = free_loopback_port();
        let base_url = format!("http://127.0.0.1:{port}");
        let child = Command::new(&binary)
            .arg("--devnet")
            .arg("--data-dir")
            .arg(data_dir.path().join("data"))
            .arg("--listen")
            .arg(format!("127.0.0.1:{port}"))
            .env_remove(swal_chain_gate::RPC_ENV)
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(log_err)
            .current_dir(data_dir.path())
            .spawn()
            .expect("spawn swal-node");
        let mut node = Self {
            child: Some(child),
            base_url,
            _data_dir: data_dir,
        };
        node.wait_ready().await;
        node
    }

    async fn wait_ready(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(child) = self.child.as_mut() {
                let exited = child.try_wait().expect("poll swal-node");
                assert!(exited.is_none(), "swal-node exited before becoming ready");
            }
            match reqwest::get(format!("{}/healthz", self.base_url)).await {
                Ok(resp) if resp.status().is_success() => {
                    let body: Value = resp.json().await.expect("healthz json");
                    assert_eq!(body["height"], json!(0), "fresh devnet starts at genesis");
                    return;
                }
                _ => {}
            }
            assert!(Instant::now() < deadline, "swal-node not ready within 30s");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub(super) fn stop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        #[cfg(unix)]
        {
            if let Ok(pid) = i32::try_from(child.id()) {
                // Safe SIGTERM via the `kill` binary: this crate denies
                // `unsafe_code`, and SIGTERM mirrors the python harness
                // teardown (graceful flush on shutdown). If the binary is
                // unavailable the wait loop below escalates to SIGKILL.
                let _ = Command::new("kill").arg(pid.to_string()).status();
            }
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
            }
        }
    }
}

impl Drop for EphemeralNode {
    fn drop(&mut self) {
        self.stop();
    }
}

fn tx_header(
    seed: &[u8; 32],
    nonce: u64,
    payload: &mut dyn FnMut(&mut Vec<u8>),
) -> (Vec<u8>, Vec<u8>) {
    let signing = SigningKey::from_bytes(seed);
    let sender = signing.verifying_key().to_bytes();
    let mut buf = Vec::with_capacity(128);
    buf.extend_from_slice(b"SWAL_TX_V2");
    buf.extend_from_slice(&CHAIN_ID.to_le_bytes());
    buf.extend_from_slice(&sender);
    buf.extend_from_slice(&nonce.to_le_bytes());
    payload(&mut buf);
    let signature = signing.sign(&buf).to_bytes();
    (sender.to_vec(), signature.to_vec())
}

fn list_dataset_tx(
    seed: &[u8; 32],
    nonce: u64,
    dataset_id_hex: &str,
    content_hash_hex: &str,
) -> Value {
    let (sender, signature) = tx_header(seed, nonce, &mut |buf| {
        buf.push(0x11); // ListDataset
        buf.extend_from_slice(&hex32(dataset_id_hex));
        buf.extend_from_slice(&hex32(content_hash_hex));
        buf.extend_from_slice(&PRICE_MICRO.to_le_bytes());
        buf.extend_from_slice(
            &u32::try_from(RESOURCE_KIND.len())
                .expect("resource kind length")
                .to_le_bytes(),
        );
        buf.extend_from_slice(RESOURCE_KIND.as_bytes());
    });
    json!({
        "sender": crate::crypto::hex_encode(&sender),
        "nonce": nonce,
        "payload": {"ListDataset": {
            "dataset_id": dataset_id_hex,
            "content_hash": content_hash_hex,
            "price_swal": PRICE_MICRO,
            "resource_kind": RESOURCE_KIND,
        }},
        "signature": {"Ed25519Strict": {"signature": signature}},
    })
}

fn buy_dataset_tx(seed: &[u8; 32], nonce: u64, dataset_id_hex: &str) -> Value {
    let (sender, signature) = tx_header(seed, nonce, &mut |buf| {
        buf.push(0x12); // BuyDatasetAccess
        buf.extend_from_slice(&hex32(dataset_id_hex));
    });
    json!({
        "sender": crate::crypto::hex_encode(&sender),
        "nonce": nonce,
        "payload": {"BuyDatasetAccess": {"dataset_id": dataset_id_hex}},
        "signature": {"Ed25519Strict": {"signature": signature}},
    })
}

async fn post_tx(base_url: &str, tx: &Value) -> (u16, Value) {
    let resp = reqwest::Client::new()
        .post(format!("{base_url}/v1/tx"))
        .json(tx)
        .send()
        .await
        .expect("post tx to devnet node");
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    (status, body)
}

async fn get_json(url: &str) -> (u16, Value) {
    let resp = reqwest::get(url).await.expect("get from devnet node");
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    (status, body)
}

pub(super) fn set_gate(url: Option<&str>) {
    match url {
        Some(url) => std::env::set_var(swal_chain_gate::RPC_ENV, url),
        None => std::env::remove_var(swal_chain_gate::RPC_ENV),
    }
}

/// Mounts the market router behind a real loopback socket.
async fn serve_market() -> String {
    let market: Router = mount(Router::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind market");
    let addr = listener.local_addr().expect("market addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, market).await;
    });
    format!("http://{addr}")
}

/// Serves the pack bytes the seller distributes, over loopback only.
async fn serve_pack(bytes: Vec<u8>) -> String {
    let app = Router::new().route(
        "/pack",
        get(move || {
            let bytes = bytes.clone();
            async move { bytes }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind pack blob");
    let addr = listener.local_addr().expect("pack blob addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

fn pack_fixture(payload: &[u8], dek: &[u8; 32]) -> Vec<u8> {
    let sealed = crate::crypto::encryption::aes_encrypt(
        payload,
        dek,
        &crate::crypto::encryption::NonceBytes::generate(),
    )
    .expect("seal payload");
    write_pack(&[PackEntry {
        name: "memories.jsonl".into(),
        bytes: sealed,
    }])
    .expect("write pack")
}

#[tokio::test]
#[ignore = "needs a built swal-node binary; see module docs"]
async fn publish_buy_receipt_grant_decrypt_against_real_ephemeral_devnet() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let node = EphemeralNode::spawn().await;

    let buyer = BuyerIdentity::from_seed(BUYER_SEED).expect("buyer identity");
    let seller_account = Signer::from_seed(CREATOR_SEED).public_key_hex();
    assert_eq!(
        Signer::from_seed(BUYER_SEED).public_key_hex(),
        buyer.account_hex(),
        "buyer identity must be the devnet buyer account"
    );

    let dek = [0x2au8; 32];
    let payload = b"ephemeral devnet pilot payload".to_vec();
    let pack = pack_fixture(&payload, &dek);
    let content_hash = pack_content_hash(&pack, META);
    assert_eq!(content_hash.len(), 64);
    let dataset_id = pilot_dataset_id(&content_hash, &seller_account);

    // The creator lists the dataset on the real node (genesis nonce 0).
    let list_tx = list_dataset_tx(&CREATOR_SEED, 0, &dataset_id, &content_hash);
    assert!(
        list_tx["sender"]
            .as_str()
            .is_some_and(|s| s == seller_account),
        "list tx sender must be the devnet creator account"
    );
    let (status, body) = post_tx(&node.base_url, &list_tx).await;
    assert_eq!(status, 200, "ListDataset rejected at height check");
    assert_eq!(body["queued"], json!(false));
    assert_eq!(
        body["height"],
        json!(1),
        "ListDataset must commit at height 1"
    );

    // Access is denied before purchase: the node says 404, not a stub.
    let access_url = format!(
        "{}/v1/marketplace/access/{dataset_id}/{}",
        node.base_url,
        buyer.account_hex()
    );
    let (status, denied) = get_json(&access_url).await;
    assert_eq!(status, 404, "access before purchase must be denied");
    assert_eq!(denied["has_access"], json!(false));
    assert_eq!(denied["receipt"], Value::Null);

    // Xavier side, gated by the real node from this point on.
    set_gate(Some(&node.base_url));
    let base = serve_market().await;
    let publisher = MarketClient::new(&base, Signer::from_seed(CREATOR_SEED)).expect("publisher");
    let published = publisher
        .publish_pack_listing(PackListing {
            title: "Ephemeral devnet dataset",
            license: License::CcBy40,
            price_credits: 25,
            consent_ref: Some("consent-2026-12-09"),
            pack_bytes: &pack,
            meta_utf8: META,
            dataset_id_hex: Some(&dataset_id),
        })
        .await
        .expect("publish");
    assert_eq!(published.content_hash, content_hash);
    assert!(
        published.dataset_id == dataset_id,
        "published dataset mismatch"
    );

    // Negative control (M1): the buyer above has no purchase on the node
    // yet, so the seller's grant attempt for that same buyer must be
    // refused by the gate before any wrapped key is stored. The expected
    // refusal is the gate's own no-receipt denial — HTTP 403 whose body
    // carries `no on-chain access for dataset ...` (the handler maps
    // `GateError::Denied` to 403; the verifier turns the node's 404 into
    // that denial). Any other error (format, transport, 503) fails here
    // too. With the gate `Disabled` instead of `Ready`, `authorize()`
    // returns `Ok(())`, the handler skips its checks, and this attempt
    // would unexpectedly succeed — which is exactly what this control
    // exists to catch (mutation-checked).
    let denied = publisher
        .create_grant(GrantOffer {
            listing_id: &published.listing.id,
            package_key: &dek,
            buyer: &buyer,
            expires_at_ms: now_ms() + 3_600_000,
            ephemeral_seed: [66u8; 32],
            nonce: [99u8; 12],
        })
        .await;
    match denied {
        Err(ClientError::Status { status: 403, body }) => {
            assert!(
                body.contains("no on-chain access"),
                "pre-purchase denial must be the gate's no-receipt 403, got: {body}"
            );
        }
        Err(other) => {
            panic!("expected the gate's 403 denial before purchase, got client error: {other:?}")
        }
        Ok(_) => panic!(
            "grant before purchase unexpectedly succeeded: the gate must be \
             Disabled (authorize() returned Ok and the handler skipped its checks)"
        ),
    }

    // The buyer purchases on the real node (genesis nonce 0).
    let buy_tx = buy_dataset_tx(&BUYER_SEED, 0, &dataset_id);
    let (status, body) = post_tx(&node.base_url, &buy_tx).await;
    assert_eq!(status, 200, "BuyDatasetAccess rejected at height check");
    assert_eq!(body["queued"], json!(false));
    assert_eq!(
        body["height"],
        json!(2),
        "BuyDatasetAccess must commit at height 2"
    );

    // The receipt Xavier will trust comes from the node, via the same
    // verifier the sovereign gate uses.
    let receipt = fetch_access_receipt(&node.base_url, &dataset_id, buyer.account_hex())
        .await
        .expect("real on-chain receipt");
    assert!(receipt.dataset_id == dataset_id, "receipt dataset mismatch");
    assert!(
        receipt.buyer == buyer.account_hex(),
        "receipt buyer mismatch"
    );
    assert_eq!(receipt.content_hash, content_hash);
    assert_eq!(receipt.price_paid_swal, PRICE_MICRO);
    assert_eq!(receipt.purchased_at_height, 2);

    let buyer_client =
        MarketClient::new(&base, Signer::from_seed(BUYER_SEED)).expect("buyer client");
    let _market_receipt = buyer_client
        .record_receipt(&published.listing.id, buyer.wrap_public_hex())
        .await
        .expect("market receipt");

    // Grant creation asks the real node first; without the purchase above
    // the gate would refuse (403) and no wrapped key would be stored.
    let grant = publisher
        .create_grant(GrantOffer {
            listing_id: &published.listing.id,
            package_key: &dek,
            buyer: &buyer,
            expires_at_ms: now_ms() + 3_600_000,
            ephemeral_seed: [77u8; 32],
            nonce: [88u8; 12],
        })
        .await
        .expect("grant against real receipt");
    assert!(!grant.wrapped_key_hex.is_empty());

    let fetched = buyer_client.get_grant(&grant.id).await.expect("grant read");
    fetched
        .verify_signature()
        .expect("seller signed the key material");
    let released = buyer
        .unwrap(&fetched, now_ms())
        .expect("buyer unwraps the released key");
    assert_eq!(released, dek);

    // Verify the downloaded bytes against the node receipt, then decrypt.
    let blob_base = serve_pack(pack.clone()).await;
    let downloaded = reqwest::get(format!("{blob_base}/pack"))
        .await
        .expect("download pack")
        .bytes()
        .await
        .expect("download body");
    let entries =
        verify_and_open_pack_against_receipt(&downloaded, META, &receipt).expect("verified pack");
    assert_eq!(entries.len(), 1);
    let plaintext = crate::crypto::encryption::aes_decrypt(&entries[0].bytes, &dek)
        .expect("decrypt with the released key");
    assert_eq!(plaintext, payload);

    // A tampered body never reaches the pack parser.
    let mut tampered = downloaded.to_vec();
    let last = tampered.len() - 1;
    tampered[last] ^= 0xff;
    assert!(
        verify_and_open_pack_against_receipt(&tampered, META, &receipt).is_err(),
        "tampered pack must be refused against the real receipt"
    );
}
