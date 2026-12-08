//! Mesh Command Handlers — CLI implementation for Xavier Mesh

use crate::cli::commands::MeshCommand;
use crate::cli::config::resolve_http_token;
use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::sync::Arc;
use xavier::mesh::private_mesh::derive_wallet_id;
use xavier::mesh::wallet_ownership::{sign_wallet_action, WalletChallenge};
use xavier::mesh::{
    pairing_registry::PairingSecretRegistry, MeshTransport, NodeId, NodeIdentity, PeerInfo,
    PeerRegistry,
};
use xavier::sync::SyncTransport;

/// Handle mesh command.
pub async fn handle_mesh_command(cmd: MeshCommand) -> Result<()> {
    // License check for Mesh features
    let settings = xavier::settings::XavierSettings::current();
    xavier::security::license::require_mesh_license(&settings).map_err(|e| anyhow::anyhow!(e))?;

    match cmd {
        MeshCommand::Id => {
            let identity = NodeIdentity::load_or_create()?;
            println!("Xavier Mesh Identity:");
            println!("  NodeID:     {}", identity.node_id);
            println!(
                "  Public Key: {}",
                xavier::crypto::hex_encode(&identity.public_key)
            );
            println!("  Version:    {}", env!("CARGO_PKG_VERSION"));
        }
        MeshCommand::AddPeer {
            node_id,
            endpoint,
            alias,
            cloud,
        } => {
            let node_id = NodeId::parse(&node_id)?;
            let mut registry = PeerRegistry::load()?;

            let peer = PeerInfo {
                node_id: node_id.clone(),
                alias: alias.clone(),
                endpoint_url: endpoint.clone(),
                public_key_hex: String::new(), // Will be filled on first handshake
                added_at: jiff::Timestamp::now().as_second(),
                last_seen_at: None,
                sync_enabled: true,
                is_cloud: cloud,
                iroh_addr: None,
                shared_workspace_ids: Vec::new(),
                shared_workspace_tokens: std::collections::HashMap::new(),
                capabilities: Vec::new(),
            };

            registry.add_peer(peer)?;
            println!("✅ Added peer {} ({})", node_id, endpoint);
        }
        MeshCommand::List => {
            let registry = PeerRegistry::load()?;
            let peers = registry.list_peers();

            if peers.is_empty() {
                println!("No peers registered. Use 'xavier mesh add-peer' to add one.");
                return Ok(());
            }

            println!("{:<30} {:<30} {:<10}", "NodeID", "Endpoint", "Status");
            println!("{}", "-".repeat(70));
            for peer in peers {
                let status = if peer.sync_enabled {
                    "Enabled"
                } else {
                    "Disabled"
                };
                println!(
                    "{:<30} {:<30} {:<10}",
                    peer.node_id.as_str(),
                    peer.endpoint_url,
                    status
                );
            }
        }
        MeshCommand::RemovePeer { node_id } => {
            let node_id = NodeId::parse(&node_id)?;
            let mut registry = PeerRegistry::load()?;
            registry.remove_peer(&node_id)?;
            println!("✅ Removed peer {}", node_id);
        }
        MeshCommand::Ping { node_id } => {
            let node_id = NodeId::parse(&node_id)?;
            let registry = PeerRegistry::load()?;
            let peer = registry
                .get_peer(&node_id)
                .context("Peer not found in registry")?;

            let identity = Arc::new(NodeIdentity::load_or_create()?);
            let transport = SyncTransport::for_peer(peer, identity, xavier::mesh::dummy_store())?;
            let token = resolve_http_token().unwrap_or_default();

            println!("Pinging {} at {}...", node_id, peer.endpoint_url);
            match transport.handshake(&peer.endpoint_url, &token).await {
                Ok(resp) => {
                    println!("✅ Pong! Remote node identity verified.");
                    println!("   Remote NodeID: {}", resp.node_id);

                    // Update registry with public key if it was missing
                    let mut registry = PeerRegistry::load()?;
                    if let Some(p) = registry.get_peer(&node_id) {
                        let mut updated_peer = p.clone();
                        updated_peer.public_key_hex = resp.public_key_hex;
                        updated_peer.last_seen_at = Some(jiff::Timestamp::now().as_second());
                        registry.add_peer(updated_peer)?;
                    }
                }
                Err(e) => {
                    bail!("❌ Ping failed: {}", e);
                }
            }
        }
        MeshCommand::Sync { node_id, mode } => {
            let node_id = NodeId::parse(&node_id)?;
            let registry = PeerRegistry::load()?;
            let peer = registry
                .get_peer(&node_id)
                .context("Peer not found in registry")?;

            let identity = Arc::new(NodeIdentity::load_or_create()?);
            let transport =
                SyncTransport::for_peer(peer, identity.clone(), xavier::mesh::dummy_store())?;

            let token = resolve_http_token().unwrap_or_default();

            println!("Starting sync with {} (mode: {})...", node_id, mode);

            // Phase 1: Simple full pull/push
            if mode == "pull" || mode == "bidirectional" {
                println!("Fetching manifest...");
                let manifest = transport.fetch_manifest(peer, &token).await?;
                let hashes: Vec<String> = manifest.chunks.iter().map(|c| c.hash.clone()).collect();

                if hashes.is_empty() {
                    println!("Remote node has no chunks.");
                } else {
                    println!("Fetching {} chunks...", hashes.len());
                    let chunks: HashMap<String, Vec<u8>> =
                        transport.fetch_chunks(peer, &token, &hashes).await?;

                    println!("Importing chunks...");
                    // Using the same logic as v1_mesh_chunks_push but locally
                    let _identity = NodeIdentity::load_or_create()?;
                    let config = xavier::workspace::WorkspaceConfig::from_env();
                    let runtime_config = xavier::agents::RuntimeConfig::from_env();
                    let workspace_dir = dirs::config_dir()
                        .context("Could not determine config directory")?
                        .join("xavier")
                        .join("workspaces")
                        .join(&config.id);

                    let workspace = xavier::workspace::WorkspaceState::new(
                        config,
                        runtime_config,
                        workspace_dir,
                    )
                    .await?;

                    let sync_dir = workspace
                        .usage_state_path
                        .parent()
                        .unwrap_or(&workspace.usage_state_path)
                        .join("sync");
                    let chunks_dir = sync_dir.join("chunks");
                    std::fs::create_dir_all(&chunks_dir)?;

                    let mut imported_count = 0;
                    for (hash, data) in chunks {
                        let valid_hash = (8..=64).contains(&hash.len())
                            && hash
                                .chars()
                                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
                        if !valid_hash {
                            eprintln!("Skipping chunk with invalid hash: {}", hash);
                            continue;
                        }
                        let chunk_path = chunks_dir.join(format!("{}.jsonl.gz", hash));
                        if std::fs::write(&chunk_path, &data).is_ok() {
                            if let Ok(docs) =
                                xavier::sync::chunks::import_from_chunk(&sync_dir, &hash)
                            {
                                for doc in docs {
                                    let doc_clearance = doc.clearance.max(
                                        xavier::security::clearance::level_from_metadata(
                                            &doc.metadata,
                                        ),
                                    );
                                    let typed = xavier::memory::schema::TypedMemoryPayload {
                                        clearance: Some(doc_clearance),
                                        ..Default::default()
                                    };
                                    let embedding =
                                        (!doc.embedding.is_empty()).then_some(doc.embedding);
                                    if let Err(e) =
                                        xavier::memory::qmd::writer::add_document_typed_with_embedding(
                                            &workspace.memory,
                                            doc.path,
                                            doc.content,
                                            doc.metadata,
                                            Some(typed),
                                            embedding,
                                        )
                                        .await
                                    {
                                        eprintln!("Failed to import document: {}", e);
                                    } else {
                                        imported_count += 1;
                                    }
                                }
                            }
                        }
                    }
                    println!(
                        "✅ Pull sync complete. Imported {} documents from {} chunks.",
                        imported_count,
                        hashes.len()
                    );
                }
            }

            if mode == "push" || mode == "bidirectional" {
                println!("Preparing local chunks for push...");
                let config = xavier::workspace::WorkspaceConfig::from_env();
                let runtime_config = xavier::agents::RuntimeConfig::from_env();
                let workspace_dir = dirs::config_dir()
                    .context("Could not determine config directory")?
                    .join("xavier")
                    .join("workspaces")
                    .join(&config.id);

                let workspace =
                    xavier::workspace::WorkspaceState::new(config, runtime_config, workspace_dir)
                        .await?;

                let sync_dir = workspace
                    .usage_state_path
                    .parent()
                    .unwrap_or(&workspace.usage_state_path)
                    .join("sync");

                // Export local docs to chunks
                let docs = workspace.memory.all_documents().await;
                if docs.is_empty() {
                    println!("No local memories to push.");
                } else {
                    // El transporte no soporta lotes grandes (el receptor corta la conexion) y el
                    // tamaño NO depende del numero de documentos sino de su contenido: cada
                    // MemoryDocument lleva sus embeddings serializados (~5 KB por documento), asi
                    // que 2.000 docs daban ~9,5 MB y el push moria. Se acota por BYTES.
                    const MAX_DOCS_PER_BATCH: usize = 2_000;
                    const MAX_BYTES_PER_BATCH: usize = 1_500_000;

                    let mut manifest = xavier::sync::chunks::load_manifest(&sync_dir)?;

                    // Agrupar por tamaño estimado (contenido + vectores; un f32 se serializa como texto).
                    let mut batches: Vec<Vec<_>> = Vec::new();
                    let mut batch: Vec<_> = Vec::new();
                    let mut bytes = 0usize;
                    for doc in &docs {
                        let est = doc.content.len()
                            + doc.embedding.len() * 8
                            + doc
                                .content_vector
                                .as_ref()
                                .map(|v| v.len() * 8)
                                .unwrap_or(0)
                            + 256;
                        if !batch.is_empty()
                            && (bytes + est > MAX_BYTES_PER_BATCH
                                || batch.len() >= MAX_DOCS_PER_BATCH)
                        {
                            batches.push(std::mem::take(&mut batch));
                            bytes = 0;
                        }
                        bytes += est;
                        batch.push(doc.clone());
                    }
                    if !batch.is_empty() {
                        batches.push(batch);
                    }

                    let total_batches = batches.len();
                    let mut pushed_total: Vec<String> = Vec::new();

                    for (idx, batch) in batches.iter().enumerate() {
                        let hash =
                            xavier::sync::chunks::export_to_chunk(&sync_dir, batch, &mut manifest)?;

                        let chunk_path = sync_dir.join("chunks").join(format!("{}.jsonl.gz", hash));
                        let data = std::fs::read(chunk_path)?;
                        let kib = data.len() / 1024;

                        // Ultima red de seguridad: avisar en vez de morir con un error opaco.
                        if data.len() > 8 * 1024 * 1024 {
                            println!(
                                "⚠️  Lote {}/{} pesa {} KiB; conviene bajar MAX_BYTES_PER_BATCH.",
                                idx + 1,
                                total_batches,
                                kib
                            );
                        }

                        println!(
                            "Pushing chunk {}/{} ({} docs, {} KiB) to {}...",
                            idx + 1,
                            total_batches,
                            batch.len(),
                            kib,
                            node_id
                        );
                        let pushed = transport.push_chunks(peer, &token, &[(hash, data)]).await?;
                        pushed_total.extend(pushed);
                    }

                    // Publish manifest if in cloud mode
                    let mesh_manifest = xavier::mesh::protocol::MeshManifest {
                        node_id: identity.node_id.clone(),
                        chunks: manifest
                            .chunks
                            .values()
                            .map(|c| xavier::mesh::protocol::ChunkRef {
                                hash: c.hash.clone(),
                                document_count: c.document_ids.len(),
                                created_at: c.created_at,
                            })
                            .collect(),
                        generated_at: jiff::Timestamp::now().as_second(),
                    };
                    transport.publish_manifest(&mesh_manifest).await?;

                    println!(
                        "✅ Push sync complete. Remote accepted {} chunks.",
                        pushed_total.len()
                    );
                }
            }
        }
        MeshCommand::PrivateSync {
            wallet_id,
            target_node,
        } => {
            println!(
                "Initiating private mesh sync for wallet '{}' targeting node '{}'...",
                wallet_id, target_node
            );

            let identity = NodeIdentity::load_or_create()?;
            ensure_wallet_owner(&identity, &wallet_id)?;

            let client = &crate::cli::commands::enums::CLI_HTTP_CLIENT;
            let port = settings.server.port;

            let challenge_url = format!(
                "http://127.0.0.1:{}/v1/f12/private-mesh/challenge?wallet_id={}",
                port,
                urlencoding::encode(&wallet_id)
            );
            let challenge_resp = client.get(&challenge_url).send().await?;
            if !challenge_resp.status().is_success() {
                let err_text = challenge_resp.text().await?;
                bail!("❌ Could not get a wallet challenge: {}", err_text);
            }
            let challenge: WalletChallenge = challenge_resp.json().await?;

            let url = format!("http://127.0.0.1:{}/v1/f12/private-mesh/sync", port);
            let body = private_sync_body(&identity, &wallet_id, &target_node, &challenge)?;

            let resp = client.post(&url).json(&body).send().await?;

            if resp.status().is_success() {
                let json_resp: serde_json::Value = resp.json().await?;
                println!(
                    "✅ Private sync complete! Synced {} memories, {} snapshots with node {}",
                    json_resp["synced_memories"],
                    json_resp["synced_snapshots"],
                    json_resp["target_node"]
                );
            } else {
                let err_text = resp.text().await?;
                bail!("❌ Private sync failed: {}", err_text);
            }
        }
        MeshCommand::PairingCode { endpoint } => {
            let identity = NodeIdentity::load_or_create()?;
            let endpoint = endpoint.unwrap_or_else(|| "http://localhost:8006".to_string());
            let (code, secret) = xavier::mesh::pairing::generate_pairing_code(
                identity.node_id.clone(),
                endpoint,
                xavier::crypto::hex_encode(&identity.public_key),
            );

            // Register the secret locally (canonical data-dir registry: the one
            // the join route reads, #4237).
            let expires_at = xavier::mesh::pairing::decode_pairing_code(&code)?.expires_at;
            PairingSecretRegistry::mint(&secret, expires_at)?;

            println!("✨ Xavier Mesh Pairing Code generated (valid for 1 hour):");
            println!("\n  {}\n", code);
            println!("Verification Secret (share separately): {}", secret);
            println!("\nInstructions:");
            println!("  On the other node, run: xavier mesh join <CODE>");
        }
        MeshCommand::Join { code } => {
            let data = xavier::mesh::pairing::decode_pairing_code(&code)?;
            println!(
                "🔗 Joining Xavier Mesh node: {} at {}",
                data.node_id, data.endpoint
            );

            let mut registry = PeerRegistry::load()?;
            let peer = PeerInfo {
                node_id: data.node_id.clone(),
                alias: None,
                endpoint_url: data.endpoint.clone(),
                public_key_hex: data.public_key_hex.clone(),
                added_at: jiff::Timestamp::now().as_second(),
                last_seen_at: None,
                sync_enabled: true,
                is_cloud: false,
                iroh_addr: None,
                shared_workspace_ids: Vec::new(),
                shared_workspace_tokens: std::collections::HashMap::new(),
                capabilities: Vec::new(),
            };

            registry.add_peer(peer)?;
            println!("✅ Node {} added as a trusted peer.", data.node_id);

            // Optional: immediately perform a handshake to verify
            let identity = Arc::new(NodeIdentity::load_or_create()?);
            let transport = MeshTransport::new(identity);
            let token = resolve_http_token().unwrap_or_default();

            println!("Verifying connection with pairing secret...");
            match transport
                .handshake_with_secret(&data.endpoint, &token, Some(data.secret))
                .await
            {
                Ok(_) => {
                    // El peer ya verificó el handshake: refrescar last_seen_at y persistir.
                    // Sin esto el registro queda con last_seen_at=None y el health calcula
                    // un lag absurdo (now - 0) marcando el mesh como "degraded".
                    if let Ok(mut reg) = PeerRegistry::load() {
                        if let Some(existing) = reg.get_peer_mut(&data.node_id) {
                            existing.last_seen_at = Some(jiff::Timestamp::now().as_second());
                        }
                        let _ = reg.save();
                    }
                    println!("✅ Connection verified and node registered!");
                }
                Err(e) => println!("⚠️ Could not verify connection immediately: {}", e),
            }
        }
        MeshCommand::Status => {
            let identity = NodeIdentity::load_or_create()?;
            let registry = PeerRegistry::load()?;
            println!("Xavier Mesh Status:");
            println!("  Local NodeID:   {}", identity.node_id);
            println!("  Trusted Peers:  {}", registry.list_peers().len());
        }
    }
    Ok(())
}

/// Fails unless the local node key is the owner of `wallet_id`.
fn ensure_wallet_owner(identity: &NodeIdentity, wallet_id: &str) -> Result<()> {
    if derive_wallet_id(&identity.public_key) != wallet_id {
        bail!(
            "❌ The local node key does not own wallet '{}'. Run private-sync from the node that owns this wallet.",
            wallet_id
        );
    }
    Ok(())
}

/// Builds the `/private-mesh/sync` body, with the challenge signed for this target.
fn private_sync_body(
    identity: &NodeIdentity,
    wallet_id: &str,
    target_node: &str,
    challenge: &WalletChallenge,
) -> Result<serde_json::Value> {
    if challenge.wallet_id != wallet_id {
        bail!("❌ Wallet challenge was issued for a different wallet");
    }
    let proof = sign_wallet_action(identity, challenge, "sync", target_node);
    Ok(serde_json::json!({
        "wallet_id": wallet_id,
        "target_node": target_node,
        "proof": proof,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    use xavier::mesh::wallet_ownership::{wallet_action_payload, WalletRegistrationProof};

    fn challenge_for(wallet_id: &str) -> WalletChallenge {
        WalletChallenge {
            challenge_id: "challenge-1".to_string(),
            wallet_id: wallet_id.to_string(),
            nonce_hex: "00".repeat(32),
            expires_at: 1_900_000_000,
        }
    }

    #[test]
    fn private_sync_body_carries_proof_for_target() {
        let key = NodeIdentity::generate();
        let wallet = derive_wallet_id(&key.public_key);
        let challenge = challenge_for(&wallet);

        let body = private_sync_body(&key, &wallet, "node-b", &challenge).unwrap();
        assert_eq!(body["wallet_id"], wallet.as_str());
        assert_eq!(body["target_node"], "node-b");

        let proof: WalletRegistrationProof = serde_json::from_value(body["proof"].clone()).unwrap();
        assert_eq!(proof.challenge_id, challenge.challenge_id);
        let signature = xavier::crypto::hex_decode(&proof.signature_hex).unwrap();
        let payload = wallet_action_payload(&challenge, "sync", "node-b");
        assert!(NodeIdentity::verify(&key.public_key, &payload, &signature));
        // the same signature does not cover a different target
        let other = wallet_action_payload(&challenge, "sync", "node-c");
        assert!(!NodeIdentity::verify(&key.public_key, &other, &signature));
    }

    #[test]
    fn private_sync_rejects_wallet_not_owned_by_local_key() {
        let key = NodeIdentity::generate();
        let own_wallet = derive_wallet_id(&key.public_key);
        let other = NodeIdentity::generate();
        let other_wallet = derive_wallet_id(&other.public_key);

        assert!(ensure_wallet_owner(&key, &own_wallet).is_ok());
        let err = ensure_wallet_owner(&key, &other_wallet).unwrap_err();
        assert!(err.to_string().contains("does not own wallet"));

        // a challenge issued for another wallet is refused before signing
        let challenge = challenge_for(&other_wallet);
        assert!(private_sync_body(&key, &own_wallet, "node-b", &challenge).is_err());
    }

    #[tokio::test]
    async fn test_mesh_ping_failure_returns_err() {
        let _env = crate::settings::tests::TempEnv::new();
        let tmp = tempdir().expect("tempdir");
        let xavier_dir = tmp.path().join("xavier");
        std::fs::create_dir_all(&xavier_dir).expect("create dir");

        // Set mesh license in config
        std::fs::write(
            xavier_dir.join("xavier.config.json"),
            r#"{"license": {"mesh_accepted": true}}"#,
        )
        .expect("write config");

        let node_id_str = "xv1-pingfail0000000000000000000000";
        let node_id = NodeId::parse(node_id_str).expect("parse node_id");

        let mut registry =
            PeerRegistry::load_from(xavier_dir.join("mesh_peers.json")).expect("load registry");
        let peer = PeerInfo {
            node_id: node_id.clone(),
            alias: None,
            endpoint_url: "http://127.0.0.1:1".to_string(),
            public_key_hex: "00".repeat(32),
            added_at: 0,
            last_seen_at: None,
            sync_enabled: true,
            is_cloud: false,
            iroh_addr: None,
            shared_workspace_ids: Vec::new(),
            shared_workspace_tokens: HashMap::new(),
            capabilities: Vec::new(),
        };
        registry.add_peer(peer).expect("add peer");

        let prev_xdg = std::env::var_os("XDG_CONFIG_HOME");
        std::env::set_var("XDG_CONFIG_HOME", tmp.path());
        std::env::set_var("XAVIER_CONFIG_DIR", &xavier_dir);

        let res = handle_mesh_command(MeshCommand::Ping {
            node_id: node_id_str.to_string(),
        })
        .await;

        match prev_xdg {
            Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        std::env::remove_var("XAVIER_CONFIG_DIR");

        assert!(res.is_err());
        assert!(res.unwrap_err().to_string().contains("❌ Ping failed:"));
    }
}
