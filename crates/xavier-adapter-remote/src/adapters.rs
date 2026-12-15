use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use xavier_ports::{NamedAdapter, PortError, RemoteStorePort, TransportKind};

use crate::http_client::HttpClientPort;

fn valid_chunk(namespace: &str, hash: &str) -> bool {
    (1..=64).contains(&namespace.len())
        && namespace != "."
        && !namespace.contains("..")
        && namespace
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && (16..=128).contains(&hash.len())
        && hash
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// Fail-closed scheme gate for `HttpDeadDropStoreAdapter`: a bearer token must
/// never be attached to a plaintext request to a non-loopback host. Only
/// `https://` is allowed remotely; `http://` is accepted solely for loopback
/// dev hosts (`127.0.0.1`, `localhost`, `[::1]`, optional port). The authority
/// is parsed by hand: a literal `://` is required (rejects `https:/x`), any
/// `@` in the authority is rejected (rejects `http://127.0.0.1@evil.com`
/// userinfo tricks), and the host must match exactly (rejects
/// `http://localhost.evil.com`). Scheme and host compare case-insensitively.
fn base_url_allows_bearer(base_url: &str) -> bool {
    let Some((scheme, rest)) = base_url.split_once("://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or(rest);
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host: &str = if let Some(after_bracket) = authority.strip_prefix('[') {
        match after_bracket.split(']').next() {
            Some(h) => h,
            None => return false,
        }
    } else {
        authority.split(':').next().unwrap_or(authority)
    };
    if host.is_empty() {
        return false;
    }
    if scheme.eq_ignore_ascii_case("https") {
        return true;
    }
    scheme.eq_ignore_ascii_case("http")
        && (host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1")
}

/// Generic HTTP dead-drop adapter shared by Cloudflare BYO Worker, cPanel BYO (Node/PHP),
/// and Neon REST bridge. Only handles opaque encrypted chunks (`SealedVectorPack v2`).
pub struct HttpDeadDropStoreAdapter {
    adapter_id: String,
    kind: TransportKind,
    base_url: String,
    bearer_token: String,
    client: Arc<dyn HttpClientPort>,
}

impl HttpDeadDropStoreAdapter {
    pub fn new(
        adapter_id: impl Into<String>,
        kind: TransportKind,
        base_url: impl Into<String>,
        bearer_token: impl Into<String>,
        client: Arc<dyn HttpClientPort>,
    ) -> Self {
        Self {
            adapter_id: adapter_id.into(),
            kind,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            bearer_token: bearer_token.into(),
            client,
        }
    }

    fn chunk_url(&self, namespace: &str, content_hash: &str) -> Result<String, PortError> {
        if !valid_chunk(namespace, content_hash) {
            return Err(PortError::InvalidInput {
                detail: "invalid namespace or content_hash for remote chunk URL".to_string(),
            });
        }
        if !base_url_allows_bearer(&self.base_url) {
            return Err(PortError::InvalidInput {
                detail: "refusing to attach bearer token: base_url must be https:// (http:// only for loopback dev hosts)"
                    .to_string(),
            });
        }
        Ok(format!(
            "{}/v1/cloud/chunks/{}/{}",
            self.base_url, namespace, content_hash
        ))
    }
}

impl NamedAdapter for HttpDeadDropStoreAdapter {
    fn adapter_id(&self) -> &str {
        &self.adapter_id
    }
}

impl RemoteStorePort for HttpDeadDropStoreAdapter {
    fn kind(&self) -> TransportKind {
        self.kind
    }

    fn put_chunk(
        &self,
        namespace: &str,
        content_hash: &str,
        bytes: &[u8],
    ) -> Result<(), PortError> {
        let url = self.chunk_url(namespace, content_hash)?;
        let auth = format!("Bearer {}", self.bearer_token);
        let resp = self.client.put(
            &url,
            &[
                ("Authorization", &auth),
                ("Content-Type", "application/octet-stream"),
            ],
            bytes,
        )?;
        if (200..300).contains(&resp.status) {
            Ok(())
        } else {
            Err(PortError::AdapterUnavailable {
                adapter: self.adapter_id.clone(),
                reason: format!("HTTP {} on PUT chunk", resp.status),
            })
        }
    }

    fn get_chunk(&self, namespace: &str, content_hash: &str) -> Result<Option<Vec<u8>>, PortError> {
        let url = self.chunk_url(namespace, content_hash)?;
        let auth = format!("Bearer {}", self.bearer_token);
        let resp = self.client.get(&url, &[("Authorization", &auth)])?;
        match resp.status {
            200 => Ok(Some(resp.body)),
            404 => Ok(None),
            code => Err(PortError::AdapterUnavailable {
                adapter: self.adapter_id.clone(),
                reason: format!("HTTP {code} on GET chunk"),
            }),
        }
    }

    fn has_chunk(&self, namespace: &str, content_hash: &str) -> Result<bool, PortError> {
        let url = self.chunk_url(namespace, content_hash)?;
        let auth = format!("Bearer {}", self.bearer_token);
        let resp = self.client.head(&url, &[("Authorization", &auth)])?;
        match resp.status {
            200 => Ok(true),
            404 => Ok(false),
            code => Err(PortError::AdapterUnavailable {
                adapter: self.adapter_id.clone(),
                reason: format!("HTTP {code} on HEAD chunk"),
            }),
        }
    }
}

/// Durable local disk outbox acting as the final degraded-mode tier in `FallbackChain`.
/// Ensures zero pack loss when all remote BYO backends (Cloudflare/cPanel/Neon) are offline.
pub struct LocalOfflineQueueStore {
    adapter_id: String,
    queue_dir: PathBuf,
    index: Mutex<BTreeMap<String, usize>>,
}

impl LocalOfflineQueueStore {
    pub fn new(adapter_id: impl Into<String>, queue_dir: PathBuf) -> Result<Self, PortError> {
        fs::create_dir_all(&queue_dir).map_err(|e| PortError::AdapterUnavailable {
            adapter: "local-offline-queue".to_string(),
            reason: format!("failed to create queue_dir: {e}"),
        })?;
        Ok(Self {
            adapter_id: adapter_id.into(),
            queue_dir,
            index: Mutex::new(BTreeMap::new()),
        })
    }

    pub fn queued_count(&self) -> usize {
        self.index.lock().expect("queue mutex poisoned").len()
    }

    fn file_path(&self, namespace: &str, content_hash: &str) -> Result<PathBuf, PortError> {
        if !valid_chunk(namespace, content_hash) {
            return Err(PortError::InvalidInput {
                detail: "path traversal rejected in local offline queue".to_string(),
            });
        }
        Ok(self
            .queue_dir
            .join(format!("{namespace}__{content_hash}.bin")))
    }
}

impl NamedAdapter for LocalOfflineQueueStore {
    fn adapter_id(&self) -> &str {
        &self.adapter_id
    }
}

impl RemoteStorePort for LocalOfflineQueueStore {
    fn kind(&self) -> TransportKind {
        TransportKind::LocalOfflineQueue
    }

    fn put_chunk(
        &self,
        namespace: &str,
        content_hash: &str,
        bytes: &[u8],
    ) -> Result<(), PortError> {
        let path = self.file_path(namespace, content_hash)?;
        fs::write(&path, bytes).map_err(|e| PortError::AdapterUnavailable {
            adapter: self.adapter_id.clone(),
            reason: format!("disk write failed: {e}"),
        })?;
        self.index
            .lock()
            .expect("queue mutex poisoned")
            .insert(format!("{namespace}/{content_hash}"), bytes.len());
        Ok(())
    }

    fn get_chunk(&self, namespace: &str, content_hash: &str) -> Result<Option<Vec<u8>>, PortError> {
        let path = self.file_path(namespace, content_hash)?;
        if !path.exists() {
            return Ok(None);
        }
        let data = fs::read(&path).map_err(|e| PortError::AdapterUnavailable {
            adapter: self.adapter_id.clone(),
            reason: format!("disk read failed: {e}"),
        })?;
        Ok(Some(data))
    }

    fn has_chunk(&self, namespace: &str, content_hash: &str) -> Result<bool, PortError> {
        Ok(self.file_path(namespace, content_hash)?.exists())
    }
}

#[test]
fn chunk_keys_are_single_safe_components() {
    assert!(valid_chunk("app_xavier", "deadbeef12345678"));
    for bad in ["", ".", "..", "a/b", r"a\b", "c:", "a?b", "x%2f"] {
        assert!(!valid_chunk(bad, "deadbeef12345678"));
        assert!(!valid_chunk("ok", bad));
    }
}
