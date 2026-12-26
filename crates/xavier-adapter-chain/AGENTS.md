# AGENTS.md — `crates/xavier-adapter-chain`

## Propósito (Cierre Bug P0 de `STABILITY_VALIDATION_2026-12-06.md` + Descubrimiento por Karma)
1. **Fix P0 `Ed25519AccountId`:** `GET /v1/marketplace/access/{dataset_id}/{buyer}` recibe estrictamente `Ed25519AccountId` (nunca `buyer_x25519_pubkey_hex`). La clave `HybridKemPublicKey` (`X25519 + ML-KEM`) se usa exclusivamente para envolver la DEK después de verificar el recibo on-chain.
2. **Fail-Closed Strict:** Ante error HTTP 5xx, timeout o 404 en `swal-node`, `SwalChainMarketGate` **NUNCA** libera claves; intenta la réplica standby vía `FallbackChain` (`FailClosedNoDowngrade`) y, si todos los nodos fallan, rechaza el acceso.
3. **Descubrimiento de "Nodos Válidos" por Karma:** `KarmaSourceDirectory` filtra fuentes confiables por `karma_bps >= min_karma_bps`, excluye cuentas `slashed`, y prioriza nodos `zero_fee_eligible`.

## Verificación Obligatoria
```bash
cargo test --offline -p xavier-adapter-chain
cargo clippy --offline -p xavier-adapter-chain --all-targets -- -D warnings
```
