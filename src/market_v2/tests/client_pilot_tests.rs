//! End-to-end local pilot for Xavier Market + SWAL Chain.
//!
//! The three pieces that had no client are exercised here through the real
//! HTTP route and the real client in [`crate::market_v2::client`]:
//!
//! 1. the seller hashes the pack it sells and publishes the listing binding;
//! 2. the buyer records the receipt and signs every key-reading request with
//!    the same ed25519 account whose Montgomery form is the wrap key;
//! 3. the buyer recomputes the content hash over the downloaded bytes and only
//!    then opens the pack and decrypts the payload with the released DEK.
//!
//! Nothing leaves loopback and nothing is signed for a real chain: `swal-node`
//! is a stub that echoes the receipt a node would return, and the pack bytes
//! come from a loopback blob stub. No funds exist anywhere in this flow.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

use axum::{routing::get, Router};
use serde_json::json;
use xavier_market::{write_pack, License, NewListing, PackEntry, Signer};

use crate::market_v2::client::{
    fetch_access_receipt, pack_content_hash, verify_and_open_pack,
    verify_and_open_pack_against_receipt, BuyerIdentity, ClientError, GrantOffer, MarketClient,
    PackIntegrityError, PackListing,
};
use crate::market_v2::swal_chain_gate;
use crate::market_v2::{mount, now_ms};

use super::*;

const META: &str = r#"{"v":1,"app":"xavier-market-pilot"}"#;

fn granted_body(dataset: &str, buyer: &str, hash: &str) -> String {
    json!({
        "has_access": true,
        "receipt": {
            "dataset_id": dataset,
            "buyer": buyer,
            "purchased_at_height": 7,
            "price_paid_swal": 1_000_000u64,
            "content_hash": hash,
        }
    })
    .to_string()
}

fn set_gate(url: Option<&str>) {
    match url {
        Some(url) => std::env::set_var(swal_chain_gate::RPC_ENV, url),
        None => std::env::remove_var(swal_chain_gate::RPC_ENV),
    }
}

/// A one-response-per-request `swal-node` stub on loopback.
struct ChainStub {
    url: String,
    requests: thread::JoinHandle<Vec<String>>,
}

impl ChainStub {
    fn spawn(responses: Vec<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind chain stub");
        let addr = listener.local_addr().expect("addr");
        let requests = thread::spawn(move || {
            let mut seen = Vec::new();
            for body in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let read = stream.read(&mut buf).unwrap_or(0);
                seen.push(String::from_utf8_lossy(&buf[..read]).to_string());
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
            seen
        });
        Self {
            url: format!("http://{addr}"),
            requests,
        }
    }
}

/// A loopback blob stub that serves the pack bytes the seller distributes.
struct PackBlob {
    url: String,
}

impl PackBlob {
    async fn spawn(bytes: Vec<u8>) -> Self {
        let app = Router::new().route(
            "/pack",
            get(move || {
                let bytes = bytes.clone();
                async move { bytes }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind blob");
        let addr = listener.local_addr().expect("blob addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            url: format!("http://{addr}"),
        }
    }
}

/// Mounts the market router behind a real loopback socket and returns its base URL.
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

/// The fixture the seller sells: a pack whose only entry is the payload
/// encrypted with the DEK that the grant will release.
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
async fn publish_receipt_grant_and_local_decrypt_end_to_end() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = BuyerIdentity::from_seed([55u8; 32]).expect("buyer identity");
    let dek = [0x2au8; 32];
    let payload = b"pilot confidential payload".to_vec();
    let pack = pack_fixture(&payload, &dek);

    // The seller knows the dataset id only after listing it on chain. The pilot
    // derives it from the content, so the stub and the listing agree.
    let content_hash = pack_content_hash(&pack, META);
    let dataset_id = crate::market_v2::client::pilot_dataset_id(
        &content_hash,
        &Signer::from_seed([7u8; 32]).public_key_hex(),
    );

    // One receipt lookup for the grant create, one for the grant read, and one
    // for the buyer's own pack check.
    let chain = ChainStub::spawn(vec![
        granted_body(&dataset_id, buyer.account_hex(), &content_hash),
        granted_body(&dataset_id, buyer.account_hex(), &content_hash),
        granted_body(&dataset_id, buyer.account_hex(), &content_hash),
    ]);
    set_gate(Some(&chain.url));
    let base = serve_market().await;

    let publisher = MarketClient::new(&base, Signer::from_seed([7u8; 32])).expect("publisher");
    let published = publisher
        .publish_pack_listing(PackListing {
            title: "Pilot dataset",
            license: License::CcBy40,
            price_credits: 25,
            consent_ref: Some("consent-2026-12-07"),
            pack_bytes: &pack,
            meta_utf8: META,
            dataset_id_hex: None,
        })
        .await
        .expect("publish");
    assert_eq!(published.content_hash, content_hash);
    assert_eq!(published.dataset_id, dataset_id);
    assert_eq!(
        published.listing.on_chain_content_hash.as_deref(),
        Some(content_hash.as_str())
    );

    let buyer_client =
        MarketClient::new(&base, Signer::from_seed([55u8; 32])).expect("buyer client");
    let receipt = buyer_client
        .record_receipt(&published.listing.id, buyer.wrap_public_hex())
        .await
        .expect("receipt");
    assert_eq!(receipt.listing_id, published.listing.id);
    assert_eq!(receipt.buyer_id, buyer.wrap_public_hex());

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
        .expect("grant");
    assert!(!grant.wrapped_key_hex.is_empty());

    // The buyer reads the seller-signed binding from the listing, not from a
    // local variable, so the hash it verifies is the published one.
    let listing = buyer_client
        .get_listing(&published.listing.id)
        .await
        .expect("listing");
    let expected_hash = listing
        .on_chain_content_hash
        .clone()
        .expect("listing carries a content hash");
    assert_eq!(
        listing.on_chain_dataset_id.as_deref(),
        Some(dataset_id.as_str())
    );

    let fetched = buyer_client.get_grant(&grant.id).await.expect("grant read");
    fetched
        .verify_signature()
        .expect("seller signed the key material");
    let released = buyer
        .unwrap(&fetched, now_ms())
        .expect("buyer unwraps the released key");
    assert_eq!(released, dek);

    // Download the pack over loopback and verify the bytes against the receipt
    // the buyer read from the node, not against the listing the market served.
    let receipt = fetch_access_receipt(&chain.url, &dataset_id, buyer.account_hex())
        .await
        .expect("on-chain receipt");
    assert_eq!(receipt.content_hash, expected_hash);
    let blob = PackBlob::spawn(pack.clone()).await;
    let downloaded = reqwest::get(format!("{}/pack", blob.url))
        .await
        .expect("download")
        .bytes()
        .await
        .expect("download body");
    let entries =
        verify_and_open_pack_against_receipt(&downloaded, META, &receipt).expect("verified pack");
    let plaintext = crate::crypto::encryption::aes_decrypt(&entries[0].bytes, &dek)
        .expect("decrypt with the released key");
    assert_eq!(plaintext, payload);

    // A tampered body never reaches the pack parser.
    let mut tampered = downloaded.to_vec();
    let last = tampered.len() - 1;
    tampered[last] ^= 0xff;
    assert!(matches!(
        verify_and_open_pack_against_receipt(&tampered, META, &receipt),
        Err(PackIntegrityError::ContentHashMismatch { .. })
    ));

    let requests = chain.requests.join().expect("chain stub");
    assert_eq!(requests.len(), 3);
    let expected_path = format!(
        "/v1/marketplace/access/{dataset_id}/{}",
        buyer.account_hex()
    );
    assert!(requests.iter().all(|req| req.contains(&expected_path)));
}

#[tokio::test]
async fn another_account_cannot_read_the_released_key() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let buyer = BuyerIdentity::from_seed([55u8; 32]).expect("buyer identity");
    let dek = [0x2au8; 32];
    let pack = pack_fixture(b"payload", &dek);
    let content_hash = pack_content_hash(&pack, META);
    let dataset_id = crate::market_v2::client::pilot_dataset_id(
        &content_hash,
        &Signer::from_seed([7u8; 32]).public_key_hex(),
    );

    // Only the create queries the node; the stranger is refused before that.
    let chain = ChainStub::spawn(vec![granted_body(
        &dataset_id,
        buyer.account_hex(),
        &content_hash,
    )]);
    set_gate(Some(&chain.url));
    let base = serve_market().await;

    let publisher = MarketClient::new(&base, Signer::from_seed([7u8; 32])).expect("publisher");
    let published = publisher
        .publish_pack_listing(PackListing {
            title: "Pilot dataset",
            license: License::CcBy40,
            price_credits: 25,
            consent_ref: Some("consent-2026-12-07"),
            pack_bytes: &pack,
            meta_utf8: META,
            dataset_id_hex: Some(dataset_id.as_str()),
        })
        .await
        .expect("publish");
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
        .expect("grant");

    let stranger = MarketClient::new(&base, Signer::from_seed([9u8; 32])).expect("stranger");
    let error = stranger.get_grant(&grant.id).await.expect_err("refused");
    assert!(
        matches!(error, ClientError::Status { status: 403, .. }),
        "unexpected error: {error}"
    );
    let _ = chain.requests.join();
}

#[tokio::test]
async fn gate_off_keeps_the_unbound_listing_and_grant_flow_working() {
    let _env = MarketEnv::with_flag(Some("beta"));
    set_gate(None);
    let base = serve_market().await;

    let dek = [0x2au8; 32];
    let buyer = BuyerIdentity::from_seed([55u8; 32]).expect("buyer identity");
    let publisher = MarketClient::new(&base, Signer::from_seed([7u8; 32])).expect("publisher");
    let listing = publisher
        .create_listing(
            NewListing {
                seller_id: publisher.account_hex(),
                title: "Unbound listing".to_string(),
                license: License::CcBy40,
                price_credits: 25,
                on_chain_dataset_id: None,
                on_chain_content_hash: None,
            },
            Some("consent-2026-12-07"),
        )
        .await
        .expect("listing");
    assert!(listing.on_chain_content_hash.is_none());

    let grant = publisher
        .create_grant(GrantOffer {
            listing_id: &listing.id,
            package_key: &dek,
            buyer: &buyer,
            expires_at_ms: now_ms() + 3_600_000,
            ephemeral_seed: [77u8; 32],
            nonce: [88u8; 12],
        })
        .await
        .expect("grant");

    // The buyer still signs, and the gate-off server simply does not ask.
    let buyer_client =
        MarketClient::new(&base, Signer::from_seed([55u8; 32])).expect("buyer client");
    let fetched = buyer_client.get_grant(&grant.id).await.expect("grant read");
    assert_eq!(buyer.unwrap(&fetched, now_ms()).expect("unwrap"), dek);

    let listed = buyer_client
        .list_grants_for_buyer(buyer.wrap_public_hex())
        .await
        .expect("list");
    assert_eq!(listed.len(), 1);
    assert!(!listed[0].wrapped_key_hex.is_empty());
}

#[test]
fn client_transport_policy_rejects_plaintext_remote_markets() {
    let error = MarketClient::new("http://10.20.30.40:8000", Signer::from_seed([1u8; 32]))
        .err()
        .expect("remote plaintext must be refused");
    assert!(matches!(error, ClientError::InvalidBaseUrl(_)));
    assert!(
        MarketClient::new("https://market.example", Signer::from_seed([1u8; 32])).is_ok(),
        "https with rustls is accepted"
    );
}

/// M2: the client must anchor to the chain receipt, not to the market server.
///
/// A compromised market can serve a listing and a pack that agree with each
/// other but not with the chain. The listing-only check opens that pack; the
/// receipt read from `swal-node` refuses it, and opens the same pack when the
/// receipt names its hash.
#[tokio::test]
async fn a_coherent_listing_and_pack_are_refused_when_the_receipt_disagrees() {
    let _env = MarketEnv::with_flag(Some("beta"));
    set_gate(None);
    let base = serve_market().await;

    let buyer = BuyerIdentity::from_seed([55u8; 32]).expect("buyer identity");
    let dek = [0x2au8; 32];
    let payload = b"content the compromised market wants to swap".to_vec();
    let pack = pack_fixture(&payload, &dek);

    let publisher = MarketClient::new(&base, Signer::from_seed([7u8; 32])).expect("publisher");
    let published = publisher
        .publish_pack_listing(PackListing {
            title: "Coherent but off-chain dataset",
            license: License::CcBy40,
            price_credits: 25,
            consent_ref: Some("consent-2026-12-08"),
            pack_bytes: &pack,
            meta_utf8: META,
            dataset_id_hex: None,
        })
        .await
        .expect("publish");
    let listing = publisher
        .get_listing(&published.listing.id)
        .await
        .expect("listing");
    let listing_hash = listing
        .on_chain_content_hash
        .as_deref()
        .expect("listing carries a content hash");

    // What the server alone can prove: its own listing and pack agree.
    assert!(
        verify_and_open_pack(&pack, META, listing_hash).is_ok(),
        "the listing-only path accepts the coherent pair"
    );

    // The chain recorded another content hash for the same dataset.
    let chain_hash = pack_content_hash(&pack, "content the chain actually recorded");
    assert_ne!(chain_hash, listing_hash);
    let chain = ChainStub::spawn(vec![granted_body(
        &published.dataset_id,
        buyer.account_hex(),
        &chain_hash,
    )]);
    let receipt = fetch_access_receipt(&chain.url, &published.dataset_id, buyer.account_hex())
        .await
        .expect("on-chain receipt");
    assert_eq!(receipt.content_hash, chain_hash);
    assert!(
        matches!(
            verify_and_open_pack_against_receipt(&pack, META, &receipt),
            Err(PackIntegrityError::ContentHashMismatch { .. })
        ),
        "a receipt with another content hash must refuse the pack"
    );

    // Positive control: the same pack opens when the receipt names its hash.
    let agreeing = ChainStub::spawn(vec![granted_body(
        &published.dataset_id,
        buyer.account_hex(),
        &published.content_hash,
    )]);
    let receipt = fetch_access_receipt(&agreeing.url, &published.dataset_id, buyer.account_hex())
        .await
        .expect("on-chain receipt");
    let entries = verify_and_open_pack_against_receipt(&pack, META, &receipt)
        .expect("receipt matches the pack");
    assert_eq!(entries.len(), 1);
    let plaintext = crate::crypto::encryption::aes_decrypt(&entries[0].bytes, &dek)
        .expect("decrypt with the released key");
    assert_eq!(plaintext, payload);

    let _ = chain.requests.join();
    let _ = agreeing.requests.join();
}
