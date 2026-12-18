# RFC-001 — Arquitectura de 2 Workspaces Rust (`edge-mesh` + `xavier`) para Xavier 1.0.0

- **Estado:** Aprobado para Fase 1 (`v0.3.0`) — 2026-12-18
- **Estrategia Git:** Rama de soporte `release/0.2.x` congelada en `v0.2.32`; evolución aditiva hacia `v1.0.0` en `main` mediante Cargo feature flags (`v1-mesh`, `v1-decision`, `v1-audit`, `v1-cortex`, `v1-cognitive`).

---

## 1. Frontera entre Workspaces

### Workspace 1: `cores/edge-mesh` (Red, Identidad y Sincronización — Cero IA)
- `crates/mesh-crypto`: Fuente única (`Ed25519`, `ML-DSA-65`, `X25519`, `ML-KEM-768`, `XChaCha20-Poly1305`, `AES-256-GCM`, `BLAKE3`, Shamir M-de-N). Compatible nativo + `wasm32`.
- `crates/mesh-protocol`: Estrictamente **sans-IO** (cero Tokio, reloj y entropía inyectados). Framing `postcard`, OpLog HLC, Recibos Bilaterales, Merkle `batch_hash` ciego, `yrs` CRDT, delegación UCAN/BeeKEM y 4 Anillos.
- `crates/mesh-transport-native`: Drivers `LanMdns`, `IrohQuic` (Iroh 1.0), `WebRtcData`, `HttpsRelay`, `TorOnion`.
- `crates/mesh-relay`: Evolución de `swal-relay` con buzón cifrado store-and-forward para peers offline.
- `crates/mesh-ffi` y `crates/mesh-wasm`: Salidas unificadas hacia móvil y futura PWA.

### Workspace 2: `apps/xavier` (Sistema Operativo Cognitivo Instalable)
- `crates/xavier-ports`: Contratos hexagonales (`TransportDriver`, `SyncPort`, `DecisionPort`, `OnDeviceDecisionDriver`, `AuditPort`, `StoragePort`, `VaultPort`).
- `crates/xavier-crypto`: Fachada fina reexportando `mesh-crypto`.
- `crates/xavier-vpack`: `SynapticPacket` + cortafuegos físico `FrontierExternal => trainable = false`.
- `crates/xavier-audit`: **NUEVO MÓDULO CORE** — Motor de Auditoría de la Información e Investigación con Datos (ver `SPEC-003`).
- `crates/xavier-core-logic`: Cognitive Scheduler en 5 niveles, memoria `working/short/long` y DLP Aho-Corasick + entropía.
- `crates/xavier-retrieval` + `crates/xavier-pageindex`: SQLite + FTS5 + `sqlite-vec` + CodeGraph + PageIndex (preservando 100% compatibilidad con `v0.2.32`).
- `crates/xavier-embed-ort`: ONNX Runtime para embeddings + modelos de decisión Nivel 1 + futuro JEPA.
- `crates/xavier-runtime` + `crates/xavier-ffi`: Ensamblaje nativo instalable para PC y Android/iOS (aislando `code-parsers` de Tree-sitter solo a escritorio).
