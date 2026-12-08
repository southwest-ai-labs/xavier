//! On-chain access receipt verifier for `xavier-market` (`market-v2`) against `swal-node`.
//!
//! Queries `GET {swal_node_url}/v1/marketplace/access/{dataset_id}/{buyer}` before
//! releasing a dataset DEK (`grant::wrap_key_for_buyer`) or mounting a `Xavier` sandbox.
//!
//! Zero extra crate dependencies: uses `std::net::TcpStream` for local/mesh HTTP (`http://`)
//! and exposes [`SwalChainHttpTransport`] so callers can inject a custom TLS/HTTPS client
//! (e.g. `reqwest`) when connecting to remote nodes.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default TCP connect/read/write timeout when querying `swal-node`.
pub const DEFAULT_SWAL_NODE_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum response body size accepted from `swal-node` (64 KiB).
const MAX_RESPONSE_BODY_BYTES: usize = 65_536;
/// Maximum number of HTTP response headers accepted from `swal-node`.
const MAX_RESPONSE_HEADERS: usize = 64;
/// Maximum length in bytes of any single HTTP status or header line (8 KiB).
const MAX_HEADER_LINE_BYTES: usize = 8_192;

/// Mirror of `swal_chain::marketplace::AccessReceipt` returned by `swal-node`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnChainAccessReceipt {
    pub dataset_id: String,
    pub buyer: String,
    pub purchased_at_height: u64,
    pub price_paid_swal: u128,
    pub content_hash: String,
}

/// Mirror of `swal_chain::rpc::MarketplaceAccessResponse`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketplaceAccessResponse {
    pub has_access: bool,
    pub receipt: Option<OnChainAccessReceipt>,
}

/// Structured error distinguishing transport/node availability failures (`NodeUnreachable`)
/// from cryptographic/economic authorization failures (`AccessDenied`).
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SwalChainVerifyError {
    #[error("invalid swal-node URL: {0}")]
    InvalidNodeUrl(String),
    #[error("invalid 64-char lowercase hex for {field}: {value}")]
    InvalidHexId { field: &'static str, value: String },
    #[error("swal-node unreachable at {url}: {reason}")]
    NodeUnreachable { url: String, reason: String },
    #[error("on-chain access denied for dataset {dataset_id} and buyer {buyer}: {reason}")]
    AccessDenied {
        dataset_id: String,
        buyer: String,
        reason: String,
    },
    #[error("content_hash mismatch: expected {expected}, on-chain receipt has {actual}")]
    ContentHashMismatch { expected: String, actual: String },
    #[error("invalid HTTP response from swal-node (status {status}): {reason}")]
    InvalidResponse { status: u16, reason: String },
}

/// Minimal HTTP response returned by a [`SwalChainHttpTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpGetResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Injectable HTTP GET transport so `xavier-market` stays dependency-free while allowing
/// callers in `xavier` to plug in an HTTPS/TLS client if needed.
pub trait SwalChainHttpTransport: Send + Sync {
    fn get(&self, url: &str) -> Result<HttpGetResponse, SwalChainVerifyError>;
}

/// Pure-`std` HTTP/1.1 GET transport for local/mesh `swal-node` endpoints (`http://host:port`).
#[derive(Debug, Clone)]
pub struct StdHttpTransport {
    timeout: Duration,
}

impl Default for StdHttpTransport {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_SWAL_NODE_TIMEOUT,
        }
    }
}

impl StdHttpTransport {
    #[must_use]
    pub const fn new(timeout: Duration) -> Self {
        Self { timeout }
    }
}

impl SwalChainHttpTransport for StdHttpTransport {
    fn get(&self, url: &str) -> Result<HttpGetResponse, SwalChainVerifyError> {
        let (host, port, path) = parse_http_url(url)?;
        let addr_str = format!("{host}:{port}");
        let addrs: Vec<_> = addr_str
            .to_socket_addrs()
            .map_err(|e| SwalChainVerifyError::NodeUnreachable {
                url: url.to_string(),
                reason: format!("DNS/address resolution failed: {e}"),
            })?
            .collect();
        if addrs.is_empty() {
            return Err(SwalChainVerifyError::NodeUnreachable {
                url: url.to_string(),
                reason: "no socket addresses resolved".to_string(),
            });
        }

        let mut last_err = None;
        let mut connected = None;
        // `localhost` se valida por nombre en la puerta; aquí se comprueba la
        // dirección ya resuelta. Un /etc/hosts o un DNS manipulado podía apuntar
        // `localhost` a un host remoto y saltarse la política de loopback.
        if host.eq_ignore_ascii_case("localhost") {
            if let Some(bad) = addrs.iter().find(|addr| !addr.ip().is_loopback()) {
                return Err(SwalChainVerifyError::NodeUnreachable {
                    url: url.to_string(),
                    reason: format!("localhost resolved to a non-loopback address: {}", bad.ip()),
                });
            }
        }
        for sock_addr in addrs {
            match TcpStream::connect_timeout(&sock_addr, self.timeout) {
                Ok(stream) => {
                    connected = Some(stream);
                    break;
                }
                Err(e) => {
                    last_err = Some(e);
                }
            }
        }
        let mut stream = connected.ok_or_else(|| SwalChainVerifyError::NodeUnreachable {
            url: url.to_string(),
            reason: format!(
                "TCP connect failed: {}",
                last_err
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "unknown error".to_string())
            ),
        })?;
        let _ = stream.set_read_timeout(Some(self.timeout));
        let _ = stream.set_write_timeout(Some(self.timeout));

        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nAccept: application/json\r\nConnection: close\r\nUser-Agent: xavier-market-verifier/1.0\r\n\r\n"
        );
        stream
            .write_all(req.as_bytes())
            .map_err(|e| SwalChainVerifyError::NodeUnreachable {
                url: url.to_string(),
                reason: format!("TCP write failed: {e}"),
            })?;

        let mut reader = BufReader::new(stream);
        let status_line =
            read_bounded_line(&mut reader, MAX_HEADER_LINE_BYTES, url, "status line")?;
        let status = parse_status_code(&status_line).ok_or_else(|| {
            SwalChainVerifyError::InvalidResponse {
                status: 0,
                reason: format!("malformed HTTP status line: {}", status_line.trim()),
            }
        })?;

        let mut is_chunked = false;
        let mut header_count = 0usize;
        loop {
            let header_line =
                read_bounded_line(&mut reader, MAX_HEADER_LINE_BYTES, url, "headers")?;
            if header_line.is_empty() || header_line == "\r\n" || header_line == "\n" {
                break;
            }
            header_count += 1;
            if header_count > MAX_RESPONSE_HEADERS {
                return Err(SwalChainVerifyError::InvalidResponse {
                    status,
                    reason: format!("too many HTTP headers (>{MAX_RESPONSE_HEADERS})"),
                });
            }
            let lower = header_line.to_ascii_lowercase();
            if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
                is_chunked = true;
            }
        }

        let mut raw_body = Vec::new();
        reader
            .take((MAX_RESPONSE_BODY_BYTES + 1) as u64)
            .read_to_end(&mut raw_body)
            .map_err(|e| SwalChainVerifyError::NodeUnreachable {
                url: url.to_string(),
                reason: format!("failed reading HTTP body: {e}"),
            })?;
        if raw_body.len() > MAX_RESPONSE_BODY_BYTES {
            return Err(SwalChainVerifyError::InvalidResponse {
                status,
                reason: format!(
                    "HTTP response body exceeds maximum allowed size ({MAX_RESPONSE_BODY_BYTES} bytes)"
                ),
            });
        }

        let body = if is_chunked {
            decode_chunked_body(&raw_body).ok_or_else(|| SwalChainVerifyError::InvalidResponse {
                status,
                reason: "malformed chunked HTTP body".to_string(),
            })?
        } else {
            raw_body
        };

        Ok(HttpGetResponse { status, body })
    }
}

/// On-chain verifier queried by `xavier-market` (`market-v2`) before releasing a DEK
/// or mounting a buyer's sandbox.
#[derive(Debug, Clone)]
pub struct SwalChainVerifier<T: SwalChainHttpTransport = StdHttpTransport> {
    base_url: String,
    transport: T,
}

impl SwalChainVerifier<StdHttpTransport> {
    /// Creates a verifier pointing at a `swal-node` HTTP endpoint (e.g. `http://127.0.0.1:8545`).
    pub fn new(swal_node_url: impl Into<String>) -> Result<Self, SwalChainVerifyError> {
        Self::with_timeout(swal_node_url, DEFAULT_SWAL_NODE_TIMEOUT)
    }

    /// Creates a verifier with a custom TCP connect/read/write timeout.
    pub fn with_timeout(
        swal_node_url: impl Into<String>,
        timeout: Duration,
    ) -> Result<Self, SwalChainVerifyError> {
        let base_url = normalize_base_url(swal_node_url.into())?;
        if base_url.starts_with("https://") {
            return Err(SwalChainVerifyError::InvalidNodeUrl(
                "StdHttpTransport supports http:// only; inject a custom SwalChainHttpTransport for https://"
                    .to_string(),
            ));
        }
        Ok(Self {
            base_url,
            transport: StdHttpTransport::new(timeout),
        })
    }
}

impl<T: SwalChainHttpTransport> SwalChainVerifier<T> {
    /// Creates a verifier with a custom HTTP transport (e.g. TLS/HTTPS or test double).
    pub fn with_transport(
        swal_node_url: impl Into<String>,
        transport: T,
    ) -> Result<Self, SwalChainVerifyError> {
        let base_url = normalize_base_url(swal_node_url.into())?;
        Ok(Self {
            base_url,
            transport,
        })
    }

    /// Returns the normalized base URL of the configured `swal-node`.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Verifies that `buyer_hex` holds an on-chain `AccessReceipt` for `dataset_id_hex`
    /// by querying `GET {swal_node_url}/v1/marketplace/access/{dataset_id}/{buyer}`.
    pub fn verify_access(
        &self,
        dataset_id_hex: &str,
        buyer_hex: &str,
    ) -> Result<OnChainAccessReceipt, SwalChainVerifyError> {
        validate_hex_64("dataset_id", dataset_id_hex)?;
        validate_hex_64("buyer", buyer_hex)?;

        let url = format!(
            "{}/v1/marketplace/access/{}/{}",
            self.base_url, dataset_id_hex, buyer_hex
        );
        let resp = self.transport.get(&url)?;

        match resp.status {
            200 => {
                let parsed: MarketplaceAccessResponse = serde_json::from_slice(&resp.body)
                    .map_err(|e| SwalChainVerifyError::InvalidResponse {
                        status: 200,
                        reason: format!("invalid JSON payload: {e}"),
                    })?;
                if !parsed.has_access {
                    return Err(SwalChainVerifyError::AccessDenied {
                        dataset_id: dataset_id_hex.to_string(),
                        buyer: buyer_hex.to_string(),
                        reason: "swal-node returned has_access=false".to_string(),
                    });
                }
                let receipt = parsed
                    .receipt
                    .ok_or_else(|| SwalChainVerifyError::AccessDenied {
                        dataset_id: dataset_id_hex.to_string(),
                        buyer: buyer_hex.to_string(),
                        reason: "swal-node omitted access receipt".to_string(),
                    })?;
                if receipt.dataset_id != dataset_id_hex || receipt.buyer != buyer_hex {
                    return Err(SwalChainVerifyError::AccessDenied {
                        dataset_id: dataset_id_hex.to_string(),
                        buyer: buyer_hex.to_string(),
                        reason: "receipt dataset_id or buyer does not match request".to_string(),
                    });
                }
                if validate_hex_64("receipt.content_hash", &receipt.content_hash).is_err() {
                    return Err(SwalChainVerifyError::InvalidResponse {
                        status: 200,
                        reason: format!(
                            "receipt content_hash is not valid 64-char lowercase hex: {}",
                            receipt.content_hash
                        ),
                    });
                }
                Ok(receipt)
            }
            403 => Err(SwalChainVerifyError::AccessDenied {
                dataset_id: dataset_id_hex.to_string(),
                buyer: buyer_hex.to_string(),
                reason: format!(
                    "on-chain access forbidden (HTTP 403): {}",
                    String::from_utf8_lossy(&resp.body).trim()
                ),
            }),
            404 => Err(SwalChainVerifyError::AccessDenied {
                dataset_id: dataset_id_hex.to_string(),
                buyer: buyer_hex.to_string(),
                reason: "no on-chain access receipt found (HTTP 404)".to_string(),
            }),
            429 | 500..=599 => Err(SwalChainVerifyError::NodeUnreachable {
                url,
                reason: format!("swal-node returned HTTP {}", resp.status),
            }),
            other => Err(SwalChainVerifyError::InvalidResponse {
                status: other,
                reason: String::from_utf8_lossy(&resp.body).trim().to_string(),
            }),
        }
    }

    /// Gate helper for `xavier-market` before releasing a DEK or mounting a sandbox:
    /// verifies the on-chain receipt and optionally asserts that `receipt.content_hash`
    /// matches the local `.swalpack` content hash.
    pub fn verify_access_for_dek(
        &self,
        dataset_id_hex: &str,
        buyer_hex: &str,
        expected_content_hash: Option<&str>,
    ) -> Result<OnChainAccessReceipt, SwalChainVerifyError> {
        if let Some(expected) = expected_content_hash {
            validate_hex_64("expected_content_hash", expected)?;
        }
        let receipt = self.verify_access(dataset_id_hex, buyer_hex)?;
        if let Some(expected) = expected_content_hash {
            if receipt.content_hash != expected {
                return Err(SwalChainVerifyError::ContentHashMismatch {
                    expected: expected.to_string(),
                    actual: receipt.content_hash,
                });
            }
        }
        Ok(receipt)
    }
}

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
    url: &str,
    stage: &'static str,
) -> Result<String, SwalChainVerifyError> {
    let mut buf = Vec::new();
    let mut limited = reader.take((max_bytes + 1) as u64);
    let read =
        limited
            .read_until(b'\n', &mut buf)
            .map_err(|e| SwalChainVerifyError::NodeUnreachable {
                url: url.to_string(),
                reason: format!("failed reading HTTP {stage}: {e}"),
            })?;
    if read > max_bytes {
        return Err(SwalChainVerifyError::InvalidResponse {
            status: 0,
            reason: format!("HTTP {stage} line exceeds {max_bytes} bytes"),
        });
    }
    String::from_utf8(buf).map_err(|_| SwalChainVerifyError::InvalidResponse {
        status: 0,
        reason: format!("HTTP {stage} contains non-UTF-8 bytes"),
    })
}

fn normalize_base_url(raw: String) -> Result<String, SwalChainVerifyError> {
    let trimmed = raw.trim().trim_end_matches('/').to_string();
    if trimmed.is_empty() || (!trimmed.starts_with("http://") && !trimmed.starts_with("https://")) {
        return Err(SwalChainVerifyError::InvalidNodeUrl(format!(
            "expected http:// or https:// URL, got '{raw}'"
        )));
    }
    if trimmed
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(SwalChainVerifyError::InvalidNodeUrl(
            "swal-node URL must not contain whitespace or control characters".to_string(),
        ));
    }
    if trimmed.contains('?') || trimmed.contains('#') {
        return Err(SwalChainVerifyError::InvalidNodeUrl(
            "swal-node base URL must not contain query parameters or fragments".to_string(),
        ));
    }
    Ok(trimmed)
}

fn validate_hex_64(field: &'static str, value: &str) -> Result<(), SwalChainVerifyError> {
    let valid = value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !valid {
        return Err(SwalChainVerifyError::InvalidHexId {
            field,
            value: value.to_string(),
        });
    }
    Ok(())
}

fn parse_http_url(url: &str) -> Result<(String, u16, String), SwalChainVerifyError> {
    if url
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(SwalChainVerifyError::InvalidNodeUrl(
            "URL must not contain whitespace or control characters".to_string(),
        ));
    }
    let rest = url.strip_prefix("http://").ok_or_else(|| {
        SwalChainVerifyError::InvalidNodeUrl(
            "StdHttpTransport supports http:// only; inject a custom SwalChainHttpTransport for https://"
                .to_string(),
        )
    })?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err(SwalChainVerifyError::InvalidNodeUrl(
            "missing host or unsupported userinfo in URL".to_string(),
        ));
    }
    let (host, port) = if authority.starts_with('[') {
        let close = authority.find(']').ok_or_else(|| {
            SwalChainVerifyError::InvalidNodeUrl("unclosed IPv6 literal in URL".to_string())
        })?;
        let ipv6_host = &authority[..=close];
        let trailing = &authority[close + 1..];
        if trailing.is_empty() {
            (ipv6_host.to_string(), 80)
        } else if let Some(port_str) = trailing.strip_prefix(':') {
            let parsed_port = port_str.parse::<u16>().map_err(|_| {
                SwalChainVerifyError::InvalidNodeUrl(format!("invalid port in URL: {port_str}"))
            })?;
            (ipv6_host.to_string(), parsed_port)
        } else {
            return Err(SwalChainVerifyError::InvalidNodeUrl(format!(
                "invalid IPv6 authority in URL: {authority}"
            )));
        }
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) if !h.is_empty() => {
                let parsed_port = p.parse::<u16>().map_err(|_| {
                    SwalChainVerifyError::InvalidNodeUrl(format!("invalid port in URL: {p}"))
                })?;
                (h.to_string(), parsed_port)
            }
            _ => (authority.to_string(), 80),
        }
    };
    Ok((host, port, path.to_string()))
}

fn parse_status_code(status_line: &str) -> Option<u16> {
    let mut parts = status_line.split_whitespace();
    let proto = parts.next()?;
    if !proto.starts_with("HTTP/") {
        return None;
    }
    parts.next()?.parse::<u16>().ok()
}

fn decode_chunked_body(raw: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        let rel_end = raw[pos..].windows(2).position(|w| w == b"\r\n")?;
        let line_end = pos.checked_add(rel_end)?;
        let size_str = std::str::from_utf8(&raw[pos..line_end]).ok()?.trim();
        let size_hex = size_str.split(';').next()?.trim();
        let chunk_len = usize::from_str_radix(size_hex, 16).ok()?;
        pos = pos.checked_add(rel_end)?.checked_add(2)?;
        if chunk_len == 0 {
            return Some(out);
        }
        let end = pos.checked_add(chunk_len)?;
        let next_pos = end.checked_add(2)?;
        if next_pos > raw.len() || &raw[end..next_pos] != b"\r\n" {
            return None;
        }
        out.extend_from_slice(&raw[pos..end]);
        pos = next_pos;
    }
    // Truncated stream without terminating 0-length chunk
    None
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    const DATASET_HEX: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const BUYER_HEX: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const CONTENT_HEX: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

    fn spawn_mock_http_server(
        status_line: &'static str,
        extra_headers: &'static str,
        body: String,
    ) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local_addr");
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).expect("read request");
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let resp = format!("{status_line}\r\n{extra_headers}\r\n{body}");
            stream.write_all(resp.as_bytes()).expect("write response");
            let _ = stream.flush();
            req
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn test_verify_access_granted_returns_receipt_and_matches_content_hash() {
        let payload = serde_json::to_string(&MarketplaceAccessResponse {
            has_access: true,
            receipt: Some(OnChainAccessReceipt {
                dataset_id: DATASET_HEX.to_string(),
                buyer: BUYER_HEX.to_string(),
                purchased_at_height: 42,
                price_paid_swal: 500_000_000,
                content_hash: CONTENT_HEX.to_string(),
            }),
        })
        .expect("serialize");
        let (url, handle) = spawn_mock_http_server(
            "HTTP/1.1 200 OK",
            "Content-Type: application/json\r\n",
            payload,
        );

        let verifier = SwalChainVerifier::new(&url).expect("verifier");
        let receipt = verifier
            .verify_access_for_dek(DATASET_HEX, BUYER_HEX, Some(CONTENT_HEX))
            .expect("access should be granted");

        assert_eq!(receipt.dataset_id, DATASET_HEX);
        assert_eq!(receipt.buyer, BUYER_HEX);
        assert_eq!(receipt.purchased_at_height, 42);
        assert_eq!(receipt.price_paid_swal, 500_000_000);
        assert_eq!(receipt.content_hash, CONTENT_HEX);

        let req = handle.join().expect("server thread");
        let expected_path =
            format!("GET /v1/marketplace/access/{DATASET_HEX}/{BUYER_HEX} HTTP/1.1");
        assert!(req.starts_with(&expected_path), "unexpected request: {req}");
    }

    #[test]
    fn test_verify_access_denied_on_404() {
        let payload = serde_json::to_string(&MarketplaceAccessResponse {
            has_access: false,
            receipt: None,
        })
        .expect("serialize");
        let (url, handle) = spawn_mock_http_server(
            "HTTP/1.1 404 Not Found",
            "Content-Type: application/json\r\n",
            payload,
        );

        let verifier = SwalChainVerifier::new(&url).expect("verifier");
        let err = verifier
            .verify_access(DATASET_HEX, BUYER_HEX)
            .expect_err("must deny access on 404");
        assert!(matches!(err, SwalChainVerifyError::AccessDenied { .. }));
        let _ = handle.join();
    }

    #[test]
    fn test_verify_access_node_unreachable_on_refused_and_503() {
        // 1) Bind and immediately drop a port so TCP connect fails deterministically.
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let dead_addr = listener.local_addr().expect("addr");
        drop(listener);

        let verifier =
            SwalChainVerifier::with_timeout(format!("http://{dead_addr}"), Duration::from_secs(1))
                .expect("verifier");
        let err = verifier
            .verify_access(DATASET_HEX, BUYER_HEX)
            .expect_err("must report NodeUnreachable");
        assert!(matches!(err, SwalChainVerifyError::NodeUnreachable { .. }));

        // 2) HTTP 503 Service Unavailable (paused/degraded node) also maps to NodeUnreachable.
        let (url, handle) = spawn_mock_http_server(
            "HTTP/1.1 503 Service Unavailable",
            "Content-Type: application/json\r\n",
            r#"{"error":"storage is in DegradedReadOnly mode"}"#.to_string(),
        );
        let verifier_503 = SwalChainVerifier::new(&url).expect("verifier");
        let err_503 = verifier_503
            .verify_access(DATASET_HEX, BUYER_HEX)
            .expect_err("503 must map to NodeUnreachable");
        assert!(matches!(
            err_503,
            SwalChainVerifyError::NodeUnreachable { .. }
        ));
        let _ = handle.join();
    }

    #[test]
    fn test_verify_access_rejects_content_hash_mismatch_and_invalid_hex() {
        let verifier = SwalChainVerifier::new("http://127.0.0.1:8545").expect("verifier");
        assert!(matches!(
            verifier.verify_access("not-hex", BUYER_HEX),
            Err(SwalChainVerifyError::InvalidHexId {
                field: "dataset_id",
                ..
            })
        ));
        assert!(matches!(
            verifier.verify_access(DATASET_HEX, "BBBB"),
            Err(SwalChainVerifyError::InvalidHexId { field: "buyer", .. })
        ));

        let payload = serde_json::to_string(&MarketplaceAccessResponse {
            has_access: true,
            receipt: Some(OnChainAccessReceipt {
                dataset_id: DATASET_HEX.to_string(),
                buyer: BUYER_HEX.to_string(),
                purchased_at_height: 9,
                price_paid_swal: 100_000_000,
                content_hash: CONTENT_HEX.to_string(),
            }),
        })
        .expect("serialize");
        let (url, handle) = spawn_mock_http_server(
            "HTTP/1.1 200 OK",
            "Content-Type: application/json\r\n",
            payload,
        );
        let verifier_live = SwalChainVerifier::new(&url).expect("verifier");
        let wrong_hash = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
        let err = verifier_live
            .verify_access_for_dek(DATASET_HEX, BUYER_HEX, Some(wrong_hash))
            .expect_err("must reject mismatched content_hash");
        assert!(matches!(
            err,
            SwalChainVerifyError::ContentHashMismatch { .. }
        ));
        let _ = handle.join();
    }

    #[test]
    fn test_verify_access_decodes_chunked_transfer_encoding() {
        let json = serde_json::to_string(&MarketplaceAccessResponse {
            has_access: true,
            receipt: Some(OnChainAccessReceipt {
                dataset_id: DATASET_HEX.to_string(),
                buyer: BUYER_HEX.to_string(),
                purchased_at_height: 77,
                price_paid_swal: 250_000_000,
                content_hash: CONTENT_HEX.to_string(),
            }),
        })
        .expect("serialize");
        let chunked = format!("{:x}\r\n{}\r\n0\r\n\r\n", json.len(), json);
        let (url, handle) = spawn_mock_http_server(
            "HTTP/1.1 200 OK",
            "Content-Type: application/json\r\nTransfer-Encoding: chunked\r\n",
            chunked,
        );

        let verifier = SwalChainVerifier::new(&url).expect("verifier");
        let receipt = verifier
            .verify_access(DATASET_HEX, BUYER_HEX)
            .expect("chunked response should parse cleanly");
        assert_eq!(receipt.purchased_at_height, 77);
        let _ = handle.join();
    }

    #[test]
    fn test_parse_http_url_supports_ipv6_and_rejects_crlf_injection() {
        let (h1, p1, path1) =
            parse_http_url("http://[::1]/v1/marketplace/access").expect("ipv6 default port");
        assert_eq!(h1, "[::1]");
        assert_eq!(p1, 80);
        assert_eq!(path1, "/v1/marketplace/access");

        let (h2, p2, path2) =
            parse_http_url("http://[::1]:8545/healthz").expect("ipv6 custom port");
        assert_eq!(h2, "[::1]");
        assert_eq!(p2, 8545);
        assert_eq!(path2, "/healthz");

        assert!(matches!(
            SwalChainVerifier::new("http://127.0.0.1:8545\r\nX-Injected: 1"),
            Err(SwalChainVerifyError::InvalidNodeUrl(_))
        ));
        assert!(matches!(
            SwalChainVerifier::new("http://127.0.0.1:8545?foo=bar"),
            Err(SwalChainVerifyError::InvalidNodeUrl(_))
        ));
    }

    #[test]
    fn test_verify_access_maps_403_to_access_denied_and_429_to_node_unreachable() {
        let (url_403, h_403) = spawn_mock_http_server(
            "HTTP/1.1 403 Forbidden",
            "Content-Type: application/json\r\n",
            r#"{"error":"honeypot trap triggered"}"#.to_string(),
        );
        let err_403 = SwalChainVerifier::new(&url_403)
            .expect("verifier")
            .verify_access(DATASET_HEX, BUYER_HEX)
            .expect_err("403 must map to AccessDenied");
        assert!(matches!(err_403, SwalChainVerifyError::AccessDenied { .. }));
        let _ = h_403.join();

        let (url_429, h_429) = spawn_mock_http_server(
            "HTTP/1.1 429 Too Many Requests",
            "Content-Type: application/json\r\n",
            r#"{"error":"karma epoch cap exceeded"}"#.to_string(),
        );
        let err_429 = SwalChainVerifier::new(&url_429)
            .expect("verifier")
            .verify_access(DATASET_HEX, BUYER_HEX)
            .expect_err("429 must map to NodeUnreachable");
        assert!(matches!(
            err_429,
            SwalChainVerifyError::NodeUnreachable { .. }
        ));
        let _ = h_429.join();
    }

    #[test]
    fn test_verify_access_rejects_oversized_body_truncated_chunk_and_bad_receipt_hash() {
        // 1) Oversized body (> 64 KiB) must be rejected instead of silently truncated.
        let huge_body = "x".repeat(MAX_RESPONSE_BODY_BYTES + 128);
        let (url_big, h_big) = spawn_mock_http_server(
            "HTTP/1.1 200 OK",
            "Content-Type: application/json\r\n",
            huge_body,
        );
        let err_big = SwalChainVerifier::new(&url_big)
            .expect("verifier")
            .verify_access(DATASET_HEX, BUYER_HEX)
            .expect_err("oversized body must fail");
        assert!(matches!(
            err_big,
            SwalChainVerifyError::InvalidResponse { status: 200, .. }
        ));
        let _ = h_big.join();

        // 2) Truncated chunked body without 0\r\n terminator must return None.
        assert!(decode_chunked_body(b"4\r\nabcd\r\n").is_none());
        assert!(decode_chunked_body(b"4\r\nabcdXX0\r\n\r\n").is_none());

        // 3) Invalid content_hash in receipt must be rejected even when expected_content_hash is None.
        let bad_payload = serde_json::to_string(&MarketplaceAccessResponse {
            has_access: true,
            receipt: Some(OnChainAccessReceipt {
                dataset_id: DATASET_HEX.to_string(),
                buyer: BUYER_HEX.to_string(),
                purchased_at_height: 12,
                price_paid_swal: 100,
                content_hash: "not-a-valid-hash".to_string(),
            }),
        })
        .expect("serialize");
        let (url_bad, h_bad) = spawn_mock_http_server(
            "HTTP/1.1 200 OK",
            "Content-Type: application/json\r\n",
            bad_payload,
        );
        let err_bad = SwalChainVerifier::new(&url_bad)
            .expect("verifier")
            .verify_access(DATASET_HEX, BUYER_HEX)
            .expect_err("invalid receipt content_hash must fail");
        assert!(matches!(
            err_bad,
            SwalChainVerifyError::InvalidResponse { status: 200, .. }
        ));
        let _ = h_bad.join();
    }

    #[test]
    fn test_std_transport_rejects_https_at_construction() {
        let err = SwalChainVerifier::new("https://swal-node.example:443")
            .expect_err("https must be rejected by StdHttpTransport");
        assert!(matches!(err, SwalChainVerifyError::InvalidNodeUrl(_)));
    }
}
