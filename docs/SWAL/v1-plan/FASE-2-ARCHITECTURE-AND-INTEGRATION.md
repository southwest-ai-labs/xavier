# Guía de Integración — Fase 2 (`v0.4.0`): Auditoría Real SQLite/MCP, Espacios Acme y Router Multiprotocolo

- **Paquete:** `xavier-v1-fase2-ola2-bundle.zip`
- **Fecha:** 2026-12-18
- **Basado en diagnóstico real:** `docs/SWAL/reports/DIAGNOSTICO_BASELINE_v0.2.32.md`

---

## 1. Hallazgos Reales de `v0.2.32` Atacados Directamente en Fase 2

El diagnóstico baseline sobre `apps/xavier/data` y `apps/xavier/.xavier/code_graph.db` reveló 5 brechas cuantitativas exactas que `xavier-audit-bridge` ahora detecta automáticamente en solo lectura:

1. **Brecha de embeddings (~24.5%):** `vec-store.sqlite3` tiene `46,998` `memory_records`, pero `34,992` filas en `memory_embeddings_768` + `485` en `memory_embeddings` (`~11,521` memorias sin vector).
2. **Desincronización FTS5:** `46,994` filas en `memory_fts` frente a `46,998` en `memory_records` (`4` registros fuera del índice léxico).
3. **Grafo de entidades desconectado:** `49,488` filas en `entities`, pero solo `35` vínculos en `memory_entities` y `35` en `relations`.
4. **Rutas huérfanas / vacías:** `apps/xavier/data/code_graph.db` (0 filas) y `memory-store.sqlite3` (0 filas) coexisten con el CodeGraph canónico `apps/xavier/.xavier/code_graph.db` (`106,360` símbolos, `1,332,132` edges, `1,926` archivos, pero `0` en `memory_symbol_links`, `symbol_embeddings`, `refs` e `imports`).
5. **Ausencia de exposición MCP de auditoría:** `v0.2.32` solo expone `memory_prune` y `wiki_lint_status` vía MCP; no existe ningún tool de síntesis, contradicciones, topología ni cadena de evidencia.

---

## 2. Nuevos Crates Entregados en Fase 2

| Crate | Destino | `wasm32` | Responsabilidad |
| :--- | :--- | :--- | :--- |
| `xavier-spaces` | `apps/xavier/crates/xavier-spaces` | Sí (`EXIT=0`) | Espacios Cifrados 1-a-N (piloto Acme), tablero Braid CRDT, señalización E2EE, `CognitiveBoundaryGuard`, emisión de Recibos Bilaterales y proyección directa a `xavier-audit`. |
| `xavier-net-router` | `apps/xavier/crates/xavier-net-router` | Sí (`EXIT=0`) | `MultiTransportRouter` multiprotocolo por Anillo (`LanMdns`, `IrohQuic`, `WebRtcData`, `HttpsRelay`, `TorOnion`), `BlindMailboxQueue` store-and-forward anti-DoS y simulación E2E entre dos sedes. |
| `xavier-audit-bridge` | `apps/xavier/crates/xavier-audit-bridge` | Core sí / `sqlite` nativo | Puente real de solo lectura (`SQLITE_OPEN_READ_ONLY`) hacia `vec-store.sqlite3`, `pageindex.sqlite3` y `.xavier/code_graph.db`, más el contrato JSON-RPC de los 4 nuevos tools MCP (`audit_information_synthesis`, `audit_list_contradictions`, `audit_topology_map`, `audit_research_evidence_chain`). |

---

## 3. Regla de Enlace Seguro de SQLite (`rusqlite`)

Para evitar conflictos de símbolo nativo `links = "sqlite3"` en Cargo:
- `xavier-audit-bridge` declara el feature opcional `sqlite`.
- El Integrador Local debe alinear la versión exacta de `rusqlite` en `crates/xavier-audit-bridge/Cargo.toml` con la que ya usa `apps/xavier/Cargo.toml` antes de correr `cargo test -p xavier-audit-bridge --features sqlite`.

## 4. Feature Flags Aditivos en `apps/xavier/Cargo.toml`

Mantener `default` 100% compatible con `v0.2.32`:
- `v1-decision = ["dep:xavier-v1-contracts"]` (Fase 1)
- `v1-audit = ["dep:xavier-audit", "dep:xavier-audit-bridge"]` (ampliado en Fase 2)
- `v1-spaces = ["dep:xavier-spaces"]` (Fase 2)
- `v1-mesh = ["dep:xavier-net-router"]` (Fase 2)
- `v1-all = ["v1-decision", "v1-audit", "v1-spaces", "v1-mesh"]`
