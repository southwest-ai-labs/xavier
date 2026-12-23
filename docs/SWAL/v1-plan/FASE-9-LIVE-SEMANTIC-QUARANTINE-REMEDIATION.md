# Fase 9 (`v1.4.0`) — Release Seguro (`v1-audit`), Auditoría Semántica Viva en RAM, Cuarentena Aislada y Remediación Controlada (`REM-001`..`REM-005`)

- **Ciclo:** Ciclo 2 de Puesta en Producción 100% (`v1.4.0 -> v1.6.0`)
- **Base congelada de partida:** `origin/main` en `14517b012` (`v1.3.0`, 14 crates Core v1, CI `17/17` en verde)
- **Rama estable congelada:** `release/0.2.x` en `468ca1998` (`v0.2.32`) — **NO TOCAR**
- **Alineación arquitectónica:** `ADR-055`, `RFC-001`, `SPEC-002`, `SPEC-003`
- **Diagnóstico de partida verificado:** `FASE9_V14_PREP_MAP.md` (`2026-12-20`)

---

## 1. Decisión de Ingeniería sobre `release-safe` (Promoción Escalonada)

El mapa de preparación (`FASE9_V14_PREP_MAP.md`) confirmó que `release.yml` compila para tres plataformas (`x86_64-unknown-linux-gnu`, `aarch64-apple-darwin`, `x86_64-pc-windows-msvc`) usando `--features release-safe[,cli-interactive]`, mientras que `v1-all` solo se ha compilado en Linux (WSL) y arrastra `v1-mesh` (Iroh QUIC) y `v1-ffi`.

**Decisión obligatoria de Fase 9:**
1. Promover **únicamente `v1-audit`** (ya cableado en CLI/MCP y respaldado por `xavier-audit`, `xavier-audit-bridge/sqlite`, `xavier-audit-semantic` y el nuevo crate #15 `xavier-remediation/sqlite`) hacia `release-safe` y `ci-safe`.
2. Mantener `rusqlite = "0.42"` con `features = ["bundled"]` unificado en todo el workspace (una sola instancia de `libsqlite3-sys`, cero colisiones de enlazado).
3. Validar la matriz completa (Linux GNU, macOS Apple Silicon, Windows MSVC) en el PR de `v1.4.0` antes de cortar el tag.
4. Reservar la promoción de `v1-mesh` / `v1-ffi` / `v1-all` para las Fases 10 y 11 una vez cableados y probados en la matriz multiplataforma.

---

## 2. Cuarentena Persistente Aislada (`memory_quarantine`)

En `data/vec-store.sqlite3` (`47,010` registros en `memory_records`), existen `2,513` filas `XRK1` (`1,929` en `default`, `584` en `agent:hermes`) cuyo `encrypted_dek` no se desenvuelve con ninguna clave conocida y hoy se enmascaran solo en memoria con `LOCKED_PLACEHOLDER` (`src/memory/sqlite_vec_store/at_rest.rs`).

Para aislarlas de forma persistente, auditable, reversible y **100% compatible hacia atrás con `release/0.2.x`**, NO se altera destructivamente el esquema de `memory_records`. Se crea la tabla lateral idempotente `memory_quarantine`:

```sql
CREATE TABLE IF NOT EXISTS memory_quarantine (
    memory_id TEXT PRIMARY KEY,
    space_id TEXT NOT NULL,
    reason TEXT NOT NULL,
    key_fingerprint TEXT,
    detected_at_utc TEXT NOT NULL,
    quarantine_epoch INTEGER NOT NULL DEFAULT 1,
    restorable INTEGER NOT NULL DEFAULT 1
);
```

### Reglas de Seguridad Inviolables
- **Frontera estricta CLI-Admin:** Ningún verbo de escritura de cuarentena ni de remediación (`quarantine-scan --apply`, `remediate apply`, `link-code-graph`) puede registrarse jamás en `src/server/mcp/`. Los 4 tools MCP de `tools_audit.rs` permanecen estrictamente `read-only`.
- **Cero persistencia de texto plano:** La auditoría semántica viva descifra en RAM mediante `at_rest.rs` en lotes acotados (`batch_size = 512`), limpia los buffers al cierre de cada lote, nunca imprime ni serializa material criptográfico (`record.key` / `DEK`) y aplica redacción automática de secretos/PII sobre los extractos del informe.
- **Compuerta de Backup Obligatoria (`BackupGate`):** Cualquier mutación exige un `BACKUP_RECEIPT.json` generado por `VACUUM INTO` con `PRAGMA quick_check = ok` y `SHA-256` verificado de 64 hex.

---

## 3. Plan de Remediación Controlada (`REM-001`..`REM-005`)

| Acción | Prioridad | Objetivo Real (`2026-12-20`) | Operación Controlada |
| :--- | :--- | :--- | :--- |
| **`REM-001`** | **P0** | `vec-store.sqlite3` (`4` filas faltantes en `memory_fts`) | Localiza los IDs exactos en `memory_records` ausentes en `memory_fts` (excluyendo `memory_quarantine`) y ejecuta sincronización dirigida / verificación `fts-check`. |
| **`REM-002`** | **P1** | `vec-store.sqlite3` (`embedding_status` desalineado: `6,211` completed, `17,155` pending, `23,644` retry vs `~35.5k` vectores existentes) | Reconcilia `embedding_status = 'completed'` para filas que ya poseen vector real en `memory_embeddings_768`/`memory_embeddings`, excluye explícitamente `memory_quarantine` del ciclo `retry` y calcula la cola limpia restante en lotes resumibles de `256`. |
| **`REM-003`** | **P2** | `vec-store.sqlite3` (`49,488` `entities` vs `35` `memory_entities` y `35` `relations`) | Reconstruye vínculos `memory_entities` en lotes desde texto descifrado en RAM (excluyendo `memory_quarantine`), de forma idempotente. |
| **`REM-004`** | **P2** | `.xavier/code_graph.db` (`106,360` símbolos, `0` filas en `memory_symbol_links`) | Nuevo subcomando CLI `xavier remediate link-code-graph`: enlaza memorias legibles descifradas en RAM con símbolos canónicos de `code_graph.db` con filtro anti-ruido (`len >= 4`, límites de identificador, cota máxima por memoria). |
| **`REM-005`** | **P3** | `apps/xavier/data/` (`code_graph.db`, `memory-store.sqlite3`) | Verifica estrictamente `0` filas de usuario en todas las tablas no-internas y archiva con manifiesto SHA-256 en `data/_archive_v14/` (nunca borrado destructivo). |

---

## 4. Protocolo de Ensayo en Clon Sombra antes de Producción

1. **Integración sin mutar `apps/xavier/data/`:** Se integra `crates/xavier-remediation` (crate #15), se conecta `src/cli/commands/remediate.rs` y se promueve `v1-audit` a `release-safe`.
2. **Instantánea y Clon Sombra (`VACUUM INTO`):** Se ejecuta `scripts/backup_and_verify_sqlite.py` fuera de `apps/xavier/data/` (en `E:\proyectosSWAL\backups\xavier-v1.4\<timestamp>\`).
3. **Ensayo Real sobre el Clon Sombra:** Se corre `quarantine-scan`, auditoría semántica viva en RAM y `REM-001`..`REM-004` sobre el **clon sombra** (cero bytes modificados en producción).
4. **Auditoría del Arquitecto en Google Drive:** Tras revisar `INTEGRATION_REPORT_v1.4-fase9.md`, `FASE9_PRE_REMEDIATION_SNAPSHOT.json` y el reporte del clon sombra, se autoriza la ejecución sobre producción (con backup fresco), el bump sincronizado de los 20 manifiestos a `1.4.0`, el PR con matriz multiplataforma verde y el tag `v1.4.0`.
