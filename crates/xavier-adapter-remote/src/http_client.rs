use xavier_ports::PortError;

/// Minimal synchronous HTTP abstraction injected by the composition root (e.g. reqwest::blocking
/// or a Tor SOCKS5 client), allowing 100% deterministic offline testing in `xavier-adapter-remote`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

pub trait HttpClientPort: Send + Sync {
    fn put(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Result<HttpResponse, PortError>;

    fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<HttpResponse, PortError>;

    fn head(&self, url: &str, headers: &[(&str, &str)]) -> Result<HttpResponse, PortError>;
}
