# AGENTS.md — `crates/xavier-auth-guard`

## Propósito (Cierre de Issues `#4147` y `#4152`)
- **`#4147` (`token_cache.rs`):** Resuelve `XAVIER_TOKEN` una única vez al arrancar en estado compartido inmutable (`Arc<Zeroizing<String>>`), evitando lecturas repetidas de `std::env::var` por request y aplicando comparación en tiempo constante (sin *timing side-channel*).
- **`#4152` (`public_allowlist.rs`):** Minimiza y endurece los endpoints públicos sin autenticación mediante coincidencia exacta `(Method, Path)` — jamás `starts_with` — bloqueando *path traversal* (`..`, `//`, `%2e`, `%2f`).

## Verificación Obligatoria
```bash
cargo test --offline -p xavier-auth-guard
cargo clippy --offline -p xavier-auth-guard --all-targets -- -D warnings
```
