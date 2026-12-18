# PLAN-XAVIER-V1-OLAS — Hoja de Ruta Oficial hacia Xavier 1.0.0 (Flujo de Entrega por ZIPs)

- **Actualización:** 2026-12-18
- **Flujo operativo:**
  1. **Arquitecto (esta sesión):** Diseña, audita y entrega cada paquete `xavier-v1-faseN-*.zip` + Prompt del Integrador.
  2. **Usuario:** Descarga el ZIP a `%USERPROFILE%\Downloads` y dispara el Integrador Local en `E:\proyectosSWAL`.
  3. **Integrador Local:** Verifica SHA-256, aplica en rama `integrate/fase-N`, corre diagnóstico y tests reales contra el repo local, actualiza `docs/SWAL/` y sube reportes a Drive.
  4. **Arquitecto:** Revisa el resumen + reportes en Drive, autoriza el merge a `main` / corte de tag y genera el ZIP de la siguiente fase.

---

## Mapa de Versiones SemVer hacia Xavier 1.0.0

| Hito | Fase / ZIP | Entregables Core |
| :--- | :--- | :--- |
| **`release/0.2.x`** *(v0.2.32)* | Fase 0 (Cerrada/En cierre) | RAG + AST + MCP estable congelado, cuarentena de 2,513 memorias ilegibles, custodia keystore Android. |
| **`v0.3.0`** | **Fase 1 (`xavier-v1-fase1-ola1-bundle.zip`)** | Diagnóstico real de calidad de indexación/síntesis sobre `v0.2.32` + Contratos Rust (`SynapticPacket`, `DecisionPort`, `TransportDriver`, Recibos Bilaterales, Merkle ciego) + **Núcleo Core `xavier-audit`** (Auditoría de la Información e Investigación con Datos) + Docs canónicos actualizados. |
| **`v0.4.0`** | **Fase 2 (`xavier-v1-fase2-ola2-bundle.zip`)** | Conexión real de `xavier-audit` sobre SQLite/CodeGraph/PageIndex/MCP + `mesh-transport-native` (Iroh 1.0 + buzón ciego) + App instalable PC/Android + **Espacio Cifrado 1-a-N** (Piloto real Cali-Chile con Leonardo / Tripro). |
| **`v0.5.0`** | **Fase 3 (`xavier-v1-fase3-ola3-bundle.zip`)** | **Bóveda Social M-de-N** (Shamir + recuperación real) + **Sistema 1 calibrado local/on-device** (`Laya`/ONNX + `OnDeviceDecisionDriver` conectado a `DecisionPort` y `xavier-audit` con bandas `0.90/0.50`). |
| **`v1.0.0`** | **Fase 4 (`xavier-v1-fase4-v1-release-bundle.zip`)** | **Cortex Empresas** (jerarquía UCAN/BeeKEM, partición aislada con TTL, offboarding offline, DLP bidireccional, auditoría corporativa completa `xavier-audit`) + endurecimiento final y lanzamiento público de **Xavier 1.0.0**. |
| **`v1.1.x / v1.2.x`** | Post-1.0 (Ecosistema Líquido) | Predictor JEPA (`LeJEPA + SIGReg`), Mini-Expertos LoRA sobre datos `trainable: true`, economía silenciosa (`swal-chain` ciego) y PWA WASM. |
