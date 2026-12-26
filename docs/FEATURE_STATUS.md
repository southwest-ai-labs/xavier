# Xavier Feature Status

- **Last updated:** 2026-12-25
- **Current workspace version (`Cargo.toml` / `panel-ui` / `src-tauri`):** `1.4.0` (`main` includes `v1.4` remediation `#4349`, standalone agent readiness `#4358`, default feature trimming `#4359`, and `ADR-056` Phase B1 `#4364`; stacked PRs `#4365` HyDE/tests, `#4366` docs cleanup, `#4367` B2 `sqlx` opt-in, `#4368` B3 `release-safe` dep trim; `release/0.2.x` frozen at `0.2.32`)
- **Core scope decision:** [`docs/adr/ADR-056-core-scope.md`](adr/ADR-056-core-scope.md)

> **What the ledger covers:** the summary below is generated from `.gitcore/features.json`, which is promoted only by the Ledger Promoter. See **Runtime wiring by layer** for how the remaining opt-in crates and features are wired.

<!-- ledger:summary:start -->
Ledger: 111 stable, 0 beta, 0 in_progress, 1 planned (130 total, 85.4% stable). Generated from .gitcore/features.json by scripts/ledger-docs-sync.py; do not edit by hand.

| category | stable | beta | in_progress | planned | other | total |
|---|---|---|---|---|---|---|
| ai | 2 | 0 | 0 | 0 | 0 | 2 |
| auto-improvement | 1 | 0 | 0 | 0 | 0 | 1 |
| cli | 3 | 0 | 0 | 0 | 0 | 3 |
| code-graph | 7 | 0 | 0 | 0 | 0 | 7 |
| cognitive | 4 | 0 | 0 | 0 | 0 | 4 |
| context | 5 | 0 | 0 | 0 | 0 | 5 |
| core | 10 | 0 | 0 | 0 | 0 | 10 |
| cost | 1 | 0 | 0 | 0 | 0 | 1 |
| data | 1 | 0 | 0 | 0 | 0 | 1 |
| docs | 1 | 0 | 0 | 0 | 0 | 1 |
| documentation | 2 | 0 | 0 | 0 | 0 | 2 |
| enterprise | 3 | 0 | 0 | 0 | 2 | 5 |
| explain | 7 | 0 | 0 | 0 | 0 | 7 |
| governance | 2 | 0 | 0 | 0 | 1 | 3 |
| identity | 1 | 0 | 0 | 0 | 3 | 4 |
| infra | 1 | 0 | 0 | 0 | 0 | 1 |
| integration | 6 | 0 | 0 | 0 | 1 | 7 |
| local-first | 1 | 0 | 0 | 0 | 0 | 1 |
| maloca | 0 | 0 | 0 | 0 | 5 | 5 |
| marketplace | 0 | 0 | 0 | 0 | 1 | 1 |
| mcp | 1 | 0 | 0 | 0 | 0 | 1 |
| memory | 4 | 0 | 0 | 0 | 0 | 4 |
| mesh | 1 | 0 | 0 | 0 | 4 | 5 |
| observability | 2 | 0 | 0 | 0 | 0 | 2 |
| packaging | 1 | 0 | 0 | 0 | 0 | 1 |
| platform | 1 | 0 | 0 | 0 | 0 | 1 |
| process | 2 | 0 | 0 | 0 | 0 | 2 |
| retrieval | 3 | 0 | 0 | 0 | 0 | 3 |
| runtime | 1 | 0 | 0 | 0 | 0 | 1 |
| search | 4 | 0 | 0 | 0 | 1 | 5 |
| security | 14 | 0 | 0 | 0 | 0 | 14 |
| self-manage | 2 | 0 | 0 | 0 | 0 | 2 |
| self-management | 1 | 0 | 0 | 0 | 0 | 1 |
| server | 1 | 0 | 0 | 0 | 0 | 1 |
| skills | 6 | 0 | 0 | 0 | 0 | 6 |
| storage / search | 1 | 0 | 0 | 0 | 0 | 1 |
| testing | 2 | 0 | 0 | 0 | 0 | 2 |
| ui | 2 | 0 | 0 | 0 | 0 | 2 |
| ui / search | 1 | 0 | 0 | 0 | 0 | 1 |
| uncategorized | 3 | 0 | 0 | 1 | 0 | 4 |
<!-- ledger:summary:end -->

## Runtime wiring by layer

| Layer | Wiring in `src/` | Remaining gap |
|---|---|---|
| **Production Core** (`default` / `release-safe`) | HTTP, CLI, MCP (`stdio` + Streamable HTTP), `code-graph`, `pageindex`, panel, encrypted-at-rest (`XRK1`), HyDE HTTP + deterministic fallback, graph hops on encrypted memories | Apply `v1.4` quarantine/remediation on native Windows production DB with updated binary; resolve 5 Playwright auth `fixme` tests (`#2547`). |
| `v1-audit` (in `release-safe` & `ci-safe`) | CLI `audit` / `remediate` and 4 read-only MCP audit tools (`xavier-audit`, `xavier-audit-bridge`, `xavier-remediation`) | Wired end-to-end; production `--apply` pending native Windows execution with verified backup receipt. |
| **In-tree non-core product modules** (`mesh`, `espacio`, `maloca`, `telecom`, `data_commons`, `governance`, `humanchallenge`, `training`, `agents/swarm`, `auth2`, `enterprise`, `billing`, `chronicle`, `telegram`, `drive`) | Still linked in `src/` (~135k LOC) or behind opt-in flags (`market-v2`, `chain-bridge`, `byo-remote`, `embed-native`, `local-gllm`, `post-quantum`, `data-commons`, `dao-evm`, `experimental-*`) | Scheduled per `ADR-056` for staged extraction into separate HTTP/MCP services or redesign on top of Core primitives (`xavier-market` / `src/market_v2` remains active). |

## Current Surface Status (`v1.4.0` + `ADR-056` Core)

| Surface | Current status | Notes |
|---|---|---|
| HTTP health/readiness | Stable | `/health` and `/readiness` work reliably. Deferred non-core stubs return explicit `501 NOT_IMPLEMENTED` (e.g. `/v1/maloca/models/*`, unconfigured OAuth providers, HTTP master key export/import, headless agent stubs, encrypted spaces HTTP, Clavis proxy/admin). |
| HTTP memory add/search/stats | Stable | Authenticated memory write, hybrid BM25+vector+RRF search, HTTP HyDE with deterministic fallback, quarantine exclusion across all search/reconcile paths, and graph hops on encrypted memories. |
| Canonical runtime config | Stable | `config/xavier.config.json` is canonical for non-secret config; `.env` is reserved for secrets and credentials. |
| CLI (`xavier`) | Stable | Includes `http`, `mcp`, `code scan/reindex` (standalone without daemon), `audit`/`remediate` (`v1-audit`), `wiki`, `node`/`nodes`, `space`. `xavier space lock` remains a stub. |
| MCP (`stdio` + Streamable HTTP) | Stable | **Protocol `2026-07-28`** (`src/server/mcp/session.rs:22`) with result envelope and `Origin` validation. Standalone `xavier mcp` indexes the current repo in the background and lists only usable tools. Modular registries: `tools_core`, `tools_memory`, `tools_context`, `tools_secrets`, `tools_expert`, `tools_wiki`, `tools_pageindex`, `tools_audit` (`v1-audit`), `telecom_tools` (`experimental-telecom`). |
| Panel UI & Tauri Desktop | Stable | React 19, Tailwind v4, Vite 8, Tauri v2 (`panel-ui/`, synced at `1.4.0`, 557/557 Vitest passing). 5 Playwright auth tests remain `fixme` (`#2547`). |
| Windows Installers (Inno + WiX) | Stable | Both `XavierSetup.exe` (Inno Setup) and `XavierInstaller.msi` (WiX) ship via `.github/workflows/release.yml`. macOS `.dmg` installer pending (CLI tarball ships). |
| Workspace/storage isolation | Stable | `XAVIER_WORKSPACE_DIR` / `XAVIER_DATA_DIR` isolate runtime, conversations, and self-management state cleanly. |
| Public docs alignment | **Aligned (`2026-12-25`)** | Reconciled against `ADR-056` and current codebase; obsolete historical plans and stale internal docs removed. |

## XTSP (Token-Saving Protocol) — Ola 9

| Feature | Status | Notes |
|---|--------|-------|
| Snippet search via `mode` parameter | Stable | `POST /v1/memories/search` accepts `mode=ids|snippet|full`. Hard cap 8KB. Page-in support. |
| Semantic dedup on `memory_add` | Stable | Configurable per-workspace via `dedup` policy. Default: disabled (opt-in). |
| Soft-delete prune with audit | Stable | Tombstone-based pruning. `memory_prune` tool removes soft-deleted records with audit trail. |
| MCP Streamable HTTP (port 8100) | Stable | Native MCP server with Streamable HTTP transport. Tools: `create_memory`, `search_memory`, `memory_prune`. |
| Clavis key masking | Stable | API keys masked in logs. Auto-rotation support. |
| Provider router local URIs | Stable | Local model URIs resolved correctly in provider router. |

## XTSP Integration Tests

All 7 XTSP end-to-end tests pass:
- `xtsp_fat_search`, `xtsp_page_in`, `xtsp_dedup`, `xtsp_full_flow`, `xtsp_persist`, `xtsp_prune`, `xtsp_token_savings`

See `tests/xtsp/` for the complete integration test suite.
## Maloca V1 Integration (Ola 15) — v0.13.0

| Surface | Status | Notes |
|---|---|---|
| Unified Axum router | Stable | `v1_maloca_router` in `src/server/maloca/mod.rs`, merged into the live daemon (`src/cli/server.rs`). |
| Ecosystem App Registry | Stable | `GET /v1/maloca/registry[/{app_id}]`, ETag-cached. |
| Alignment audit | Stable | `GET /v1/maloca/alignment[/goals]` — GOAL.md compliance. |
| Unified backlog | Stable | `GET /v1/maloca/backlog/unified|summary` — multi-repo aggregation, TTL cache. |
| <a name="maloca-model-router"></a>Model Router | Unsupported | `/v1/maloca/models/*` return 501. Use `/v1/providers` instead. |
| HumanChallenge engine | Stable | `POST challenges/generate|answer`, `GET list|stats`. |
| Panel UI tabs | Stable | Registry / Goals / Backlog / Challenges / Models in `panel-ui/src/maloca/MalocaView.tsx`. |

**Model Router unsupported contract.** `POST /v1/maloca/models/infer`, `GET /v1/maloca/models/list` and `GET /v1/maloca/models/health` all answer `501 Not Implemented`. `POST /v1/maloca/models/infer` needs `Authorization: Bearer <token>` like the other authenticated API routes (without it the auth middleware answers `401` first). The JSON body has five fields:

| Field | Value |
|---|---|
| `status` | `"unsupported"` |
| `feature` | `"maloca-model-router"` |
| `route` | the requested path, e.g. `"/v1/maloca/models/infer"` |
| `use_instead` | `"/v1/providers"` |
| `docs` | `"docs/FEATURE_STATUS.md#maloca-model-router"` |

Verified by `test_maloca_http_e2e` (5/5), `test_hc_e2e` (1/1), `maloca-core` unit suite (59/59) and the backoffice E2E `e2e_maloca_flow.spec.ts` (4/4).

### Definition Of Core Readiness (Baseline Gate)
- One canonical server contract for CLI, HTTP, MCP (`stdio` + Streamable HTTP), panel, and smoke scripts.
- Token, workspace, and storage isolation reproducible without a running daemon (`xavier mcp`, `xavier code scan`).
- Release smoke passes across Linux, macOS, and Windows without manual patching.
- Public docs describe the verified product surface rather than retired crates or aspirational plans.
