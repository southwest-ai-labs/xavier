---
title: "Xavier Mesh P2P Network & Data Commons"
description: "Distributed P2P memory synchronization with encrypted telemetry, Ed25519 identity, Deep Permissions (ACL), and Data Commons reward funnel"
---

**Status:** `deferred` | **Last Tested:** 2026-07-18

## Overview
Xavier Mesh represents a secure, distributed peer-to-peer (P2P) network and shared Data Commons for decentralized context sharing, memory synchronization, and collaborative AI reasoning. It includes robust node-level authentication, cryptographic pairing, deep access control lists (ACLs), and automated feature maturity tracking.

## Architecture & Design
Nodes utilize Ed25519 keys for identity and establish secure sessions via base64 encoded SWAL (Secure Workspace Access License) tokens. Real-time connections authenticate and validate signatures using `NodeIdentity::verify`. Active sharing consents are logged in `mesh_active_consents.json` with token revocations monitored dynamically via `mesh_token_revocations.json`. Deep federated queries propagate cleanly with hop controls and cycle exclusions to prevent routing loops.

## Implementation Paths
- `src/mesh/iroh_transport.rs` and `src/mesh/fallback_transport.rs` (transport layer and fallback routing)
- `src/mesh/` (P2P networking, SWAL authentication, data consent management, and context bridge registry)
- `src/data_commons/` (reputation engines and consent governance wrappers)
- `tests/mesh_integration.rs` (end-to-end multi-node query verification)

## Sub-features
- **Node Identity & Discovery:** Ed25519 node keys, pairing codes, and signed handshake verification.
- **Deep Permissions & ACL:** Namespace and folder-path access control rules with consent tracking and revocation logs.
- **Transport Roadmap:** Experimental Iroh/QUIC NAT traversal, CRDT conflict-free merge, and Tor/Yggdrasil transport tracks.

## Test References
- `tests/mesh_integration.rs` (`test_e2e_join_roundtrip_live`).
- `test_mesh_handshake_and_sync` and `test_heartbeat_service_with_peer_count`.

## Known Issues & Notes
- This feature is currently `deferred` and gated behind the opt-in `experimental-telecom` Cargo feature.
- P2P synchronization currently sends empty vectors (`Vec::new()`), requiring local re-embedding on the receiving node, `ContextBridge` operates as a static registry without distributed semantic resolution, and `check_permission` is not yet wired into the `/v1/search` pipeline.

### Functional Mesh P2P Example
Share a local workspace database over the P2P Mesh Network:

```bash
# Share workspace via HTTP endpoint
curl -X POST "http://localhost:8006/v1/mesh/workspaces/share" \
  -H "X-Xavier-Token: $XAVIER_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{
    "workspace_id": "workspace-123",
    "namespaces": ["core::auth", "cognitive::beliefs"]
  }'
```

Verify P2P Node Identity:
```bash
xavier mesh status
```
