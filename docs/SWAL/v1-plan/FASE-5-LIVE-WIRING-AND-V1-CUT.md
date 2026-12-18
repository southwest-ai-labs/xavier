# Guía de Integración — Fase 5 (`v1.0.0` Live Wiring): Cableado en Vivo de MCP y CLI `xavier audit`

- **Paquete:** `xavier-v1-fase5-live-wiring-bundle.zip`
- **Hito SemVer:** Pre-corte definitivo de **`v1.0.0`** (sobre `main` = `v1.0.0-rc.1` / `2b6a61608`)
- **Alineado con:** `ADR-055`, `RFC-001`, `SPEC-002`, `SPEC-003`, `FASE5_WIRING_MAP.md`
- **Rama estable congelada:** `release/0.2.x` intacta en `468ca1998` (`v0.2.32`).

---

## 1. Qué Conecta Fase 5 en Vivo dentro de `apps/xavier/src/`

Hasta `v1.0.0-rc.1`, los **9 crates Core v1** existían y pasaban pruebas en verde sin tocar `apps/xavier/src/`. Fase 5 realiza el **cableado quirúrgico, aditivo y estrictamente read-only** sobre el binario real de Xavier:

1. **Upgrade de `crates/xavier-audit-bridge` (retrocompatible):**
   - Mantiene `rusqlite = { version = "0.42", features = ["bundled"], optional = true }` alineado con `apps/xavier/Cargo.toml:333`.
   - Añade `resolve_code_graph_path` (orden canónico confirmado en `FASE5_WIRING_MAP.md`: override explícito -> `XAVIER_CODE_GRAPH_DB_PATH` -> `<workspace>/.xavier/code_graph.db` -> `<data_dir>/code_graph.db`).
   - Añade `run_live_audit_from_disk` (abre `vec-store.sqlite3`, `pageindex.sqlite3` y `code_graph.db` con `SQLITE_OPEN_READ_ONLY` y devuelve `(StoreHealthMetrics, AuditReport)` completo).
   - Añade test real de integración SQLite read-only (`sqlite_reader::tests::reads_real_sqlite_fixture_readonly_and_dispatches_mcp`).
2. **4 Tools MCP en Vivo (`src/server/mcp/tools_audit.rs`, bajo `#[cfg(feature = "v1-audit")]`):**
   - `audit_information_synthesis`
   - `audit_list_contradictions`
   - `audit_topology_map`
   - `audit_research_evidence_chain`
   - Respetan los controles `claims`/RBAC existentes en `src/server/mcp/server.rs:70` (requieren sesión autenticada, solo lectura).
3. **Subcomando CLI en Vivo `xavier audit` (`src/cli/commands/audit.rs`):**
   - `xavier audit run [--scope ...] [--mode enterprise|research|personal] [--format md|json|both] [--out <path>] [--data-dir ...] [--code-graph ...]`
   - `xavier audit contradictions [--severity critical|high|medium|low|all] [--json]`
   - `xavier audit topology [--json]`
   - `xavier audit verify-claim --subject "<clave>" [--json]`
   - Compila limpiamente tanto con `--features v1-audit` / `--features v1-all` (ejecución real) como bajo features `default` (devuelve mensaje explicativo sin romper `v0.2.32`).
4. **Rutas de red Mesh:** `FASE5_WIRING_MAP.md` confirmó que `mesh_network_routes::router` y `mesh_governance_routes::router` **ya están montados en `main`** (`src/cli/server.rs:752-766`), por lo que no se requieren cambios en `src/cli/server.rs`.

---

## 2. Puntos Exactos de Cableado Quirúrgico (4 Archivos Existentes)

1. **`apps/xavier/Cargo.toml`:**
   - Actualizar el feature `v1-audit` para habilitar el lector SQLite nativo:
     `v1-audit = ["dep:xavier-audit", "dep:xavier-audit-bridge", "xavier-audit-bridge/sqlite"]`
   - Mantener `default` sin cambios para garantizar 0 regresiones en builds por defecto.
2. **`apps/xavier/src/server/mcp/mod.rs` y `src/server/mcp/server.rs`:**
   - En `mod.rs`: `#[cfg(feature = "v1-audit")] pub mod tools_audit;`
   - En `server.rs` (`get_xavier_tools`, L29):
     ```rust
     #[cfg(feature = "v1-audit")]
     tools.extend(super::tools_audit::get_xavier_audit_tools());
     ```
   - En `server.rs` (`handle_tool_call`, L70, después de validar `claims` y antes del fallback de tool desconocido):
     ```rust
     #[cfg(feature = "v1-audit")]
     if super::tools_audit::is_audit_tool(name) {
         let data_dir = crate::settings::resolve_data_dir();
         let ws_path = workspace.root_dir_or_equivalent(); // alinear con el campo/método exacto de WorkspaceContext usado en tools_wiki.rs:338
         return super::tools_audit::handle_audit_tool(&data_dir, Some(ws_path), name, arguments);
     }
     ```
3. **`apps/xavier/src/cli/commands/mod.rs` y `src/cli/commands/enums.rs`:**
   - En `commands/mod.rs`: `pub mod audit;`
   - En `enums.rs` (`pub enum Command`, L42): añadir variante `Audit(super::audit::AuditArgs),`
   - En `enums.rs` (`match cli.command`, L2698/2721):
     ```rust
     Command::Audit(args) => {
         let data_dir = xavier::settings::resolve_data_dir();
         let ws_dir = std::env::current_dir().ok();
         super::audit::run_audit_command(args, &data_dir, ws_dir.as_deref())?;
     }
     ```
     *(Ajustar `xavier::settings` vs `crate::settings` según cómo `enums.rs` importe `settings`.)*

---

## 3. Verificación Obligatoria Antes de Cortar `v1.0.0`

1. `cargo test` de los 9 crates v1 (`EXIT=0`).
2. `cargo test -p xavier-audit-bridge --features sqlite` (`EXIT=0`, incluyendo el nuevo test de fixture SQLite read-only).
3. `cargo check` de los 9 crates v1 en `--target wasm32-unknown-unknown` (`EXIT=0`).
4. `cargo clippy` sobre los 9 crates v1 con `--all-targets -- -D warnings` (`EXIT=0`).
5. `cargo check` (features `default`) y `cargo check --features v1-all` (`EXIT=0`).
6. **Prueba en vivo del binario compilado** contra tu base real en modo read-only:
   - `cargo run --features v1-all -- audit run --scope "SWAL-v1.0.0-Live" --mode enterprise --format both --out docs/SWAL/reports/XAVIER_CLI_AUDIT_LIVE_FASE5 --data-dir apps/xavier/data --code-graph apps/xavier/.xavier/code_graph.db`
   - `cargo run --features v1-all -- audit topology --json --data-dir apps/xavier/data --code-graph apps/xavier/.xavier/code_graph.db`
   - `cargo run --features v1-all -- audit contradictions --severity all --json --data-dir apps/xavier/data --code-graph apps/xavier/.xavier/code_graph.db`
7. Ejecutar `verify_fase5_v1_cut.py` con `"ok": true`.
