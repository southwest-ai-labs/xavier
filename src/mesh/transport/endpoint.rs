//! Peer endpoint validation for secret-bearing mesh requests.
//!
//! Every request [`super::MeshTransport`] sends to a peer carries
//! `X-Xavier-Token`, and a peer chooses `endpoint_url` when it announces
//! itself. Without a check, a malicious peer can name any address and receive
//! the node's token on every keepalive, manifest or sync call.
//! [`validate_peer_endpoint`] vets the destination before any request is built.
//!
//! The mesh runs on a LAN, so private ranges (`10/8`, `172.16/12`,
//! `192.168/16`, `fc00::/7`) are legitimate peers. Addresses that can never be
//! a remote node — loopback, unspecified, link-local (including the cloud
//! metadata endpoint), multicast and broadcast — are refused. Loopback is
//! re-enabled only by `XAVIER_MESH_ALLOW_LOOPBACK=1`, for tests and local
//! development.
//!
//! Domain names are checked by name and never resolved here. Resolving would
//! be a time-of-check/time-of-use gap, because reqwest resolves again when it
//! connects. A name cannot be proven to stay on the LAN, so the only domains
//! refused are the ones that are loopback by definition: `localhost` and
//! `*.localhost`.

use std::net::{IpAddr, Ipv4Addr};

use url::{Host, Url};

/// Env var that re-enables loopback peers for tests and local development.
pub const ALLOW_LOOPBACK_ENV: &str = "XAVIER_MESH_ALLOW_LOOPBACK";

/// `fe80::/10`, link-local. `Ipv6Addr::is_unicast_link_local` is not stable.
const IPV6_LINK_LOCAL_MASK: u16 = 0xffc0;
const IPV6_LINK_LOCAL_PREFIX: u16 = 0xfe80;

/// Link-local metadata endpoint published by cloud providers.
const CLOUD_METADATA_V4: Ipv4Addr = Ipv4Addr::new(169, 254, 169, 254);

/// Parses and vets a peer base URL before `X-Xavier-Token` may be attached.
///
/// The returned [`Url`] is the vetted value callers must build on; using the
/// original string would skip the normalisation this check validated.
pub fn validate_peer_endpoint(peer_url: &str) -> Result<Url, String> {
    let url = Url::parse(peer_url).map_err(|e| format!("not a valid URL: {e}"))?;

    match url.scheme() {
        "http" | "https" => {}
        other => return Err(format!("scheme {other:?} is not http or https")),
    }

    match url.host().ok_or("URL has no host")? {
        Host::Ipv4(ip) => validate_ip(IpAddr::V4(ip))?,
        Host::Ipv6(ip) => validate_ip(IpAddr::V6(ip))?,
        Host::Domain(domain) => validate_domain(domain)?,
    }

    Ok(url)
}

/// Rejects the address categories that can never be a remote mesh peer.
fn validate_ip(ip: IpAddr) -> Result<(), String> {
    if ip.is_loopback() {
        return if loopback_allowed() {
            Ok(())
        } else {
            Err(format!(
                "loopback address {ip} (set {ALLOW_LOOPBACK_ENV}=1 for tests only)"
            ))
        };
    }

    if let IpAddr::V6(v6) = ip {
        // `::ffff:127.0.0.1` must be judged as the IPv4 loopback it is.
        if let Some(v4) = v6.to_ipv4_mapped() {
            return validate_ip(IpAddr::V4(v4));
        }
    }

    match ip {
        IpAddr::V4(v4) => {
            let reason = if v4 == CLOUD_METADATA_V4 {
                "cloud metadata address"
            } else if v4.is_unspecified() {
                "unspecified address"
            } else if v4.is_link_local() {
                "link-local address"
            } else if v4.is_multicast() {
                "multicast address"
            } else if v4.is_broadcast() {
                "broadcast address"
            } else {
                // `is_private()` (10/8, 172.16/12, 192.168/16) is a valid
                // mesh peer: the mesh is a LAN.
                return Ok(());
            };
            Err(format!("{reason} {v4}"))
        }
        IpAddr::V6(v6) => {
            let reason = if v6.is_unspecified() {
                "unspecified address"
            } else if (v6.segments()[0] & IPV6_LINK_LOCAL_MASK) == IPV6_LINK_LOCAL_PREFIX {
                "link-local address"
            } else if v6.is_multicast() {
                "multicast address"
            } else {
                // `fc00::/7` unique-local is a valid mesh peer.
                return Ok(());
            };
            Err(format!("{reason} {v6}"))
        }
    }
}

/// Rejects loopback-by-definition domain names; every other name is allowed.
fn validate_domain(domain: &str) -> Result<(), String> {
    let name = domain.trim_end_matches('.').to_ascii_lowercase();
    if name.is_empty() {
        return Err("URL host is empty".to_string());
    }
    if name == "localhost" || name.ends_with(".localhost") {
        return if loopback_allowed() {
            Ok(())
        } else {
            Err(format!(
                "loopback host {domain:?} (set {ALLOW_LOOPBACK_ENV}=1 for tests only)"
            ))
        };
    }
    Ok(())
}

/// `XAVIER_MESH_ALLOW_LOOPBACK=1` is the only value that opens loopback.
fn loopback_allowed() -> bool {
    std::env::var(ALLOW_LOOPBACK_ENV)
        .map(|value| value.trim() == "1")
        .unwrap_or(false)
}

/// Test-only guard: sets `XAVIER_MESH_ALLOW_LOOPBACK` and restores it on drop.
///
/// Every test that reads the variable must be `#[serial]`, or a loopback
/// rejection could race with a test that enables it.
#[cfg(test)]
pub(crate) struct LoopbackEnvGuard {
    previous: Option<std::ffi::OsString>,
}

#[cfg(test)]
impl LoopbackEnvGuard {
    pub(crate) fn set(value: Option<&str>) -> Self {
        let previous = std::env::var_os(ALLOW_LOOPBACK_ENV);
        match value {
            Some(value) => std::env::set_var(ALLOW_LOOPBACK_ENV, value),
            None => std::env::remove_var(ALLOW_LOOPBACK_ENV),
        }
        Self { previous }
    }
}

#[cfg(test)]
impl Drop for LoopbackEnvGuard {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(previous) => std::env::set_var(ALLOW_LOOPBACK_ENV, previous),
            None => std::env::remove_var(ALLOW_LOOPBACK_ENV),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;

    /// Every test here is `#[serial]`: they read a process-wide env var.
    #[test]
    #[serial]
    fn lan_addresses_are_allowed() {
        // The mesh is a LAN network: private ranges are the intended peers.
        for url in [
            "http://10.0.0.5:8006",
            "http://172.16.4.4:8006",
            "http://172.31.255.254:8006",
            "http://192.168.1.20:8006",
            "http://[fd00::1]:8006",
            "http://[fc00::1]",
            "http://192.168.1.20:8006/xavier",
        ] {
            assert!(
                validate_peer_endpoint(url).is_ok(),
                "{url} must be a valid LAN peer: {:?}",
                validate_peer_endpoint(url)
            );
        }
    }

    #[test]
    #[serial]
    fn public_addresses_and_domains_are_allowed_without_resolving_them() {
        for url in [
            "http://203.0.113.10:8006",
            "https://mesh.example.com:8006",
            "http://xavier.example.org",
            "https://münchen.example",
        ] {
            assert!(
                validate_peer_endpoint(url).is_ok(),
                "{url} must be accepted: {:?}",
                validate_peer_endpoint(url)
            );
        }
    }

    #[test]
    #[serial]
    fn non_http_schemes_and_missing_hosts_are_rejected() {
        let _env = LoopbackEnvGuard::set(None);
        for url in [
            "ftp://192.168.1.20:8006",
            "file:///etc/passwd",
            "ws://192.168.1.20:8006",
            "mailto:peer@example.com",
            "not-a-url",
            "http://",
        ] {
            assert!(
                validate_peer_endpoint(url).is_err(),
                "{url} must be rejected"
            );
        }
    }

    #[test]
    #[serial]
    fn loopback_is_rejected_without_the_opt_in() {
        let _env = LoopbackEnvGuard::set(None);
        for url in [
            "http://127.0.0.1:8006",
            "http://127.9.9.9:8006",
            "http://[::1]:8006",
            "http://localhost:8006",
            "http://LOCALHOST:8006",
            "http://peer.localhost:8006",
            "http://localhost.",
            "http://[::ffff:127.0.0.1]:8006",
            // WHATWG normalises decimal IPv4 to 127.0.0.1.
            "http://2130706433:8006",
        ] {
            let err = validate_peer_endpoint(url).expect_err(url);
            assert!(err.contains("loopback"), "{url} -> {err}");
        }
    }

    #[test]
    #[serial]
    fn the_opt_in_allows_only_loopback() {
        let _env = LoopbackEnvGuard::set(Some("1"));
        for url in [
            "http://127.0.0.1:8006",
            "http://[::1]:8006",
            "http://localhost:8006",
            "http://peer.localhost:8006",
        ] {
            assert!(
                validate_peer_endpoint(url).is_ok(),
                "{url} must be allowed with the opt-in"
            );
        }

        // Everything that is not loopback stays refused.
        for url in [
            "http://169.254.169.254",
            "http://169.254.1.1",
            "http://0.0.0.0:8006",
            "http://[::]",
            "http://[fe80::1]",
            "http://224.0.0.1",
            "http://[ff02::1]",
            "http://255.255.255.255",
        ] {
            assert!(
                validate_peer_endpoint(url).is_err(),
                "{url} must stay refused even with the opt-in"
            );
        }
    }

    #[test]
    #[serial]
    fn every_forbidden_address_category_is_rejected() {
        let _env = LoopbackEnvGuard::set(None);
        for (url, reason) in [
            ("http://169.254.1.1:8006", "link-local"),
            ("http://[fe80::1]:8006", "link-local"),
            ("http://169.254.169.254", "metadata"),
            ("http://0.0.0.0:8006", "unspecified"),
            ("http://[::]", "unspecified"),
            ("http://224.0.0.1:8006", "multicast"),
            ("http://239.255.255.250", "multicast"),
            ("http://[ff02::1]", "multicast"),
            ("http://255.255.255.255", "broadcast"),
        ] {
            let err = validate_peer_endpoint(url).expect_err(url);
            assert!(err.contains(reason), "{url} -> {err}");
        }
    }

    #[test]
    #[serial]
    fn the_opt_in_is_exactly_one() {
        let _env = LoopbackEnvGuard::set(Some("true"));
        assert!(validate_peer_endpoint("http://127.0.0.1:8006").is_err());
        let _env = LoopbackEnvGuard::set(Some("0"));
        assert!(validate_peer_endpoint("http://127.0.0.1:8006").is_err());
    }
}
