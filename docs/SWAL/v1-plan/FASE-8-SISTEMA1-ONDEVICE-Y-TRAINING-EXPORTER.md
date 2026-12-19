# Guía de Integración — Fase 8 (`v1.3.0`): Sistema 1 On-Device Real y Exportador Legal JEPA/LoRA

- **Paquete:** `xavier-v1.3-fase8-system1-jepa-exporter-bundle.zip`
- **Hito SemVer:** `v1.3.0` (Sprint 3 de 3 — Cierre de la Hoja de Ruta de Producción 100%)
- **Alineado con:** `ADR-055`, `RFC-001`, `SPEC-002`, `SPEC-003`, `V1.1-ROADMAP-PRODUCTION-100.md`
- **Base esperada:** `main` en `v1.2.0` (tras merge de `integrate/v1.2-fase7-iroh-ffi`), `release/0.2.x` intacta en `468ca1998`.

---

## 1. Nuevos Crates Entregados en Fase 8 (14 Crates Core v1 Completos)

| Crate | Destino | `wasm32` | Responsabilidad Core |
| :--- | :--- | :--- | :--- |
| `xavier-decision-ondevice` | `apps/xavier/crates/xavier-decision-ondevice` | Sí (`EXIT=0`) | Adaptadores reales de **Sistema 1 On-Device**: `OnnxLocalDecisionAdapter` (con escalado de temperatura calibrado para `Laya`, `H2O-Lightning-4B`, `Liquid-d1`, `GLiDE` sobre `xavier-embed-ort`), `MobileOnDeviceBridge` (`AndroidMlKitNano4` vía AICore NPU / `MediaPipeLiteRt` `.litertlm` con cero bloat de APK) y `System1DriverRegistry` (rechaza backends `AutoregressiveGguf`, monitorea `Brier Score`/`ECE` en vivo y activa fallback automático a `DeterministicLocalDecisionDriver` si un driver se descalibra). |
| `xavier-training-exporter` | `apps/xavier/crates/xavier-training-exporter` | Sí (`EXIT=0`) | **Exportador Legal Anti-Destilación** para **JEPA (`LeJEPA + SIGReg`)**, **Mini-Expertos LoRA (Apache 2.0 / MIT)** y **Recalibración RLCD**: aplica físicamente `validate_for_training` (`FrontierExternal` siempre bloqueado), ejecuta la **Aduana DLP Bidireccional** (secretos, Ley 1581, entropía de Shannon) y aislamiento de Anillo 3, genera JSONL determinista y emite un `TrainingDatasetManifest` auditable con contadores exactos de rechazos. |

---

## 2. Mapa Completo de los 14 Crates Core de Xavier (`v1.3.0`)

1. `crates/xavier-v1-contracts` — Contratos sans-IO (`SynapticPacket`, `DecisionPort`, `TrustRing`, `BilateralReceipt`).
2. `crates/xavier-audit` — Motor Core de Auditoría de la Información e Investigación con Datos.
3. `crates/xavier-audit-bridge` — Puente SQLite read-only + 4 tools MCP.
4. `crates/xavier-spaces` — Espacios Cifrados 1-a-N (Piloto Tripro), Braid CRDT y `CognitiveBoundaryGuard`.
5. `crates/xavier-net-router` — `MultiTransportRouter` multiprotocolo + `BlindMailboxQueue` anti-DoS.
6. `crates/xavier-social-vault` — Bóveda Social M-de-N real sobre Shamir GF(256), SAS y revocación.
7. `crates/xavier-decision-engine` — Calibración `Brier Score`/`ECE`, bandas `0.90/0.50` y triaje de auditoría.
8. `crates/xavier-cortex` — Organizaciones Cortex, UCAN jerárquico, TTL, offboarding BeeKEM y DLP Ley 1581.
9. `crates/xavier-v1-runtime` — Kernel unificado `XavierV1Kernel` + suite E2E.
10. `crates/xavier-audit-semantic` — Extractor semántico en RAM + planificador de remediación dry-run.
11. `crates/xavier-transport-iroh` — Driver `IrohTransportDriver` (Iroh 1.0) + códec `RelayMailboxFrame`.
12. `crates/xavier-ffi` — Fachada FFI plana para Flutter (PC/Android/iOS) y Tauri sin bloat Tree-sitter.
13. `crates/xavier-decision-ondevice` — Adaptadores Sistema 1 ONNX/AICore/LiteRT + registro con fallback calibrado.
14. `crates/xavier-training-exporter` — Exportador legal anti-destilación (`trainable: true`) para JEPA, LoRA y RLCD.

---

## 3. Feature Flags Opt-In en `apps/xavier/Cargo.toml`

Manteniendo `default` 100% libre de regresiones:
- `v1-decision = ["dep:xavier-v1-contracts", "dep:xavier-decision-engine", "dep:xavier-decision-ondevice"]`
- `v1-cognitive = ["dep:xavier-training-exporter"]`
- `v1-all = ["v1-decision", "v1-audit", "v1-spaces", "v1-mesh", "v1-vault", "v1-cortex", "v1-runtime", "v1-ffi", "v1-cognitive"]`
