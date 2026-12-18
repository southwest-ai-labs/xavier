# Guía de Integración — Fase 4 (`v1.0.0`): Cortex Empresas, DLP Bidireccional y Kernel Unificado `Xavier 1.0.0`

- **Paquete:** `xavier-v1-fase4-v1-release-bundle.zip`
- **Hito SemVer:** `v1.0.0` (Lanzamiento Oficial de Xavier 1.0.0 — Sistema Operativo Cognitivo, Distribuido y Auditable)
- **Alineado con:** `ADR-055`, `RFC-001`, `SPEC-002`, `SPEC-003`, `PLAN-XAVIER-V1-OLAS`
- **Base esperada:** `main` en `v0.5.0` (tras merge de `integrate/fase-3-ola-3`), `release/0.2.x` intacta en `468ca1998`.

---

## 1. Nuevos Crates Entregados en Fase 4 (Cierre del Ecosistema de 9 Crates v1)

| Crate | Destino | `wasm32` | Responsabilidad Core |
| :--- | :--- | :--- | :--- |
| `xavier-cortex` | `apps/xavier/crates/xavier-cortex` | Sí (`EXIT=0`) | **Empresas Cortex (Anillo 3):** jerarquía `Organización -> Área -> Proyecto/Espacio -> Empleado`, delegación criptográfica UCAN acotada (sin escalada de privilegios ni cruce de área), partición de trabajo cifrada con TTL (`WorkPartitionLease`), offboarding instantáneo y offline con rotación de época BeeKEM + orden de purga (`WorkPartitionPurgeOrder`), y **Aduana DLP Bidireccional** (patrones de secretos + PII Ley 1581 de 2012 + entropía de Shannon) con bloqueo fail-closed y emisión de eventos a `xavier-audit`. |
| `xavier-v1-runtime` | `apps/xavier/crates/xavier-v1-runtime` | Sí (`EXIT=0`) | **Kernel Unificado `XavierV1Kernel`:** ensambla los 8 crates anteriores en una sola fachada ejecutable lista para FFI móvil (Flutter), PC (Tauri/CLI) y WASM. Ejecuta el Cognitive Scheduler en 5 niveles, enruta paquetes por Anillo, integra `xavier-audit` + `xavier-audit-bridge` + triaje Sistema 1 y valida todos los flujos E2E de `Xavier 1.0.0`. |

---

## 2. Mapa Completo de los 9 Crates Core de Xavier `1.0.0`

1. `crates/xavier-v1-contracts` — `SynapticPacket` (cortafuegos `FrontierExternal => trainable = false`), `DecisionPort`, `TrustRing`, `ProtocolId`, `BilateralReceipt`, `ShamirThresholdPolicy`.
2. `crates/xavier-audit` — Motor Core de Auditoría de la Información e Investigación con Datos (`SPEC-003`).
3. `crates/xavier-audit-bridge` — Puente SQLite read-only (`sqlite` feature) + detección estructural + 4 tools MCP.
4. `crates/xavier-spaces` — Espacios Cifrados 1-a-N (Piloto Tripro), Braid CRDT, E2EE calls, `CognitiveBoundaryGuard`.
5. `crates/xavier-net-router` — `MultiTransportRouter` por Anillo + `BlindMailboxQueue` store-and-forward anti-DoS.
6. `crates/xavier-social-vault` — Bóveda Social M-de-N real sobre Shamir GF(256), verificación SAS y revocación de equipo robado.
7. `crates/xavier-decision-engine` — Sistema 1 calibrado (`Brier Score` / `ECE`), bandas `0.90/0.50`, regla anti-GGUF y `OnDeviceDecisionDriver`.
8. `crates/xavier-cortex` — Organizaciones Cortex, UCAN jerárquico, TTL `KeyLendingEngine`, offboarding offline BeeKEM y DLP bidireccional Ley 1581.
9. `crates/xavier-v1-runtime` — Fachada unificada `XavierV1Kernel` y suite E2E integral de `v1.0.0`.

---

## 3. Feature Flags Finales en `apps/xavier/Cargo.toml` (Preservando `default` 100% Compatible con `v0.2.32`)

- `v1-decision = ["dep:xavier-v1-contracts", "dep:xavier-decision-engine"]`
- `v1-audit = ["dep:xavier-audit", "dep:xavier-audit-bridge"]`
- `v1-spaces = ["dep:xavier-spaces"]`
- `v1-mesh = ["dep:xavier-net-router"]`
- `v1-vault = ["dep:xavier-social-vault"]`
- `v1-cortex = ["dep:xavier-cortex"]`
- `v1-runtime = ["dep:xavier-v1-runtime"]`
- `v1-all = ["v1-decision", "v1-audit", "v1-spaces", "v1-mesh", "v1-vault", "v1-cortex", "v1-runtime"]`

---

## 4. Criterios de Liberación para Cortar `v1.0.0`

1. Los 9 crates v1 compilan y pasan el 100% de sus pruebas unitarias y E2E sin fallos (`EXIT=0`).
2. `cargo test -p xavier-audit-bridge --features sqlite` pasa en verde (`EXIT=0`).
3. Los 9 crates compilan limpiamente a `--target wasm32-unknown-unknown` (`EXIT=0`).
4. `cargo clippy` sobre los 9 crates con `--all-targets -- -D warnings` pasa con 0 advertencias (`EXIT=0`).
5. `cargo check --features v1-all` pasa en verde (`EXIT=0`) y `git diff main..HEAD -- src/` permanece intacto (0 regresiones sobre el binario estable `v0.2.32`).
6. `verify_v1_release_readiness.py` devuelve `"ok": true` con 0 crates faltantes, 0 features faltantes y 0 referencias obsoletas al número de ADR colisionado (renumerado a `ADR-055`).
