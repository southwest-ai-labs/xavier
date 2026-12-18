# SPEC-003 — Módulo Core: Auditoría de la Información e Investigación con Datos (`xavier-audit`)

- **Estado:** Especificación Core v1.0 (2026-12-18)
- **Autoridad:** Belal (BELA) — SWAL Labs
- **Alineado con:** ADR-013, RFC-001, SPEC-002, PLAN-XAVIER-V1-OLAS
- **Ubicación objetivo:** `apps/xavier/crates/xavier-audit` (activado por feature `v1-audit` en `v0.3.0`, core obligatorio en `v1.0.0`)

---

## 1. Diagnóstico del Estado Actual (`v0.2.32`) vs. Brecha Real

Xavier `v0.2.32` cuenta con una base sólida de **indexación y recuperación híbrida**, pero **aún no cuenta con síntesis autónoma ni motor de auditoría**:

| Capacidad | Estado en `v0.2.32` | Brecha para Auditoría Empresarial e Investigación |
| :--- | :--- | :--- |
| **Indexación de código** | Fuerte: Tree-sitter (7 lenguajes) + `code_graph.db` (1,912 archivos, 106,360 símbolos, 18,684 imports). | Falta cruce automático entre el estado del código real y los planes/tareas declarados en memorias. |
| **Indexación documental** | Fuerte: `xavier-pageindex` (árboles ToC jerárquicos para Markdown, PDF y contratos) + SQLite FTS5 + `sqlite-vec`. | No existe un inventario global auditable de cobertura, frescura, fuentes huérfanas ni registros corruptos/ilegibles (ej. las 2,513 memorias en cuarentena). |
| **Recuperación (RAG)** | Fuerte: RRF de 3 vías (BM25 + vector + expansión AST), dedupe top-k, snippets UTF-8 safe y reducción >90% de payload. | Recupera fragmentos relevantes ante una consulta, pero delega la síntesis al LLM externo que llama al MCP. |
| **Síntesis orgánica** | **Ausente como módulo nativo.** | No separa automáticamente el corpus ingestado en artefactos tipados (Tareas, Planes, Decisiones, Factos, Políticas, Hipótesis, Evidencias) entendiendo el contexto y la temporalidad. |
| **Detección de contradicciones** | **Ausente.** | Deduplica repeticiones cercanas, pero no detecta afirmaciones opuestas, cifras divergentes, tareas obsoletas ni choques entre documentos y estado vivo. |
| **Mapa de conexiones y topología** | **Parcial (disperso en rutas/config).** | No genera una fotografía auditable única de: fuentes conectadas, clientes MCP, repositorios indexados y nodos Xavier externos (con su Anillo y permisos). |
| **Investigación con datos** | **Ausente.** | Carece de cadena formal Afirmación -> Evidencia verificable (hash, ruta, página/línea), matriz de corroboración multi-fuente y separación estricta entre Hipótesis y Facto verificado. |

---

## 2. Propósito del Módulo `xavier-audit`

Convertir a Xavier en un **motor de Auditoría de la Información e Investigación con Datos** reutilizable en dos modos de producción:

1. **Modo Auditoría Interna Empresarial (Cortex / Organizaciones):**
   - Inventario vivo de todo lo ingestado por organización, área, proyecto y fuente.
   - Mapa completo de conexiones (integraciones, MCPs activos, nodos del mismo dueño, nodos de empleados, nodos externos y su Anillo de Confianza).
   - Separación orgánica de **Planes, Tareas, Decisiones, Políticas, Contratos/Evidencias y Riesgos**.
   - Detección sistemática de contradicciones, información desactualizada (staleness), brechas de cumplimiento (ej. Ley 1581 / DLP) y registros ilegibles o en cuarentena.
2. **Modo Investigación con Datos (Data Research / Veeduría / Análisis Técnico-Científico):**
   - Construcción de expedientes con trazabilidad estricta **Claim -> Evidence** (ID de memoria, archivo fuente, rango de líneas/páginas y hash criptográfico).
   - Matriz de corroboración (cuántas fuentes independientes respaldan o refutan una afirmación).
   - Separación dura entre **Facto verificado**, **Hipótesis abierta**, **Afirmación sin soporte** y **Contradicción activa**.
   - Reconstrucción cronológica (línea de tiempo de cambios de versión, decisiones y cifras).

---

## 3. Arquitectura del Pipeline de `xavier-audit`

El módulo sigue el principio **Zero-LLM obligatorio para el esqueleto factual**: los conteos, inventarios, hashes, linajes, grafos de conexiones y detección estructural de contradicciones se calculan de forma **100% determinista en Rust**, usando **Sistema 1 (`DecisionPort` calibrado con bandas 0.90 / 0.50)** para clasificación semántica de alta velocidad, y dejando el **Sistema 2 (mini-experto o LLM opcional)** estrictamente como redactor ejecutivo sobre evidencia ya verificada.

### Etapas del Motor

1. **Etapa 1 — Inventario de Ingesta y Salud (`IngestionInventory`):**
   - Recorre bases activas (`apps/xavier/data`), índices `code_graph.db`, árboles `xavier-pageindex` y tablas de cuarentena.
   - Reporta: total de memorias, distribución por namespace/anillo/capa (`working/short/long`), tasa de frescura, tasa de duplicados, registros sin embedding, registros ilegibles/en cuarentena y cobertura por fuente.
2. **Etapa 2 — Mapa de Topología y Conexiones (`TopologySnapshot`):**
   - Inventaria todas las conexiones activas y pasivas:
     - Fuentes locales (repositorios Git, carpetas vigiladas, SQLite, PageIndex).
     - Puertos externos e integraciones (servidores/clientes MCP, webhooks, nubes BYO).
     - Nodos Xavier conectados (mismo dueño en Anillo 1, confianza en Anillo 2, organización en Anillo 3, externos en Anillo 4), indicando protocolo activo (`LanMdns`, `IrohQuic`, `HttpsRelay`), estado y último Recibo Bilateral.
3. **Etapa 3 — Clasificador Orgánico de Contexto (`OrganicClassifier`):**
   - Clasifica cada memoria o documento ingestado en una taxonomía orgánica según estructura, metadatos de ruta/origen, contexto semántico y señales de `DecisionPort`:
     - `Task` (acción pendiente/en curso/bloqueada/completada + responsable y fecha)
     - `Plan` (hoja de ruta, hitos, versión objetivo)
     - `Decision` (ADR, acuerdo aprobado, cambio de alcance)
     - `Fact` (dato medido, cifra verificada, estado de sistema con evidencia)
     - `Policy` (regla de seguridad, cumplimiento normativo, restricción de negocio)
     - `Hypothesis` (supuesto o pregunta de investigación sin validar aún)
     - `Evidence` (log de test, contrato, recibo bilateral, captura o documento primario)
     - `Connection` (registro de integración o peer)
     - `Unreadable` (registro corrupto o sin clave de descifrado)
4. **Etapa 4 — Motor de Contraste, Contradicciones y Corroboración (`ContradictionDetector` + `CorroborationMatrix`):**
   - Agrupa artefactos por entidad/tema (`subject_key`, ej. versión activa, estado de tarea, presupuesto, fecha de entrega, regla de acceso).
   - Detecta cuatro clases de hallazgos auditables:
     - **Contradicción directa (`DirectConflict`):** Dos fuentes activas asignan valores incompatibles al mismo atributo/sujeto (ej. Plan A fija versión `v0.2.31`, Plan B fija `v0.3.0`; Política A exige `trainable: false` y Config B permite entrenamiento).
     - **Deriva temporal (`TemporalStaleness`):** Un plan o tarea sigue marcada como abierta/activa aunque exista evidencia posterior (commit, test, decisión) que la supera o contradice.
     - **Afirmación huérfana (`UnsupportedClaim`):** Un dato clave en un informe o plan sin enlace a ninguna `Evidence` primaria.
     - **Brecha de integridad (`IntegrityGap`):** Memorias ilegibles, fuentes desconectadas o nodos con sincronización atrasada.
   - Cuando `DecisionPort` está activo, evalúa pares candidatos en lote (`evaluate_batch`) usando `Noul` / `Score` y aplica las bandas calibradas:
     - `p >= 0.90`: hallazgo confirmado automáticamente.
     - `0.50 < p < 0.90`: marcado como `NeedsReview` para escalado a Sistema 2 o auditor humano.
     - `p <= 0.50`: descartado como falso positivo.
5. **Etapa 5 — Generador de Informe de Síntesis Firmado (`AuditReport`):**
   - Exporta simultáneamente:
     - **JSON estructurado** (consumible por UI, MCP, CI y herramientas de investigación).
     - **Markdown ejecutivo** (listo para auditoría interna o comité directivo).
   - Calcula una huella criptográfica determinista (`report_sha256`) y admite firma dual (`Ed25519 + ML-DSA-65`) + inclusión en `batch_hash` ciego para trazabilidad probatoria.

---

## 4. Superficie de Exposición (CLI, REST y MCP)

Para que cualquier empresa, investigador o agente consuma el módulo de forma uniforme:

- **CLI:**
  - `xavier audit run --scope <all|org:ID|project:ID|research:ID> --format <md|json|both> --out <path>`
  - `xavier audit contradictions --severity <high|medium|all>`
  - `xavier audit topology`
  - `xavier audit verify-claim --subject "<clave>"`
- **MCP Tools (solo lectura auditable, sujetas a permisos de Anillo/Rol):**
  - `audit_information_synthesis`
  - `audit_list_contradictions`
  - `audit_topology_map`
  - `audit_research_evidence_chain`

---

## 5. Criterios de Aceptación

1. Un mismo conjunto de memorias de prueba genera exactamente el mismo `report_sha256` (reproducibilidad determinista total).
2. El motor separa correctamente tareas, planes, decisiones, factos, políticas, hipótesis y registros ilegibles sin depender de ningún LLM externo.
3. Detecta contradicciones directas sobre atributos de una misma entidad, calcula matriz de corroboración multi-fuente y cita exactamente `source_id` y `evidence_ref` en cada hallazgo.
4. Ningún dato de Anillo 3 (Organización) se mezcla en un reporte de Anillo 1 (Personal) ni se filtra hacia puertos `frontier_external`.
