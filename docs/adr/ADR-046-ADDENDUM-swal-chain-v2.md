# ADR-046-ADDENDUM — Desbloqueo de `xavier-market` v2 sobre `swal-chain v0.5.0` (ADR-009)

| Campo | Valor |
|-------|--------|
| **ID** | ADR-046-ADDENDUM |
| **Estado** | Propuesto (en validación offline. Sin despliegue ni cobros habilitados.) |
| **Fecha** | 2026-12-14 |
| **Autores** | Xavier architecture contributors |
| **Relacionados** | `ADR-046-marketplace-currency-settlement-licensing.md` y `ADR-009` |
| **Alcance** | Contrato del adaptador para el P0. Falta validar contra devnet y conectar el adaptador al arranque. El servidor conserva su verificador actual y la vinculación de la clave de cifrado al comprador. |

## 1. Corrección del Contrato P0 (`Ed25519` vs `X25519`)
En `market-v2`, se prohíbe pasar `buyer_x25519_pubkey_hex` como parámetro `{buyer}` hacia `swal-node`.
Todo `MarketGrantRequest` separa explícitamente:
1. **`buyer_ed25519` (`Ed25519AccountId`, 64 hex):** Identidad on-chain consultada en `GET /v1/marketplace/access/{dataset_id}/{buyer}`.
2. **`recipient_kem_key` (`HybridKemPublicKey`: `X25519 + ML-KEM`):** Clave usada únicamente off-chain para encapsular la DEK del `SealedVectorPack v2` una vez aprobado el recibo.
3. **Vinculación inmutable:** `on_chain_dataset_id` y `pinned_content_hash` se verifican contra el recibo de `swal-node` antes de liberar acceso.

## 2. Política Fail-Closed y Réplica Standby
`SwalChainMarketGate` opera sobre `FallbackChain` con política `FailClosedNoDowngrade`:
- Primario: `https://chain.swal.network`
- Secundario: réplica standby (`swal-node` en VPS/Tablet)
- Si todos los nodos fallan o responden `404`/`5xx`: **denegar acceso (403/503)**; nunca liberar DEK en modo *fail-open*.

## 3. Regulación y Activación Gradual
- `market.currency = internal_credits` sigue siendo el default seguro en producción hasta contar con opinión legal escrita.
- La activación on-chain queda pendiente de validar el contrato real y la revisión legal.

## 4. Integración pendiente
Las features opcionales byo-remote y chain-bridge permiten registrar instancias en HealthMonitor. Mientras no se registren, no aparecen en /health. No se crean clientes de red por defecto.
En el Worker, BYO_ALLOWED_ORIGINS limita los orígenes de rutas sin cookies. Sin valor se usa DEFAULT_ALLOWED_ORIGINS. Las rutas /auth/ mantienen su lista de confianza independiente.

Las rutas de datos con cookie de sesion tambien requieren un origen de confianza cuando se recibe Origin. Los nuevos registros usan SHA-256 del correo normalizado. Antes de desplegar se deben auditar colisiones en cuentas y sesiones antiguas. No se migran implicitamente.
cPanel y Neon son para una sola entidad de confianza por instancia. Un namespace no sustituye la autorizacion por usuario. No compartir credenciales entre usuarios independientes.
