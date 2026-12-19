# Guía de Integración — Fase 7 (`v1.2.0`): Transporte Iroh 1.0, Buzón Ciego y Puente FFI PC/Android (Piloto Tripro)

- **Paquete:** `xavier-v1.2-fase7-iroh-ffi-bundle.zip`
- **Hito SemVer:** `v1.2.0` (Sprint 2 de 3 hacia Producción 100%)
- **Alineado con:** `ADR-055`, `RFC-001`, `SPEC-002`, `SPEC-003`, `V1.1-ROADMAP-PRODUCTION-100.md`
- **Base esperada:** `main` en `v1.1.0` (tras merge de `integrate/v1.1-fase6-semantic-audit`), `release/0.2.x` intacta en `468ca1998`.

---

## 1. Nuevos Crates Entregados en Fase 7 (12 Crates Core v1)

| Crate | Destino | `wasm32` | Responsabilidad Core |
| :--- | :--- | :--- | :--- |
| `xavier-transport-iroh` | `apps/xavier/crates/xavier-transport-iroh` | Sí (`EXIT=0`) | Implementación de `IrohTransportDriver` sobre `xavier-net-router::TransportDriver` (`ProtocolId::IrohQuic`), direccionamiento por `NodeId` de llave pública, configuración de relay stateless + códec de buzón ciego (`RelayMailboxFrame`) para `swal-relay` y fallback automático offline Cali–Chile. |
| `xavier-ffi` | `apps/xavier/crates/xavier-ffi` | Sí (`EXIT=0`) | Fachada FFI plana (`XavierFfiBridge`) sobre `XavierV1Kernel`, `EncryptedSpace` (Piloto Tripro), `RecoverySession` (Shamir M-de-N) y `xavier-audit-semantic`. Cero dependencia de Tree-sitter (`code-parsers` queda aislado a PC) para mantener la APK Android liviana y lista para `flutter_rust_bridge` v2. |

---

## 2. Feature Flags Opt-In en `apps/xavier/Cargo.toml`

Manteniendo `default` 100% libre de regresiones:
- `v1-mesh = ["dep:xavier-net-router", "dep:xavier-transport-iroh"]`
- `v1-ffi = ["dep:xavier-ffi"]`
- `v1-all = ["v1-decision", "v1-audit", "v1-spaces", "v1-mesh", "v1-vault", "v1-cortex", "v1-runtime", "v1-ffi"]`

---

## 3. Resolución del Bloqueo `GH013` en `origin/main`

GitHub rechazó el push directo a `main` (`GH013`) porque exige Pull Request + 2 status checks en verde:
1. Subir rama temporal `release/v1.0.0` apuntando a `47700a11b` (`git push origin 47700a11b:refs/heads/release/v1.0.0`).
2. Abrir PR `release/v1.0.0 -> main` en GitHub (`gh pr create`) para que corran los 2 status checks obligatorios.
3. Una vez en verde, mergear el PR en GitHub y sincronizar `main` local.
