# AGENTS.md — `crates/xavier-adapter-remote`

## Propósito (ADR-019 & ADR-033)
- Implementa `RemoteStorePort` para los backends BYO gratuitos (Cloudflare R2/Worker, cPanel HTTP dead-drop, Neon Postgres bridge) más `LocalOfflineQueueStore` como modo degradado sin pérdida de paquetes.
- Usa un trait inyectable `HttpClientPort` para que toda la lógica de enrutamiento, cabeceras, cuotas y failover sobre `FallbackChain` se pruebe 100% offline en milisegundos, y el binario raíz (`apps/xavier`) inyecte `reqwest` en producción.

## Verificación Obligatoria
```bash
cargo test --offline -p xavier-adapter-remote
cargo clippy --offline -p xavier-adapter-remote --all-targets -- -D warnings
```
