//! Sovereign DEK release gate backed by a `swal-chain` access receipt.
//!
//! `market-v2` releases wrapped dataset keys through three routes: grant
//! creation, a single grant read, and a grant listing. Those are the only
//! places where key material leaves the daemon, so they are the only places
//! gated here.
//!
//! The gate is on when [`RPC_ENV`] (`XAVIER_SWAL_CHAIN_RPC`) holds the base URL
//! of a `swal-node` HTTP endpoint. With the variable unset or empty, behaviour
//! is exactly the pre-gate one (compatibility with explicit opt-out).
//!
//! When the gate is on it fails closed (the batch list keeps `200` and sanitizes
//! the grants it cannot verify):
//! - a missing, denied or mismatching receipt is `403`;
//! - an unreachable/slow node, a malformed response, or an invalid gate
//!   configuration is `503`;
//! - nothing is released in either case.
//!
//! Identity contract: `swal-chain` authorizes an `AccountId`, the buyer's
//! ed25519 public key (64 lowercase hex). A wrapped key, however, is encrypted
//! to an X25519 public key. The two are linked cryptographically: the X25519
//! key must be the Montgomery form of the account's ed25519 verifying key
//! ([`montgomery_pubkey_hex`]). No persisted mapping and no unsigned client
//! assertion is accepted.
//!
//! The verifier's transport is a blocking `std::net::TcpStream` client, so the
//! call runs on `spawn_blocking` under a deadline and never on a Tokio worker.

use std::time::Duration;

use ed25519_dalek::VerifyingKey;
use xavier_market::{StdHttpTransport, SwalChainVerifier, SwalChainVerifyError};

/// Base URL of the `swal-node` HTTP API. Empty or unset leaves the gate off.
pub const RPC_ENV: &str = "XAVIER_SWAL_CHAIN_RPC";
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

#[derive(Debug, Clone)]
enum Mode {
    Disabled,
    Invalid(String),
    Ready {
        verifier: SwalChainVerifier<StdHttpTransport>,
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
        // `var_os` + `into_string().unwrap_or_default()` distingue "no está" de
        // "está pero no es UTF-8 válido": lo primero desactiva la puerta, lo
        // segundo la deja en `Invalid` y responde 503. Con `var(..).ok()` ambos
        // casos se confundían y un valor corrupto apagaba la puerta en silencio.
        Self::from_values(
            std::env::var_os(RPC_ENV).map(|value| value.into_string().unwrap_or_default()),
            std::env::var(TIMEOUT_ENV).ok(),
            std::env::var(ALLOW_PLAINTEXT_REMOTE_ENV).is_ok_and(|value| truthy(&value)),
        )
    }

    /// Testable constructor over already-read values.
    pub fn from_values(
        rpc: Option<String>,
        timeout_ms: Option<String>,
        allow_plaintext_remote: bool,
    ) -> Self {
        let Some(raw) = rpc.map(|value| value.trim().to_string()) else {
            return Self {
                mode: Mode::Disabled,
            };
        };
        if raw.is_empty() {
            // Presente pero vacío no es lo mismo que ausente. Un drop-in de
            // systemd con `${VAR}` sin expandir dejaba la puerta apagada sin
            // avisar; ahora falla cerrado. Para desactivarla, quitar la variable.
            return Self {
                mode: Mode::Invalid(format!(
                    "{RPC_ENV} is set but empty; unset it to disable the swal-chain gate"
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
                    }
                }
            },
        };
        if let Err(reason) = validate_rpc_url(&raw, allow_plaintext_remote) {
            return Self {
                mode: Mode::Invalid(reason),
            };
        }
        match SwalChainVerifier::with_timeout(&raw, timeout) {
            Ok(verifier) => Self {
                mode: Mode::Ready {
                    // The std transport applies `timeout` per connect/write/read.
                    deadline: timeout.saturating_mul(3) + Duration::from_millis(500),
                    verifier,
                },
            },
            Err(err) => Self {
                mode: Mode::Invalid(err.to_string()),
            },
        }
    }

    /// True when the gate is explicitly off (no `swal-node` configured).
    pub fn is_disabled(&self) -> bool {
        matches!(self.mode, Mode::Disabled)
    }

    /// The configuration problem when the gate is on but unusable.
    pub fn invalid_reason(&self) -> Option<&str> {
        match &self.mode {
            Mode::Invalid(reason) => Some(reason),
            _ => None,
        }
    }

    /// Verifies an on-chain access receipt for `dataset_id`/`buyer_account_id`
    /// and asserts the receipt's content hash equals `content_hash`.
    ///
    /// The blocking HTTP client runs on `spawn_blocking` under the total
    /// deadline, so a slow node cannot stall the async runtime.
    pub async fn authorize(
        &self,
        dataset_id: &str,
        buyer_account_id: &str,
        content_hash: &str,
    ) -> Result<(), GateError> {
        match &self.mode {
            Mode::Disabled => Ok(()),
            Mode::Invalid(reason) => Err(GateError::Unavailable(format!(
                "swal-chain gate is misconfigured: {reason}"
            ))),
            Mode::Ready { verifier, deadline } => {
                let verifier = verifier.clone();
                let dataset = dataset_id.to_string();
                let buyer = buyer_account_id.to_string();
                let hash = content_hash.to_string();
                let call = tokio::task::spawn_blocking(move || {
                    verifier.verify_access_for_dek(&dataset, &buyer, Some(&hash))
                });
                match tokio::time::timeout(*deadline, call).await {
                    Err(_) => Err(GateError::Unavailable(
                        "swal-node access check timed out".to_string(),
                    )),
                    Ok(Err(err)) => Err(GateError::Unavailable(format!(
                        "swal-node access check task failed: {err}"
                    ))),
                    Ok(Ok(Ok(_receipt))) => Ok(()),
                    Ok(Ok(Err(err))) => Err(map_verify_error(err)),
                }
            }
        }
    }
}

fn map_verify_error(err: SwalChainVerifyError) -> GateError {
    match err {
        SwalChainVerifyError::AccessDenied {
            dataset_id,
            buyer,
            reason,
        } => GateError::Denied(format!(
            "no on-chain access for dataset {dataset_id} and buyer {buyer}: {reason}"
        )),
        mismatched @ SwalChainVerifyError::ContentHashMismatch { .. } => {
            GateError::Denied(mismatched.to_string())
        }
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

    #[test]
    fn default_timeout_tracks_the_verifier_default() {
        assert_eq!(
            DEFAULT_TIMEOUT_MS,
            xavier_market::DEFAULT_SWAL_NODE_TIMEOUT.as_millis() as u64
        );
    }

    #[test]
    fn unset_rpc_disables_the_gate_but_empty_rpc_fails_closed() {
        // Ausente = la puerta está apagada a propósito.
        assert!(SwalChainGate::from_values(None, None, false).is_disabled());

        // Presente pero vacía o sólo espacios = configuración rota. Antes se
        // trataba como "apagada", así que un drop-in de systemd con `${VAR}` sin
        // expandir desactivaba la puerta en silencio. Ahora falla cerrado.
        for raw in ["", "   "] {
            let gate = SwalChainGate::from_values(Some(raw.into()), None, false);
            assert!(
                !gate.is_disabled(),
                "empty {raw:?} must not disable the gate"
            );
            assert!(
                gate.invalid_reason().unwrap().contains("empty"),
                "empty {raw:?} must report a configuration error"
            );
        }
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

        let bad_timeout = SwalChainGate::from_values(
            Some("http://127.0.0.1:8545".into()),
            Some("0".into()),
            false,
        );
        assert!(bad_timeout.invalid_reason().unwrap().contains("TIMEOUT"));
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
