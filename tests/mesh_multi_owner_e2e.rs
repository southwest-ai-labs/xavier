//! Multi-owner mesh security, CrossGrant federation, clearance enforcement,
//! persistent vector KNN recall across restarts, `/v1/context/package` transfer,
//! replay protection, real process-kill offline queue drain, and
//! `FallbackMeshTransport` E2E tests against isolated `xavier http` child processes.

// Sandbox HOME/XDG/XAVIER_* dirs before main: tests must never touch the real ~/.xavier.
xavier::isolate_test_process!();

#[cfg(feature = "mesh")]
mod mesh_multi_owner {
    use std::net::{TcpListener, TcpStream};
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use axum::{routing::post, Json, Router};
    use iroh::endpoint::presets::Minimal;
    use iroh::Endpoint;
    use rusqlite::{Connection, OpenFlags};
    use tempfile::{tempdir, TempDir};
    use xavier::crypto::hex_encode;
    use xavier::enterprise::rbac::Role;
    use xavier::memory::schema::ClearanceLevel;
    use xavier::memory::store::{InMemoryMemoryStore, MemoryRecord};
    use xavier::memory::sync::merge::{chunk_hash, serialise_chunk};
    use xavier::memory::sync::{ChunkDiff, DiffAction};
    use xavier::mesh::acl::{MeshAcl, NodeAclEntry};
    use xavier::mesh::derive_wallet_id;
    use xavier::mesh::fallback_transport::{FallbackMeshTransport, FallbackTransport, SendOutcome};
    use xavier::mesh::iroh_transport::IrohTransport;
    use xavier::mesh::node::NodeIdentity;
    use xavier::mesh::private_mesh::{PrivateMemoryDelta, PrivateSyncPayload};
    use xavier::mesh::replay_store::{Claim, ReplayStore, SqliteReplayStore};
    use xavier::mesh::wallet_ownership::{
        sign_wallet_action, sign_wallet_registration, WalletChallenge,
    };
    use xavier::server::v1_api::V1ContextPackageResponse;

    const EMBED_DIM: usize = 768;

    fn get_free_port() -> u16 {
        TcpListener::bind("127.0.0.1:0")
            .expect("bind ephemeral port")
            .local_addr()
            .expect("local addr")
            .port()
    }

    fn unit_basis_vec(axis: usize) -> Vec<f32> {
        let mut v = vec![0.0_f32; EMBED_DIM];
        v[axis] = 1.0;
        v
    }

    fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
        if a.len() != b.len() || a.is_empty() {
            return 0.0;
        }
        let dot: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
        let na: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
        let nb: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
        if na == 0.0 || nb == 0.0 {
            0.0
        } else {
            dot / (na * nb)
        }
    }

    /// Starts a deterministic OpenAI-compatible `/v1/embeddings` mock server.
    /// Texts containing `handbook`/`lexical`/`decoy` map to axis 1 (`[0, 1, 0, ...]`),
    /// texts containing `orbital`/`knn`/`celestial`/`delta-seven` map to axis 0
    /// (`[1, 0, 0, ...]`), and all other inputs map to axis 2.
    async fn start_mock_embedder() -> (String, tokio::task::JoinHandle<()>) {
        #[derive(serde::Deserialize)]
        struct EmbedReq {
            input: String,
            #[serde(default)]
            model: Option<String>,
        }

        async fn handle_embed(Json(req): Json<EmbedReq>) -> Json<serde_json::Value> {
            let lower = req.input.to_ascii_lowercase();
            let vec = if lower.contains("handbook")
                || lower.contains("lexical")
                || lower.contains("decoy")
            {
                unit_basis_vec(1)
            } else if lower.contains("orbital")
                || lower.contains("knn")
                || lower.contains("celestial")
                || lower.contains("delta-seven")
            {
                unit_basis_vec(0)
            } else {
                unit_basis_vec(2)
            };
            Json(serde_json::json!({
                "object": "list",
                "data": [{
                    "object": "embedding",
                    "index": 0,
                    "embedding": vec,
                }],
                "model": req.model.unwrap_or_else(|| "test-embed".to_string()),
                "usage": {
                    "prompt_tokens": 1,
                    "total_tokens": 1,
                }
            }))
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock embedder");
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route("/v1/embeddings", post(handle_embed));
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (base_url, handle)
    }

    struct ChildGuard(Child);

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    struct OwnerNode {
        name: &'static str,
        root: TempDir,
        port: u16,
        token: String,
        embed_url: String,
        identity: Arc<NodeIdentity>,
        wallet_id: String,
        xavier_config_dir: PathBuf,
        vec_db_path: PathBuf,
        log_path: PathBuf,
        child: Option<ChildGuard>,
    }

    impl OwnerNode {
        fn spawn(name: &'static str, embed_url: String) -> Self {
            let root = tempdir().expect("create owner tempdir");
            let port = get_free_port();
            let token = format!("tok-{}-{}", name, uuid::Uuid::new_v4());

            let xdg_config = root.path().join("xdg_config");
            let xavier_config_dir = xdg_config.join("xavier");
            let identity_path = xavier_config_dir.join("mesh_identity.json");
            let identity =
                Arc::new(NodeIdentity::load_or_create_at(&identity_path).expect("node identity"));
            let wallet_id = derive_wallet_id(&identity.public_key);

            let workspace_dir = root.path().join("workspace");
            let data_dir = workspace_dir.join("data");
            let vec_db_path = data_dir.join("vec-store.sqlite3");
            let log_path = root.path().join(format!("xavier-{name}.log"));

            for dir in [
                root.path().join("cwd"),
                root.path().join("home"),
                xdg_config,
                xavier_config_dir.clone(),
                root.path().join("xdg_data"),
                root.path().join("xdg_state"),
                root.path().join("xdg_cache"),
                root.path().join("xavier_home"),
                root.path().join("state"),
                root.path().join("state/panel"),
                root.path().join("state/recovery"),
                root.path().join("logs"),
                workspace_dir,
                data_dir,
            ] {
                std::fs::create_dir_all(&dir).expect("create isolated dir");
            }

            let mut node = Self {
                name,
                root,
                port,
                token,
                embed_url,
                identity,
                wallet_id,
                xavier_config_dir,
                vec_db_path,
                log_path,
                child: None,
            };
            node.spawn_child();
            node
        }

        fn spawn_child(&mut self) {
            let r = self.root.path();
            let cwd = r.join("cwd");
            let xdg_config = r.join("xdg_config");
            let workspace_dir = r.join("workspace");
            let data_dir = workspace_dir.join("data");
            let state_dir = r.join("state");
            let url = self.url();
            let embed_endpoint = format!("{}/v1/embeddings", self.embed_url);

            let log_file = std::fs::File::create(&self.log_path).expect("create node log");
            let err_file = log_file.try_clone().expect("clone node log");

            let child = Command::new(env!("CARGO_BIN_EXE_xavier"))
                .arg("http")
                .arg(self.port.to_string())
                .arg("--mcp-port")
                .arg("0")
                .arg("--no-ui")
                .current_dir(&cwd)
                .env("HOME", r.join("home"))
                .env("XDG_CONFIG_HOME", &xdg_config)
                .env("XDG_DATA_HOME", r.join("xdg_data"))
                .env("XDG_STATE_HOME", r.join("xdg_state"))
                .env("XDG_CACHE_HOME", r.join("xdg_cache"))
                .env("XAVIER_HOME", r.join("xavier_home"))
                .env("XAVIER_CONFIG_DIR", &self.xavier_config_dir)
                .env("XAVIER_DATA_DIR", &data_dir)
                .env("XAVIER_STATE_DIR", &state_dir)
                .env("XAVIER_WORKSPACE_DIR", &workspace_dir)
                .env("XAVIER_CODE_GRAPH_DB_PATH", data_dir.join("code_graph.db"))
                .env("XAVIER_MEMORY_VEC_PATH", &self.vec_db_path)
                .env(
                    "XAVIER_MEMORY_SQLITE_PATH",
                    data_dir.join("memory-store.sqlite3"),
                )
                .env("XAVIER_MEMORY_FILE_PATH", data_dir.join("memory.md"))
                .env(
                    "XAVIER_EMBEDDING_CACHE_DB_PATH",
                    data_dir.join("embedding_cache.db"),
                )
                .env("XAVIER_ENTERPRISE_DB_PATH", data_dir.join("enterprise.db"))
                .env("XAVIER_FILE_STORE_PATH", data_dir.join("file_store.json"))
                .env("XAVIER_LOG_DIR", r.join("logs"))
                .env("XAVIER_PANEL_STORE_DIR", state_dir.join("panel"))
                .env("XAVIER_RECOVERY_DIR", state_dir.join("recovery"))
                .env(
                    "XAVIER_REPO_MEMORY_DB_PATH",
                    data_dir.join("repo_memory.db"),
                )
                .env(
                    "XAVIER_RUNTIME_STATE_PATH",
                    state_dir.join("xavier.runtime.json"),
                )
                .env("XAVIER_TELEMETRY_DB_PATH", data_dir.join("telemetry.db"))
                .env(
                    "XAVIER_NODE_REGISTRY_PATH",
                    self.xavier_config_dir.join("nodes.json"),
                )
                .env("XAVIER_HOST", "127.0.0.1")
                .env("XAVIER_PORT", self.port.to_string())
                .env("XAVIER_URL", &url)
                .env("XAVIER_MCP_PORT", "0")
                .env("XAVIER_TOKEN", &self.token)
                .env("XAVIER_MESH_LOCALHOST_ONLY", "1")
                .env("XAVIER_MESH_SYNC_WORKSPACES", "default")
                .env("XAVIER_MEMORY_EAGER_LOAD", "1")
                .env("XAVIER_AUTO_UPDATE", "0")
                .env("XAVIER_CODE_GRAPH_SKIP_EMBED", "1")
                .env("XAVIER_SYNC_CLEARANCE_CEILING", "internal")
                .env("XAVIER_INGESTION_INTERVAL_SECS", "0")
                .env(
                    "DBUS_SESSION_BUS_ADDRESS",
                    "unix:path=/nonexistent-xavier-test-secret-service",
                )
                .env(
                    "DBUS_SYSTEM_BUS_ADDRESS",
                    "unix:path=/nonexistent-xavier-test-secret-service",
                )
                .env("XAVIER_EMBEDDING_PROVIDER_MODE", "local")
                .env("XAVIER_EMBEDDER", "openai-compatible")
                .env("XAVIER_EMBEDDING_LOCAL_URL", &embed_endpoint)
                .env("XAVIER_EMBEDDING_URL", &embed_endpoint)
                .env("XAVIER_EMBEDDING_MODEL", "test-embed")
                .env("XAVIER_EMBEDDING_DIMENSIONS", EMBED_DIM.to_string())
                .env_remove("XAVIER_CONFIG_PATH")
                .env_remove("XAVIER_ENV_FILE")
                .env_remove("XAVIER_EMBED_PROVIDER")
                .env_remove("XAVIER_EMBEDDING_API_FLAVOR")
                .env_remove("XAVIER_PEERS")
                .env_remove("PGHEART_URL")
                .stdin(Stdio::null())
                .stdout(log_file)
                .stderr(err_file)
                .spawn()
                .expect("failed to start xavier binary");

            self.child = Some(ChildGuard(child));
        }

        fn stop(&mut self) {
            self.child = None; // drops ChildGuard -> kill + wait
            for _ in 0..40 {
                match TcpStream::connect(("127.0.0.1", self.port)) {
                    Ok(_) => std::thread::sleep(Duration::from_millis(150)),
                    Err(_) => break,
                }
            }
        }

        fn resume(&mut self) {
            self.spawn_child();
        }

        fn url(&self) -> String {
            format!("http://127.0.0.1:{}", self.port)
        }

        async fn wait_until_ready(&self, client: &reqwest::Client) {
            let ready_url = format!("{}/ready", self.url());
            for _ in 0..160 {
                if let Ok(resp) = client.get(&ready_url).send().await {
                    if resp.status().is_success() {
                        return;
                    }
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            let log_tail = std::fs::read_to_string(&self.log_path).unwrap_or_default();
            panic!(
                "Node {} on port {} did not become ready. Log:\n{}",
                self.name, self.port, log_tail
            );
        }
    }

    async fn wait_for_receiver(client: &reqwest::Client, node: &OwnerNode) -> String {
        let url = format!("{}/v1/f12/private-mesh/receiver", node.url());
        for _ in 0..80 {
            if let Ok(resp) = client
                .get(&url)
                .header("X-Xavier-Token", &node.token)
                .send()
                .await
            {
                if resp.status() == reqwest::StatusCode::OK {
                    let info: serde_json::Value = resp.json().await.expect("receiver json");
                    assert_eq!(
                        info["node_id"].as_str(),
                        Some(node.identity.node_id.as_str())
                    );
                    if let Some(addr) = info["iroh_addr"].as_str().filter(|s| !s.is_empty()) {
                        return addr.to_string();
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        panic!("Node {} private-mesh receiver did not start", node.name);
    }

    async fn fetch_challenge(
        client: &reqwest::Client,
        server_url: &str,
        token: &str,
        wallet: &str,
    ) -> WalletChallenge {
        client
            .get(format!(
                "{}/v1/f12/private-mesh/challenge?wallet_id={}",
                server_url, wallet
            ))
            .header("X-Xavier-Token", token)
            .send()
            .await
            .expect("challenge request")
            .json()
            .await
            .expect("challenge json")
    }

    async fn register_node_under_owner(
        client: &reqwest::Client,
        server_url: &str,
        token: &str,
        owner: &NodeIdentity,
        wallet: &str,
        node: &NodeIdentity,
        iroh_addr: Option<String>,
    ) {
        let challenge = fetch_challenge(client, server_url, token, wallet).await;
        let proof = sign_wallet_registration(owner, &challenge, node.node_id.as_str());
        let resp = client
            .post(format!("{}/v1/f12/private-mesh/nodes", server_url))
            .header("X-Xavier-Token", token)
            .json(&serde_json::json!({
                "node_id": node.node_id.as_str(),
                "wallet_id": wallet,
                "name": node.node_id.as_str(),
                "iroh_addr": iroh_addr,
                "public_key_hex": hex_encode(&node.public_key),
                "proof": proof,
            }))
            .send()
            .await
            .expect("register node request");
        assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    }

    async fn post_private_sync(
        client: &reqwest::Client,
        source: &OwnerNode,
        target_node: &str,
        memories: serde_json::Value,
        vectors: serde_json::Value,
    ) -> reqwest::Response {
        let challenge =
            fetch_challenge(client, &source.url(), &source.token, &source.wallet_id).await;
        let proof = sign_wallet_action(&source.identity, &challenge, "sync", target_node);
        client
            .post(format!("{}/v1/f12/private-mesh/sync", source.url()))
            .header("X-Xavier-Token", &source.token)
            .json(&serde_json::json!({
                "wallet_id": source.wallet_id,
                "target_node": target_node,
                "proof": proof,
                "memories": memories,
                "vectors": vectors,
                "snapshots": [],
            }))
            .send()
            .await
            .expect("private sync request")
    }

    async fn create_network_and_grant(
        client: &reqwest::Client,
        server: &OwnerNode,
        net_id: &str,
        owner_node: &str,
        target_node: &str,
        expires_at: Option<&str>,
    ) -> String {
        let net_resp = client
            .post(format!("{}/v1/f12/networks", server.url()))
            .header("X-Xavier-Token", &server.token)
            .json(&serde_json::json!({
                "id": net_id,
                "name": net_id,
                "owner_node": owner_node,
            }))
            .send()
            .await
            .expect("create network");
        assert!(
            net_resp.status() == reqwest::StatusCode::CREATED
                || net_resp.status() == reqwest::StatusCode::CONFLICT,
            "unexpected network status: {}",
            net_resp.status()
        );

        let mut body = serde_json::json!({
            "resource_id": "*",
            "target_node": target_node,
            "permission": "write",
        });
        if let Some(exp) = expires_at {
            body["expires_at"] = serde_json::json!(exp);
        }
        let grant_resp = client
            .post(format!(
                "{}/v1/f12/networks/{}/grants",
                server.url(),
                net_id
            ))
            .header("X-Xavier-Token", &server.token)
            .json(&body)
            .send()
            .await
            .expect("create grant");
        assert_eq!(grant_resp.status(), reqwest::StatusCode::CREATED);
        let grant_json: serde_json::Value = grant_resp.json().await.expect("grant json");
        grant_json["id"].as_str().expect("grant id").to_string()
    }

    async fn add_memory(
        client: &reqwest::Client,
        node: &OwnerNode,
        path: &str,
        content: &str,
        metadata: serde_json::Value,
    ) {
        let resp = client
            .post(format!("{}/memory/add", node.url()))
            .header("X-Xavier-Token", &node.token)
            .json(&serde_json::json!({
                "path": path,
                "content": content,
                "metadata": metadata,
            }))
            .send()
            .await
            .expect("add memory request");
        assert!(
            resp.status().is_success(),
            "/memory/add failed on {}: {}",
            node.name,
            resp.status()
        );
    }

    async fn get_memory(
        client: &reqwest::Client,
        node: &OwnerNode,
        path: &str,
    ) -> reqwest::Response {
        let mut encoded_path = String::with_capacity(path.len());
        for byte in path.bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
                encoded_path.push(byte as char);
            } else {
                encoded_path.push_str(&format!("%{:02X}", byte));
            }
        }
        client
            .get(format!("{}/memory/get?path={}", node.url(), encoded_path))
            .header("X-Xavier-Token", &node.token)
            .send()
            .await
            .expect("get memory request")
    }

    struct RealIrohTransport {
        transport: Arc<IrohTransport>,
        target_addr: iroh::EndpointAddr,
        recipient_public_key: Vec<u8>,
        path: String,
    }

    #[async_trait::async_trait]
    impl FallbackTransport for RealIrohTransport {
        async fn send(&self, _peer_id: &str, payload: &[u8]) -> anyhow::Result<()> {
            let sync_payload = PrivateSyncPayload {
                memories: vec![PrivateMemoryDelta {
                    path: self.path.clone(),
                    content: String::from_utf8_lossy(payload).into_owned(),
                    metadata: serde_json::json!({
                        "clearance": "Internal",
                        "workspace_id": "default",
                    }),
                    created_at: jiff::Timestamp::now().as_second(),
                }],
                vectors: Vec::new(),
                snapshots: Vec::new(),
            };
            let ack = tokio::time::timeout(
                Duration::from_secs(3),
                self.transport.send_memory_sync(
                    self.target_addr.clone(),
                    &self.recipient_public_key,
                    &sync_payload,
                ),
            )
            .await
            .map_err(|_| anyhow::anyhow!("iroh memory sync timed out"))??;
            if !ack.accepted {
                anyhow::bail!("iroh memory sync rejected: {:?}", ack.reason);
            }
            Ok(())
        }

        async fn is_available(&self) -> bool {
            true
        }

        fn name(&self) -> &'static str {
            "iroh"
        }
    }

    struct RealHttpTransport {
        client: reqwest::Client,
        target_url: String,
        token: String,
        path: String,
    }

    #[async_trait::async_trait]
    impl FallbackTransport for RealHttpTransport {
        async fn send(&self, _peer_id: &str, payload: &[u8]) -> anyhow::Result<()> {
            let mut record = MemoryRecord {
                id: format!("mem_{}", ulid::Ulid::new()),
                workspace_id: "default".to_string(),
                path: self.path.clone(),
                content: String::from_utf8_lossy(payload).into_owned(),
                metadata: serde_json::json!({
                    "clearance": "Internal",
                    "workspace_id": "default",
                }),
                created_at: jiff::Timestamp::now(),
                updated_at: jiff::Timestamp::now(),
                revision: 1,
                primary: true,
                ..Default::default()
            };
            record.embedding_status = "pending".to_string();
            let diff = ChunkDiff {
                chunk_hash: chunk_hash(&record),
                namespace: "default".to_string(),
                action: DiffAction::Add,
                data: Some(serialise_chunk(&record)?),
                timestamp: std::time::SystemTime::now(),
                record_path: Some(record.path.clone()),
            };
            let resp = self
                .client
                .post(format!("{}/v1/memory/push", self.target_url))
                .header("X-Xavier-Token", &self.token)
                .json(&vec![diff])
                .send()
                .await?;
            resp.error_for_status()?;
            Ok(())
        }

        async fn is_available(&self) -> bool {
            true
        }

        fn name(&self) -> &'static str {
            "http"
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_multi_owner_cross_grant_vectors_clearance_replay_and_fallback() {
        let (embed_url, embed_server) = start_mock_embedder().await;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .expect("reqwest client");

        // 1. Spawn isolated `xavier http` child processes for Owner A, Owner B, and Owner C
        let node_a = OwnerNode::spawn("owner-a", embed_url.clone());
        let mut node_b = OwnerNode::spawn("owner-b", embed_url.clone());
        let node_c = OwnerNode::spawn("owner-c", embed_url.clone());

        node_a.wait_until_ready(&client).await;
        node_b.wait_until_ready(&client).await;
        node_c.wait_until_ready(&client).await;

        assert_ne!(node_a.identity.node_id, node_b.identity.node_id);
        assert_ne!(node_b.identity.node_id, node_c.identity.node_id);
        assert_ne!(node_a.identity.node_id, node_c.identity.node_id);

        let addr_a = wait_for_receiver(&client, &node_a).await;
        let addr_b = wait_for_receiver(&client, &node_b).await;
        let addr_c = wait_for_receiver(&client, &node_c).await;
        assert_ne!(addr_a, addr_b);
        assert_ne!(addr_b, addr_c);
        assert_ne!(addr_a, addr_c);

        // 2. Register A, B, C under their own wallets on A and B (and C on C)
        for server in [&node_a, &node_b] {
            register_node_under_owner(
                &client,
                &server.url(),
                &server.token,
                &node_a.identity,
                &node_a.wallet_id,
                &node_a.identity,
                Some(addr_a.clone()),
            )
            .await;
            register_node_under_owner(
                &client,
                &server.url(),
                &server.token,
                &node_b.identity,
                &node_b.wallet_id,
                &node_b.identity,
                Some(addr_b.clone()),
            )
            .await;
            register_node_under_owner(
                &client,
                &server.url(),
                &server.token,
                &node_c.identity,
                &node_c.wallet_id,
                &node_c.identity,
                Some(addr_c.clone()),
            )
            .await;
        }
        register_node_under_owner(
            &client,
            &node_c.url(),
            &node_c.token,
            &node_c.identity,
            &node_c.wallet_id,
            &node_c.identity,
            Some(addr_c.clone()),
        )
        .await;

        // Without CrossGrant, A -> C and A -> B must be rejected (403 Forbidden)
        let blocked_c = post_private_sync(
            &client,
            &node_a,
            node_c.identity.node_id.as_str(),
            serde_json::json!([]),
            serde_json::json!([]),
        )
        .await;
        assert_eq!(blocked_c.status(), reqwest::StatusCode::FORBIDDEN);

        let blocked_b = post_private_sync(
            &client,
            &node_a,
            node_b.identity.node_id.as_str(),
            serde_json::json!([]),
            serde_json::json!([]),
        )
        .await;
        assert_eq!(blocked_b.status(), reqwest::StatusCode::FORBIDDEN);

        // Configure Owner B's MeshAcl with Owner A at ClearanceLevel::Internal
        let mut acl_b = MeshAcl::load_from(node_b.xavier_config_dir.join("mesh_acl.json"))
            .expect("load B MeshAcl");
        acl_b
            .set_entry(
                node_a.identity.node_id.clone(),
                NodeAclEntry {
                    role: Role::Editor,
                    clearance: ClearanceLevel::Internal,
                    namespaces: None,
                    public_key_hex: hex_encode(&node_a.identity.public_key),
                    namespace_acl: None,
                },
            )
            .expect("save B MeshAcl");

        // Expired CrossGrant must still be rejected
        for server in [&node_a, &node_b] {
            create_network_and_grant(
                &client,
                server,
                "expired-net",
                node_a.identity.node_id.as_str(),
                node_b.identity.node_id.as_str(),
                Some("2020-01-01T00:00:00Z"),
            )
            .await;
        }
        create_network_and_grant(
            &client,
            &node_a,
            "expired-net",
            node_a.identity.node_id.as_str(),
            node_c.identity.node_id.as_str(),
            Some("2020-01-01T00:00:00Z"),
        )
        .await;
        let expired_c = post_private_sync(
            &client,
            &node_a,
            node_c.identity.node_id.as_str(),
            serde_json::json!([]),
            serde_json::json!([]),
        )
        .await;
        assert_eq!(expired_c.status(), reqwest::StatusCode::FORBIDDEN);
        let expired_b = post_private_sync(
            &client,
            &node_a,
            node_b.identity.node_id.as_str(),
            serde_json::json!([]),
            serde_json::json!([]),
        )
        .await;
        assert_eq!(expired_b.status(), reqwest::StatusCode::FORBIDDEN);

        // Valid CrossGrant on A & B for A <-> B
        for server in [&node_a, &node_b] {
            for target in [
                node_a.identity.node_id.as_str(),
                node_b.identity.node_id.as_str(),
            ] {
                create_network_and_grant(
                    &client,
                    server,
                    "cross-owner-net",
                    node_a.identity.node_id.as_str(),
                    target,
                    None,
                )
                .await;
            }
        }

        // TopSecret sync A -> B must be rejected by clearance enforcement and absent from B
        let now = jiff::Timestamp::now().as_second();
        let sync_ts = post_private_sync(
            &client,
            &node_a,
            node_b.identity.node_id.as_str(),
            serde_json::json!([{
                "path": "classified/top_secret_note",
                "content": "TopSecret payload",
                "metadata": { "clearance": "TopSecret", "workspace_id": "default" },
                "created_at": now,
            }]),
            serde_json::json!([]),
        )
        .await;
        assert_ne!(sync_ts.status(), reqwest::StatusCode::OK);
        let ts_on_b = get_memory(&client, &node_b, "classified/top_secret_note").await;
        assert_eq!(ts_on_b.status(), reqwest::StatusCode::NOT_FOUND);

        // Revoked CrossGrant: create temporary grant for C, delete it, verify 403 Forbidden
        let temp_grant_id = create_network_and_grant(
            &client,
            &node_a,
            "revoke-net",
            node_a.identity.node_id.as_str(),
            node_c.identity.node_id.as_str(),
            None,
        )
        .await;
        let revoke_resp = client
            .delete(format!(
                "{}/v1/f12/networks/revoke-net/grants/{}",
                node_a.url(),
                temp_grant_id
            ))
            .header("X-Xavier-Token", &node_a.token)
            .send()
            .await
            .expect("revoke grant");
        assert_eq!(revoke_resp.status(), reqwest::StatusCode::OK);
        let revoked_c = post_private_sync(
            &client,
            &node_a,
            node_c.identity.node_id.as_str(),
            serde_json::json!([]),
            serde_json::json!([]),
        )
        .await;
        assert_eq!(revoked_c.status(), reqwest::StatusCode::FORBIDDEN);

        // 3. Persistent KNN vector search across restart (VecSqliteMemoryStore)
        let orbital_vec = unit_basis_vec(0);
        let sync_knn = post_private_sync(
            &client,
            &node_a,
            node_b.identity.node_id.as_str(),
            serde_json::json!([{
                "path": "shared/knn_target",
                "content": "celestial telemetry delta-seven",
                "metadata": { "clearance": "Internal", "workspace_id": "default" },
                "created_at": now,
            }]),
            serde_json::json!([{
                "path": "shared/knn_target",
                "embedding": orbital_vec,
                "metadata": { "clearance": "Internal", "workspace_id": "default" },
            }]),
        )
        .await;
        assert_eq!(sync_knn.status(), reqwest::StatusCode::OK);

        add_memory(
            &client,
            &node_b,
            "local/lexical_decoy",
            "vector-probe-orbital handbook",
            serde_json::json!({ "clearance": "Internal" }),
        )
        .await;
        tokio::time::sleep(Duration::from_millis(300)).await;

        // Restart Owner B and verify disk persistence + KNN vector search
        node_b.stop();

        assert!(
            node_b.vec_db_path.exists(),
            "B vec-store.sqlite3 must exist at {}",
            node_b.vec_db_path.display()
        );
        {
            let conn =
                Connection::open_with_flags(&node_b.vec_db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .expect("open B vec-store.sqlite3");
            let rec_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM memory_records WHERE path = 'shared/knn_target'",
                    [],
                    |r| r.get(0),
                )
                .expect("count memory_records");
            assert_eq!(rec_count, 1, "shared/knn_target must be persisted on disk");
            let vec_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM memory_embeddings_768 WHERE length(embedding) = ?1 AND id IN (SELECT id FROM memory_records WHERE path = 'shared/knn_target')",
                    rusqlite::params![(EMBED_DIM * 4) as i64],
                    |r| r.get(0),
                )
                .expect("count memory_embeddings_768");
            assert_eq!(
                vec_count, 1,
                "768-dim embedding row must be persisted in memory_embeddings_768"
            );
        }

        node_b.resume();
        node_b.wait_until_ready(&client).await;
        let addr_b_restarted = wait_for_receiver(&client, &node_b).await;
        register_node_under_owner(
            &client,
            &node_a.url(),
            &node_a.token,
            &node_b.identity,
            &node_b.wallet_id,
            &node_b.identity,
            Some(addr_b_restarted),
        )
        .await;

        let v1_search_resp: serde_json::Value = client
            .post(format!("{}/v1/memories/search", node_b.url()))
            .header("X-Xavier-Token", &node_b.token)
            .json(&serde_json::json!({
                "query": "vector-probe-orbital",
                "limit": 10,
            }))
            .send()
            .await
            .expect("v1 search on B")
            .json()
            .await
            .expect("v1 search json");
        let v1_hits = v1_search_resp["results"]
            .as_array()
            .expect("v1 search results array");
        assert!(
            v1_hits.iter().any(|r| {
                r["user_id"].as_str() == Some("shared/knn_target")
                    && r["embedding_status"].as_str() == Some("indexed")
            }),
            "shared/knn_target must be returned by persistent vector KNN after restart, got: {:?}",
            v1_hits
        );

        let hybrid_search_resp: serde_json::Value = client
            .post(format!("{}/memory/search", node_b.url()))
            .header("X-Xavier-Token", &node_b.token)
            .json(&serde_json::json!({
                "query": "vector-probe-orbital",
                "limit": 10,
            }))
            .send()
            .await
            .expect("hybrid search on B")
            .json()
            .await
            .expect("hybrid search json");
        let hybrid_hits = hybrid_search_resp["results"]
            .as_array()
            .expect("hybrid search results");
        assert!(!hybrid_hits.is_empty());
        assert_eq!(
            hybrid_hits[0]["path"].as_str(),
            Some("shared/knn_target"),
            "vector KNN hit must rank ahead of lexical decoy, got: {:?}",
            hybrid_hits
        );
        if let Some(decoy) = hybrid_hits
            .iter()
            .find(|r| r["path"].as_str() == Some("local/lexical_decoy"))
        {
            let decoy_emb: Vec<f32> =
                serde_json::from_value(decoy["embedding"].clone()).unwrap_or_default();
            if !decoy_emb.is_empty() {
                assert!(
                    cosine_similarity(&decoy_emb, &orbital_vec).abs() < 1e-5,
                    "lexical decoy must have ~0 cosine similarity with orbital probe"
                );
            }
        }

        // 4. Real /v1/context/package transfer & clearance
        add_memory(
            &client,
            &node_a,
            "context/internal_brief",
            "orbital trajectory telemetry package alpha-nine",
            serde_json::json!({ "clearance": "Internal", "kind": "decision" }),
        )
        .await;

        let mut pkg_a: Option<V1ContextPackageResponse> = None;
        let mut last_pkg_diag = String::new();
        for _ in 0..20 {
            let resp = client
                .post(format!("{}/v1/context/package", node_a.url()))
                .header("X-Xavier-Token", &node_a.token)
                .json(&serde_json::json!({
                    "query": "orbital trajectory",
                    "limit": 5,
                    "max_tokens_budget": 1024,
                }))
                .send()
                .await
                .expect("context package on A");
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if status.is_success() {
                let parsed: V1ContextPackageResponse =
                    serde_json::from_str(&text).expect("parse pkg A");
                if !parsed.snippets.is_empty() && parsed.total_tokens_estimate > 0 {
                    pkg_a = Some(parsed);
                    break;
                }
            }
            last_pkg_diag = format!("status={status} body={text}");
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        let pkg_a = pkg_a.unwrap_or_else(|| {
            panic!("A /v1/context/package must return non-empty snippets ({last_pkg_diag})")
        });
        let serialized_pkg = serde_json::to_string(&pkg_a).expect("serialize pkg A");

        let sync_pkg = post_private_sync(
            &client,
            &node_a,
            node_b.identity.node_id.as_str(),
            serde_json::json!([{
                "path": "shared/context_pkg",
                "content": serialized_pkg,
                "metadata": {
                    "clearance": "Internal",
                    "workspace_id": "default",
                    "kind": "context_package",
                },
                "created_at": jiff::Timestamp::now().as_second(),
            }]),
            serde_json::json!([{
                "path": "shared/context_pkg",
                "embedding": orbital_vec,
                "metadata": {
                    "clearance": "Internal",
                    "workspace_id": "default",
                    "kind": "context_package",
                },
            }]),
        )
        .await;
        assert_eq!(sync_pkg.status(), reqwest::StatusCode::OK);

        // Restart B so eager load picks up `shared/context_pkg`, then verify /v1/context/package
        node_b.stop();
        node_b.resume();
        node_b.wait_until_ready(&client).await;
        let addr_b_after_pkg = wait_for_receiver(&client, &node_b).await;
        register_node_under_owner(
            &client,
            &node_a.url(),
            &node_a.token,
            &node_b.identity,
            &node_b.wallet_id,
            &node_b.identity,
            Some(addr_b_after_pkg),
        )
        .await;

        let pkg_b: V1ContextPackageResponse = client
            .post(format!("{}/v1/context/package", node_b.url()))
            .header("X-Xavier-Token", &node_b.token)
            .json(&serde_json::json!({
                "query": "orbital trajectory",
                "limit": 10,
                "max_tokens_budget": 2048,
            }))
            .send()
            .await
            .expect("context package on B")
            .json()
            .await
            .expect("parse pkg B");
        assert!(
            pkg_b
                .snippets
                .iter()
                .any(|s| s.path == "shared/context_pkg" && s.snippet.contains("orbital")),
            "B /v1/context/package must include synced context package, got: {:?}",
            pkg_b.snippets
        );
        assert!(
            !pkg_b.snippets.iter().any(|s| {
                s.path == "classified/top_secret_note" || s.snippet.contains("TopSecret")
            }),
            "B /v1/context/package must never leak blocked TopSecret record"
        );

        // 5. Real kill of receiver B -> OfflineQueue -> restart -> drain
        node_b.stop();
        let queued = post_private_sync(
            &client,
            &node_a,
            node_b.identity.node_id.as_str(),
            serde_json::json!([{
                "path": "shared/offline_drain",
                "content": "Drained after reconnect orbital-drain",
                "metadata": { "clearance": "Internal", "workspace_id": "default" },
                "created_at": jiff::Timestamp::now().as_second(),
            }]),
            serde_json::json!([]),
        )
        .await;
        assert_eq!(queued.status(), reqwest::StatusCode::ACCEPTED);
        let queued_body: serde_json::Value = queued.json().await.expect("queued json");
        assert_eq!(queued_body["status"].as_str(), Some("queued"));

        node_b.resume();
        node_b.wait_until_ready(&client).await;
        let addr_b_drained = wait_for_receiver(&client, &node_b).await;
        register_node_under_owner(
            &client,
            &node_a.url(),
            &node_a.token,
            &node_b.identity,
            &node_b.wallet_id,
            &node_b.identity,
            Some(addr_b_drained.clone()),
        )
        .await;

        let deadline = Instant::now() + Duration::from_secs(30);
        let mut drained = false;
        while Instant::now() < deadline {
            let resp = get_memory(&client, &node_b, "shared/offline_drain").await;
            if resp.status() == reqwest::StatusCode::OK {
                let body: serde_json::Value = resp.json().await.expect("get drained json");
                if body["content"].as_str() == Some("Drained after reconnect orbital-drain") {
                    drained = true;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        assert!(
            drained,
            "offline queued memory must drain to restarted B within deadline"
        );

        // Restart B once more so QmdMemory eager-loads the drained record and verify /v1/memories/search
        node_b.stop();
        node_b.resume();
        node_b.wait_until_ready(&client).await;
        let addr_b_restarted = wait_for_receiver(&client, &node_b).await;
        register_node_under_owner(
            &client,
            &node_a.url(),
            &node_a.token,
            &node_b.identity,
            &node_b.wallet_id,
            &node_b.identity,
            Some(addr_b_restarted),
        )
        .await;
        let live_addr_b_str = wait_for_receiver(&client, &node_b).await;
        let drained_search: serde_json::Value = client
            .post(format!("{}/v1/memories/search", node_b.url()))
            .header("X-Xavier-Token", &node_b.token)
            .json(&serde_json::json!({
                "query": "Drained after reconnect orbital-drain",
                "limit": 10,
            }))
            .send()
            .await
            .expect("search drained on B")
            .json()
            .await
            .expect("search drained json");
        assert!(
            drained_search["results"].as_array().is_some_and(|arr| arr
                .iter()
                .any(|r| r["user_id"].as_str() == Some("shared/offline_drain"))),
            "drained record must be searchable via /v1/memories/search on B"
        );

        // Replay protection check
        let replay_dir = tempdir().expect("replay tempdir");
        let replay_db = SqliteReplayStore::open(replay_dir.path().join("iroh_replay.db"))
            .expect("open replay db");
        let ts = jiff::Timestamp::now().as_second();
        assert_eq!(
            replay_db
                .claim(
                    node_a.identity.node_id.as_str(),
                    "multi-owner-nonce-1",
                    ts,
                    ts
                )
                .expect("first claim"),
            Claim::Fresh
        );
        assert_eq!(
            replay_db
                .claim(
                    node_a.identity.node_id.as_str(),
                    "multi-owner-nonce-1",
                    ts,
                    ts
                )
                .expect("replay claim"),
            Claim::Replayed
        );

        // 6. FallbackMeshTransport (Iroh -> HTTP -> both down) against real child processes
        let live_addr_b: iroh::EndpointAddr =
            serde_json::from_str(&live_addr_b_str).expect("parse live addr B");
        let sender_iroh = Arc::new(
            IrohTransport::new(
                node_a.identity.clone(),
                Arc::new(InMemoryMemoryStore::default()),
            )
            .localhost_only(),
        );

        // Case A: Both Iroh and HTTP live -> uses primary "iroh", degraded == false
        let chain_live = FallbackMeshTransport::new(vec![
            Arc::new(RealIrohTransport {
                transport: sender_iroh.clone(),
                target_addr: live_addr_b.clone(),
                recipient_public_key: node_b.identity.public_key.clone(),
                path: "shared/fallback_iroh".to_string(),
            }),
            Arc::new(RealHttpTransport {
                client: client.clone(),
                target_url: node_b.url(),
                token: node_b.token.clone(),
                path: "shared/fallback_http_unused".to_string(),
            }),
        ]);
        let outcome_a = chain_live
            .send_with_fallback(node_b.identity.node_id.as_str(), b"fallback-iroh-live")
            .await
            .expect("Case A fallback send");
        assert_eq!(
            outcome_a,
            SendOutcome {
                backend: "iroh",
                degraded: false,
            }
        );
        let iroh_landed = get_memory(&client, &node_b, "shared/fallback_iroh").await;
        assert_eq!(iroh_landed.status(), reqwest::StatusCode::OK);

        // Case B: Primary Iroh unreachable -> falls back to HTTP, degraded == true
        let dead_ep = Endpoint::builder(Minimal)
            .relay_mode(iroh::RelayMode::Disabled)
            .clear_address_lookup()
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")
            .expect("bind dead ep")
            .bind()
            .await
            .expect("start dead ep");
        let dead_addr = dead_ep.addr();
        dead_ep.close().await;

        let chain_degraded = FallbackMeshTransport::new(vec![
            Arc::new(RealIrohTransport {
                transport: sender_iroh.clone(),
                target_addr: dead_addr,
                recipient_public_key: node_b.identity.public_key.clone(),
                path: "shared/fallback_http".to_string(),
            }),
            Arc::new(RealHttpTransport {
                client: client.clone(),
                target_url: node_b.url(),
                token: node_b.token.clone(),
                path: "shared/fallback_http".to_string(),
            }),
        ]);
        let outcome_b = chain_degraded
            .send_with_fallback(node_b.identity.node_id.as_str(), b"fallback-http-degraded")
            .await
            .expect("Case B fallback send");
        assert_eq!(
            outcome_b,
            SendOutcome {
                backend: "http",
                degraded: true,
            }
        );
        let http_landed = get_memory(&client, &node_b, "shared/fallback_http").await;
        assert_eq!(http_landed.status(), reqwest::StatusCode::OK);
        let http_body: serde_json::Value = http_landed.json().await.expect("http landed json");
        assert_eq!(
            http_body["content"].as_str(),
            Some("fallback-http-degraded")
        );

        // Case C: Kill B so BOTH Iroh and HTTP are down -> returns Err(...)
        node_b.stop();
        let chain_both_down = FallbackMeshTransport::new(vec![
            Arc::new(RealIrohTransport {
                transport: sender_iroh,
                target_addr: live_addr_b,
                recipient_public_key: node_b.identity.public_key.clone(),
                path: "shared/fallback_down".to_string(),
            }),
            Arc::new(RealHttpTransport {
                client: client.clone(),
                target_url: node_b.url(),
                token: node_b.token.clone(),
                path: "shared/fallback_down".to_string(),
            }),
        ]);
        let outcome_c = chain_both_down
            .send_with_fallback(node_b.identity.node_id.as_str(), b"fallback-both-down")
            .await;
        assert!(
            outcome_c.is_err(),
            "Case C must fail when both Iroh and HTTP are down"
        );

        embed_server.abort();
    }
}
