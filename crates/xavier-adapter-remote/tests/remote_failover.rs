xavier_test_sandbox::isolate_test_process!();

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use xavier_adapter_remote::{
    HttpClientPort, HttpDeadDropStoreAdapter, HttpResponse, LocalOfflineQueueStore,
    MultiBackendByoStore,
};
use xavier_ports::{CircuitBreakerConfig, PortError, SubsystemHealthState, TransportKind};

struct MockHttp {
    fail_prefix: String,
    store: Mutex<HashMap<String, Vec<u8>>>,
}

impl HttpClientPort for MockHttp {
    fn put(
        &self,
        url: &str,
        _headers: &[(&str, &str)],
        body: &[u8],
    ) -> Result<HttpResponse, PortError> {
        if !self.fail_prefix.is_empty() && url.starts_with(&self.fail_prefix) {
            return Ok(HttpResponse {
                status: 503,
                body: b"quota exceeded".to_vec(),
            });
        }
        self.store
            .lock()
            .unwrap()
            .insert(url.to_string(), body.to_vec());
        Ok(HttpResponse {
            status: 201,
            body: Vec::new(),
        })
    }

    fn get(&self, url: &str, _headers: &[(&str, &str)]) -> Result<HttpResponse, PortError> {
        if !self.fail_prefix.is_empty() && url.starts_with(&self.fail_prefix) {
            return Ok(HttpResponse {
                status: 503,
                body: Vec::new(),
            });
        }
        match self.store.lock().unwrap().get(url) {
            Some(b) => Ok(HttpResponse {
                status: 200,
                body: b.clone(),
            }),
            None => Ok(HttpResponse {
                status: 404,
                body: Vec::new(),
            }),
        }
    }

    fn head(&self, url: &str, _headers: &[(&str, &str)]) -> Result<HttpResponse, PortError> {
        let status = if self.store.lock().unwrap().contains_key(url) {
            200
        } else {
            404
        };
        Ok(HttpResponse {
            status,
            body: Vec::new(),
        })
    }
}

#[test]
fn cloudflare_outage_fails_over_to_cpanel_and_total_outage_lands_in_local_queue() {
    let http = Arc::new(MockHttp {
        fail_prefix: "https://cf-byo.example".to_string(),
        store: Mutex::new(HashMap::new()),
    });

    let cf = Arc::new(HttpDeadDropStoreAdapter::new(
        "cloudflare-byo",
        TransportKind::CloudflareByoR2,
        "https://cf-byo.example",
        "tok-cf",
        http.clone(),
    ));
    let cpanel = Arc::new(HttpDeadDropStoreAdapter::new(
        "cpanel-byo",
        TransportKind::CpanelByoHttp,
        "https://cpanel-byo.example",
        "tok-cp",
        http.clone(),
    ));
    let tmp_dir = std::env::temp_dir().join(format!("xavier-byo-q-{}", std::process::id()));
    let queue = Arc::new(LocalOfflineQueueStore::new("local-queue", tmp_dir.clone()).unwrap());

    let store = MultiBackendByoStore::new(
        CircuitBreakerConfig {
            failure_threshold: 1,
            cooldown_ms: 60_000,
            half_open_success_threshold: 1,
        },
        vec![cf, cpanel, queue.clone()],
    );

    // 1. Cloudflare returns 503 -> automatically fails over to cPanel (degraded = true)
    let out1 = store
        .put_pack("app_xavier", "deadbeef12345678", b"opaque-pq2-pack")
        .expect("cpanel should accept chunk");
    assert_eq!(out1.adapter_id, "cpanel-byo");
    assert!(out1.degraded);
    assert_eq!(
        store.health_snapshot().state,
        SubsystemHealthState::Degraded
    );

    // 2. Hot-disconnect cPanel -> automatically falls back to durable local disk queue
    assert!(store.set_backend_enabled("cpanel-byo", false));
    let out2 = store
        .put_pack("app_xavier", "cafebabe87654321", b"queued-offline-pack")
        .expect("local queue guarantees zero loss");
    assert_eq!(out2.adapter_id, "local-queue");
    assert_eq!(queue.queued_count(), 1);

    let fetched = store
        .get_pack("app_xavier", "cafebabe87654321")
        .expect("read from local queue");
    assert_eq!(fetched.value.as_deref(), Some(&b"queued-offline-pack"[..]));

    let _ = std::fs::remove_dir_all(tmp_dir);
}
