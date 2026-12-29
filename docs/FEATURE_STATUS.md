# Xavier Feature Status

- **Last updated:** 2026-12-29
- **Current workspace version (`Cargo.toml` / `panel-ui` / `src-tauri`):** `1.4.2` (`main` includes `v1.4` remediation `#4349`, unified `AddMemoryService` `#4494`/`#4527`/`#4529`, `memory_service` `#4500`/`#4528`/`#4534`, `MemorySearchCoordinator` `#4507`/`#4530`/`#4531`, and `ADR-056` Phase B1–B4 cuts `#4364`, `#4367`, `#4368`, `#4532` `maloca` opt-in, `#4533` `governance` opt-in, `#4535` `data_commons`/`polygon_anchor` opt-in, `#4537` dead `501` removal; `release/0.2.x` frozen at `0.2.32`)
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
| **Opt-in gated non-core modules** (`maloca`, `data_commons`, `governance`, `polygon_anchor`, `humanchallenge`, `market-v2`, `telecom`, `training`, `telegram`, `postgres`, `chronicle`, `mesh`) | Excluded from `default` and `release-safe` behind opt-in Cargo features (`maloca`, `data-commons`, `market-v2`, `experimental-*`, `telegram`, `postgres`, `chronicle`, `mesh`) | Compiled only when explicitly requested (`xavier-market` / `src/market_v2` remains active). |
| **Remaining in-tree non-core modules** (`espacio`, `agents/swarm`, `auth2`, `enterprise`, `billing`, `drive`, `wiki`) | Still linked in `src/` | Scheduled per `ADR-056` for staged extraction into separate HTTP/MCP services or redesign on top of Core primitives. |

## Current Surface Status (`v1.4.2` + `ADR-056` Core)

| Surface | Current status | Notes |
|---|---|---|
| HTTP health/readiness | Stable | `/health` and `/readiness` work reliably. Remaining non-core stubs return explicit `501 NOT_IMPLEMENTED` (unconfigured OAuth providers, HTTP master key export/import, headless agent/tool stubs, Clavis proxy/admin). `/v1/maloca/models/*` and unmounted `headless_memory_*` stubs were retired (`#4532`, `#4537`). |
| HTTP memory add/search/stats | Stable | Authenticated memory write, hybrid BM25+vector+RRF search, HTTP HyDE with deterministic fallback, quarantine exclusion across all search/reconcile paths, and graph hops on encrypted memories. |
| Canonical runtime config | Stable | `config/xavier.config.json` is canonical for non-secret config; `.env` is reserved for secrets and credentials. |
| CLI (`xavier`) | Stable | Includes `http`, `mcp`, `code scan/reindex` (standalone without daemon), `audit`/`remediate` (`v1-audit`), `wiki`, `node`/`nodes`, `space`. `xavier space lock` remains a stub. |
| MCP (`stdio` + Streamable HTTP) | Stable | **Protocol `2026-07-28`** (`src/server/mcp/session.rs:22`) with result envelope and `Origin` validation. Standalone `xavier mcp` indexes the current repo in the background and lists only usable tools. Modular registries: `tools_core`, `tools_memory`, `tools_context`, `tools_secrets`, `tools_expert`, `tools_wiki`, `tools_pageindex`, `tools_audit` (`v1-audit`), `telecom_tools` (`experimental-telecom`). |
| Panel UI & Tauri Desktop | Stable | React 19, Tailwind v4, Vite 8, Tauri v2 (`panel-ui/`, synced at `1.4.2`, 557/557 Vitest passing). 5 Playwright auth tests remain `fixme` (`#2547`). |
| Windows Installers (Inno + WiX) | Stable | Both `XavierSetup.exe` (Inno Setup) and `XavierInstaller.msi` (WiX) ship via `.github/workflows/release.yml`. macOS `.dmg` installer pending (CLI tarball ships). |
| Workspace/storage isolation | Stable | `XAVIER_WORKSPACE_DIR` / `XAVIER_DATA_DIR` isolate runtime, conversations, and self-management state cleanly. |
| Public docs alignment | **Aligned (`2026-12-29`)** | Reconciled against `ADR-056` Phase B4 (`maloca`, `governance`, `data_commons`, `polygon_anchor` opt-in) and current codebase; obsolete historical plans and retired route rows removed. |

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
## Maloca V1 Integration (Opt-in `--features maloca`, ADR-056 B4)

| Surface | Status | Notes |
|---|---|---|
| Unified Axum router | Opt-in (`maloca`) | `v1_maloca_router` in `src/server/maloca/mod.rs`, mounted only when compiled with `--features maloca` (`#4532`). |
| Ecosystem App Registry | Opt-in (`maloca`) | `GET /v1/maloca/registry[/{app_id}]`, ETag-cached. |
| Alignment audit | Opt-in (`maloca`) | `GET /v1/maloca/alignment[/goals]` — GOAL.md compliance. |
| Unified backlog | Opt-in (`maloca`) | `GET /v1/maloca/backlog/unified|summary` — multi-repo aggregation, TTL cache. |
| <a name="maloca-model-router"></a>Model Router | Retired (`#4532`) | `/v1/maloca/models/*` 501 stubs were removed (`src/server/maloca/model_routes.rs` deleted). Use `/v1/providers` instead. |
| HumanChallenge engine | Opt-in (`maloca` + `experimental-humanchallenge`) | `POST challenges/generate|answer`, `GET list|stats`. |
| Panel UI tabs | Optional | Registry / Goals / Backlog / Challenges / Models in `panel-ui/src/maloca/MalocaView.tsx`. |

### Definition Of Core Readiness (Baseline Gate)
- One canonical server contract for CLI, HTTP, MCP (`stdio` + Streamable HTTP), panel, and smoke scripts.
- Token, workspace, and storage isolation reproducible without a running daemon (`xavier mcp`, `xavier code scan`).
- Release smoke passes across Linux, macOS, and Windows without manual patching.
- Public docs describe the verified product surface rather than retired crates or aspirational plans.
