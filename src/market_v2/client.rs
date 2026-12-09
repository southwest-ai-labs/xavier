//! Client for the `market-v2` routes, used by the local SWAL Chain pilot.
//!
//! The panel (`panel-ui/src/maloca/api.ts`) only reads listings and receipts
//! through the browser session, and `@swal/chain-client` talks to the chain,
//! not to Xavier. Neither one can sign with an ed25519 account or hold a
//! wrapped DEK, so the grant routes had no client at all. This module is that
//! client. It is the reference for wiring a UI or CLI later, and it is what the
//! pilot tests drive end to end.
//!
//! What it adds over a plain `fetch`:
//!
//! - **Content-derived binding.** [`MarketClient::publish_pack_listing`] hashes
//!   the pack it is selling with the same definition the anchor uses
//!   ([`crate::polygon_anchor::sealed_pack_content_hash`]) and sends that hash
//!   as `on_chain_content_hash`, plus a dataset id derived from the content when
//!   the caller does not have the chain registration at hand. The seller never
//!   types a hash that is unrelated to the bytes.
//! - **Buyer identity.** [`BuyerIdentity`] derives the X25519 key-wrap key from
//!   the ed25519 account seed, so the wrap key is the Montgomery form of the
//!   chain `AccountId` (ADR-054). The buyer then signs every key-reading request
//!   with that account.
//! - **Pack verification before opening.** [`verify_and_open_pack_against_receipt`]
//!   recomputes the content hash over the bytes it received and compares it
//!   with the hash of the receipt the buyer read from `swal-node`, *before*
//!   parsing the pack. Anchoring to the receipt (not to the listing the market
//!   server returned) is what stops a compromised market from serving a
//!   listing and a pack that agree with each other but not with the chain.
//!   [`fetch_access_receipt`] reads that receipt.
//!
//! Transport policy: `http://` is accepted only on loopback hosts (the local
//! pilot); `https://` is accepted anywhere because the client carries rustls. A
//! plaintext remote node is refused, so a remote pilot needs an authenticated
//! tunnel (e.g. `ssh -L 8545:127.0.0.1:8545`) and stays on loopback plaintext.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use xavier_market::{
    grant_signing_bytes, unwrap_key_as_buyer, wrap_key_for_buyer, AccessGrant, GrantError, License,
    Listing, NewListing, OnChainAccessReceipt, PackEntry, PackError, Receipt, Signer,
    SwalChainVerifier,
};

use super::swal_chain_gate::{host_of, is_loopback_host};
use super::{ACTOR_KEY_HEADER, ACTOR_SIGNATURE_HEADER, ACTOR_TIMESTAMP_HEADER};

/// Request timeout for one client call. Longer than the gate's node deadline so
/// a slow receipt check surfaces as the server's `503`, not a client timeout.
pub const DEFAULT_CLIENT_TIMEOUT: Duration = Duration::from_secs(20);

/// Longest error body kept in [`ClientError::Status`], to avoid logging whole
/// responses.
const MAX_ERROR_BODY: usize = 512;

/// Why a client call failed. No variant carries key material.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("invalid market base URL: {0}")]
    InvalidBaseUrl(String),
    #[error("market transport error: {0}")]
    Transport(String),
    #[error("market returned HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("invalid response from market: {0}")]
    Decode(String),
    #[error("invalid buyer identity: {0}")]
    Identity(String),
    #[error("grant could not be created: {0}")]
    Grant(#[from] GrantError),
    #[error("swal-node receipt could not be read: {0}")]
    Receipt(String),
}

/// A downloaded pack that does not match the seller's signed binding, or that
/// does not parse as a pack once the hash matches.
#[derive(Debug, thiserror::Error)]
pub enum PackIntegrityError {
    #[error(
        "downloaded pack does not match the listing content hash: expected {expected}, computed {computed}"
    )]
    ContentHashMismatch { expected: String, computed: String },
    #[error("pack could not be opened: {0}")]
    Pack(#[from] PackError),
}

/// The buyer's account and the X25519 key its DEK is wrapped to.
///
/// Both halves come from the same ed25519 seed: the chain `AccountId` is the
/// ed25519 public key and the wrap key is the Montgomery form of that verifying
/// key, which is exactly the link the sovereign gate checks. Construction fails
/// closed if the derived pair does not match, so a client cannot accidentally
/// build a buyer the gate will refuse.
pub struct BuyerIdentity {
    signer: Signer,
    account_hex: String,
    wrap_secret: [u8; 32],
    wrap_public_hex: String,
}

impl BuyerIdentity {
    /// Derives the buyer identity from an ed25519 account seed.
    pub fn from_seed(seed: [u8; 32]) -> Result<Self, ClientError> {
        let signer = Signer::from_seed(seed);
        let account_hex = signer.public_key_hex();
        let wrap_secret = wrap_secret_for_seed(&seed);
        let wrap_public =
            x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(wrap_secret));
        let wrap_public_hex = crate::crypto::hex_encode(wrap_public.as_bytes());
        let derived = super::swal_chain_gate::montgomery_pubkey_hex(&account_hex)
            .map_err(ClientError::Identity)?;
        if derived != wrap_public_hex {
            return Err(ClientError::Identity(
                "the derived wrap key is not the Montgomery form of the account".to_string(),
            ));
        }
        Ok(Self {
            signer,
            account_hex,
            wrap_secret,
            wrap_public_hex,
        })
    }

    /// The ed25519 account id used on-chain and in signed requests.
    pub fn account_hex(&self) -> &str {
        &self.account_hex
    }

    /// The X25519 key this buyer's dataset keys are wrapped to.
    pub fn wrap_public_hex(&self) -> &str {
        &self.wrap_public_hex
    }

    /// Signs requests with the account key.
    pub fn signer(&self) -> &Signer {
        &self.signer
    }

    /// Unwraps a released DEK. Refuses revoked or expired grants.
    pub fn unwrap(&self, grant: &AccessGrant, now_ms: i64) -> Result<Vec<u8>, GrantError> {
        unwrap_key_as_buyer(grant, &self.wrap_secret, now_ms)
    }
}

/// The X25519 secret that corresponds to an ed25519 seed: the clamped first
/// half of SHA-512(seed), the scalar Ed25519 itself signs with.
fn wrap_secret_for_seed(seed: &[u8; 32]) -> [u8; 32] {
    let digest = Sha512::digest(seed);
    let mut scalar = [0u8; 32];
    scalar.copy_from_slice(&digest[..32]);
    scalar[0] &= 248;
    scalar[31] &= 127;
    scalar[31] |= 64;
    scalar
}

/// The on-chain content hash of a pack: the anchor's definition, so the value
/// the seller lists, the value the chain records and the value the buyer
/// recomputes are the same function.
pub fn pack_content_hash(pack_bytes: &[u8], meta_utf8: &str) -> String {
    crate::polygon_anchor::sealed_pack_content_hash(pack_bytes, meta_utf8)
}

/// A deterministic dataset id for the local pilot, so the seller does not have
/// to invent one before the content exists.
///
/// A real deployment lists the dataset on chain first and uses *that* id here;
/// the server never trusts the id on its own (it asks the node for the receipt
/// of the listing's binding).
pub fn pilot_dataset_id(content_hash_hex: &str, creator_account_hex: &str) -> String {
    let mut hasher = sha2::Sha256::new();
    hasher.update(b"swal-chain:pilot-dataset:v1\n");
    hasher.update(content_hash_hex.as_bytes());
    hasher.update(b"\n");
    hasher.update(creator_account_hex.as_bytes());
    crate::crypto::hex_encode(hasher.finalize())
}

/// Recomputes the content hash over the received bytes and only then parses the
/// pack.
///
/// The expected value comes from the caller. It is safe only when that value was
/// read from the on-chain receipt (see
/// [`verify_and_open_pack_against_receipt`]); passing the listing's
/// `on_chain_content_hash` re-anchors the check to the market server, which the
/// gate cannot protect against (ADR-054, M2). This function is
/// `pub(crate)` on purpose: no caller outside the crate can silently anchor to
/// the listing, and the tests keep it to exercise the gap explicitly. New code
/// must use the receipt variant.
pub(crate) fn verify_and_open_pack(
    downloaded: &[u8],
    meta_utf8: &str,
    expected_content_hash_hex: &str,
) -> Result<Vec<PackEntry>, PackIntegrityError> {
    let computed = pack_content_hash(downloaded, meta_utf8);
    if !computed.eq_ignore_ascii_case(expected_content_hash_hex.trim()) {
        return Err(PackIntegrityError::ContentHashMismatch {
            expected: expected_content_hash_hex.trim().to_ascii_lowercase(),
            computed,
        });
    }
    Ok(xavier_market::read_pack(downloaded)?)
}

/// Recomputes the content hash over the received bytes and compares it with the
/// hash recorded in the on-chain access receipt, never with the listing.
///
/// The receipt must come from `swal-node` ([`fetch_access_receipt`]), which is
/// the buyer's independent source of truth: a compromised market node can serve
/// a listing and a pack that agree with each other but are not the chain's
/// `(dataset_id, content_hash)` pair. That pair passes
/// `verify_and_open_pack`; it does not pass this check. A mismatch is returned
/// before any entry is handed out.
pub fn verify_and_open_pack_against_receipt(
    downloaded: &[u8],
    meta_utf8: &str,
    receipt: &OnChainAccessReceipt,
) -> Result<Vec<PackEntry>, PackIntegrityError> {
    verify_and_open_pack(downloaded, meta_utf8, &receipt.content_hash)
}

/// Reads the on-chain access receipt that authorizes `buyer_account_hex` for
/// `dataset_id_hex` from `swal-node` at `node_base_url`.
///
/// This is how a buyer obtains the content hash it must pass to
/// [`verify_and_open_pack_against_receipt`]: the receipt is fetched from the
/// chain's node, not from the market server. [`SwalChainVerifier`] validates the
/// HTTP status, `has_access`, the echoed dataset/buyer and that
/// `content_hash` is 64 lowercase hex. The blocking std transport runs on
/// `spawn_blocking` so it never stalls the async runtime.
///
/// Transport: plaintext `http://` is accepted only on loopback, mirroring
/// [`MarketClient`]. A remote node needs an authenticated tunnel that keeps the
/// last hop on loopback; the bundled std transport has no TLS client.
pub async fn fetch_access_receipt(
    node_base_url: &str,
    dataset_id_hex: &str,
    buyer_account_hex: &str,
) -> Result<OnChainAccessReceipt, ClientError> {
    let base = node_base_url.trim().trim_end_matches('/').to_string();
    let Some(rest) = base.strip_prefix("http://") else {
        return Err(ClientError::Receipt(
            "swal-node receipts are read over plaintext http:// only; \
             use a loopback node or an authenticated tunnel"
                .to_string(),
        ));
    };
    let host = host_of(rest.split('/').next().unwrap_or_default());
    if !is_loopback_host(host) {
        return Err(ClientError::Receipt(format!(
            "plaintext swal-node http:// is only accepted on loopback, got {base}"
        )));
    }
    let dataset = dataset_id_hex.trim().to_ascii_lowercase();
    let buyer = buyer_account_hex.trim().to_ascii_lowercase();
    let call = tokio::task::spawn_blocking(move || {
        SwalChainVerifier::new(base).and_then(|verifier| verifier.verify_access(&dataset, &buyer))
    });
    match call.await {
        Ok(Ok(receipt)) => Ok(receipt),
        Ok(Err(err)) => Err(ClientError::Receipt(err.to_string())),
        Err(err) => Err(ClientError::Receipt(format!(
            "swal-node receipt task failed: {err}"
        ))),
    }
}

/// What the seller sells: the listing fields plus the pack its hash comes from.
pub struct PackListing<'a> {
    pub title: &'a str,
    pub license: License,
    pub price_credits: u64,
    pub consent_ref: Option<&'a str>,
    pub pack_bytes: &'a [u8],
    pub meta_utf8: &'a str,
    /// Dataset id already registered on chain. `None` derives the pilot id from
    /// the content (see [`pilot_dataset_id`]).
    pub dataset_id_hex: Option<&'a str>,
}

/// A listing plus the values derived from the pack, so the seller can log them
/// and the buyer can cross-check them against the published listing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishedListing {
    pub listing: Listing,
    pub content_hash: String,
    pub dataset_id: String,
}

/// Seller-side inputs to wrap one package key for one buyer.
pub struct GrantOffer<'a> {
    pub listing_id: &'a str,
    /// The key the pack is encrypted with. Wrapped, never sent in the clear.
    pub package_key: &'a [u8],
    pub buyer: &'a BuyerIdentity,
    pub expires_at_ms: i64,
    /// Deterministic in tests, random in production.
    pub ephemeral_seed: [u8; 32],
    pub nonce: [u8; 12],
}

/// HTTP client for `/v2/marketplace/*` that signs with an ed25519 account.
pub struct MarketClient {
    base_url: String,
    signer: Signer,
    http: reqwest::Client,
}

impl MarketClient {
    /// Points a client at `base_url` and signs with `signer`.
    pub fn new(base_url: impl Into<String>, signer: Signer) -> Result<Self, ClientError> {
        let http = reqwest::Client::builder()
            .timeout(DEFAULT_CLIENT_TIMEOUT)
            .build()
            .map_err(|err| ClientError::Transport(err.to_string()))?;
        Self::with_http(base_url, signer, http)
    }

    /// Same as [`MarketClient::new`] with a caller-built HTTP client (custom
    /// timeout, proxy, TLS roots).
    pub fn with_http(
        base_url: impl Into<String>,
        signer: Signer,
        http: reqwest::Client,
    ) -> Result<Self, ClientError> {
        Ok(Self {
            base_url: normalize_base_url(&base_url.into())?,
            signer,
            http,
        })
    }

    /// The account id this client signs as.
    pub fn account_hex(&self) -> String {
        self.signer.public_key_hex()
    }

    /// The normalized base URL.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Creates a listing bound to `new.on_chain_dataset_id`/`_content_hash`.
    pub async fn create_listing(
        &self,
        new: NewListing,
        consent_ref: Option<&str>,
    ) -> Result<Listing, ClientError> {
        let payload = super::CreateListingPayload {
            listing: new,
            consent_ref: consent_ref.map(str::to_string),
        };
        let body = serde_json::to_vec(&payload)
            .map_err(|err| ClientError::Decode(format!("listing body: {err}")))?;
        let (status, bytes) = self
            .send(
                reqwest::Method::POST,
                "/v2/marketplace/listings",
                Some(&body),
                true,
            )
            .await?;
        decode_json(status, &bytes)
    }

    /// Publishes a pack, deriving the chain binding from the bytes it sells.
    pub async fn publish_pack_listing(
        &self,
        spec: PackListing<'_>,
    ) -> Result<PublishedListing, ClientError> {
        let content_hash = pack_content_hash(spec.pack_bytes, spec.meta_utf8);
        let dataset_id = match spec.dataset_id_hex {
            Some(id) => id.trim().to_ascii_lowercase(),
            None => pilot_dataset_id(&content_hash, &self.account_hex()),
        };
        let new = NewListing {
            seller_id: self.account_hex(),
            title: spec.title.to_string(),
            license: spec.license,
            price_credits: spec.price_credits,
            on_chain_dataset_id: Some(dataset_id.clone()),
            on_chain_content_hash: Some(content_hash.clone()),
        };
        let listing = self.create_listing(new, spec.consent_ref).await?;
        Ok(PublishedListing {
            listing,
            content_hash,
            dataset_id,
        })
    }

    /// Reads one listing, including the seller-signed chain binding.
    pub async fn get_listing(&self, id: &str) -> Result<Listing, ClientError> {
        let path = format!("/v2/marketplace/listings/{}", encode(id));
        let (status, bytes) = self.send(reqwest::Method::GET, &path, None, false).await?;
        decode_json(status, &bytes)
    }

    /// Records the purchase that the chain already settled.
    ///
    /// The route is the version-0 receipt endpoint and does not authenticate the
    /// caller; the sovereign gate never relies on it.
    pub async fn record_receipt(
        &self,
        listing_id: &str,
        buyer_id: &str,
    ) -> Result<Receipt, ClientError> {
        let body = serde_json::to_vec(&serde_json::json!({
            "listing_id": listing_id,
            "buyer_id": buyer_id,
        }))
        .map_err(|err| ClientError::Decode(format!("receipt body: {err}")))?;
        let (status, bytes) = self
            .send(
                reqwest::Method::POST,
                "/v2/marketplace/receipts",
                Some(&body),
                false,
            )
            .await?;
        decode_json(status, &bytes)
    }

    /// Seller-side: wraps `offer.package_key` for the buyer and registers the
    /// grant. The gate checks the buyer's receipt before the key is stored.
    pub async fn create_grant(&self, offer: GrantOffer<'_>) -> Result<AccessGrant, ClientError> {
        let (wrapped, ephemeral, nonce) = wrap_key_for_buyer(
            offer.package_key,
            &hex32(offer.buyer.wrap_public_hex())?,
            &offer.ephemeral_seed,
            &offer.nonce,
        )?;
        let signing_bytes = grant_signing_bytes(
            offer.listing_id,
            offer.buyer.wrap_public_hex(),
            &ephemeral,
            &wrapped,
            &nonce,
            offer.expires_at_ms,
        );
        let body = serde_json::to_vec(&serde_json::json!({
            "listing_id": offer.listing_id,
            "buyer_x25519_pubkey_hex": offer.buyer.wrap_public_hex(),
            "buyer_chain_id_hex": offer.buyer.account_hex(),
            "ephemeral_pubkey_hex": ephemeral,
            "wrapped_key_hex": wrapped,
            "nonce_hex": nonce,
            "expires_at_ms": offer.expires_at_ms,
            "signature_hex": self.signer.sign_message_hex(&signing_bytes),
        }))
        .map_err(|err| ClientError::Decode(format!("grant body: {err}")))?;
        let (status, bytes) = self
            .send(
                reqwest::Method::POST,
                "/v2/marketplace/grants",
                Some(&body),
                true,
            )
            .await?;
        decode_json(status, &bytes)
    }

    /// Buyer-side: reads a grant with the buyer's signature. With the gate on,
    /// the response only carries key material if the receipt still holds, and
    /// any released key material must carry a valid seller signature.
    pub async fn get_grant(&self, id: &str) -> Result<AccessGrant, ClientError> {
        let path = format!("/v2/marketplace/grants/{}", encode(id));
        let (status, bytes) = self.send(reqwest::Method::GET, &path, None, true).await?;
        let grant: AccessGrant = decode_json(status, &bytes)?;
        verify_released_grant(grant, &self.account_wrap_key()?)
    }

    /// The X25519 wrap key that belongs to this client's account: the Montgomery
    /// form of its ed25519 verifying key. Fails closed if it cannot be derived.
    fn account_wrap_key(&self) -> Result<String, ClientError> {
        crate::market_v2::swal_chain_gate::montgomery_pubkey_hex(&self.signer.public_key_hex())
            .map_err(ClientError::Identity)
    }

    /// Buyer-side: lists the grants wrapped to `buyer_x25519_hex`.
    pub async fn list_grants_for_buyer(
        &self,
        buyer_x25519_hex: &str,
    ) -> Result<Vec<AccessGrant>, ClientError> {
        let path = format!(
            "/v2/marketplace/grants?buyer_id={}",
            encode(buyer_x25519_hex)
        );
        let expected = self.account_wrap_key()?;
        if !expected.eq_ignore_ascii_case(buyer_x25519_hex) {
            return Err(ClientError::Identity(
                "the requested buyer key is not this account's wrap key".to_string(),
            ));
        }
        let (status, bytes) = self.send(reqwest::Method::GET, &path, None, true).await?;
        let grants: Vec<AccessGrant> = decode_json(status, &bytes)?;
        grants
            .into_iter()
            .map(|grant| verify_released_grant(grant, &expected))
            .collect()
    }

    /// Signs (when asked) and sends one request. The signed path excludes the
    /// query string, matching the server's `uri.path()`.
    async fn send(
        &self,
        method: reqwest::Method,
        path_and_query: &str,
        body: Option<&[u8]>,
        signed: bool,
    ) -> Result<(u16, Vec<u8>), ClientError> {
        let url = format!("{}{}", self.base_url, path_and_query);
        let mut request = self.http.request(method.clone(), &url);
        if body.is_some() {
            request = request.header("content-type", "application/json");
        }
        if signed {
            let path = path_and_query.split('?').next().unwrap_or(path_and_query);
            let headers = self.signer.sign(
                method.as_str(),
                path,
                super::now_ms(),
                body.unwrap_or_default(),
            );
            request = request
                .header(ACTOR_KEY_HEADER, headers.public_key_hex)
                .header(ACTOR_TIMESTAMP_HEADER, headers.timestamp_ms.to_string())
                .header(ACTOR_SIGNATURE_HEADER, headers.signature_hex);
        }
        let request = match body {
            Some(bytes) => request.body(bytes.to_vec()),
            None => request,
        };
        let response = request
            .send()
            .await
            .map_err(|err| ClientError::Transport(format!("{method} {url}: {err}")))?;
        let status = response.status().as_u16();
        let bytes = response
            .bytes()
            .await
            .map_err(|err| ClientError::Transport(format!("{method} {url} body: {err}")))?
            .to_vec();
        Ok((status, bytes))
    }
}

/// Refuses key material the seller did not sign. Sanitized grants (revoked or
/// expired) carry no key and are returned as they are.
fn verify_released_grant(
    grant: AccessGrant,
    expected_buyer_wrap_hex: &str,
) -> Result<AccessGrant, ClientError> {
    if !grant.wrapped_key_hex.is_empty() {
        // A released key must be wrapped to this buyer's own account key: the
        // server must not hand out a grant (or a key) for another account.
        if !grant.buyer_id.eq_ignore_ascii_case(expected_buyer_wrap_hex) {
            return Err(ClientError::Identity(format!(
                "released grant is bound to {}, not to this account's wrap key",
                grant.buyer_id
            )));
        }
        grant.verify_signature().map_err(ClientError::Grant)?;
    }
    Ok(grant)
}

fn decode_json<T: serde::de::DeserializeOwned>(
    status: u16,
    bytes: &[u8],
) -> Result<T, ClientError> {
    if !(200..300).contains(&status) {
        let body = String::from_utf8_lossy(bytes);
        let body: String = body.chars().take(MAX_ERROR_BODY).collect();
        return Err(ClientError::Status { status, body });
    }
    serde_json::from_slice(bytes).map_err(|err| ClientError::Decode(err.to_string()))
}

fn hex32(hex_value: &str) -> Result<[u8; 32], ClientError> {
    let bytes = crate::crypto::hex_decode(hex_value.trim())
        .map_err(|err| ClientError::Identity(format!("wrap key is not hex: {err}")))?;
    bytes
        .try_into()
        .map_err(|_| ClientError::Identity("wrap key must be 32 bytes".to_string()))
}

fn encode(value: &str) -> String {
    // Path/query segment encoding without pulling a new dependency: only the
    // characters that can break a path or query are escaped.
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Accepts `http://` only on loopback and `https://` anywhere; rejects
/// credentials and query/fragment noise on the base URL.
fn normalize_base_url(raw: &str) -> Result<String, ClientError> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(ClientError::InvalidBaseUrl("empty URL".to_string()));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(ClientError::InvalidBaseUrl(
            "URL must not contain whitespace".to_string(),
        ));
    }
    if trimmed.contains('@') {
        return Err(ClientError::InvalidBaseUrl(
            "URL must not carry credentials".to_string(),
        ));
    }
    if trimmed.contains('?') || trimmed.contains('#') {
        return Err(ClientError::InvalidBaseUrl(
            "base URL must not carry a query or fragment".to_string(),
        ));
    }
    if let Some(rest) = trimmed.strip_prefix("https://") {
        if rest.split('/').next().unwrap_or_default().is_empty() {
            return Err(ClientError::InvalidBaseUrl("missing host".to_string()));
        }
        return Ok(trimmed.to_string());
    }
    let Some(rest) = trimmed.strip_prefix("http://") else {
        return Err(ClientError::InvalidBaseUrl(
            "must start with http:// or https://".to_string(),
        ));
    };
    let authority = rest.split('/').next().unwrap_or_default();
    let host = host_of(authority);
    if host.is_empty() {
        return Err(ClientError::InvalidBaseUrl("missing host".to_string()));
    }
    if !is_loopback_host(host) {
        return Err(ClientError::InvalidBaseUrl(format!(
            "plaintext http:// is only accepted on loopback; use https:// or an \
             authenticated tunnel to {host}"
        )));
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buyer_identity_links_account_and_wrap_key() {
        let buyer = BuyerIdentity::from_seed([55u8; 32]).expect("buyer");
        assert!(super::super::swal_chain_gate::wrap_key_matches_account(
            buyer.account_hex(),
            buyer.wrap_public_hex()
        )
        .unwrap());
    }

    #[test]
    fn pack_hash_is_derived_from_the_bytes() {
        let pack = xavier_market::write_pack(&[PackEntry {
            name: "memories.jsonl".into(),
            bytes: b"{\"id\":\"m1\"}\n".to_vec(),
        }])
        .unwrap();
        let hash = pack_content_hash(&pack, "meta");
        assert_eq!(hash.len(), 64);
        assert_ne!(hash, pack_content_hash(&pack, "other meta"));

        let opened = verify_and_open_pack(&pack, "meta", &hash).expect("verified pack");
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].bytes, b"{\"id\":\"m1\"}\n");
    }

    #[test]
    fn receipt_hash_overrides_a_coherent_listing_binding() {
        let pack = xavier_market::write_pack(&[PackEntry {
            name: "memories.jsonl".into(),
            bytes: b"paid content".to_vec(),
        }])
        .unwrap();
        // What a compromised market would serve: listing and pack agree.
        let listing_hash = pack_content_hash(&pack, "meta");
        assert!(verify_and_open_pack(&pack, "meta", &listing_hash).is_ok());

        // The receipt the buyer read from the node names another hash.
        let receipt = OnChainAccessReceipt {
            dataset_id: "11".repeat(32),
            buyer: "22".repeat(32),
            purchased_at_height: 42,
            price_paid_swal: 1,
            content_hash: "dd".repeat(32),
        };
        assert!(matches!(
            verify_and_open_pack_against_receipt(&pack, "meta", &receipt),
            Err(PackIntegrityError::ContentHashMismatch { .. })
        ));

        // The same function opens the pack when the receipt names its hash.
        let matching = OnChainAccessReceipt {
            content_hash: listing_hash,
            ..receipt
        };
        let opened = verify_and_open_pack_against_receipt(&pack, "meta", &matching)
            .expect("receipt matches the pack");
        assert_eq!(opened[0].bytes, b"paid content");
    }

    #[test]
    fn tampered_pack_is_refused_before_parsing() {
        let pack = xavier_market::write_pack(&[PackEntry {
            name: "memories.jsonl".into(),
            bytes: b"original".to_vec(),
        }])
        .unwrap();
        let hash = pack_content_hash(&pack, "meta");
        let mut tampered = pack.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xff;

        assert!(matches!(
            verify_and_open_pack(&tampered, "meta", &hash),
            Err(PackIntegrityError::ContentHashMismatch { .. })
        ));
        // A truncated but hash-matching body still fails on the pack format.
        let empty_pack = b"SWALPACK1\n".to_vec();
        let empty_hash = pack_content_hash(&empty_pack, "meta");
        assert!(matches!(
            verify_and_open_pack(&empty_pack, "meta", &empty_hash),
            Err(PackIntegrityError::Pack(PackError::Truncated))
        ));
    }

    #[tokio::test]
    async fn receipt_transport_policy_keeps_plaintext_on_loopback() {
        let dataset = "11".repeat(32);
        let buyer = "22".repeat(32);
        for url in [
            "http://10.20.30.40:8545",
            "https://node.example:8545",
            "ftp://127.0.0.1:8545",
        ] {
            let error = fetch_access_receipt(url, &dataset, &buyer)
                .await
                .expect_err("non-loopback or non-http node must be refused");
            assert!(matches!(error, ClientError::Receipt(_)), "{url}: {error}");
        }
    }

    #[test]
    fn base_url_policy_keeps_plaintext_on_loopback() {
        for good in [
            "http://127.0.0.1:8000",
            "http://localhost:8000/",
            "https://market.example",
        ] {
            assert!(normalize_base_url(good).is_ok(), "rejected {good}");
        }
        assert!(normalize_base_url("http://10.0.0.5:8000").is_err());
        assert!(normalize_base_url("http://user:pw@127.0.0.1:8000").is_err());
        assert!(normalize_base_url("ftp://127.0.0.1").is_err());
        assert!(normalize_base_url("http://127.0.0.1:8000/?x=1").is_err());
    }
}
