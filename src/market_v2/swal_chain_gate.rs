//! Sovereign DEK release gate backed by `SwalChainMarketGate` (xavier-adapter-chain).
//!
//! `market-v2` releases wrapped dataset keys through three routes: grant
//! creation, a single grant read, and a grant listing. Those are the only
//! places where key material leaves the daemon, so they are the only places
//! gated here.
//!
//! Authorization is fail-closed by construction:
//! - the gate is keyed by [`Ed25519AccountId`] (`swal-chain` identity), never
//!   by an X25519 encryption key; the wrap key must be the Montgomery form of
//!   that account key ([`montgomery_pubkey_hex`]);
//! - an unreachable/slow node, a malformed response, a misconfigured gate **or
//!   an unset/empty** `XAVIER_SWAL_CHAIN_RPC` is `503`;
//! - a missing, denied or mismatching receipt is `403`;
//! - nothing is released in either case.
//!
//! The verifier's transport is a blocking `std::net::TcpStream` client, so the
//! call runs on `spawn_blocking` under a deadline and never on a Tokio worker.

use std::sync::Arc;
use std::time::Duration;

use ed25519_dalek::VerifyingKey;
use xavier_adapter_chain::{
    AuthorizedDekRelease, ChainHttpGetPort, MarketGrantRequest, SwalChainMarketGate,
    SwalNodeRpcAdapter,
};
use xavier_market::{StdHttpTransport, SwalChainHttpTransport};
use xavier_ports::{CapabilityHealth, CircuitBreakerConfig, PortError, SubsystemHealthState};

/// Base URL of the `swal-node` HTTP API. Unset or empty fails closed (503).
pub const RPC_ENV: &str = "XAVIER_SWAL_CHAIN_RPC";
/// Comma-separated standby `swal-node` base URLs tried in order after the
/// primary through the gate's `FallbackChain`. Empty/unset means primary only.
pub const STANDBY_ENV: &str = "XAVIER_SWAL_CHAIN_STANDBY_RPCS";
/// Per-operation timeout for the node query, in milliseconds.
pub const TIMEOUT_ENV: &str = "XAVIER_SWAL_CHAIN_TIMEOUT_MS";
/// Opt-in for a plaintext `http://` node that is not on loopback. Only for a
/// trusted private network; unset by default.
pub const ALLOW_PLAINTEXT_REMOTE_ENV: &str = "XAVIER_SWAL_CHAIN_ALLOW_PLAINTEXT_REMOTE";

/// Timeout used when [`TIMEOUT_ENV`] is unset. Matches
/// `DEFAULT_SWAL_NODE_TIMEOUT` (5 s); the equality is asserted in the tests.
pub const DEFAULT_TIMEOUT_MS: u64 = 5_000;
const MIN_TIMEOUT_MS: u64 = 100;
const MAX_TIMEOUT_MS: u64 = 30_000;

/// How many distinct listing bindings one list request may verify. Grants over
/// the cap keep their metadata but are returned without key material.
pub const MAX_VERIFICATIONS_PER_REQUEST: usize = 32;

/// Port name emitted by the chain `FallbackChain` health snapshot.
const CHAIN_PORT_NAME: &str = "swal_chain_verifier";

/// Why a release was refused. Both variants must withhold the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateError {
    /// The chain says there is no valid receipt for this buyer/dataset/content.
    Denied(String),
    /// The gate could not get a trustworthy answer (node down, bad config, timeout).
    Unavailable(String),
}

impl GateError {
    /// Reason string without leaking key material.
    pub fn reason(&self) -> &str {
        match self {
            GateError::Denied(reason) | GateError::Unavailable(reason) => reason,
        }
    }
}

/// Minimal blocking HTTP adapter from `xavier_market::StdHttpTransport` to
/// `xavier-adapter-chain::ChainHttpGetPort`. Transport errors are flattened so
/// a URL never leaks into `/health` or an error body.
struct StdChainHttpGet {
    transport: StdHttpTransport,
}

impl ChainHttpGetPort for StdChainHttpGet {
    fn get_json(&self, url: &str) -> Result<(u16, Vec<u8>), PortError> {
        match self.transport.get(url) {
            Ok(response) => Ok((response.status, response.body)),
            Err(_) => Err(PortError::AdapterUnavailable {
                adapter: "swal-node-http".to_string(),
                reason: "swal-node request failed or timed out".to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone)]
enum Mode {
    /// Gate is configured but unusable (unset/empty RPC, invalid URL/timeout).
    /// Every authorization is refused with `Unavailable` (503).
    Invalid(String),
    Ready {
        gate: Arc<SwalChainMarketGate>,
        deadline: Duration,
    },
}

/// Resolved gate configuration, built once when the routes are mounted.
#[derive(Debug, Clone)]
pub struct SwalChainGate {
    mode: Mode,
}

impl SwalChainGate {
    /// Reads the gate configuration from the process environment.
    pub fn from_env() -> Self {
        Self::from_values_with_standby(
            std::env::var_os(RPC_ENV).map(|value| value.into_string().unwrap_or_default()),
            std::env::var(STANDBY_ENV).ok(),
            std::env::var(TIMEOUT_ENV).ok(),
            std::env::var(ALLOW_PLAINTEXT_REMOTE_ENV).is_ok_and(|value| truthy(&value)),
        )
    }

    /// Testable constructor over already-read values (primary endpoint only).
    pub fn from_values(
        rpc: Option<String>,
        timeout_ms: Option<String>,
        allow_plaintext_remote: bool,
    ) -> Self {
        Self::from_values_with_standby(rpc, None, timeout_ms, allow_plaintext_remote)
    }

    /// Testable constructor over already-read values, including standby replicas.
    pub fn from_values_with_standby(
        rpc: Option<String>,
        standby_rpcs: Option<String>,
        timeout_ms: Option<String>,
        allow_plaintext_remote: bool,
    ) -> Self {
        let Some(raw) = rpc.map(|value| value.trim().to_string()) else {
            return Self {
                mode: Mode::Invalid(format!(
                    "{RPC_ENV} is unset; the swal-chain gate fails closed (503)"
                )),
            };
        };
        if raw.is_empty() {
            // Presente pero vacío no es lo mismo que ausente. Un drop-in de
            // systemd con `${VAR}` sin expandir dejaba la puerta apagada sin
            // avisar; ahora falla cerrado. Para desactivarla, no existe opt-out.
            return Self {
                mode: Mode::Invalid(format!(
                    "{RPC_ENV} is set but empty; the swal-chain gate fails closed (503)"
                )),
            };
        }
        let timeout = match timeout_ms
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            None => Duration::from_millis(DEFAULT_TIMEOUT_MS),
            Some(value) => match value.parse::<u64>() {
                Ok(ms) if (MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&ms) => {
                    Duration::from_millis(ms)
                }
                _ => {
                    return Self {
                        mode: Mode::Invalid(format!(
                            "{TIMEOUT_ENV} must be an integer between {MIN_TIMEOUT_MS} and {MAX_TIMEOUT_MS}"
                        )),
                    };
                }
            },
        };
        if let Err(reason) = validate_rpc_url(&raw, allow_plaintext_remote) {
            return Self {
                mode: Mode::Invalid(reason),
            };
        }

        let mut endpoints: Vec<(String, String)> =
            vec![("swal-node-primary".to_string(), raw)];
        if let Some(standby) = standby_rpcs {
            for entry in standby.split(',') {
                let entry = entry.trim();
                if entry.is_empty() {
                    continue;
                }
                if let Err(reason) = validate_rpc_url(entry, allow_plaintext_remote) {
                    return Self {
                        mode: Mode::Invalid(format!("{STANDBY_ENV}: {reason}")),
                    };
                }
                let id = format!("swal-node-standby-{}", endpoints.len());
                endpoints.push((id, entry.to_string()));
            }
        }

        let mut adapters: Vec<Arc<dyn xavier_ports::ChainVerifierPort>> = Vec::new();
        for (label, url) in endpoints {
            let http = Arc::new(StdChainHttpGet {
                transport: StdHttpTransport::new(timeout),
            });
            adapters.push(Arc::new(SwalNodeRpcAdapter::new(label, url, http)));
        }

        let gate = SwalChainMarketGate::new(CircuitBreakerConfig::default(), adapters);
        Self {
            mode: Mode::Ready {
                gate: Arc::new(gate),
                // The std transport applies `timeout` per connect/write/read.
                deadline: timeout.saturating_mul(3) + Duration::from_millis(500),
            },
        }
    }

    /// True when the gate is explicitly off. With the fail-closed wiring it is
    /// never off; kept for callers that only need to know whether authorization
    /// will be attempted.
    pub fn is_disabled(&self) -> bool {
        false
    }

    /// The configuration problem when the gate is unusable.
    pub fn invalid_reason(&self) -> Option<&str> {
        match &self.mode {
            Mode::Invalid(reason) => Some(reason),
            Mode::Ready { .. } => None,
        }
    }

    /// `/health` snapshot of the chain `FallbackChain`. Misconfiguration is
    /// exposed as `FailClosed` without echoing endpoint URLs or credentials.
    pub fn health_snapshot(&self) -> CapabilityHealth {
        match &self.mode {
            Mode::Ready { gate, .. } => gate.health_snapshot(),
            Mode::Invalid(_) => CapabilityHealth {
                port_name: CHAIN_PORT_NAME.to_string(),
                state: SubsystemHealthState::FailClosed,
                active_adapter: None,
                degraded_reason: Some(
                    "swal-chain RPC unavailable or misconfigured; gate fails closed".to_string(),
                ),
                adapters: Vec::new(),
            },
        }
    }

    /// Verifies an on-chain access receipt for the grant request and asserts
    /// the receipt matches dataset, buyer `Ed25519AccountId`, content hash and
    /// listing price.
    ///
    /// The blocking HTTP client runs on `spawn_blocking` under the total
    /// deadline, so a slow node cannot stall the async runtime.
    #[allow(clippy::result_large_err)]
    pub async fn authorize(
        &self,
        request: &MarketGrantRequest,
    ) -> Result<AuthorizedDekRelease, GateError> {
        match &self.mode {
            Mode::Invalid(reason) => Err(GateError::Unavailable(format!(
                "swal-chain gate is unavailable: {reason}"
            ))),
            Mode::Ready { gate, deadline } => {
                let gate = Arc::clone(gate);
                let request = request.clone();
                let call = tokio::task::spawn_blocking(move || gate.authorize_release(&request));
                match tokio::time::timeout(*deadline, call).await {
                    Err(_) => Err(GateError::Unavailable(
                        "swal-node access check timed out".to_string(),
                    )),
                    Ok(Err(err)) => Err(GateError::Unavailable(format!(
                        "swal-node access check task failed: {err}"
                    ))),
                    Ok(Ok(Ok(release))) => Ok(release),
                    Ok(Ok(Err(err))) => Err(map_port_error(err)),
                }
            }
        }
    }
}

fn map_port_error(err: PortError) -> GateError {
    match err {
        PortError::ChainVerificationFailed { detail } => GateError::Denied(detail),
        PortError::InvalidInput { detail } => GateError::Denied(detail),
        PortError::CryptoVerificationFailed { detail } => GateError::Denied(detail),
        other => GateError::Unavailable(other.to_string()),
    }
}

fn truthy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Rejects origins the std transport cannot secure: `https://` (no TLS client
/// here), URLs with credentials or query/fragment noise, and plaintext
/// non-loopback hosts unless the operator opts in.
fn validate_rpc_url(raw: &str, allow_plaintext_remote: bool) -> Result<(), String> {
    if raw.chars().any(char::is_whitespace) {
        return Err(format!("{RPC_ENV} must not contain whitespace"));
    }
    if raw.contains('@') {
        return Err(format!("{RPC_ENV} must not carry credentials"));
    }
    if raw.contains('?') || raw.contains('#') {
        return Err(format!(
            "{RPC_ENV} must be a bare base URL without query or fragment"
        ));
    }
    let rest = if let Some(rest) = raw.strip_prefix("http://") {
        rest
    } else if raw.starts_with("https://") {
        return Err(format!(
            "{RPC_ENV} cannot use https://: the bundled std transport has no TLS client. \
             Point it at a loopback swal-node over http://, or inject a TLS transport"
        ));
    } else {
        return Err(format!("{RPC_ENV} must start with http://"));
    };
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() {
        return Err(format!("{RPC_ENV} is missing a host"));
    }
    let host = host_of(authority);
    if host.is_empty() {
        return Err(format!("{RPC_ENV} is missing a host"));
    }
    if !is_loopback_host(host) && !allow_plaintext_remote {
        return Err(format!(
            "{RPC_ENV} points at a non-loopback host over plaintext http; set \
             {ALLOW_PLAINTEXT_REMOTE_ENV}=1 only on a trusted private network"
        ));
    }
    Ok(())
}

pub(super) fn host_of(authority: &str) -> &str {
    if let Some(rest) = authority.strip_prefix('[') {
        // Bracketed IPv6 literal, with or without a port.
        return rest.split(']').next().unwrap_or_default();
    }
    match authority.rsplit_once(':') {
        Some((host, _port)) => host,
        None => authority,
    }
}

pub(super) fn is_loopback_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host == "localhost"
        || host == "::1"
        || host == "0:0:0:0:0:0:0:1"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|address| address.is_loopback())
}

/// Returns the X25519 public key (lowercase hex) that corresponds to an ed25519
/// account key: the Montgomery form of its verifying key.
///
/// This is the only accepted link between a chain `AccountId` and the key a
/// dataset is wrapped to. A buyer that wraps to an unrelated X25519 key cannot
/// prove ownership of that key from their account, so the gate refuses it.
pub fn montgomery_pubkey_hex(ed25519_account_hex: &str) -> Result<String, String> {
    let bytes = crate::crypto::hex_decode(ed25519_account_hex.trim())
        .map_err(|err| format!("account id is not hex: {err}"))?;
    let key: [u8; 32] = bytes
        .try_into()
        .map_err(|_| "account id must be 32 bytes".to_string())?;
    let verifying = VerifyingKey::from_bytes(&key)
        .map_err(|err| format!("account id is not a valid ed25519 key: {err}"))?;
    Ok(crate::crypto::hex_encode(
        verifying.to_montgomery().as_bytes(),
    ))
}

/// Checks that `wrap_key_hex` is the Montgomery form of `account_hex`.
pub fn wrap_key_matches_account(account_hex: &str, wrap_key_hex: &str) -> Result<bool, String> {
    let derived = montgomery_pubkey_hex(account_hex)?;
    Ok(derived.eq_ignore_ascii_case(wrap_key_hex.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use xavier_ports::{Ed25519AccountId, HybridKemPublicKey};

    fn sample_request() -> MarketGrantRequest {
        MarketGrantRequest {
            on_chain_dataset_id: "a".repeat(64),
            pinned_content_hash: "c".repeat(64),
            listing_price_micro_swal: 25,
            buyer_ed25519: Ed25519AccountId::parse_hex("b".repeat(64)).unwrap(),
            recipient_kem_key: HybridKemPublicKey {
                x25519_pubkey_hex: "d".repeat(64),
                ml_kem_pubkey_b64: String::new(),
                kem_level: "x25519".to_string(),
            },
        }
    }

    #[test]
    fn default_timeout_tracks_the_verifier_default() {
        assert_eq!(
            DEFAULT_TIMEOUT_MS,
            xavier_market::DEFAULT_SWAL_NODE_TIMEOUT.as_millis() as u64
        );
    }

    #[test]
    fn fasec_unset_and_empty_rpc_fail_closed_instead_of_disabling() {
        let unset = SwalChainGate::from_values(None, None, false);
        assert!(!unset.is_disabled());
        assert!(unset
            .invalid_reason()
            .expect("unset is invalid")
            .contains("unset"));

        for raw in ["", "   "] {
            let gate = SwalChainGate::from_values(Some(raw.into()), None, false);
            assert!(!gate.is_disabled());
            assert!(
                gate.invalid_reason().unwrap().contains("empty"),
                "empty {raw:?} must report a configuration error"
            );
        }
    }

    #[tokio::test]
    async fn fasec_unset_rpc_denies_authorization_with_unavailable() {
        let gate = SwalChainGate::from_values(None, None, false);
        let err = gate
            .authorize(&sample_request())
            .await
            .expect_err("unset RPC must deny");
        assert!(
            matches!(err, GateError::Unavailable(_)),
            "unset RPC must map to 503/Unavailable, got {err:?}"
        );
        let health = gate.health_snapshot();
        assert_eq!(health.state, SubsystemHealthState::FailClosed);
        assert_eq!(health.port_name, CHAIN_PORT_NAME);
    }

    #[test]
    fn invalid_configuration_is_reported_instead_of_silently_disabling() {
        let https =
            SwalChainGate::from_values(Some("https://node.example:8545".into()), None, false);
        assert!(https.invalid_reason().unwrap().contains("https"));

        let remote = SwalChainGate::from_values(Some("http://10.0.0.5:8545".into()), None, false);
        assert!(remote.invalid_reason().unwrap().contains("non-loopback"));

        let creds =
            SwalChainGate::from_values(Some("http://user:pw@127.0.0.1:8545".into()), None, false);
        assert!(creds.invalid_reason().unwrap().contains("credentials"));
        // `/health` must never echo URL credentials or endpoints.
        let health = serde_json::to_string(&creds.health_snapshot()).unwrap();
        assert!(!health.contains("user"));
        assert!(!health.contains("pw"));
        assert!(!health.contains("8545"));

        let bad_timeout = SwalChainGate::from_values(
            Some("http://127.0.0.1:8545".into()),
            Some("0".into()),
            false,
        );
        assert!(bad_timeout.invalid_reason().unwrap().contains("TIMEOUT"));

        let bad_standby = SwalChainGate::from_values_with_standby(
            Some("http://127.0.0.1:8545".into()),
            Some("http://10.0.0.5:8545".into()),
            None,
            false,
        );
        assert!(bad_standby
            .invalid_reason()
            .unwrap()
            .contains("non-loopback"));
    }

    #[test]
    fn loopback_and_opt_in_remote_hosts_are_accepted() {
        for url in [
            "http://127.0.0.1:8545",
            "http://127.1.2.3:8545/mesh",
            "http://localhost:8545",
            "http://[::1]:8545",
        ] {
            let gate = SwalChainGate::from_values(Some(url.into()), None, false);
            assert!(gate.invalid_reason().is_none(), "rejected {url}");
            assert!(!gate.is_disabled());
        }
        let opted_in = SwalChainGate::from_values(Some("http://10.0.0.5:8545".into()), None, true);
        assert!(opted_in.invalid_reason().is_none());
    }

    #[test]
    fn montgomery_link_matches_the_x25519_key_derived_from_the_account() {
        let signing = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let account = crate::crypto::hex_encode(signing.verifying_key().as_bytes());

        let linked = montgomery_pubkey_hex(&account).expect("montgomery");
        assert!(wrap_key_matches_account(&account, &linked).unwrap());
        assert!(wrap_key_matches_account(&account, &linked.to_uppercase()).unwrap());

        let unrelated = crate::crypto::hex_encode([9u8; 32]);
        assert!(!wrap_key_matches_account(&account, &unrelated).unwrap());
        assert!(montgomery_pubkey_hex("not-hex").is_err());
    }
}
