# AGENTS.md — `crates/xavier-ports`

## Propósito y Fronteras (ADR-019 & ADR-033)
- Este crate define **únicamente contratos**: tipos de dominio puros, traits de puertos outbound/inbound, políticas de seguridad (`FailClosedNoDowngrade`), políticas anti-correlación de transporte (`StealthOnly` / `SplitMultipath`) y el motor genérico `FallbackChain<A>`.
- **Prohibiciones estrictas:**
  1. CERO dependencias de I/O, sockets, `tokio`, `reqwest`, `rusqlite` o toolchains C.
  2. CERO `#[serde(deny_unknown_fields)]` en tipos de contrato (regla ADR-019: tolerancia a campos desconocidos de versiones minor superiores).
  3. Ningún adaptador concreto vive aquí; los adaptadores (`xavier-crypto`, `xavier-adapter-remote`, `xavier-adapter-chain`) dependen de `xavier-ports`, nunca al revés.
  4. Cualquier cambio a un trait público requiere actualización de pruebas de contrato y revisión del owner.

## Invariantes Críticas
1. **Crypto No-Downgrade:** `EnvelopeCipherPort` nunca degrada a suites de menor fortaleza criptográfica.
2. **Separación de Claves:** `Ed25519AccountId` (firma/identidad en `swal-chain`) y `KemPublicKey` (`X25519 + ML-KEM`) son tipos nominales distintos; imposible mezclarlos en tiempo de compilación.
3. **Anti-Correlación Multi-Transporte:** En `RoutingMode::StealthOnly` se rechazan adaptadores clearnet (`HttpsRelay`, `P2pEdgeMesh` directo sin relay anónimo). En `RoutingMode::SplitMultipath` jamás se reutiliza el mismo `wire_envelope_id` entre rutas.

## Verificación Obligatoria
```bash
cargo test --offline -p xavier-ports
cargo clippy --offline -p xavier-ports --all-targets -- -D warnings
```
