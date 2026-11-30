//! URL validation for security scanning
//!
//! Provides the implementation and data structures for this module's
//! responsibilities within the Xavier cognitive memory system.
use reqwest::Url;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};

/// Returns `true` if `ip` is loopback, private, link-local, ULA (`fc00::/7`),
/// CGNAT (`100.64.0.0/10`), unspecified, multicast, or IPv4-mapped IPv6 to any of those.
pub fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_forbidden_v4(mapped);
            }
            let segments = v6.segments();
            let is_ula = (segments[0] & 0xfe00) == 0xfc00; // fc00::/7
            let is_link_local = (segments[0] & 0xffc0) == 0xfe80; // fe80::/10
            v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() || is_ula || is_link_local
        }
    }
}

fn is_forbidden_v4(v4: Ipv4Addr) -> bool {
    let octets = v4.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0xc0) == 64; // 100.64.0.0/10
    let is_benchmark = octets[0] == 198 && (octets[1] & 0xfe) == 18; // 198.18.0.0/15
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || is_cgnat
        || is_benchmark
}

/// Validates a URL intended for internal Xavier daemon communication (allows explicit
/// loopback `127.0.0.1` / `::1` / `localhost`, while blocking metadata, private non-loopback,
/// link-local, ULA, CGNAT, unspecified, and multicast targets).
pub fn validate_internal_url(url_str: &str) -> Result<Url, String> {
    validate_url_inner(url_str, true)
}

/// Validates an outbound URL against SSRF (blocks loopback, private, link-local, ULA, CGNAT,
/// unspecified, IPv4-mapped IPv6, metadata hostnames, localhost, and DNS resolutions to those).
pub fn validate_outbound_url(url_str: &str) -> Result<Url, String> {
    validate_url_inner(url_str, false)
}

fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return ip.is_loopback();
    }
    false
}

fn validate_url_inner(url_str: &str, allow_loopback: bool) -> Result<Url, String> {
    let url = Url::parse(url_str).map_err(|e| format!("Invalid URL format: {}", e))?;

    // 1. Block non-HTTP/HTTPS schemes
    match url.scheme() {
        "http" | "https" => {}
        _ => return Err(format!("Unsupported scheme: {}", url.scheme())),
    }

    // 2. Validate Host (strip IPv6 brackets if present)
    let raw_host = url.host_str().ok_or("URL must have a host")?;
    let host = raw_host.trim_start_matches('[').trim_end_matches(']');

    // 3. Block known metadata services and (for outbound) localhost aliases
    let forbidden_hosts = [
        "169.254.169.254",
        "metadata.google.internal",
        "metadata",
        "instance-data",
        "100.100.100.200", // Alibaba Cloud
    ];

    if forbidden_hosts
        .iter()
        .any(|&h| host.eq_ignore_ascii_case(h))
        || (!allow_loopback
            && (host.eq_ignore_ascii_case("localhost")
                || host.to_ascii_lowercase().ends_with(".localhost")))
    {
        return Err(format!("Forbidden host detected: {}", host));
    }

    let ip_forbidden = |ip: IpAddr| -> bool {
        if allow_loopback && ip.is_loopback() {
            return false;
        }
        is_forbidden_ip(ip)
    };

    // 4. IP-based validation
    if let Ok(ip) = host.parse::<IpAddr>() {
        if ip_forbidden(ip) {
            return Err(format!("Forbidden IP address: {}", ip));
        }
    } else if let Ok(v6) = host.parse::<Ipv6Addr>() {
        if ip_forbidden(IpAddr::V6(v6)) {
            return Err(format!("Forbidden IPv6 address: {}", v6));
        }
    } else if !(allow_loopback && is_loopback_host(host)) {
        // 5. DNS resolution check for hostnames
        let port = url.port_or_known_default().unwrap_or(80);
        if let Ok(addrs) = (host, port).to_socket_addrs() {
            for addr in addrs {
                if ip_forbidden(addr.ip()) {
                    return Err(format!(
                        "Host '{}' resolves to forbidden IP address {}",
                        host,
                        addr.ip()
                    ));
                }
            }
        }
    }

    // 6. Allowlist validation (optional)
    if let Ok(allowlist) = std::env::var("XAVIER_ALLOWED_DOMAINS") {
        let domains: Vec<&str> = allowlist.split(',').collect();
        if !domains.iter().any(|&d| host.eq_ignore_ascii_case(d.trim())) {
            return Err(format!(
                "Host '{}' is not in the allowed domains list",
                host
            ));
        }
    }

    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_url_validator_all() {
        // Test valid public IP URLs and internal loopback
        assert!(validate_internal_url("http://localhost:8006").is_ok());
        assert!(validate_internal_url("http://127.0.0.1:8006").is_ok());
        assert!(validate_internal_url("https://93.184.216.34").is_ok());
        assert!(validate_outbound_url("https://93.184.216.34").is_ok());
        assert!(validate_outbound_url("http://8.8.8.8:8080/hook").is_ok());

        // Test invalid format
        assert!(validate_internal_url("not-a-url").is_err());

        // Test unsupported scheme
        assert!(validate_internal_url("ftp://93.184.216.34").is_err());
        assert!(validate_internal_url("file:///etc/passwd").is_err());

        // Test forbidden hosts & SSRF ranges
        assert!(validate_internal_url("http://169.254.169.254").is_err());
        assert!(validate_internal_url("http://metadata.google.internal").is_err());
        assert!(validate_internal_url("http://METADATA").is_err());
        assert!(validate_outbound_url("http://localhost:8006").is_err());
        assert!(validate_outbound_url("http://127.0.0.1:8006").is_err());
        assert!(validate_outbound_url("http://[::1]:8006").is_err());
        assert!(validate_outbound_url("http://[::ffff:127.0.0.1]:8006").is_err());
        assert!(validate_internal_url("http://[fc00::1]:8006").is_err());
        assert!(validate_internal_url("http://100.64.0.1").is_err());
        assert!(validate_internal_url("http://10.0.0.1").is_err());
        assert!(validate_internal_url("http://192.168.1.1").is_err());
        assert!(validate_internal_url("http://0.0.0.0").is_err());
        assert!(validate_internal_url("http://169.254.1.1").is_err());

        // Test allowlist
        std::env::set_var("XAVIER_ALLOWED_DOMAINS", "93.184.216.34, 8.8.8.8");
        assert!(validate_internal_url("https://93.184.216.34").is_ok());
        assert!(validate_internal_url("http://8.8.8.8").is_ok());
        assert!(validate_internal_url("https://1.1.1.1").is_err());
        std::env::remove_var("XAVIER_ALLOWED_DOMAINS");
    }
}
