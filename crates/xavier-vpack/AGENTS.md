# AGENTS.md — `crates/xavier-vpack`

## Propósito y Fronteras (ADR-019 & ADR-033)
- Implementa el adaptador criptográfico hexagonal `EnvelopeCipherPort` definido en `crates/xavier-ports`, más la dispersión de información GF(256) para `RoutingMode::SplitMultipath`.
- **Cero `unsafe` (`#![forbid(unsafe_code)]`)**, cero sockets, cero dependencias de C/OpenSSL, 100% compilable offline.
- **Doble defensa simétrica:** `XChaCha20-Poly1305` (capa interna, $K_1$) → `AES-256-GCM` (capa externa, $K_2$), con llaves independientes derivadas por `HKDF-SHA256` con separación de dominio y `AAD` canónico ligado a `SealedVectorPackHeader`.
- **Doble defensa asimétrica (Crypto-Agility):** Combiner estilo X-Wing (`X25519` + `PqKemProvider`) y firma dual obligatoria (`Ed25519` + `PqSignatureProvider`).

## Invariantes de Seguridad
1. Modificar 1 solo bit en el header, capa externa, capa interna o cualquiera de las 2 firmas DEBE devolver `PortError::CryptoVerificationFailed`.
2. Ninguna llave secreta efímera o derivada persiste sin `Zeroize`.
3. `SplitMultipath` sobre `GF(256)` (polinomio `0x11b`) usa padding en cubetas uniformes (mín. 4 KiB) y genera `wire_envelope_id` aleatorios distintos por cada share.

## Verificación Obligatoria
```bash
cargo test --offline -p xavier-vpack
cargo clippy --offline -p xavier-vpack --all-targets -- -D warnings
```
