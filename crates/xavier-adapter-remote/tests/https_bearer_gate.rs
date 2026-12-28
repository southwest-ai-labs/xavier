//! Denial tests for the bearer-over-plaintext gate: `HttpDeadDropStoreAdapter`
//! must refuse any `http://` base_url except loopback dev hosts, and must do so
//! BEFORE any request is built (the mock client records every call, so zero
//! recorded requests proves no bearer token was ever attached for a bad URL).

xavier_test_sandbox::isolate_test_process!();

use std::sync::{Arc, Mutex};

use xavier_adapter_remote::{HttpClientPort, HttpDeadDropStoreAdapter, HttpResponse};
use xavier_ports::{PortError, RemoteStorePort, TransportKind};

#[derive(Default)]
struct CountingHttp {
    requests: Mutex<Vec<String>>,
}

impl CountingHttp {
    fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
    fn record(&self, url: &str) {
        self.requests.lock().unwrap().push(url.to_string());
    }
}

impl HttpClientPort for CountingHttp {
    fn put(
        &self,
        url: &str,
        _headers: &[(&str, &str)],
        _body: &[u8],
    ) -> Result<HttpResponse, PortError> {
        self.record(url);
        Ok(HttpResponse {
            status: 201,
            body: Vec::new(),
        })
    }

    fn get(&self, url: &str, _headers: &[(&str, &str)]) -> Result<HttpResponse, PortError> {
        self.record(url);
        Ok(HttpResponse {
            status: 404,
            body: Vec::new(),
        })
    }

    fn head(&self, url: &str, _headers: &[(&str, &str)]) -> Result<HttpResponse, PortError> {
        self.record(url);
        Ok(HttpResponse {
            status: 404,
            body: Vec::new(),
        })
    }
}

fn adapter_with(base_url: &str, http: Arc<CountingHttp>) -> HttpDeadDropStoreAdapter {
    HttpDeadDropStoreAdapter::new(
        "gate-test",
        TransportKind::CloudflareByoR2,
        base_url,
        "secret-bearer-token",
        http,
    )
}

#[test]
fn http_remote_host_is_denied_and_sends_nothing() {
    let http = Arc::new(CountingHttp::default());
    let adapter = adapter_with("http://byo.example.com", http.clone());

    let put = adapter.put_chunk("app_xavier", "deadbeef12345678", b"opaque");
    assert!(
        matches!(&put, Err(PortError::InvalidInput { .. })),
        "plaintext http to a remote host must be refused, got {put:?}"
    );
    let get = adapter.get_chunk("app_xavier", "deadbeef12345678");
    assert!(matches!(get, Err(PortError::InvalidInput { .. })));
    let has = adapter.has_chunk("app_xavier", "deadbeef12345678");
    assert!(matches!(has, Err(PortError::InvalidInput { .. })));

    assert_eq!(
        http.count(),
        0,
        "no request (and therefore no bearer token) may leave for a disallowed URL"
    );
}

#[test]
fn https_remote_host_is_allowed() {
    let http = Arc::new(CountingHttp::default());
    let adapter = adapter_with("https://byo.example.com", http.clone());

    adapter
        .put_chunk("app_xavier", "deadbeef12345678", b"opaque")
        .expect("https remote host must be allowed");

    assert_eq!(http.count(), 1);
}

#[test]
fn loopback_http_dev_hosts_are_allowed() {
    for base_url in [
        "http://127.0.0.1",
        "http://127.0.0.1:8080",
        "http://localhost",
        "http://localhost:3000",
        "http://[::1]",
        "http://[::1]:9000",
        "HTTP://LOCALHOST:8080",
        "HTTPS://BYO.EXAMPLE.COM",
    ] {
        let http = Arc::new(CountingHttp::default());
        let adapter = adapter_with(base_url, http.clone());
        adapter
            .put_chunk("app_xavier", "deadbeef12345678", b"opaque")
            .unwrap_or_else(|e| panic!("{base_url} must be allowed, got {e:?}"));
        assert_eq!(
            http.count(),
            1,
            "{base_url} must reach the client exactly once"
        );
    }
}

#[test]
fn tricky_base_urls_are_denied_fail_closed() {
    for base_url in [
        "http://localhost.evil.com",
        "http://127.0.0.1@evil.com",
        "http://127.0.0.1.evil.com",
        "http://[::1]@evil.com",
        "http://user@localhost.evil.com",
        "https:/only-one-slash.example.com",
        "https://",
        "ftp://example.com",
        "//example.com",
        "example.com",
        "http://127.0.0.1.",
        "http://:8080",
    ] {
        let http = Arc::new(CountingHttp::default());
        let adapter = adapter_with(base_url, http.clone());
        let put = adapter.put_chunk("app_xavier", "deadbeef12345678", b"opaque");
        assert!(
            matches!(&put, Err(PortError::InvalidInput { .. })),
            "{base_url} must be refused, got {put:?}"
        );
        assert_eq!(http.count(), 0, "{base_url} must not produce any request");
    }
}
