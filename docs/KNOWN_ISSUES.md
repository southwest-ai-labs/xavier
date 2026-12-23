# Xavier — Known Issues & Remediation Guide

- **Last updated:** `2026-12-22`
- **Canonical workspace version:** `1.3.0` (`v1.4.0` in progress on `integrate/v1.4-fase9-live-semantic`)
- **Feature status:** [`FEATURE_STATUS.md`](FEATURE_STATUS.md)

## Active Known Issues (`v1.3.0` / `v1.4.0-dev`)

| # | Area | Issue / Limitation | Impact | Workaround / Planned Fix |
|---|---|---|---|---|
| A1 | **HTTP / CLI `501` Stubs** | Several deferred routes still return `501 NOT_IMPLEMENTED`: unconfigured OAuth providers (`src/auth2/mod.rs`), encrypted spaces (`src/cli/http_setup.rs`, `xavier space lock`), headless agent management (`src/cli/handlers/headless_api.rs`), HTTP master key export/import (`src/cli/handlers/recovery.rs`), `/v1/maloca/models/*` (`src/server/maloca/model_routes.rs`), and Clavis proxy/admin (`src/adapters/inbound/http/handlers/clavis.rs`). | 🟡 Explicit `501` error when invoked | Keep behind `v1-deferred-routes` or wire in `v1.5.0`–`v1.6.0`. |
| A2 | **Core v1 Runtime Wiring** | Only `v1-audit` is wired end-to-end in `src/`; the other 8 `v1-*` flags (`v1-mesh`, `v1-spaces`, `v1-vault`, `v1-ffi`, `v1-decision`, `v1-cortex`, `v1-cognitive`, `v1-runtime`) have unit-tested crates but are not yet wired into CLI/HTTP/daemon. Related functionality ships separately: `xavier space` (`src/espacio/`), Iroh QUIC (`src/mesh/iroh_transport.rs`, `mesh` feature) and 2-of-3 Shamir (`src/node_identity/shamir.rs`). `xavier-audit-semantic` is linked by `v1-audit` but unused in `src/`. | 🟡 Opt-in `v1-*` features not yet user-facing | Planned in Fases 10–11 (`v1.5.0` → `v1.6.0`). |
| A3 | **Quarantine of unreadable memories** | Rows whose key can no longer be unwrapped stay in the store until quarantined with `xavier remediate quarantine-scan --apply`. Stop the daemon, MCP clients and CLI writers first. | 🟡 Degraded backfill/audit noise until applied | Implemented for `v1.4.0`; run the scan before `remediate apply --step all`. |
| A4 | **Playwright Auth E2E (`#2547`)** | 5 Chromium Playwright tests in `decentralized-node-login.spec.ts` and `webauthn-prf.spec.ts` remain marked `fixme`. | 🟢 CI coverage gap on auth UI | Tracked in `docs/plans/TODO_ESTABILIZACION_XAVIER_2026-11-27.md`. |
| A5 | **Auto-Update Modalidad B & Workflow Fallbacks** | Binary install path mismatch (`$XAVIER_DATA_DIR/xavier` vs `/usr/bin/xavier` systemd / `%LOCALAPPDATA%\Xavier\bin\xavier.exe`), `XAVIER_UPDATE_CHANNEL=server` commented out in `packaging/linux/xavier.env.example`, and hardcoded `"0.2.20"` fallbacks in `release.yml:111` and `windows-installers.yml:79`. | 🟡 Ops / release hygiene | Scheduled for PR-3 (`chore/ci-version-hygiene-and-precommit`). |
| A6 | **macOS Desktop Installer** | macOS currently ships the Apple Silicon CLI tarball only; no `.dmg` bundle yet. | 🟢 macOS UX | Build panel locally or use tarball + `panel-ui/build`. |
| A7 | **Security Advisories (Expiry `2027-03-31`)** | 11 ignored RustSec advisories (`jsonwebtoken 10.3`/`rsa 0.9`/`ed25519-dalek 2.2` `#4249`, `alloy`/`dao-evm` `#4250`, `gllm`) expire `2027-03-31`. | 🟡 Upcoming dependency migration | Tracked in [`docs/KNOWN_VULNERABILITIES.md`](KNOWN_VULNERABILITIES.md). |
| A8 | **Pre-commit Hook on Git Bash** | Local `pre-commit` hook fails in Windows Git Bash when `jq` is absent. | 🟢 Developer ergonomics | Run `git commit` from WSL Debian or make hook POSIX-portable (PR-3). |
| A9 | **Graph hops on encrypted memories** | `perform_graph_hops` matches entity names with `content LIKE` on the stored column, so encrypted memories are never matched. | 🟡 Fewer graph-expanded results | Hybrid, vector and FTS search are separate paths. Fix planned after `v1.4.0`. |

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
