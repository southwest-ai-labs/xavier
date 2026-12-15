use std::sync::Arc;

use serde::Deserialize;
use xavier_ports::{
    ChainVerifierPort, DatasetAccessReceipt, Ed25519AccountId, NamedAdapter, NodeKarmaProfile,
    PortError,
};

/// Minimal read-only JSON GET client injected by the composition root (allows 100% offline tests).
pub trait ChainHttpGetPort: Send + Sync {
    fn get_json(&self, url: &str) -> Result<(u16, Vec<u8>), PortError>;
}

/// Wire JSON returned by `swal-node` `GET /v1/marketplace/access/{dataset_id}/{buyer}`.
#[derive(Debug, Deserialize)]
struct SwalNodeAccessResponse {
    pub has_access: bool,
    /// Optional: real `swal-node` v0.5 `/v1/marketplace/access/...` responses
    /// only carry `has_access` + `receipt`. When absent the adapter fetches the
    /// authoritative current height from `GET /v1/state/summary` on the same
    /// node; it NEVER falls back to the receipt's own `purchased_at_height`
    /// (which would make `purchased_at_height <= node_height` vacuous).
    #[serde(default)]
    pub node_height: Option<u64>,
    pub receipt: Option<SwalNodeReceiptWire>,
}

/// Wire JSON returned by `swal-node` `GET /v1/state/summary`.
#[derive(Debug, Deserialize)]
struct SwalNodeStateSummaryWire {
    pub height: u64,
}

#[derive(Debug, Deserialize)]
struct SwalNodeReceiptWire {
    pub dataset_id: String,
    pub buyer: String,
    pub content_hash: String,
    pub price_paid_swal: u128,
    pub purchased_at_height: u64,
}

#[derive(Debug, Deserialize)]
struct SwalNodeKarmaWire {
    pub account_id: String,
    pub karma_bps: u64,
    pub zero_fee_eligible: bool,
    pub slashed: bool,
}

/// Concrete `ChainVerifierPort` talking to a single `swal-node` endpoint
/// (e.g. `https://chain.swal.network` or standby VPS replica).
pub struct SwalNodeRpcAdapter {
    adapter_id: String,
    base_url: String,
    security_tier: u8,
    http: Arc<dyn ChainHttpGetPort>,
}

impl SwalNodeRpcAdapter {
    pub fn new(
        adapter_id: impl Into<String>,
        base_url: impl Into<String>,
        http: Arc<dyn ChainHttpGetPort>,
    ) -> Self {
        Self {
            adapter_id: adapter_id.into(),
            base_url: base_url.into().trim_end_matches('/').to_string(),
            security_tier: 3, // Equal security tier across verified swal-node replicas
            http,
        }
    }

    /// Fetches the authoritative current chain height from the same
    /// `swal-node` (`GET /v1/state/summary`). Any transport/HTTP/parse failure
    /// is a verification failure: a missing node height must never satisfy
    /// the `purchased_at_height <= node_height` invariant.
    fn fetch_node_height(&self) -> Result<u64, PortError> {
        let url = format!("{}/v1/state/summary", self.base_url);
        let (status, body) =
            self.http
                .get_json(&url)
                .map_err(|err| PortError::ChainVerificationFailed {
                    detail: format!(
                        "access response omitted node_height and state summary failed: {err}"
                    ),
                })?;
        if status != 200 {
            return Err(PortError::ChainVerificationFailed {
                detail: format!(
                    "access response omitted node_height and state summary returned HTTP {status}"
                ),
            });
        }
        let summary: SwalNodeStateSummaryWire =
            serde_json::from_slice(&body).map_err(|err| PortError::ChainVerificationFailed {
                detail: format!(
                    "access response omitted node_height and state summary was invalid JSON: {err}"
                ),
            })?;
        Ok(summary.height)
    }
}

impl NamedAdapter for SwalNodeRpcAdapter {
    fn adapter_id(&self) -> &str {
        &self.adapter_id
    }

    fn security_tier(&self) -> u8 {
        self.security_tier
    }
}

impl ChainVerifierPort for SwalNodeRpcAdapter {
    fn verify_dataset_access(
        &self,
        dataset_id: &str,
        buyer: &Ed25519AccountId,
    ) -> Result<Option<DatasetAccessReceipt>, PortError> {
        if dataset_id.is_empty()
            || !dataset_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            || dataset_id.contains("..")
        {
            return Err(PortError::InvalidInput {
                detail: "invalid dataset_id".to_string(),
            });
        }
        // FIX P0: `buyer` is statically guaranteed to be an Ed25519AccountId (64 hex chars).
        let url = format!(
            "{}/v1/marketplace/access/{}/{}",
            self.base_url,
            dataset_id,
            buyer.as_hex()
        );
        let (status, body) = self.http.get_json(&url)?;
        match status {
            404 => Ok(None),
            200 => {
                let parsed: SwalNodeAccessResponse =
                    serde_json::from_slice(&body).map_err(|e| {
                        PortError::ChainVerificationFailed {
                            detail: format!("invalid JSON from swal-node: {e}"),
                        }
                    })?;
                if !parsed.has_access {
                    return Ok(None);
                }
                let raw = parsed
                    .receipt
                    .ok_or_else(|| PortError::ChainVerificationFailed {
                        detail: "has_access=true without receipt object (fail-closed)".to_string(),
                    })?;
                let buyer_id = Ed25519AccountId::parse_hex(raw.buyer)?;
                let node_height = match parsed.node_height {
                    Some(height) => height,
                    None => self.fetch_node_height()?,
                };
                Ok(Some(DatasetAccessReceipt {
                    dataset_id: raw.dataset_id,
                    buyer: buyer_id,
                    content_hash: raw.content_hash,
                    price_paid_micro_swal: raw.price_paid_swal,
                    purchased_at_height: raw.purchased_at_height,
                    node_height,
                }))
            }
            code => Err(PortError::AdapterUnavailable {
                adapter: self.adapter_id.clone(),
                reason: format!("swal-node HTTP {code}"),
            }),
        }
    }

    fn fetch_node_karma(
        &self,
        account: &Ed25519AccountId,
    ) -> Result<Option<NodeKarmaProfile>, PortError> {
        let url = format!("{}/v1/karma/{}", self.base_url, account.as_hex());
        let (status, body) = self.http.get_json(&url)?;
        match status {
            404 => Ok(None),
            200 => {
                let wire: SwalNodeKarmaWire = serde_json::from_slice(&body).map_err(|e| {
                    PortError::ChainVerificationFailed {
                        detail: format!("invalid karma JSON from swal-node: {e}"),
                    }
                })?;
                Ok(Some(NodeKarmaProfile {
                    account_id: Ed25519AccountId::parse_hex(wire.account_id)?,
                    karma_bps: wire.karma_bps,
                    zero_fee_eligible: wire.zero_fee_eligible,
                    slashed: wire.slashed,
                }))
            }
            code => Err(PortError::AdapterUnavailable {
                adapter: self.adapter_id.clone(),
                reason: format!("swal-node karma HTTP {code}"),
            }),
        }
    }
}
