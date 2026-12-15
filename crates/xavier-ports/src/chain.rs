use serde::{Deserialize, Serialize};

use crate::error::PortError;
use crate::fallback::NamedAdapter;

/// Nominal type enforcing that `swal-chain` queries ALWAYS use an Ed25519 AccountId
/// (32 bytes = 64 lowercase hex chars), preventing the P0 bug where an X25519 encryption key
/// was passed to `GET /v1/marketplace/access/{dataset_id}/{buyer}`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Ed25519AccountId(String);

impl Ed25519AccountId {
    pub fn parse_hex(hex_str: impl Into<String>) -> Result<Self, PortError> {
        let s = hex_str.into().to_ascii_lowercase();
        if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(PortError::InvalidInput {
                detail: format!(
                    "Ed25519AccountId must be 64 hex chars (32 bytes), got len={}",
                    s.len()
                ),
            });
        }
        Ok(Self(s))
    }

    pub fn as_hex(&self) -> &str {
        &self.0
    }
}

/// Verified marketplace receipt returned by `swal-node`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetAccessReceipt {
    pub dataset_id: String,
    pub buyer: Ed25519AccountId,
    pub content_hash: String,
    pub price_paid_micro_swal: u128,
    pub purchased_at_height: u64,
    pub node_height: u64,
}

impl DatasetAccessReceipt {
    /// Strict receipt verification invariant (fail-closed):
    /// content_hash must match pinned pack hash, price >= listing_price, and height <= node_height.
    pub fn verify_against(
        &self,
        expected_dataset_id: &str,
        expected_buyer: &Ed25519AccountId,
        expected_content_hash: &str,
        expected_price_micro_swal: u128,
    ) -> Result<(), PortError> {
        if self.dataset_id != expected_dataset_id {
            return Err(PortError::ChainVerificationFailed {
                detail: "dataset_id mismatch in on-chain receipt".to_string(),
            });
        }
        if &self.buyer != expected_buyer {
            return Err(PortError::ChainVerificationFailed {
                detail: "buyer Ed25519AccountId mismatch in on-chain receipt".to_string(),
            });
        }
        if self.content_hash != expected_content_hash {
            return Err(PortError::ChainVerificationFailed {
                detail: "content_hash mismatch between pack and on-chain receipt".to_string(),
            });
        }
        if self.price_paid_micro_swal < expected_price_micro_swal {
            return Err(PortError::ChainVerificationFailed {
                detail: "price_paid_micro_swal below listing price".to_string(),
            });
        }
        if self.purchased_at_height > self.node_height {
            return Err(PortError::ChainVerificationFailed {
                detail: "receipt purchased_at_height exceeds current node_height".to_string(),
            });
        }
        Ok(())
    }
}

/// Soulbound Karma profile queried from `swal-chain` for source discovery ("nodos válidos").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeKarmaProfile {
    pub account_id: Ed25519AccountId,
    /// Basis points in `0..=10_000` (canonical scale of `swal-chain v0.5.0`).
    pub karma_bps: u64,
    pub zero_fee_eligible: bool,
    pub slashed: bool,
}

/// Outbound port for querying `swal-chain` nodes (primary + standby replica via FallbackChain).
/// MUST ALWAYS fail closed on transport outage — never grant access on error.
pub trait ChainVerifierPort: NamedAdapter {
    fn verify_dataset_access(
        &self,
        dataset_id: &str,
        buyer: &Ed25519AccountId,
    ) -> Result<Option<DatasetAccessReceipt>, PortError>;

    fn fetch_node_karma(
        &self,
        account: &Ed25519AccountId,
    ) -> Result<Option<NodeKarmaProfile>, PortError>;
}
