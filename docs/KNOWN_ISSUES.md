# Xavier — Known Issues & Remediation Guide

- **Last updated:** `2026-12-25`
- **Canonical workspace version:** `1.4.0` (`ADR-056` core scope active)
- **Feature status:** [`FEATURE_STATUS.md`](FEATURE_STATUS.md)

## Active Known Issues

| # | Area | Issue / Limitation | Impact | Workaround / Planned Fix |
|---|---|---|---|---|
| A1 | **HTTP / CLI `501` Stubs** | Several deferred non-core routes return `501 NOT_IMPLEMENTED`: unconfigured OAuth providers (`src/auth2/mod.rs`), encrypted spaces (`src/cli/http_setup.rs`, `xavier space lock`), headless agent management (`src/cli/handlers/headless_api.rs`), HTTP master key export/import (`src/cli/handlers/recovery.rs`), `/v1/maloca/models/*` (`src/server/maloca/model_routes.rs`), and Clavis proxy/admin (`src/adapters/inbound/http/handlers/clavis.rs`). | 🟡 Explicit `501` error when invoked | Keep gated behind `v1-deferred-routes` or extract into separate services per `ADR-056`. |
| A3 | **Quarantine of unreadable memories** | Rows whose key can no longer be unwrapped stay in the store until quarantined with `xavier remediate quarantine-scan --apply` on the host that holds the production keystore. Stop the daemon, MCP clients and CLI writers first. | 🟡 Degraded backfill/audit noise until applied | Implemented (`#4349`); run dry-run first, verify backup receipt, then apply natively. |
| A4 | **Playwright Auth E2E (`#2547`)** | 5 Chromium Playwright tests in `panel-ui/tests/e2e/decentralized-node-login.spec.ts` and `webauthn-prf.spec.ts` remain marked `fixme` because they dynamically import raw `/src/auth/*.ts` paths under `vite preview`. | 🟢 CI coverage gap on auth UI | Rewrite to test through the built UI or a dedicated dev-server Playwright config (unit coverage exists in `panel-ui/tests/webauthn-prf.test.ts`, 21/21 passing). |
| A5 | **Self-update by platform** | Windows replaces the installed `xavier.exe` and restarts by itself since 1.4.0; 1.3.0 and earlier need one manual update. On Linux the updater writes `$XAVIER_DATA_DIR/xavier`, not `/usr/bin/xavier`, so packaged installs update through the package or `XAVIER_UPDATE_HOOK`. The updater does not back up the database. | 🟡 Ops | Align the Linux install path; back up the database before a swap. |
| A6 | **macOS Desktop Installer** | macOS currently ships the Apple Silicon CLI tarball only; no `.dmg` bundle yet. | 🟢 macOS UX | Build panel locally or use tarball + `panel-ui/build`. |
| A7 | **Security Advisories (Expiry `2027-03-31`)** | 11 ignored RustSec advisories (`jsonwebtoken 10.3`/`rsa 0.9`/`ed25519-dalek 2.2` `#4249`, `alloy`/`dao-evm` `#4250`, `gllm`) expire `2027-03-31`. | 🟡 Upcoming dependency migration | Tracked in [`docs/KNOWN_VULNERABILITIES.md`](KNOWN_VULNERABILITIES.md). |
| A8 | **Non-Core In-Tree Footprint (`ADR-056`)** | ~135k LOC of non-core modules (`mesh`, `agents`, `data_commons`, `espacio`, `telecom`, `maloca`, `auth2`, `enterprise`, etc.) remain compiled inside the root `xavier` crate along with 83 required dependencies. | 🟡 Build times and maintenance surface | Extract into standalone HTTP/MCP services or redesign on top of Core primitives before cutting the clean repository. |

## Resolved / Historical Issues (WAVE-5 – WAVE-7)

| # | Bug / Broken Path | Impact | Workaround | Resolution |
|---|---|---|---|---|
| 1 | `panel-ui` without Tauri guard → `invoke`/`listen` crash `TypeError/Cannot read transformCallback` | 🔴 Critical browser | Use `__TAURI_INTERNALS__` guard + dynamic import (wave5) | Fixed `4af11709` |
| 2 | `get_xavier_token` → `""` → 401 loop `/v1/memories`/`/notifications` | 🔴 | Hook `useApiToken` reading `VITE_XAVIER_API_TOKEN` | Fixed |
| 3 | `GET /v1/config` 404, real is `/v1/config/providers` | 🟡 hasConfig never true | Fallback `hasConfig=true` (Ollama local) | Fixed |
| 4 | `GET /panel/api/config` 404 | 🟡 | Use `/v1/config/providers` | Fixed |
| 5 | `AuthProvider` refresh 400 clears `token` → loses `API_TOKEN` | 🟡 logout loop | Preserve `API_TOKEN` in catch | Fixed |
| 6 | `InputArea` `scan_project_folder` no File API fallback | 🟡 button dead | `webkitdirectory` hidden input | Fixed |
| 7 | `vite __APP_VERSION__` hardcode `0.6.1-beta` vs `Cargo.toml` | 🟢 | Read `Cargo.toml` via `fs` | Fixed `b4a0fd2c` |
| 8 | `pnpm.overrides` deprecated warning | 🟢 | Migrate to `pnpm-workspace.yaml` | Fixed |
| 9 | `XAVIER_TOKEN=foo # comment` inline → token includes `# comment` | 🟡 silent auth fail | Put comment on own line | Documented in `ENV_VARS.md` |
| 10 | `.env` vs `config/xavier.config.json` canon confusion | 🟡 | Settings loader is source of truth | Documented |
| 11 | `panel-ui/build` vs `panel-ui/dist` drift (Dockerfile vs vite vs assets.rs) | 🟡 Docker serves empty | Align build output | Fixed |
| 12 | `XAVIER_WORKSPACE_DIR=.` vs `workspace_id=default` | 🟢 | Documented | Documented |
| 13 | `FEATURE_STATUS.md` version drift | 🟢 drift | Aligned to `1.3.0` (`2026-12-22`) | Resolved |
| 14 | `docs/api/README.md` Spanish when README EN | 🟢 i18n | Translate | Resolved, English translation complete |
| 15 | `docker-compose` without `XAVIER_DEV_MODE` | 🟡 dev needs token | Add `XAVIER_DEV_MODE` | Fixed |
| 16 | SQLite WAL size exceeds threshold (`wal_size_bytes` > 50MB / 55175072 bytes) causing `database.status` to report `unhealthy` | 🟡 Database degraded / health check flapping | Execute manual checkpoint with `PRAGMA wal_checkpoint(TRUNCATE); VACUUM;` or run `scripts/checkpoint.sh` | Fixed in `src/storage/pragma.rs` (WAVE 7.03) |

## WAL & Health Remediation

SQLite Write-Ahead Logging (WAL) mode enables high concurrency and fast write operations by appending modifications to a sidecar file (`.sqlite3-wal`). However, without periodic checkpointing, high-throughput write streams (such as rapid vector embeddings, memory records, and graph updates) can cause the WAL file to grow indefinitely—reaching sizes such as 55MB (`55175072` bytes) or larger.

When `wal_size_bytes` exceeds 50MB (52,428,800 bytes) or when database integrity checks flap, Xavier's observability probe marks the system database health as degraded or `unhealthy`.

### Diagnostic & Health Probe Overview

Operators can check the database health metrics by querying the system health REST endpoint:

```bash
curl -s http://127.0.0.1:8006/health | python3 -m json.tool
```

An unhealthy database response due to un-checkpointed WAL frames will present output similar to:

```json
{
  "status": "unhealthy",
  "components": {
    "database": {
      "status": "degraded",
      "wal_size_bytes": 55175072,
      "integrity_ok": true,
      "fragmentation_percent": 12.4
    }
  }
}
```

### Symptom, Cause, and Fix Summary

| Symptom | Cause | Fix |
|---|---|---|
| `curl /health` reports `database.status: degraded` or `unhealthy` with `wal_size_bytes: 55175072` (or > 50MB) | WAL log file is un-checkpointed and accumulation of uncommitted/un-truncated WAL frames exceeds safety threshold (50MB). | Run SQLite checkpoint & vacuum: `sqlite3 ~/.local/share/xavier/memory-store.sqlite3 "PRAGMA wal_checkpoint(TRUNCATE); VACUUM;"` and restart Xavier. |
| Intermittent `database.status` flapping between `ok` and `degraded` under heavy write concurrency | High concurrent transaction load preventing default SQLite passive checkpointing from truncating the WAL file. | Enforce startup and periodic WAL threshold checks using `src/storage/pragma.rs` / `src/storage/migrations.rs` and configure `PRAGMA journal_size_limit`. |

### Manual Remediation Steps

If an operator encounters a bloated WAL file or `unhealthy` database status, execute the following manual remediation procedures:

1. **Locate the Active SQLite Database File:**
   Xavier stores its primary memory and vector SQLite databases under the user data directory or a path specified by `XAVIER_MEMORY_SQLITE_PATH`:
   - Default Linux/macOS path: `~/.local/share/xavier/memory-store.sqlite3`
   - Data directory paths: `data/code_graph.db`, `data/vec-store.sqlite3`

2. **Run Manual Checkpoint and Vacuum:**
   Execute a synchronous `TRUNCATE` checkpoint to flush all WAL pages into the main database file and reset the WAL file size to 0 bytes, followed by a `VACUUM` to defragment storage:

   ```bash
   sqlite3 ~/.local/share/xavier/memory-store.sqlite3 "PRAGMA wal_checkpoint(TRUNCATE); VACUUM;"
   ```

   Alternatively, for standard Xavier deployments, execute the automated helper script:

   ```bash
   bash scripts/checkpoint.sh
   ```

3. **Restart the Xavier Engine:**
   Restart the Xavier service to apply clean connections and verify health recovery:

   ```bash
   curl -s http://127.0.0.1:8006/health | grep wal_size_bytes
   ```

### Code-Level Mitigation & Pragmas (WAVE-7.03)

In WAVE 7.03, automated WAL maintenance was integrated directly into Xavier's database core (`src/storage/pragma.rs` and `src/storage/migrations.rs`). The system automatically enforces:

- **Centralized PRAGMA Configuration (`src/storage/pragma.rs`):**
  Sets `PRAGMA journal_mode = WAL;`, `PRAGMA synchronous = NORMAL;`, `PRAGMA cache_size = -8000;`, and `PRAGMA temp_store = MEMORY;`.
- **Automatic WAL Size Threshold Checks (`maybe_wal_checkpoint`):**
  Checks WAL size against `WAL_CHECKPOINT_THRESHOLD_BYTES` (50MB). When surpassed, Xavier automatically issues `PRAGMA wal_checkpoint(TRUNCATE);` to prune the WAL frame index.
- **Journal Size Limit (`PRAGMA journal_size_limit`):**
  Caps maximum WAL journal disk retention to prevent unbounded disk usage under high transaction volumes.

## Broken Config Paths

- `XAVIER_TOKEN` inline comments: `XAVIER_TOKEN=foo # comment` becomes literal token with `# comment`. Fix: put `# comment` on its own line. Documented in `docs/reference/ENV_VARS.md`.
- `XAVIER_PANEL_UI_DIR` not in README `Environment Variables` table. Priority: 1) `XAVIER_PANEL_UI_DIR` env, 2) `<exe_dir>/panel-ui/build`, 3) `<exe_dir>/panel-ui`, 4) `<cwd>/panel-ui/build`, 5) `CARGO_MANIFEST_DIR/panel-ui/build` (see `src/server/panel/assets.rs`).
- `XAVIER_CODE_GRAPH_DB_PATH`, `XAVIER_MEMORY_*_PATH` in compose but not in README — add to ENV_VARS table.

See also: `docs/reference/ENV_VARS.md`, `README.md` Known Issues.

## Clavis vault now lives in a separate namespace

The Clavis provider-key vault (`/v1/clavis/*`, `xavier keys`) is isolated from
the node's global secret vault: it has its own storage directory
(`~/.xavier/vaults/xavier-clavis/`) and its own derived encryption key, and the
HTTP endpoints only accept names starting with `api_key_`. Nothing is migrated
automatically. Entries created earlier under the global namespace are no longer
visible to Clavis; re-add them with `xavier keys generate --name <name>` or
`PUT /v1/clavis/keys/api_key_<name>`, then remove the old global entry if it is
no longer needed.
