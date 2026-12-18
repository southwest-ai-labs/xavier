# ADR-055 — Xavier 1.0.0: Kernel Cognitivo Líquido, Auditoría de la Información, 4 Anillos y Economía Silenciosa

- **Estado:** Vigente para ejecución — Actualizado 2026-12-18
- **Autoridad:** Belal (BELA) — Dirección de Arquitectura SWAL
- **Línea base estable congelada:** `release/0.2.x` en `v0.2.32` (RAG + CodeGraph AST + MCP)
- **Ruta SemVer oficial:** `v0.2.32` (estable) -> `v0.3.0` (Fase 1) -> `v0.4.0` (Fase 2) -> `v0.5.0` (Fase 3) -> `v1.0.0` (Lanzamiento público) -> `v1.1.x` (JEPA + Mini-Expertos + PWA WASM)

---

## 1. Tesis Arquitectónica (Software Líquido + Memoria Comunicativa + Auditoría Nativa)

Xavier 1.0.0 se diseña como un **Sistema Operativo Cognitivo distribuido, local-first y auditable**:
1. **Arquitectura líquida sobre contratos estables (`xavier-ports`):** Los modelos, enrutadores y transportes cambian en semanas; los contratos de puerto y memoria permanecen estables.
2. **La memoria es comunicativa por diseño:** Embeber la intercomunicación multiprotocolo permite sincronizar entre dispositivos propios, redes familiares, empresas y nodos externos bajo 4 Anillos estrictos.
3. **Auditoría de la Información como módulo CORE (`xavier-audit`):** Xavier no solo guarda y busca fragmentos; sintetiza orgánicamente todo lo ingestado, mapea sus conexiones y otros Xaviers, detecta contradicciones y soporta auditoría interna empresarial e investigación con datos.
4. **Cortafuegos legal físico:** Cero destilación de modelos frontier (`source = FrontierExternal` fuerza `trainable = false`).
5. **Economía interna silenciosa:** Sin narrativa cripto en el escaparate comercial; reciprocidad y trazabilidad selectiva mediante Recibos Bilaterales off-chain + `batch_hash` ciego en `swal-chain`.

---

## 2. Contrato Sináptico Universal (`SynapticPacket`)

Encapsula representación vectorial, simbólica y payload cifrado junto con procedencia legal y atestación bilateral:
- `header`: `packet_id`, `timestamp_ms`, `origin_node`, `ring`, `space_id`, `memory_tier` (`Working | Short | Long`), `ttl_ms`.
- `provenance`: `source` (`UserNative | SystemVerified | PeerSigned | FrontierExternal`), `trainable: bool` (forzado a `false` si `FrontierExternal`), `verified_by`.
- `representations`: `latent_vec`, `symbolic_refs`, `payload_e2ee`.
- `scheduler`: `surprise_energy`, `decision_route`, `decision_confidence`, `energy_budget`.
- `attestation`: firma dual `Ed25519 + ML-DSA-65`, `bilateral_receipt_hash`, `blind_commitment`.

---

## 3. Cognitive Scheduler en 5 Niveles (Sistema 1 Calibrado + Sistema 2)

| Nivel | Motor Cognitivo | Latencia Objetivo | Función en Xavier 1.0.0 |
| :--- | :--- | :--- | :--- |
| **Nivel 0** | Reflejos Simbólicos (SQLite FTS5, CodeGraph AST, reglas DLP/UCAN, núcleo determinista de `xavier-audit`) | < 5 ms | Consultas exactas, permisos, inventarios de auditoría, detección estructural de conflictos. |
| **Nivel 1** | **Modelos de Decisión Calibrados (`DecisionPort` — Sistema 1)** | 5 a 50 ms | Primitivas tipadas en un solo pase (`Noul`, `Choice`, `Score`) con soporte batch y calibración RLCD/Brier Score. |
| **Nivel 2** | Predictor Latente (JEPA — `LeJEPA + SIGReg`, `v1.1.x`) | 15 a 50 ms | Modelo de mundo en espacio vectorial y medición de `surprise_energy`. |
| **Nivel 3** | Mini-Expertos Propios (open-weights Apache 2.0/MIT + LoRA, `v1.1.x`) | 80 a 400 ms | Síntesis y tareas locales entrenadas exclusivamente sobre trazas `trainable: true`. |
| **Nivel 4** | Modelos Frontier (puerto externo aislado) | 1 a 5 s | Razonamiento inédito y redacción compleja; **siempre `trainable = false`**. |

### 3.1 Bandas de Calibración del `DecisionPort`
- **`p >= 0.90` (`AutoExecute`):** Ejecución automática (enrutamiento, clasificación orgánica de memoria, confirmación de contradicción, bloqueo DLP).
- **`0.50 < p < 0.90` (`EscalateSystem2`):** Escalado a Sistema 2 o revisión de auditor humano.
- **`p <= 0.50` (`SafeDefault`):** Descarte o ruta segura por defecto.

### 3.2 Regla de Despliegue Local para Sistema 1
No cargar modelos de decisión con cabezas de lectura o atención bidireccional en motores autorregresivos GGUF/Ollama estándar. Usar:
- PC/CPU/GPU: ONNX Runtime (`xavier-embed-ort`) / Transformers locales (Laya, H2O-Lightning-4B Apache 2.0, Liquid d1, GLiDE).
- Móvil y Escritorio: `OnDeviceDecisionDriver` (MediaPipe `.litertlm` / Android ML Kit Decisions API con Gemini Nano 4 sobre AICore/NPU sin engordar la APK).
- Nube opcional (auditoría documental masiva): adaptador API batch (ej. Gemini Decision 2).

---

## 4. Los 4 Anillos de Confianza y Economía Silenciosa

- **Anillo 1 (Personal):** Dispositivos propios (LAN/Iroh).
- **Anillo 2 (Confianza):** Familia y amigos (Shamir M-de-N + Espacios privados).
- **Anillo 3 (Organización / Cortex):** Empresas con jerarquía UCAN/BeeKEM, aislamiento de partición, DLP bidireccional y auditoría interna `xavier-audit`. Aporte a SWAL únicamente vía capacidad ciega de infraestructura o cuota, nunca datos corporativos.
- **Anillo 4 (Red SWAL):** Relay cifrado opaco, pruebas Merkle ciegas y paquetes explícitos `public_commons`.
