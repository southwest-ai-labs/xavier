//! Regression tests for the sovereign DEK gate (`XAVIER_SWAL_CHAIN_RPC`).
//!
//! These exercise the real `/v2/marketplace/grants` routes over the real SQLite
//! store, with a controlled local TCP server standing in for `swal-node`. No
//! transaction is signed or broadcast and nothing leaves loopback.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant};

use ed25519_dalek::Signer as _;
use serde_json::{json, Value};
use xavier_market::{grant_signing_bytes, unwrap_key_as_buyer, wrap_key_for_buyer, Signer};

use super::*;
use crate::market_v2::swal_chain_gate::{self, montgomery_pubkey_hex};
use crate::market_v2::{mount, now_ms};

const DATASET_HEX: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const CONTENT_HEX: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const OTHER_HASH_HEX: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const OTHER_ACCOUNT_HEX: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const PACKAGE_KEY: &[u8] = b"super-secret-content-key-123456";

/// A one-shot HTTP server: replies with one queued response per request.
/// Non-blocking accept keeps a mis-asserted test from hanging the suite.
struct MockNode {
    url: String,
    requests: thread::JoinHandle<Vec<String>>,
}

impl MockNode {
    fn spawn(responses: Vec<(u16, String)>) -> Self {
        Self::spawn_with_grace(responses, Duration::from_secs(10))
    }

    /// Same as [`MockNode::spawn`] but the node thread gives up waiting for an
    /// expected request after `grace`. Use it in tests that prove *no* request
    /// is made: the join returns quickly instead of holding it for seconds.
    fn spawn_with_grace(responses: Vec<(u16, String)>, grace: Duration) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock node");
        let addr = listener.local_addr().expect("addr");
        listener.set_nonblocking(true).expect("nonblocking");
        let requests = thread::spawn(move || {
            let mut seen = Vec::new();
            let started = Instant::now();
            for (status, body) in responses {
                let deadline = Instant::now() + grace;
                loop {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let mut buf = [0u8; 4096];
                            let read = stream.read(&mut buf).unwrap_or(0);
                            seen.push(String::from_utf8_lossy(&buf[..read]).to_string());
                            let reason = match status {
                                200 => "OK",
                                404 => "Not Found",
                                _ => "Error",
                            };
                            let response = format!(
                                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n\
                                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(response.as_bytes());
                            let _ = stream.flush();
                            break;
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            if Instant::now() > deadline
                                || started.elapsed() > Duration::from_secs(20)
                            {
                                return seen;
                            }
                            thread::sleep(Duration::from_millis(1));
                        }
                        Err(_) => return seen,
                    }
                }
            }
            seen
        });
        Self {
            url: format!("http://{addr}"),
            requests,
        }
    }
}

fn granted_body(dataset: &str, buyer: &str, hash: &str) -> String {
    json!({
        "has_access": true,
        "receipt": {
            "dataset_id": dataset,
            "buyer": buyer,
            "purchased_at_height": 42,
            "price_paid_swal": 500_000_000u64,
            "content_hash": hash,
        }
    })
    .to_string()
}

fn denied_body() -> String {
    json!({"has_access": false, "receipt": null}).to_string()
}

fn hex_of(bytes: &[u8]) -> String {
    crate::crypto::hex_encode(bytes)
}

/// The X25519 secret that corresponds to an ed25519 seed: the clamped first
/// half of SHA-512(seed), the same scalar Ed25519 signs with.
fn x25519_secret_for_seed(seed: &[u8; 32]) -> [u8; 32] {
    use sha2::{Digest, Sha512};
    let digest = Sha512::digest(seed);
    let mut scalar = [0u8; 32];
    scalar.copy_from_slice(&digest[..32]);
    scalar[0] &= 248;
    scalar[31] &= 127;
    scalar[31] |= 64;
    scalar
}

struct Buyer {
    signer: Signer,
    account_hex: String,
    wrap_pubkey_hex: String,
    wrap_secret: [u8; 32],
}

fn buyer() -> Buyer {
    let seed = [55u8; 32];
    let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
    let account_hex = hex_of(signing.verifying_key().as_bytes());
    let secret = x25519_secret_for_seed(&seed);
    let public = x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(secret));
    Buyer {
        signer: Signer::from_seed(seed),
        account_hex,
        wrap_pubkey_hex: hex_of(public.as_bytes()),
        wrap_secret: secret,
    }
}

fn set_gate(url: Option<&str>) {
    match url {
        Some(url) => std::env::set_var(swal_chain_gate::RPC_ENV, url),
        None => std::env::remove_var(swal_chain_gate::RPC_ENV),
    }
}

/// A URL that refuses connections: bind a port, then drop the listener.
fn closed_port_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    format!("http://{addr}")
}

/// A node that accepts the TCP connection and then never answers. With a low
/// `XAVIER_SWAL_CHAIN_TIMEOUT_MS`, the verifier's read timeout is what fires.
struct SilentNode {
    url: String,
    stop: std::sync::mpsc::Sender<()>,
    handle: Option<thread::JoinHandle<()>>,
}

impl SilentNode {
    fn spawn() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind silent node");
        let addr = listener.local_addr().expect("addr");
        listener.set_nonblocking(true).expect("nonblocking");
        let (stop_tx, stop_rx) = std::sync::mpsc::channel();
        let handle = thread::spawn(move || {
            // Hold every accepted stream open and write nothing.
            let mut held = Vec::new();
            loop {
                if stop_rx.try_recv().is_ok() {
                    return;
                }
                match listener.accept() {
                    Ok((stream, _)) => held.push(stream),
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => return,
                }
            }
        });
        Self {
            url: format!("http://{addr}"),
            stop: stop_tx,
            handle: Some(handle),
        }
    }
}

impl Drop for SilentNode {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

async fn create_bound_listing(router: &axum::Router, dataset: &str, hash: &str) -> String {
    let body = json!({
        "seller_id": owner().public_key_hex(),
        "title": "Bound dataset",
        "license": "CC-BY-4.0",
        "price_credits": 25,
        "consent_ref": "consent-2026-10-07",
        "on_chain_dataset_id": dataset,
        "on_chain_content_hash": hash,
    });
    let (status, listing) = send(
        router,
        signed_request(
            &owner(),
            Method::POST,
            "/v2/marketplace/listings",
            Some(body),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "listing: {listing}");
    listing["id"].as_str().expect("listing id").to_string()
}

/// The same listing flow, without the on-chain binding.
async fn create_unbound_listing(router: &axum::Router) -> String {
    let body = json!({
        "seller_id": owner().public_key_hex(),
        "title": "Unbound dataset",
        "license": "CC-BY-4.0",
        "price_credits": 25,
        "consent_ref": "consent-2026-10-07",
    });
    let (status, listing) = send(
        router,
        signed_request(
            &owner(),
            Method::POST,
            "/v2/marketplace/listings",
            Some(body),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "listing: {listing}");
    listing["id"].as_str().expect("listing id").to_string()
}

/// Builds a signed grant body for `buyer` on `listing_id`.
fn grant_body(listing_id: &str, buyer: &Buyer) -> Value {
    grant_body_with_expiry(listing_id, buyer, now_ms() + 3_600_000)
}

fn grant_body_with_expiry(listing_id: &str, buyer: &Buyer, expires_at: i64) -> Value {
    let (wrapped, ephemeral, nonce) = wrap_key_for_buyer(
        PACKAGE_KEY,
        &hex_to_arr(&buyer.wrap_pubkey_hex),
        &[77u8; 32],
        &[88u8; 12],
    )
    .expect("wrap");
    let signing_bytes = grant_signing_bytes(
        listing_id,
        &buyer.wrap_pubkey_hex,
        &ephemeral,
        &wrapped,
        &nonce,
        expires_at,
    );
    let signature = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]).sign(&signing_bytes);
    json!({
        "listing_id": listing_id,
        "buyer_x25519_pubkey_hex": buyer.wrap_pubkey_hex,
        "buyer_chain_id_hex": buyer.account_hex,
        "ephemeral_pubkey_hex": ephemeral,
        "wrapped_key_hex": wrapped,
        "nonce_hex": nonce,
        "expires_at_ms": expires_at,
        "signature_hex": hex_of(&signature.to_bytes()),
    })
}

fn hex_to_arr(hex: &str) -> [u8; 32] {
    let bytes = crate::crypto::hex_decode(hex).expect("hex");
    bytes.try_into().expect("32 bytes")
}

async fn post_grant(router: &axum::Router, body: Value) -> (StatusCode, Value) {
    send(
        router,
        signed_request(&owner(), Method::POST, "/v2/marketplace/grants", Some(body)),
    )
    .await
}

#[tokio::test]
async fn fasec_unset_rpc_fails_closed_with_503_and_releases_nothing() {
    let _env = MarketEnv::with_flag(Some("beta"));
    set_gate(None);
    let router: axum::Router = mount(Router::new());
    let listing_id = create_bound_listing(&router, DATASET_HEX, CONTENT_HEX).await;

    let buyer = buyer();
    let (status, body) = post_grant(&router, grant_body(&listing_id, &buyer)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {body}");
    assert!(body.get("wrapped_key_hex").is_none());

    // No grant was stored behind the failed release.
    let (status, listed) = send(
        &router,
        signed_request(
            &buyer.signer,
            Method::GET,
            &format!("/v2/marketplace/grants?buyer_id={}", buyer.wrap_pubkey_hex),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list: {listed}");
    assert_eq!(listed, json!([]));
}

fn owner_actor() -> xavier_market::Actor {
    let headers = owner().sign("GET", "/test", now_ms(), b"");
    xavier_market::Actor::verify(
        &xavier_market::SignedRequest {
            public_key_hex: &headers.public_key_hex,
            signature_hex: &headers.signature_hex,
            timestamp_ms: headers.timestamp_ms,
            method: "GET",
            path: "/test",
            body: b"",
        },
        now_ms(),
    )
    .expect("owner actor")
}

/// Inserts a grant straight into the store (simulating a pre-gate legacy row)
/// bypassing the HTTP handler and its chain gate.
fn insert_grant_direct(listing_id: &str, buyer_wrap_hex: &str, expires_at: i64) -> String {
    let wrap_bytes = hex_to_arr(buyer_wrap_hex);
    let (wrapped, ephemeral, nonce) = wrap_key_for_buyer(
        PACKAGE_KEY,
        &wrap_bytes,
        &[77u8; 32],
        &[88u8; 12],
    )
    .expect("wrap");
    let signing_bytes = grant_signing_bytes(
        listing_id,
        buyer_wrap_hex,
        &ephemeral,
        &wrapped,
        &nonce,
        expires_at,
    );
    let signature = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]).sign(&signing_bytes);
    let db_path = std::env::var(crate::market_v2::DB_PATH_ENV).expect("db path");
    let store = xavier_market::MarketStore::open(
        std::path::Path::new(&db_path),
        xavier_market::MarketConfig::default(),
    )
    .expect("open store");
    store
        .create_access_grant(
            &owner_actor(),
            listing_id,
            buyer_wrap_hex,
            &ephemeral,
            &wrapped,
            &nonce,
            expires_at,
            &hex_of(&signature.to_bytes()),
        )
        .expect("direct grant")
        .id
}

#[tokio::test]
async fn valid_receipt_releases_the_key_to_the_linked_account() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    let node = MockNode::spawn(vec![
        (
            200,
            granted_body(DATASET_HEX, &buyer.account_hex, CONTENT_HEX),
        ),
        (
            200,
            granted_body(DATASET_HEX, &buyer.account_hex, CONTENT_HEX),
        ),
    ]);
    set_gate(Some(&node.url));
    let router: axum::Router = mount(Router::new());
    let listing_id = create_bound_listing(&router, DATASET_HEX, CONTENT_HEX).await;

    let (status, created) = post_grant(&router, grant_body(&listing_id, &buyer)).await;
    assert_eq!(status, StatusCode::CREATED, "grant: {created}");
    assert!(!created["wrapped_key_hex"].as_str().unwrap_or("").is_empty());
    let grant_id = created["id"].as_str().expect("grant id").to_string();

    let (status, fetched) = send(
        &router,
        signed_request(
            &buyer.signer,
            Method::GET,
            &format!("/v2/marketplace/grants/{grant_id}"),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "fetch: {fetched}");
    let grant: xavier_market::AccessGrant = serde_json::from_value(fetched).expect("grant");
    let plaintext = unwrap_key_as_buyer(&grant, &buyer.wrap_secret, grant.created_at_ms + 1)
        .expect("buyer decrypts the released key");
    assert_eq!(plaintext, PACKAGE_KEY);

    let requests = node.requests.join().expect("mock node");
    assert_eq!(requests.len(), 2);
    let expected = format!("/v1/marketplace/access/{DATASET_HEX}/{}", buyer.account_hex);
    assert!(
        requests[0].contains(&expected),
        "first query was not the receipt lookup: {}",
        requests[0]
    );
}

#[tokio::test]
async fn missing_receipt_denies_release_and_creates_no_grant() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    let node = MockNode::spawn(vec![(404, denied_body())]);
    set_gate(Some(&node.url));
    let router: axum::Router = mount(Router::new());
    let listing_id = create_bound_listing(&router, DATASET_HEX, CONTENT_HEX).await;

    let (status, body) = post_grant(&router, grant_body(&listing_id, &buyer)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");
    assert!(body.get("wrapped_key_hex").is_none());

    let (status, listed) = send(
        &router,
        signed_request(
            &buyer.signer,
            Method::GET,
            &format!("/v2/marketplace/grants?buyer_id={}", buyer.wrap_pubkey_hex),
            None,
        ),
    )
    .await;
    // The failed create left no grant behind (and the list makes no node call).
    assert_eq!(status, StatusCode::OK, "list: {listed}");
    assert_eq!(listed, json!([]));
    let requests = node.requests.join().expect("mock node");
    assert_eq!(requests.len(), 1);
}

#[tokio::test]
async fn content_hash_mismatch_denies_release() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    let node = MockNode::spawn(vec![(
        200,
        granted_body(DATASET_HEX, &buyer.account_hex, OTHER_HASH_HEX),
    )]);
    set_gate(Some(&node.url));
    let router: axum::Router = mount(Router::new());
    let listing_id = create_bound_listing(&router, DATASET_HEX, CONTENT_HEX).await;

    let (status, body) = post_grant(&router, grant_body(&listing_id, &buyer)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");
    let _ = node.requests.join();
}

#[tokio::test]
async fn buyer_mismatch_in_the_receipt_denies_release() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    let node = MockNode::spawn(vec![(
        200,
        granted_body(DATASET_HEX, OTHER_ACCOUNT_HEX, CONTENT_HEX),
    )]);
    set_gate(Some(&node.url));
    let router: axum::Router = mount(Router::new());
    let listing_id = create_bound_listing(&router, DATASET_HEX, CONTENT_HEX).await;

    let (status, body) = post_grant(&router, grant_body(&listing_id, &buyer)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");
    let _ = node.requests.join();
}

#[tokio::test]
async fn node_unavailable_fails_closed_with_503() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    set_gate(Some(&closed_port_url()));
    let router: axum::Router = mount(Router::new());
    let listing_id = create_bound_listing(&router, DATASET_HEX, CONTENT_HEX).await;

    let (status, body) = post_grant(&router, grant_body(&listing_id, &buyer)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {body}");
}

#[tokio::test]
async fn node_timeout_fails_closed_with_503() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    let node = SilentNode::spawn();
    // Low per-operation timeout: the node accepts but never sends a byte, so the
    // verifier's read timeout is the only way out. The gate deadline is
    // 3 × timeout + 0.5 s, so this stays well below the suite timeout.
    std::env::set_var(swal_chain_gate::TIMEOUT_ENV, "100");
    set_gate(Some(&node.url));
    let router: axum::Router = mount(Router::new());
    let listing_id = create_bound_listing(&router, DATASET_HEX, CONTENT_HEX).await;

    let started = Instant::now();
    let (status, body) = post_grant(&router, grant_body(&listing_id, &buyer)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {body}");
    assert!(body.get("wrapped_key_hex").is_none());
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the node-timeout path took {:?}; expected the verifier's read timeout to fire quickly",
        started.elapsed()
    );
}

#[tokio::test]
async fn node_down_is_503_on_grant_read_and_buyer_listing() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    // Create listing and grant with a live node, then query a dead node.
    let node = MockNode::spawn(vec![(
        200,
        granted_body(DATASET_HEX, &buyer.account_hex, CONTENT_HEX),
    )]);
    set_gate(Some(&node.url));
    let router: axum::Router = mount(Router::new());
    let listing_id = create_bound_listing(&router, DATASET_HEX, CONTENT_HEX).await;
    let (status, created) = post_grant(&router, grant_body(&listing_id, &buyer)).await;
    assert_eq!(status, StatusCode::CREATED, "grant: {created}");
    let grant_id = created["id"].as_str().expect("grant id").to_string();
    let _ = node.requests.join();

    set_gate(Some(&closed_port_url()));
    let gated: axum::Router = mount(Router::new());
    let (status, body) = send(
        &gated,
        signed_request(
            &buyer.signer,
            Method::GET,
            &format!("/v2/marketplace/grants/{grant_id}"),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "read: {body}");
    assert!(body.get("wrapped_key_hex").is_none());

    let uri = format!("/v2/marketplace/grants?buyer_id={}", buyer.wrap_pubkey_hex);
    let (status, body) = send(
        &gated,
        signed_request(&buyer.signer, Method::GET, &uri, None),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "list: {body}");
}

#[tokio::test]
async fn invalid_gate_configuration_fails_closed_without_unmounting_the_routes() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    // Non-loopback plaintext is rejected at config time; the gate stays closed
    // but the rest of the marketplace still answers.
    std::env::set_var(swal_chain_gate::RPC_ENV, "http://10.20.30.40:8545");
    let router: axum::Router = mount(Router::new());
    let listing_id = create_bound_listing(&router, DATASET_HEX, CONTENT_HEX).await;

    let (status, body) = post_grant(&router, grant_body(&listing_id, &buyer)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {body}");

    let (status, listing) = send(
        &router,
        json_request(
            Method::GET,
            &format!("/v2/marketplace/listings/{listing_id}"),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listing["on_chain_dataset_id"], DATASET_HEX);
}

#[tokio::test]
async fn another_account_cannot_fetch_a_grant_wrapped_for_someone_else() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    let node = MockNode::spawn(vec![(
        200,
        granted_body(DATASET_HEX, &buyer.account_hex, CONTENT_HEX),
    )]);
    set_gate(Some(&node.url));
    let router: axum::Router = mount(Router::new());
    let listing_id = create_bound_listing(&router, DATASET_HEX, CONTENT_HEX).await;
    let (status, created) = post_grant(&router, grant_body(&listing_id, &buyer)).await;
    assert_eq!(status, StatusCode::CREATED);
    let grant_id = created["id"].as_str().expect("grant id").to_string();

    let (status, body) = send(
        &router,
        signed_request(
            &stranger(),
            Method::GET,
            &format!("/v2/marketplace/grants/{grant_id}"),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");
    // The mismatch is refused before any node query.
    let requests = node.requests.join().expect("mock node");
    assert_eq!(requests.len(), 1);
}

#[tokio::test]
async fn pre_existing_grant_with_unlinked_wrap_key_is_never_released() {
    let _env = MarketEnv::with_flag(Some("beta"));
    set_gate(Some(&closed_port_url()));
    let router: axum::Router = mount(Router::new());
    let listing_id = create_owned_listing(&router).await;

    // A random X25519 key that is not any account's Montgomery form.
    let legacy_secret = x25519_dalek::StaticSecret::from([66u8; 32]);
    let legacy_public = x25519_dalek::PublicKey::from(&legacy_secret);
    let legacy_hex = hex_of(legacy_public.as_bytes());
    let expires_at = now_ms() + 3_600_000;
    let grant_id = insert_grant_direct(&listing_id, &legacy_hex, expires_at);

    // Rebuild the routes over the same store with the gate enabled.
    let url = closed_port_url();
    set_gate(Some(&url));
    let gated: axum::Router = mount(Router::new());
    let (status, body) = send(
        &gated,
        signed_request(
            &owner(),
            Method::GET,
            &format!("/v2/marketplace/grants/{grant_id}"),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");
    assert!(body.get("wrapped_key_hex").is_none());
}

#[tokio::test]
async fn listing_view_withholds_keys_and_rejects_impersonation() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    let node = MockNode::spawn(vec![(
        200,
        granted_body(DATASET_HEX, &buyer.account_hex, CONTENT_HEX),
    )]);
    set_gate(Some(&node.url));
    let router: axum::Router = mount(Router::new());
    let listing_id = create_bound_listing(&router, DATASET_HEX, CONTENT_HEX).await;
    let (status, _) = post_grant(&router, grant_body(&listing_id, &buyer)).await;
    assert_eq!(status, StatusCode::CREATED);

    let uri = format!("/v2/marketplace/grants?listing_id={listing_id}");
    let (status, listed) = send(&router, signed_request(&owner(), Method::GET, &uri, None)).await;
    assert_eq!(status, StatusCode::OK, "list: {listed}");
    let grants = listed.as_array().expect("array");
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0]["wrapped_key_hex"], "");
    assert_eq!(grants[0]["ephemeral_pubkey_hex"], "");
    assert_eq!(grants[0]["nonce_hex"], "");

    // Another identity cannot list the buyer's grants.
    let buyer_uri = format!("/v2/marketplace/grants?buyer_id={}", buyer.wrap_pubkey_hex);
    let (status, body) = send(
        &router,
        signed_request(&stranger(), Method::GET, &buyer_uri, None),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");
    let _ = node.requests.join();
}

#[tokio::test]
async fn buyer_list_releases_only_verified_grants() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    let node = MockNode::spawn(vec![
        (
            200,
            granted_body(DATASET_HEX, &buyer.account_hex, CONTENT_HEX),
        ),
        (
            200,
            granted_body(DATASET_HEX, &buyer.account_hex, CONTENT_HEX),
        ),
    ]);
    set_gate(Some(&node.url));
    let router: axum::Router = mount(Router::new());
    let listing_id = create_bound_listing(&router, DATASET_HEX, CONTENT_HEX).await;
    let (status, _) = post_grant(&router, grant_body(&listing_id, &buyer)).await;
    assert_eq!(status, StatusCode::CREATED);

    let uri = format!("/v2/marketplace/grants?buyer_id={}", buyer.wrap_pubkey_hex);
    let (status, listed) = send(
        &router,
        signed_request(&buyer.signer, Method::GET, &uri, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list: {listed}");
    let grants = listed.as_array().expect("array");
    assert_eq!(grants.len(), 1);
    assert!(!grants[0]["wrapped_key_hex"]
        .as_str()
        .unwrap_or("")
        .is_empty());
    let _ = node.requests.join();

    // Same request against a node that denies: metadata stays, key does not.
    let denying = MockNode::spawn(vec![(404, denied_body())]);
    set_gate(Some(&denying.url));
    let gated: axum::Router = mount(Router::new());
    let (status, listed) = send(
        &gated,
        signed_request(&buyer.signer, Method::GET, &uri, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list: {listed}");
    let grants = listed.as_array().expect("array");
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0]["wrapped_key_hex"], "");
    let _ = denying.requests.join();
}

#[test]
fn montgomery_pubkey_hex_matches_the_clamped_ed25519_scalar() {
    let buyer = buyer();
    assert_eq!(
        montgomery_pubkey_hex(&buyer.account_hex).unwrap(),
        buyer.wrap_pubkey_hex
    );
}

/// A node that only answers once the test releases it. The handler is inside
/// `gate.authorize` (a blocking call on `spawn_blocking`) while the test lands a
/// revoke or waits past the expiry, which is exactly the window the re-read
/// after the node round trip has to cover.
struct CoordinatedNode {
    url: String,
    reached: std::sync::mpsc::Receiver<()>,
    release: std::sync::mpsc::Sender<()>,
    requests: thread::JoinHandle<Vec<String>>,
}

impl CoordinatedNode {
    fn spawn(body: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind coordinated node");
        let addr = listener.local_addr().expect("addr");
        let (reached_tx, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let requests = thread::spawn(move || {
            let mut seen = Vec::new();
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 4096];
            let read = stream.read(&mut buf).unwrap_or(0);
            seen.push(String::from_utf8_lossy(&buf[..read]).to_string());
            let _ = reached_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(10));
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            seen
        });
        Self {
            url: format!("http://{addr}"),
            reached: reached_rx,
            release: release_tx,
            requests,
        }
    }
}

/// Creates a bound listing and one grant while a plain node answers the create.
/// Returns the grant id and the grant's expiry.
async fn create_grant_with_node(buyer: &Buyer, expires_at: i64) -> (String, String) {
    let node = MockNode::spawn(vec![(
        200,
        granted_body(DATASET_HEX, &buyer.account_hex, CONTENT_HEX),
    )]);
    set_gate(Some(&node.url));
    let router: axum::Router = mount(Router::new());
    let listing_id = create_bound_listing(&router, DATASET_HEX, CONTENT_HEX).await;
    let (status, created) = post_grant(
        &router,
        grant_body_with_expiry(&listing_id, buyer, expires_at),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "grant: {created}");
    let _ = node.requests.join();
    (
        listing_id,
        created["id"].as_str().expect("grant id").to_string(),
    )
}

#[tokio::test]
async fn revoke_during_the_node_round_trip_withholds_the_key() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    let (_, grant_id) = create_grant_with_node(&buyer, now_ms() + 3_600_000).await;

    let CoordinatedNode {
        url,
        reached,
        release,
        requests,
    } = CoordinatedNode::spawn(granted_body(DATASET_HEX, &buyer.account_hex, CONTENT_HEX));
    set_gate(Some(&url));
    let gated: axum::Router = mount(Router::new());

    let uri = format!("/v2/marketplace/grants/{grant_id}");
    let request = signed_request(&buyer.signer, Method::GET, &uri, None);
    let reader = gated.clone();
    let fetch = tokio::spawn(async move { send(&reader, request).await });

    tokio::task::spawn_blocking(move || reached.recv().expect("node reached"))
        .await
        .expect("join reach signal");

    let revoke_uri = format!("/v2/marketplace/grants/{grant_id}/revoke");
    let (status, revoked) = send(
        &gated,
        signed_request(&owner(), Method::POST, &revoke_uri, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "revoke: {revoked}");
    assert!(revoked["revoked_at_ms"].is_i64());

    release.send(()).expect("release the node");
    let (status, fetched) = fetch.await.expect("fetch task");
    assert_eq!(status, StatusCode::OK, "fetch: {fetched}");
    assert!(fetched["revoked_at_ms"].is_i64());
    assert_eq!(
        fetched["wrapped_key_hex"], "",
        "a positive receipt must not revive a revoked grant"
    );
    assert_eq!(fetched["ephemeral_pubkey_hex"], "");
    let _ = requests.join();
}

// T2/M-1: expiry needs no post-await store re-read, because the pre-await
// snapshot already carries `expires_at_ms`; what it *does* need is the fresh
// `now_ms()` used by `sanitized_if_inactive` after the await. These two tests
// pin that clock: with the pre-await `now` reused, a grant that expires while
// the node is parked would be returned with its key. The revocation tests below
// pin the re-read itself (`revoked_at_ms` is absent from the snapshot).
//
// Margins are deliberately wide: the handler gets 5 s to reach the node, then
// the node is parked until expiry plus 500 ms, and the verifier timeout is
// raised to 10 s so the parked response is not cut off. The `recv_timeout`
// turns a missed node call into an explicit failure instead of a hung test,
// which is what made the old version flaky under load.

#[tokio::test]
async fn expiry_during_the_node_round_trip_uses_a_fresh_clock() {
    let _env = MarketEnv::with_flag(Some("beta"));
    // The node is parked past the expiry; a 10 s verifier timeout keeps its
    // read from being cut off before the response is released.
    std::env::set_var(swal_chain_gate::TIMEOUT_ENV, "10000");
    let buyer = buyer();
    let expires_at = now_ms() + 5_000;
    let (_, grant_id) = create_grant_with_node(&buyer, expires_at).await;

    let CoordinatedNode {
        url,
        reached,
        release,
        requests,
    } = CoordinatedNode::spawn(granted_body(DATASET_HEX, &buyer.account_hex, CONTENT_HEX));
    set_gate(Some(&url));
    let gated: axum::Router = mount(Router::new());

    let uri = format!("/v2/marketplace/grants/{grant_id}");
    let request = signed_request(&buyer.signer, Method::GET, &uri, None);
    let reader = gated.clone();
    let fetch = tokio::spawn(async move { send(&reader, request).await });

    // Reaching the node proves the handler read the grant while it was active.
    tokio::task::spawn_blocking(move || {
        reached
            .recv_timeout(Duration::from_secs(10))
            .expect("handler did not query the node: the grant expired before the first read")
    })
    .await
    .expect("join reach signal");

    // Park until the grant expires, with 500 ms of slack.
    let wait = (expires_at - now_ms()).max(0) as u64 + 500;
    tokio::time::sleep(Duration::from_millis(wait)).await;
    assert!(
        now_ms() > expires_at,
        "the parked node did not outlive the grant"
    );

    release.send(()).expect("release the node");
    let (status, fetched) = fetch.await.expect("fetch task");
    assert_eq!(status, StatusCode::OK, "fetch: {fetched}");
    assert_eq!(
        fetched["wrapped_key_hex"], "",
        "the post-await sanitization reused the pre-await clock"
    );
    assert_eq!(fetched["ephemeral_pubkey_hex"], "");
    assert_eq!(fetched["nonce_hex"], "");
    let _ = requests.join();
}

#[tokio::test]
async fn expiry_during_the_list_round_trip_uses_a_fresh_clock() {
    let _env = MarketEnv::with_flag(Some("beta"));
    // Same 10 s verifier timeout as the single-read test.
    std::env::set_var(swal_chain_gate::TIMEOUT_ENV, "10000");
    let buyer = buyer();
    let expires_at = now_ms() + 5_000;
    let (_, _grant_id) = create_grant_with_node(&buyer, expires_at).await;

    let CoordinatedNode {
        url,
        reached,
        release,
        requests,
    } = CoordinatedNode::spawn(granted_body(DATASET_HEX, &buyer.account_hex, CONTENT_HEX));
    set_gate(Some(&url));
    let gated: axum::Router = mount(Router::new());

    let uri = format!("/v2/marketplace/grants?buyer_id={}", buyer.wrap_pubkey_hex);
    let request = signed_request(&buyer.signer, Method::GET, &uri, None);
    let reader = gated.clone();
    let listed = tokio::spawn(async move { send(&reader, request).await });

    tokio::task::spawn_blocking(move || {
        reached
            .recv_timeout(Duration::from_secs(10))
            .expect("handler did not query the node: the grant expired before the first read")
    })
    .await
    .expect("join reach signal");

    // Park until the grant expires, with 500 ms of slack.
    let wait = (expires_at - now_ms()).max(0) as u64 + 500;
    tokio::time::sleep(Duration::from_millis(wait)).await;
    assert!(
        now_ms() > expires_at,
        "the parked node did not outlive the grant"
    );

    release.send(()).expect("release the node");
    let (status, body) = listed.await.expect("list task");
    assert_eq!(status, StatusCode::OK, "list: {body}");
    let grants = body.as_array().expect("array");
    assert_eq!(grants.len(), 1);
    assert_eq!(
        grants[0]["wrapped_key_hex"], "",
        "the list reused the pre-await clock"
    );
    assert_eq!(grants[0]["ephemeral_pubkey_hex"], "");
    assert_eq!(grants[0]["nonce_hex"], "");
    let _ = requests.join();
}

#[tokio::test]
async fn revoke_during_the_list_round_trip_withholds_the_key() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    let (_, grant_id) = create_grant_with_node(&buyer, now_ms() + 3_600_000).await;

    let CoordinatedNode {
        url,
        reached,
        release,
        requests,
    } = CoordinatedNode::spawn(granted_body(DATASET_HEX, &buyer.account_hex, CONTENT_HEX));
    set_gate(Some(&url));
    let gated: axum::Router = mount(Router::new());

    let uri = format!("/v2/marketplace/grants?buyer_id={}", buyer.wrap_pubkey_hex);
    let request = signed_request(&buyer.signer, Method::GET, &uri, None);
    let reader = gated.clone();
    let listed = tokio::spawn(async move { send(&reader, request).await });

    tokio::task::spawn_blocking(move || reached.recv().expect("node reached"))
        .await
        .expect("join reach signal");

    let revoke_uri = format!("/v2/marketplace/grants/{grant_id}/revoke");
    let (status, revoked) = send(
        &gated,
        signed_request(&owner(), Method::POST, &revoke_uri, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "revoke: {revoked}");

    release.send(()).expect("release the node");
    let (status, body) = listed.await.expect("list task");
    assert_eq!(status, StatusCode::OK, "list: {body}");
    let grants = body.as_array().expect("array");
    assert_eq!(grants.len(), 1);
    assert!(grants[0]["revoked_at_ms"].is_i64());
    assert_eq!(grants[0]["wrapped_key_hex"], "");
    let _ = requests.join();
}

#[tokio::test]
async fn audit_log_never_exposes_grant_key_material() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    let node = MockNode::spawn(vec![(
        200,
        granted_body(DATASET_HEX, &buyer.account_hex, CONTENT_HEX),
    )]);
    set_gate(Some(&node.url));
    let router: axum::Router = mount(Router::new());
    let listing_id = create_bound_listing(&router, DATASET_HEX, CONTENT_HEX).await;

    let (status, created) = post_grant(&router, grant_body(&listing_id, &buyer)).await;
    assert_eq!(status, StatusCode::CREATED, "grant: {created}");
    let wrapped = created["wrapped_key_hex"]
        .as_str()
        .expect("wrapped")
        .to_string();
    let ephemeral = created["ephemeral_pubkey_hex"]
        .as_str()
        .expect("ephemeral")
        .to_string();
    let nonce = created["nonce_hex"].as_str().expect("nonce").to_string();
    assert!(!wrapped.is_empty() && !ephemeral.is_empty() && !nonce.is_empty());

    // The audit route takes no actor signature: anything it returns is public.
    let (status, audit) = send(
        &router,
        json_request(Method::GET, "/v2/marketplace/audit", None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "audit: {audit}");
    let raw = audit.to_string();
    for secret in [&wrapped, &ephemeral, &nonce] {
        assert!(
            !raw.contains(secret.as_str()),
            "audit leaked key material: {secret}"
        );
    }

    let record = audit
        .as_array()
        .expect("records")
        .iter()
        .find(|record| {
            record["entry_json"]
                .as_str()
                .is_some_and(|json| json.contains("\"kind\":\"grant\""))
        })
        .expect("grant audit record");
    let entry: Value = serde_json::from_str(
        record["entry_json"]
            .as_str()
            .expect("entry_json is a string"),
    )
    .expect("entry json");
    assert_eq!(entry["entry"]["listing_id"], listing_id);
    assert_eq!(entry["entry"]["wrapped_key_hex"], "");
    assert_eq!(entry["entry"]["ephemeral_pubkey_hex"], "");
    assert_eq!(entry["entry"]["nonce_hex"], "");
    let _ = node.requests.join();
}

#[tokio::test]
async fn grant_read_denied_by_the_node_releases_nothing() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    let node = MockNode::spawn(vec![
        (
            200,
            granted_body(DATASET_HEX, &buyer.account_hex, CONTENT_HEX),
        ),
        (404, denied_body()),
    ]);
    set_gate(Some(&node.url));
    let router: axum::Router = mount(Router::new());
    let listing_id = create_bound_listing(&router, DATASET_HEX, CONTENT_HEX).await;

    let (status, created) = post_grant(&router, grant_body(&listing_id, &buyer)).await;
    assert_eq!(status, StatusCode::CREATED, "grant: {created}");
    let grant_id = created["id"].as_str().expect("grant id");

    let (status, fetched) = send(
        &router,
        signed_request(
            &buyer.signer,
            Method::GET,
            &format!("/v2/marketplace/grants/{grant_id}"),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "read: {fetched}");
    assert!(
        fetched.get("wrapped_key_hex").is_none(),
        "denied read returned a body with key fields: {fetched}"
    );
    let _ = node.requests.join();
}

#[tokio::test]
async fn create_without_chain_id_is_rejected_before_the_node() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    // One queued response so a stray node call is observable: with an empty
    // queue the mock returns immediately and `requests.is_empty()` proves nothing.
    let node = MockNode::spawn(vec![(
        200,
        granted_body(DATASET_HEX, &buyer.account_hex, CONTENT_HEX),
    )]);
    set_gate(Some(&node.url));
    let router: axum::Router = mount(Router::new());
    let listing_id = create_bound_listing(&router, DATASET_HEX, CONTENT_HEX).await;

    let mut body = grant_body(&listing_id, &buyer);
    body.as_object_mut()
        .expect("object")
        .remove("buyer_chain_id_hex");

    let (status, out) = post_grant(&router, body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {out}");
    let requests = node.requests.join().expect("mock node");
    assert!(
        requests.is_empty(),
        "rejected request still queried the node: {requests:?}"
    );
}

#[tokio::test]
async fn create_with_a_wrap_key_not_derived_from_the_account_is_403() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    let node = MockNode::spawn_with_grace(
        vec![(
            200,
            granted_body(DATASET_HEX, &buyer.account_hex, CONTENT_HEX),
        )],
        Duration::from_millis(300),
    );
    set_gate(Some(&node.url));
    let router: axum::Router = mount(Router::new());
    let listing_id = create_bound_listing(&router, DATASET_HEX, CONTENT_HEX).await;

    // Correct `AccountId`, but the grant is wrapped to an X25519 key that is not
    // its Montgomery form. The signatures are valid; the identity link is not.
    let unrelated_secret = x25519_dalek::StaticSecret::from([66u8; 32]);
    let unrelated_public = x25519_dalek::PublicKey::from(&unrelated_secret);
    let unrelated_hex = hex_of(unrelated_public.as_bytes());
    assert_ne!(
        unrelated_hex,
        montgomery_pubkey_hex(&buyer.account_hex).unwrap()
    );
    let expires_at = now_ms() + 3_600_000;
    let (wrapped, ephemeral, nonce) = wrap_key_for_buyer(
        PACKAGE_KEY,
        unrelated_public.as_bytes(),
        &[77u8; 32],
        &[88u8; 12],
    )
    .expect("wrap");
    let signing_bytes = grant_signing_bytes(
        &listing_id,
        &unrelated_hex,
        &ephemeral,
        &wrapped,
        &nonce,
        expires_at,
    );
    let signature = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]).sign(&signing_bytes);

    let (status, out) = post_grant(
        &router,
        json!({
            "listing_id": listing_id,
            "buyer_x25519_pubkey_hex": unrelated_hex,
            "buyer_chain_id_hex": buyer.account_hex,
            "ephemeral_pubkey_hex": ephemeral,
            "wrapped_key_hex": wrapped,
            "nonce_hex": nonce,
            "expires_at_ms": expires_at,
            "signature_hex": hex_of(&signature.to_bytes()),
        }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body: {out}");
    assert!(out.get("wrapped_key_hex").is_none());
    let requests = node.requests.join().expect("mock node");
    assert!(
        requests.is_empty(),
        "an unlinked wrap key still queried the node: {requests:?}"
    );
}

#[tokio::test]
async fn unbound_listing_releases_nothing_under_the_gate() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    let node = MockNode::spawn(vec![(
        200,
        granted_body(DATASET_HEX, &buyer.account_hex, CONTENT_HEX),
    )]);
    set_gate(Some(&node.url));
    let router: axum::Router = mount(Router::new());

    let listing_id = create_unbound_listing(&router).await;

    let (status, out) = post_grant(&router, grant_body(&listing_id, &buyer)).await;
    assert_eq!(status, StatusCode::CONFLICT, "body: {out}");
    let requests = node.requests.join().expect("mock node");
    assert!(
        requests.is_empty(),
        "unbound listing still queried the node: {requests:?}"
    );
}

#[tokio::test]
async fn unbound_listing_read_is_409_and_releases_nothing() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    // A pre-gate grant on a listing that never had a binding (inserted directly).
    set_gate(None);
    let router: axum::Router = mount(Router::new());
    let listing_id = create_unbound_listing(&router).await;
    let grant_id = insert_grant_direct(&listing_id, &buyer.wrap_pubkey_hex, now_ms() + 3_600_000);

    // A live node would say yes; the missing binding must be refused before it.
    let node = MockNode::spawn_with_grace(
        vec![(
            200,
            granted_body(DATASET_HEX, &buyer.account_hex, CONTENT_HEX),
        )],
        Duration::from_millis(300),
    );
    set_gate(Some(&node.url));
    let gated: axum::Router = mount(Router::new());
    let (status, body) = send(
        &gated,
        signed_request(
            &buyer.signer,
            Method::GET,
            &format!("/v2/marketplace/grants/{grant_id}"),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "read: {body}");
    assert!(body.get("wrapped_key_hex").is_none());
    let requests = node.requests.join().expect("mock node");
    assert!(
        requests.is_empty(),
        "an unbound listing still queried the node: {requests:?}"
    );

    // The per-buyer listing keeps 200 and withholds the key.
    let (status, listed) = send(
        &gated,
        signed_request(
            &buyer.signer,
            Method::GET,
            &format!("/v2/marketplace/grants?buyer_id={}", buyer.wrap_pubkey_hex),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list: {listed}");
    let grants = listed.as_array().expect("array");
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0]["wrapped_key_hex"], "");
    assert_eq!(grants[0]["ephemeral_pubkey_hex"], "");
    assert_eq!(grants[0]["nonce_hex"], "");
}

#[tokio::test]
async fn legacy_audit_rows_with_key_material_are_redacted_and_the_chain_still_verifies() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    let node = MockNode::spawn(vec![(
        200,
        granted_body(DATASET_HEX, &buyer.account_hex, CONTENT_HEX),
    )]);
    set_gate(Some(&node.url));
    let router: axum::Router = mount(Router::new());
    let listing_id = create_bound_listing(&router, DATASET_HEX, CONTENT_HEX).await;

    let (status, created) = post_grant(&router, grant_body(&listing_id, &buyer)).await;
    assert_eq!(status, StatusCode::CREATED, "grant: {created}");
    let wrapped = created["wrapped_key_hex"]
        .as_str()
        .expect("wrapped")
        .to_string();

    // Reproduce a row written before the write-side fix: append the full grant
    // straight to the chain, so the stored hash matches the stored JSON and
    // `verify` must still pass.
    let db_path = std::env::var(crate::market_v2::DB_PATH_ENV).expect("db path");
    let legacy = xavier_market::MarketStore::open(
        std::path::Path::new(&db_path),
        xavier_market::MarketConfig::default(),
    )
    .expect("open the same store");
    legacy
        .audit()
        .append("grant", &created)
        .expect("append a legacy grant row");

    let (status, audit) = send(
        &router,
        json_request(Method::GET, "/v2/marketplace/audit", None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "audit: {audit}");
    assert!(
        !audit.to_string().contains(&wrapped),
        "a pre-fix audit row still exposes the wrapped key"
    );

    let (status, verify) = send(
        &router,
        json_request(Method::GET, "/v2/marketplace/audit/verify", None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "verify: {verify}");
    assert_eq!(verify["verified"], true, "verify: {verify}");
    let _ = node.requests.join();
}

#[tokio::test]
async fn a_non_seller_cannot_trigger_the_chain_query() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = buyer();
    let node = MockNode::spawn(vec![(
        200,
        granted_body(DATASET_HEX, &buyer.account_hex, CONTENT_HEX),
    )]);
    set_gate(Some(&node.url));
    let router: axum::Router = mount(Router::new());
    let listing_id = create_bound_listing(&router, DATASET_HEX, CONTENT_HEX).await;

    let (status, out) = send(
        &router,
        signed_request(
            &stranger(),
            Method::POST,
            "/v2/marketplace/grants",
            Some(grant_body(&listing_id, &buyer)),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body: {out}");
    let requests = node.requests.join().expect("mock node");
    assert!(
        requests.is_empty(),
        "a non-seller forced a node query: {requests:?}"
    );
}
