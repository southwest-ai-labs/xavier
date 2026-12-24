//! Pack trading for the panel: publish, buy and open, with test tokens.
//!
//! The browser never holds a signing key. This node keeps two test accounts, a
//! seller and a buyer, and runs the same steps the reference [`super::client`]
//! proves: seal the pack, list it on chain, pay, check the receipt, release the
//! key and verify the bytes against the receipt before decrypting.
//!
//! Limits, on purpose:
//! - **Test network only.** Transactions are signed for the devnet chain id, so
//!   any other chain rejects them.
//! - **One node.** Seller and buyer live here. Selling to another machine needs
//!   a public surface that does not exist yet.
//! - **No refunds.** The chain pays the seller at purchase time. The buyer gets
//!   the key in the same call, and a failed delivery is retried without paying
//!   twice.
//!
//! Prices are micro-SWAL everywhere: the chain charges them, and the sovereign
//! gate compares the receipt with `price_credits` in that unit.

use std::path::Path;
use std::sync::{Mutex as StdMutex, MutexGuard};
use std::time::Duration;

use axum::middleware::from_fn;
use rand::RngCore;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use xavier_market::{
    grant_signing_bytes, read_pack_info, wrap_key_for_buyer, write_pack_with_namespace, License,
    PackEntry, Signer,
};

use super::client::{
    fetch_access_receipt, pack_content_hash, pilot_dataset_id,
    verify_and_open_pack_against_receipt, BuyerIdentity,
};
use super::*;
use crate::adapters::inbound::http::middleware::rbac::require_permission;
use crate::crypto::encryption::{aes_decrypt, aes_encrypt, NonceBytes};
use crate::crypto::{hex_decode, hex_encode};
use crate::data_commons::privacy::PrivacyPipeline;

/// Hex ed25519 seed of a funded test account that tops up the buyer. Unset
/// means the panel offers no test tokens.
pub const FAUCET_SEED_ENV: &str = "XAVIER_MARKET_V2_FAUCET_SEED";
const DB_FILE: &str = "market-trade.sqlite3";
/// `DEVNET_CHAIN_ID` in `cores/swal-chain/src/bin/swal-node.rs`.
const CHAIN_ID: u64 = 202_603;
const RESOURCE_KIND: &str = "memory_pack";
const META: &str = r#"{"v":1,"app":"xavier-market-trade"}"#;
const ENTRY: &str = "memories.jsonl";
/// Hex doubles the size and the server accepts 10 MB bodies.
const MAX_PACK_BYTES: usize = 4 * 1024 * 1024;
const MICRO: u64 = 1_000_000;
const MAX_PRICE_MICRO: u64 = 1_000_000 * MICRO;
const FAUCET_AMOUNT_MICRO: u64 = 1_000 * MICRO;
const GRANT_TTL_MS: i64 = 60 * 60 * 1000;

type Reply<T> = Result<T, Response>;

fn fail<T>(status: StatusCode, message: impl Into<String>) -> Reply<T> {
    Err(error_status(status, message))
}

fn internal(err: impl std::fmt::Display) -> Response {
    tracing::error!(error = %err, "market trade error");
    error_status(
        StatusCode::INTERNAL_SERVER_ERROR,
        "market trade storage error",
    )
}

/// Accounts, sealed packs and purchases of this node.
pub struct TradeDesk {
    db: StdMutex<Connection>,
    http: reqwest::Client,
    /// Serialises everything that signs a transaction: two at once would reuse
    /// a nonce, and a revoke must not land between a payment and its delivery.
    busy: tokio::sync::Mutex<()>,
}

struct Purchase {
    content_hash: String,
    pack: Vec<u8>,
    dek: Vec<u8>,
}

impl TradeDesk {
    /// Opens the desk next to the market store.
    pub fn open(dir: &Path) -> Result<Self, MarketError> {
        let path = dir.join(DB_FILE);
        // The file holds keys: create it private before SQLite touches it.
        match crate::keystore::create_private_file_new(&path, b"") {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(MarketError::InvalidInput(format!(
                    "cannot create {DB_FILE}: {err}"
                )))
            }
        }
        let db = Connection::open(&path)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS accounts (role TEXT PRIMARY KEY, seed BLOB NOT NULL);
             CREATE TABLE IF NOT EXISTS packs (
                dataset_id TEXT PRIMARY KEY, pack BLOB NOT NULL, dek BLOB NOT NULL,
                consent_ref TEXT NOT NULL,
                -- Same request again before `listed`: finish it, do not publish twice.
                request_hash TEXT NOT NULL, listed INTEGER NOT NULL DEFAULT 0);
             -- `dek` stays NULL until the key is delivered.
             CREATE TABLE IF NOT EXISTS purchases (
                listing_id TEXT PRIMARY KEY, title TEXT NOT NULL, price_micro INTEGER NOT NULL,
                created_at_ms INTEGER NOT NULL, content_hash TEXT, pack BLOB, dek BLOB);",
        )?;
        for role in ["seller", "buyer"] {
            let mut seed = [0u8; 32];
            OsRng.fill_bytes(&mut seed);
            db.execute(
                "INSERT OR IGNORE INTO accounts (role, seed) VALUES (?1, ?2)",
                params![role, seed.as_slice()],
            )?;
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|err| MarketError::InvalidInput(err.to_string()))?;
        Ok(Self {
            db: StdMutex::new(db),
            http,
            busy: tokio::sync::Mutex::new(()),
        })
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn seed(&self, role: &str) -> Reply<[u8; 32]> {
        let seed: Vec<u8> = self
            .db()
            .query_row("SELECT seed FROM accounts WHERE role = ?1", [role], |r| {
                r.get(0)
            })
            .map_err(internal)?;
        seed.try_into()
            .map_err(|_| internal("stored account seed is not 32 bytes"))
    }

    fn buyer(&self) -> Reply<BuyerIdentity> {
        BuyerIdentity::from_seed(self.seed("buyer")?).map_err(internal)
    }

    fn purchase(&self, listing_id: &str) -> Reply<Option<Purchase>> {
        self.db()
            .query_row(
                "SELECT content_hash, pack, dek FROM purchases
                 WHERE listing_id = ?1 AND dek IS NOT NULL",
                [listing_id],
                |r| {
                    Ok(Purchase {
                        content_hash: r.get(0)?,
                        pack: r.get(1)?,
                        dek: r.get(2)?,
                    })
                },
            )
            .optional()
            .map_err(internal)
    }

    /// GET on the chain node. `Ok(None)` is the node's own 404.
    async fn chain_get(&self, path: &str) -> Reply<Option<Value>> {
        let response = self
            .http
            .get(format!("{}{path}", chain_base()?))
            .send()
            .await
            .map_err(|_| chain_down())?;
        let status = response.status();
        let body: Value = response.json().await.map_err(|_| chain_down())?;
        match status.as_u16() {
            200 => Ok(Some(body)),
            404 => Ok(None),
            _ => Err(chain_down()),
        }
    }

    async fn balance(&self, account_hex: &str) -> Reply<(u64, u64)> {
        let account = self
            .chain_get(&format!("/v1/accounts/{account_hex}"))
            .await?
            .ok_or_else(chain_down)?;
        match (
            account["nonce"].as_u64(),
            account["spendable_swal"].as_u64(),
        ) {
            (Some(nonce), Some(spendable)) => Ok((nonce, spendable)),
            _ => Err(chain_down()),
        }
    }

    /// Whether the chain already holds a receipt. Only an explicit "no" from the
    /// node counts as no; anything unclear is an error, so nobody pays twice.
    async fn has_paid(&self, dataset_id: &str, buyer_hex: &str) -> Reply<bool> {
        let url = format!(
            "{}/v1/marketplace/access/{dataset_id}/{buyer_hex}",
            chain_base()?
        );
        let response = self.http.get(url).send().await.map_err(|_| chain_down())?;
        let status = response.status().as_u16();
        let body: Value = response.json().await.map_err(|_| chain_down())?;
        match (status, body["has_access"].as_bool()) {
            (200, Some(true)) => Ok(true),
            (404, Some(false)) => Ok(false),
            _ => Err(chain_down()),
        }
    }

    /// The chain's own row for a dataset, if it is listed there.
    async fn chain_listing(&self, dataset_id: &str) -> Reply<Option<Value>> {
        let page = self
            .chain_get(&format!(
                "/v1/marketplace/listings?limit=1&after={}",
                cursor_before(dataset_id)?
            ))
            .await?
            .ok_or_else(chain_down)?;
        let row = page["listings"][0].clone();
        Ok((row["dataset_id"].as_str() == Some(dataset_id)).then_some(row))
    }

    /// The sealed pack and key of a listing this node sells. Proves they open
    /// under the listed hash, so nobody pays for something undeliverable.
    fn sellable(&self, l: &Listing) -> Reply<(Vec<u8>, Vec<u8>)> {
        let (dataset_id, content_hash) = listing_chain_binding(l)?;
        let (pack, dek): (Vec<u8>, Vec<u8>) = self
            .db()
            .query_row(
                "SELECT pack, dek FROM packs WHERE dataset_id = ?1",
                [dataset_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(internal)?
            .ok_or_else(|| {
                error_status(StatusCode::CONFLICT, "this pack is not sold by this node")
            })?;
        open_pack(&pack, content_hash, &dek)?;
        Ok((pack, dek))
    }

    /// Signs one transaction with the account's next nonce and submits it.
    async fn send_tx(&self, seed: [u8; 32], tag: u8, args: &[u8], payload: Value) -> Reply<()> {
        let signer = Signer::from_seed(seed);
        let sender = signer.public_key_hex();
        let (nonce, _) = self.balance(&sender).await?;
        let mut message = b"SWAL_TX_V2".to_vec();
        message.extend_from_slice(&CHAIN_ID.to_le_bytes());
        message.extend_from_slice(&hex_decode(&sender).map_err(internal)?);
        message.extend_from_slice(&nonce.to_le_bytes());
        message.push(tag);
        message.extend_from_slice(args);
        let signature = hex_decode(&signer.sign_message_hex(&message)).map_err(internal)?;
        let response = self
            .http
            .post(format!("{}/v1/tx", chain_base()?))
            .json(&json!({
                "sender": sender,
                "nonce": nonce,
                "payload": payload,
                "signature": {"Ed25519Strict": {"signature": signature}},
            }))
            .send()
            .await
            .map_err(|_| chain_down())?;
        match response.status().as_u16() {
            200 => Ok(()),
            // Not done yet, and the caller must not read it as done.
            202 => fail(
                StatusCode::SERVICE_UNAVAILABLE,
                "the test network queued the operation; try again in a moment",
            ),
            400..=499 => {
                let body: Value = response.json().await.unwrap_or_default();
                let reason = body["error"].as_str().unwrap_or("no reason given");
                fail(
                    StatusCode::CONFLICT,
                    format!("the test network refused the operation: {reason}"),
                )
            }
            _ => Err(chain_down()),
        }
    }

    /// Releases the key to the buyer and keeps what is needed to open the pack
    /// later. Requires the on-chain receipt; the gate checks it again.
    async fn deliver(&self, store: &MarketStore, gate: &SwalChainGate, l: &Listing) -> Reply<()> {
        let buyer = self.buyer()?;
        let (dataset_id, _) = listing_chain_binding(l)?;
        let (pack, dek) = self.sellable(l)?;

        // Seller side: the gate asks the chain before any key is wrapped.
        let request = grant_request_for(l, buyer.account_hex(), buyer.wrap_public_hex())?;
        gate.authorize(&request)
            .await
            .map_err(gate_error_response)?;
        let mut ephemeral_seed = [0u8; 32];
        OsRng.fill_bytes(&mut ephemeral_seed);
        let buyer_key: [u8; 32] = hex_decode(buyer.wrap_public_hex())
            .map_err(internal)?
            .try_into()
            .map_err(|_| internal("buyer key is not 32 bytes"))?;
        let (wrapped, ephemeral, nonce) = wrap_key_for_buyer(
            &dek,
            &buyer_key,
            &ephemeral_seed,
            NonceBytes::generate().as_bytes(),
        )
        .map_err(internal)?;
        let expires_at_ms = now_ms() + GRANT_TTL_MS;
        let seller = Signer::from_seed(self.seed("seller")?);
        let signature = seller.sign_message_hex(&grant_signing_bytes(
            &l.id,
            buyer.wrap_public_hex(),
            &ephemeral,
            &wrapped,
            &nonce,
            expires_at_ms,
        ));
        let grant = store
            .create_access_grant(
                &actor_for(&seller)?,
                &l.id,
                buyer.wrap_public_hex(),
                &ephemeral,
                &wrapped,
                &nonce,
                expires_at_ms,
                &signature,
            )
            .map_err(error_response)?;
        store
            .audit()
            .append(
                "grant",
                &serde_json::to_value(grant.sanitized()).map_err(internal)?,
            )
            .map_err(internal)?;

        // Buyer side: trust the chain's receipt, not the listing.
        grant.verify_signature().map_err(internal)?;
        let receipt = fetch_access_receipt(&chain_base()?, dataset_id, buyer.account_hex())
            .await
            .map_err(|_| chain_down())?;
        let released = buyer.unwrap(&grant, now_ms()).map_err(internal)?;
        open_pack(&pack, &receipt.content_hash, &released)?;
        self.db()
            .execute(
                "UPDATE purchases SET content_hash = ?2, pack = ?3, dek = ?4 WHERE listing_id = ?1",
                params![l.id, receipt.content_hash, pack, released],
            )
            .map_err(internal)?;
        Ok(())
    }
}

/// Verifies the sealed pack against the hash the chain recorded, then decrypts.
fn open_pack(pack: &[u8], content_hash: &str, dek: &[u8]) -> Reply<String> {
    let receipt = xavier_market::OnChainAccessReceipt {
        dataset_id: String::new(),
        buyer: String::new(),
        purchased_at_height: 0,
        price_paid_swal: 0,
        content_hash: content_hash.to_string(),
    };
    let entries = verify_and_open_pack_against_receipt(pack, META, &receipt)
        .map_err(|err| error_status(StatusCode::CONFLICT, err.to_string()))?;
    let dek: &[u8; 32] = dek.try_into().map_err(internal)?;
    let sealed = entries
        .first()
        .ok_or_else(|| internal("sealed pack has no entry"))?;
    let plain = aes_decrypt(&sealed.bytes, dek).map_err(internal)?;
    String::from_utf8(plain).map_err(internal)
}

fn chain_down() -> Response {
    error_status(
        StatusCode::SERVICE_UNAVAILABLE,
        "the test network did not answer; check your purchases before trying again",
    )
}

/// The node URL. Loopback only: these calls move (test) money over plain HTTP.
fn chain_base() -> Reply<String> {
    let raw = std::env::var(swal_chain_gate::RPC_ENV).unwrap_or_default();
    let base = raw.trim().trim_end_matches('/');
    let host = base
        .strip_prefix("http://")
        .and_then(|rest| rest.split('/').next())
        .map(swal_chain_gate::host_of);
    match host {
        Some(host) if swal_chain_gate::is_loopback_host(host) => Ok(base.to_string()),
        _ => fail(
            StatusCode::SERVICE_UNAVAILABLE,
            format!(
                "{} must point to a test node on this machine",
                swal_chain_gate::RPC_ENV
            ),
        ),
    }
}

/// An authenticated store actor for an account this node owns.
fn actor_for(signer: &Signer) -> Reply<Actor> {
    let timestamp_ms = now_ms();
    let signed = signer.sign("POST", "/trade", timestamp_ms, b"");
    Actor::verify(
        &SignedRequest {
            public_key_hex: &signed.public_key_hex,
            signature_hex: &signed.signature_hex,
            timestamp_ms,
            method: "POST",
            path: "/trade",
            body: b"",
        },
        timestamp_ms,
    )
    .map_err(error_response)
}

fn hash32(value: &str) -> Reply<Vec<u8>> {
    match hex_decode(value) {
        Ok(bytes) if bytes.len() == 32 => Ok(bytes),
        _ => fail(StatusCode::CONFLICT, "the listing has an invalid chain id"),
    }
}

/// The id right before `id`, so a page of one after it returns `id` itself.
fn cursor_before(id: &str) -> Reply<String> {
    let mut bytes = hash32(id)?;
    for byte in bytes.iter_mut().rev() {
        let (value, borrow) = byte.overflowing_sub(1);
        *byte = value;
        if !borrow {
            break;
        }
    }
    Ok(hex_encode(bytes))
}

type DeskExt = Extension<Arc<TradeDesk>>;

/// Panel routes. Every one needs the config-edit role: they spend tokens and
/// open purchased content.
pub fn routes<S>(desk: Arc<TradeDesk>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/v2/marketplace/trade", get(status_handler))
        .route("/v2/marketplace/trade/fund", post(fund_handler))
        .route("/v2/marketplace/trade/packs", post(publish_handler))
        .route("/v2/marketplace/trade/{id}/buy", post(buy_handler))
        .route("/v2/marketplace/trade/{id}/open", get(open_handler))
        .route(
            "/v2/marketplace/trade/{id}/withdraw",
            post(withdraw_handler),
        )
        .layer(from_fn(require_permission(|role| {
            crate::security::auth::Permission::can_edit_config(role)
        })))
        .layer(Extension(desk))
}

async fn status_handler(Extension(desk): DeskExt) -> Reply<Json<Value>> {
    let seller = Signer::from_seed(desk.seed("seller")?).public_key_hex();
    let buyer = desk.buyer()?.account_hex().to_string();
    let balances = async {
        Ok::<_, Response>((
            desk.balance(&seller).await?.1,
            desk.balance(&buyer).await?.1,
        ))
    }
    .await
    .ok();
    let db = desk.db();
    let mut stmt = db
        .prepare(
            "SELECT listing_id, title, price_micro, created_at_ms, dek IS NOT NULL
             FROM purchases ORDER BY created_at_ms DESC",
        )
        .map_err(internal)?;
    let purchases = stmt
        .query_map([], |r| {
            Ok(json!({
                "listing_id": r.get::<_, String>(0)?,
                "title": r.get::<_, String>(1)?,
                "price_micro": r.get::<_, i64>(2)?,
                "created_at_ms": r.get::<_, i64>(3)?,
                "delivered": r.get::<_, bool>(4)?,
            }))
        })
        .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
        .map_err(internal)?;
    Ok(Json(json!({
        "network_ready": balances.is_some(),
        "seller_id": seller,
        "seller_balance_micro": balances.map(|b| b.0),
        "buyer_balance_micro": balances.map(|b| b.1),
        "can_fund": std::env::var(FAUCET_SEED_ENV).is_ok_and(|v| !v.trim().is_empty()),
        "purchases": purchases,
    })))
}

async fn fund_handler(Extension(desk): DeskExt) -> Reply<Json<Value>> {
    let seed: [u8; 32] = std::env::var(FAUCET_SEED_ENV)
        .ok()
        .and_then(|raw| hex_decode(raw.trim()).ok())
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| {
            error_status(
                StatusCode::CONFLICT,
                format!("{FAUCET_SEED_ENV} is not configured"),
            )
        })?;
    let _busy = desk.busy.lock().await;
    let to = desk.buyer()?.account_hex().to_string();
    let mut args = hash32(&to)?;
    args.extend_from_slice(&u128::from(FAUCET_AMOUNT_MICRO).to_le_bytes());
    let payload = json!({"TransferSwal": {"to": to, "amount": FAUCET_AMOUNT_MICRO}});
    desk.send_tx(seed, 0x01, &args, payload).await?;
    Ok(Json(json!({"added_micro": FAUCET_AMOUNT_MICRO})))
}

#[derive(Deserialize)]
struct PublishPayload {
    title: String,
    license: License,
    price_micro: u64,
    pack_hex: String,
    /// The seller confirmed they may sell this data.
    consent: bool,
}

/// Checks a plaintext pack and returns its records and namespace. The records are
/// written again from the checked values: raw JSON can hide text from the check,
/// for example under a repeated key.
pub(super) fn readable_pack(pack_hex: &str) -> Reply<(Vec<u8>, String)> {
    let bad = |message: String| error_status(StatusCode::BAD_REQUEST, message);
    if pack_hex.len() > MAX_PACK_BYTES * 2 {
        return Err(bad("the pack is larger than 4 MB".into()));
    }
    let bytes = hex_decode(pack_hex).map_err(|_| bad("pack_hex is not hex".into()))?;
    let (mut entries, namespace) = read_pack_info(&bytes)
        .map_err(|err| bad(format!("the file is not a valid pack: {err}")))?;
    let entry = match (entries.pop(), entries.is_empty()) {
        (Some(entry), true) if entry.name == ENTRY => entry,
        _ => return Err(bad(format!("only packs with a single {ENTRY} can be sold"))),
    };
    let text = std::str::from_utf8(&entry.bytes)
        .map_err(|_| bad("the pack is not readable text; is it already encrypted?".into()))?;
    let privacy = PrivacyPipeline::new();
    let mut records = String::new();
    for (index, line) in text
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
    {
        let record: Value = serde_json::from_str(line)
            .map_err(|_| bad(format!("line {} is not valid JSON", index + 1)))?;
        if privacy.count_pii(&record).total() > 0 {
            return Err(bad(format!(
                "line {} contains personal data or a secret; nothing was published",
                index + 1
            )));
        }
        records.push_str(&record.to_string());
        records.push('\n');
    }
    if records.is_empty() {
        return Err(bad("the pack is empty".into()));
    }
    let namespace = namespace.unwrap_or_default();
    if privacy.count_pii(&json!(namespace)).total() > 0 {
        return Err(bad("the pack name contains personal data".into()));
    }
    Ok((records.into_bytes(), namespace))
}

async fn publish_handler(
    Extension(store): StoreExt,
    Extension(desk): DeskExt,
    Json(req): Json<PublishPayload>,
) -> Reply<Response> {
    if !req.consent {
        return fail(
            StatusCode::BAD_REQUEST,
            "the seller must confirm permission",
        );
    }
    if !(1..=MAX_PRICE_MICRO).contains(&req.price_micro) {
        return fail(StatusCode::BAD_REQUEST, "the price is out of range");
    }
    if req.title.trim().is_empty() {
        return fail(StatusCode::BAD_REQUEST, "the title is empty");
    }
    let (records, namespace) = readable_pack(&req.pack_hex)?;
    let request = json!([req.title, req.license, req.price_micro, req.pack_hex]).to_string();
    let request_hash = pack_content_hash(request.as_bytes(), "publish-request");
    let seller_seed = desk.seed("seller")?;
    let seller = Signer::from_seed(seller_seed);

    let _busy = desk.busy.lock().await;
    // An earlier attempt may have stopped halfway: continue it with the same id.
    let pending: Option<(Vec<u8>, String)> = desk
        .db()
        .query_row(
            "SELECT pack, consent_ref FROM packs WHERE request_hash = ?1 AND listed = 0",
            [&request_hash],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(internal)?;
    let resumed = pending.is_some();
    let mut dek = [0u8; 32];
    let (pack, consent_ref) = match pending {
        Some(found) => found,
        None => {
            OsRng.fill_bytes(&mut dek);
            let sealed = PackEntry {
                name: ENTRY.into(),
                bytes: aes_encrypt(&records, &dek, &NonceBytes::generate()).map_err(internal)?,
            };
            let pack = write_pack_with_namespace(&[sealed], Some(&namespace)).map_err(internal)?;
            // Points to this confirmation without naming who gave it.
            let consent_ref = format!("trade-1:{}:{}", now_ms(), &request_hash[..16]);
            (pack, consent_ref)
        }
    };
    let content_hash = pack_content_hash(&pack, META);
    let dataset_id = pilot_dataset_id(&content_hash, &seller.public_key_hex());
    let new = NewListing {
        seller_id: seller.public_key_hex(),
        title: req.title,
        license: req.license,
        price_credits: req.price_micro,
        on_chain_dataset_id: Some(dataset_id.clone()),
        on_chain_content_hash: Some(content_hash.clone()),
    };
    // Refuse before touching the chain, where a listing cannot be undone.
    listing_policy::admit_listing(&new, Some(consent_ref.clone())).map_err(|err| {
        error_status(
            StatusCode::BAD_REQUEST,
            format!("listing refused by privacy gate: {err}"),
        )
    })?;
    if !resumed {
        desk.db()
            .execute(
                "INSERT INTO packs (dataset_id, pack, dek, consent_ref, request_hash)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![dataset_id, pack, dek.as_slice(), consent_ref, request_hash],
            )
            .map_err(internal)?;
    }
    if !resumed || desk.chain_listing(&dataset_id).await?.is_none() {
        let mut args = hash32(&dataset_id)?;
        args.extend_from_slice(&hash32(&content_hash)?);
        args.extend_from_slice(&u128::from(req.price_micro).to_le_bytes());
        args.extend_from_slice(&(RESOURCE_KIND.len() as u32).to_le_bytes());
        args.extend_from_slice(RESOURCE_KIND.as_bytes());
        let payload = json!({"ListDataset": {
            "dataset_id": dataset_id,
            "content_hash": content_hash,
            "price_swal": req.price_micro,
            "resource_kind": RESOURCE_KIND,
        }});
        desk.send_tx(seller_seed, 0x11, &args, payload).await?;
    }
    let existing = store
        .list_listings()
        .map_err(error_response)?
        .into_iter()
        .find(|l| l.on_chain_dataset_id.as_deref() == Some(dataset_id.as_str()));
    let listing = match existing {
        Some(listing) => listing,
        None => store
            .create_listing(&actor_for(&seller)?, new)
            .map_err(error_response)?,
    };
    desk.db()
        .execute(
            "UPDATE packs SET listed = 1 WHERE dataset_id = ?1",
            [&dataset_id],
        )
        .map_err(internal)?;
    Ok((StatusCode::CREATED, Json(listing)).into_response())
}

#[derive(Deserialize)]
struct BuyPayload {
    /// The price the buyer saw. The purchase stops if it is not the real one.
    price_micro: u64,
}

fn find_listing(store: &MarketStore, id: &str) -> Reply<Listing> {
    store
        .get_listing(id)
        .map_err(error_response)?
        .ok_or_else(|| error_status(StatusCode::NOT_FOUND, "that pack does not exist"))
}

async fn buy_handler(
    Extension(store): StoreExt,
    Extension(gate): GateExt,
    Extension(desk): DeskExt,
    PathParam(id): PathParam<String>,
    Json(req): Json<BuyPayload>,
) -> Reply<Json<Value>> {
    let _busy = desk.busy.lock().await;
    let listing = find_listing(&store, &id)?;
    if desk.purchase(&id)?.is_some() {
        return Ok(Json(json!({"listing_id": id, "charged_micro": 0})));
    }
    let (dataset_id, content_hash) = listing_chain_binding(&listing)?;
    let buyer = desk.buyer()?;
    let paid = desk.has_paid(dataset_id, buyer.account_hex()).await?;
    if !paid {
        if listing.revoked_at_ms.is_some() {
            return fail(StatusCode::CONFLICT, "the seller withdrew this pack");
        }
        desk.sellable(&listing)?;
        // The chain charges its own price, so check that one before paying.
        let row = desk.chain_listing(dataset_id).await?.unwrap_or(Value::Null);
        let price = req.price_micro.to_string();
        if listing.price_credits != req.price_micro
            || row["content_hash"].as_str() != Some(content_hash)
            || row["price_swal"].as_str() != Some(price.as_str())
        {
            return fail(
                StatusCode::CONFLICT,
                "the price or the pack changed; nothing was charged",
            );
        }
    }
    desk.db()
        .execute(
            "INSERT OR IGNORE INTO purchases (listing_id, title, price_micro, created_at_ms)
             VALUES (?1, ?2, ?3, ?4)",
            params![id, listing.title, listing.price_credits as i64, now_ms()],
        )
        .map_err(internal)?;
    if !paid {
        let payload = json!({"BuyDatasetAccess": {"dataset_id": dataset_id}});
        let sent = desk
            .send_tx(desk.seed("buyer")?, 0x12, &hash32(dataset_id)?, payload)
            .await;
        if let Err(response) = sent {
            // 409 is a definite refusal. Anything else may have been charged, so
            // the row stays and a retry asks the chain before paying again.
            if response.status() == StatusCode::CONFLICT {
                desk.db()
                    .execute("DELETE FROM purchases WHERE listing_id = ?1", [&id])
                    .map_err(internal)?;
            }
            return Err(response);
        }
    }
    desk.deliver(&store, &gate, &listing).await?;
    let charged = if paid { 0 } else { listing.price_credits };
    Ok(Json(json!({"listing_id": id, "charged_micro": charged})))
}

async fn open_handler(
    Extension(desk): DeskExt,
    PathParam(id): PathParam<String>,
) -> Reply<Json<Value>> {
    let Some(bought) = desk.purchase(&id)? else {
        return fail(StatusCode::FORBIDDEN, "you have not bought this pack");
    };
    let jsonl = open_pack(&bought.pack, &bought.content_hash, &bought.dek)?;
    Ok(Json(
        json!({"listing_id": id, "content_hash": bought.content_hash, "jsonl": jsonl}),
    ))
}

async fn withdraw_handler(
    Extension(store): StoreExt,
    Extension(gate): GateExt,
    Extension(desk): DeskExt,
    PathParam(id): PathParam<String>,
) -> Reply<Json<Listing>> {
    let _busy = desk.busy.lock().await;
    let listing = find_listing(&store, &id)?;
    // A withdrawn listing cannot release keys: settle an unfinished sale first.
    let unfinished: bool = desk
        .db()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM purchases WHERE listing_id = ?1 AND dek IS NULL)",
            [&id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if unfinished {
        let (dataset_id, _) = listing_chain_binding(&listing)?;
        // No receipt yet does not mean no payment: it may still be queued.
        if !desk
            .has_paid(dataset_id, desk.buyer()?.account_hex())
            .await?
        {
            return fail(
                StatusCode::CONFLICT,
                "a purchase of this pack is unfinished; finish it before withdrawing",
            );
        }
        desk.deliver(&store, &gate, &listing).await?;
    }
    let seller = Signer::from_seed(desk.seed("seller")?);
    store
        .revoke_listing(&actor_for(&seller)?, &id)
        .map(Json)
        .map_err(error_response)
}
