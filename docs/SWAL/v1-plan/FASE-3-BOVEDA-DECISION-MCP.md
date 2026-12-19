# Guía de Integración — Fase 3 (`v0.5.0`): Bóveda Social M-de-N y Sistema 1 Calibrado

- **Paquete:** `xavier-v1-fase3-ola3-bundle.zip`
- **Hito SemVer:** `v0.5.0` (penúltimo paso hacia `Xavier 1.0.0`)
- **Alineado con:** `ADR-055`, `RFC-001`, `SPEC-002`, `SPEC-003`, `PLAN-XAVIER-V1-OLAS`
- **Base esperada:** `main` en `v0.4.0` (tras merge de `integrate/fase-2-ola-2`), `release/0.2.x` intacta en `468ca1998`.

---

## 1. Nuevos Crates Entregados en Fase 3

| Crate | Destino | `wasm32` | Responsabilidad Core |
| :--- | :--- | :--- | :--- |
| `xavier-social-vault` | `apps/xavier/crates/xavier-social-vault` | Sí (`EXIT=0`) | Implementación matemática real de **Shamir Secret Sharing sobre GF(256)** (polinomio `0x11B`), custodia sin confianza M-de-N (ej. 3-de-5), rotación de época/guardianes, máquina de estados de recuperación `RecoverySession` con verificación SAS humana y emisión de `DeviceRevocationOrder` para el equipo perdido/robado. |
| `xavier-decision-engine` | `apps/xavier/crates/xavier-decision-engine` | Sí (`EXIT=0`) | Motor **Sistema 1 Calibrado** conectado a `DecisionPort` (`Noul`/`Choice`/`Score`) y `xavier-audit`: evaluación de **Brier Score** y **ECE** (Expected Calibration Error), cascada de bandas (`p >= 0.90` auto-ejecución, `0.50 < p < 0.90` escalado Sistema 2/humano, `p <= 0.50` ruta segura), guardia anti-GGUF autorregresivo para modelos Tipo 1, contrato `OnDeviceDecisionDriver` (listo para Android ML Kit Gemini Nano 4 / MediaPipe `.litertlm`) y driver determinista local. |

---

## 2. Feature Flags Opt-In en `apps/xavier/Cargo.toml`

Manteniendo `default` 100% compatible con `v0.2.32` (cero cambios en `apps/xavier/src/` durante staging de crates):

- `v1-vault = ["dep:xavier-social-vault"]`
- `v1-decision = ["dep:xavier-v1-contracts", "dep:xavier-decision-engine"]`
- `v1-audit = ["dep:xavier-audit", "dep:xavier-audit-bridge"]`
- `v1-spaces = ["dep:xavier-spaces"]`
- `v1-mesh = ["dep:xavier-net-router"]`
- `v1-all = ["v1-decision", "v1-audit", "v1-spaces", "v1-mesh", "v1-vault"]`

---

## 3. Reglas de Seguridad Verificadas en Fase 3

1. **Shamir GF(256) sin fugas:** `M - 1` guardianes coludidos no pueden reconstruir la `MasterVaultKey` de 32 bytes; exactamente `M` guardianes aprobados en la misma época reconstruyen la llave bit a bit en RAM y emiten revocación inmediata del dispositivo perdido.
2. **Rechazo de épocas obsoletas:** Al rotar guardianes (`epoch + 1`), cualquier fragmento de una época anterior queda rechazado por el protocolo.
3. **Disciplina de calibración Sistema 1:** `CalibrationEvaluator` mide Brier Score y ECE sobre decisiones verificadas y degrada automáticamente un driver mal calibrado para impedir decisiones automáticas con exceso de confianza.
4. **Regla anti-GGUF (ADR-055 §3.2):** El registro de drivers de Sistema 1 rechaza explícitamente runtimes autorregresivos GGUF estándar (`DriverBackendKind::AutoregressiveGguf`) para modelos discriminativos Tipo 1, admitiendo únicamente `OnnxLocal`, `MediaPipeLiteRt`, `AndroidMlKitNano4`, `ApiBatchDecision` y `DeterministicLocal`.
