# Xavier Feature Status

- **Last updated:** 2026-12-22
- **Current workspace version (`Cargo.toml` / `panel-ui` / `src-tauri`):** `1.3.0` (`main` published `2026-12-19`; `v1.4.0` Fase 9 + Fase A1 in progress on `integrate/v1.4-fase9-live-semantic`; `release/0.2.x` frozen at `0.2.32`)
- **Historical baseline:** [`docs/plans/IMPLEMENTATION-AUDIT_2026-10-28.md`](plans/IMPLEMENTATION-AUDIT_2026-10-28.md)

> **What the ledger covers:** the summary below is generated from `.gitcore/features.json`, which is promoted only by the Ledger Promoter. It does not cover the 15 Core v1 crates or their runtime wiring; see **Runtime wiring by layer** for those.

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
| **Production Core** (`default` / `release-safe`) | HTTP, CLI, MCP and panel | Quarantine and on-disk backup verification are implemented for `v1.4.0`; the 3/3 release matrix is pending. Graph hops do not match encrypted memories. |
| `v1-audit` (in `release-safe`) | CLI `audit` / `remediate` and 4 read-only MCP tools | `xavier-audit-semantic` is linked by the flag but not used from `src/`. |
| `v1-mesh` | Not connected | `xavier-transport-iroh` mocks peers in memory. The real QUIC transport is `src/mesh/iroh_transport.rs`, under the `mesh` feature. |
| `v1-spaces` | Not connected | `xavier space` exists and runs on `src/espacio/`, not on this crate. |
| `v1-vault` | Not connected | 2-of-3 Shamir exists in `src/node_identity/shamir.rs`; the crate adds M-of-N. |
| `v1-ffi`, `v1-decision`, `v1-cortex`, `v1-cognitive`, `v1-runtime` | Not connected | Crates with unit tests only. |
| **Opt-in / experimental** (`market-v2`, `chain-bridge`, `byo-remote`, `embed-native`, `local-gllm`, `post-quantum`, `data-commons`, `dao-evm`, `experimental-*`) | Behind their own flags | Not part of `default` or `release-safe`. |

## Current Surface Status (`v1.3.0` / `v1.4.0-dev`)

| Surface | Current status | Notes |
|---|---|---|
| HTTP health/readiness | Stable | `/health` and `/readiness` work correctly. Several deferred routes still return `501 NOT_IMPLEMENTED` (e.g. `/v1/maloca/models/*`, HTTP master key export/import, headless agent stubs, spaces encryption, Clavis proxy). |
| HTTP memory add/search/stats | Stable | Authenticated memory write and search work. Fase A1 adds quarantine exclusion across hybrid search, graph hops, `search`, `list_filtered`, and `load_workspace_state`. Known gap: graph hops do not match encrypted memories. |
| Canonical runtime config | Stable | `config/xavier.config.json` is canonical for non-secret config; `.env` is reserved for secrets and credentials. |
| CLI (`xavier`) | Stable | Includes HTTP client commands, `audit`/`remediate` (`v1-audit`, promoted to `release-safe`), `wiki`, `node`/`nodes`, `space`. `xavier space lock` remains a stub until Fase 10. |
| MCP (`stdio` + Streamable HTTP) | Stable | **Protocol `2026-07-28`** (`src/server/mcp/session.rs:22`) with result envelope and `Origin` validation. Modular tool registries: `tools_core`, `tools_memory`, `tools_context`, `tools_secrets`, `tools_expert`, `tools_wiki`, `tools_pageindex` (`pageindex`), `tools_audit` (`v1-audit`, 4 read-only tools), `telecom_tools` (`experimental-telecom`). |
| Panel UI & Tauri Desktop | Stable | React 19, Tailwind v4, Vite 8, Tauri v2 (`panel-ui/`, synced at `1.3.0`). 5 Playwright auth tests still marked `fixme` (#2547); full programmatic agent configurability still in progress. |
| Windows Installers (Inno + WiX) | Stable | Both `XavierSetup.exe` (Inno Setup) and `XavierInstaller.msi` (WiX) ship via `.github/workflows/release.yml`. macOS `.dmg` installer pending (CLI tarball ships). |
| Workspace/storage isolation | Stable | `XAVIER_WORKSPACE_DIR` / `XAVIER_DATA_DIR` isolate runtime cleanly. |
| Public docs alignment | **Aligned (`2026-12-23`)** | `README.md`, `CHANGELOG.md`, `MCP_CONTRACT.md`, `ARCHITECTURE.md`, `KNOWN_ISSUES.md`, `PUBLIC_LAUNCH_CHECKLIST.md`, and `FEATURE_STATUS.md` reconciled against `v1.3.0` / `v1.4.0-dev`. |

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

## WAVE-3 Enterprise Mesh + Clearance Hardening (2026-08-31) — 10/10 verified

| # | Delta | File | Estado | Tests |
|---|-------|------|--------|-------|
| 3.01 | Mesh libp2p gossipsub + NAT | REMOVED | stable | None |
| 3.02 | Clearance 6 levels + redaction middleware | `src/security/clearance.rs` | stable | `test_redact_middleware` |
| 3.03 | Groups/ACL + audit trail | `src/security/groups.rs` | stable | `audit_trail` |
| 3.04 | Clavis KeyLeaseManager + on_task_start | `src/clavis/manager.rs` | stable | 4 tests |
| 3.05 | Vault hardening anti-exfil + MCP + lease dashboard | `src/secrets/lending.rs` | stable | `AntiExfilDetector`, `leases_list_contract_exposes_lease_id_and_never_the_token` |
| 3.06 | CodeGraph SnippetWriteThrough unified | `src/memory/snippet_writethrough.rs` | stable | 4 tests |
| 3.07 | RAG hybrid RRF + reranker + HyDE | `src/search/rerank.rs` | stable | `test_rag_*` |
| 3.08 | Knowledge graph consolidation + belief decay | `src/memory/entity_graph/mod.rs` | stable | `test_knowledge_*` |
| 3.09 | WASM xavier-wasm crate + XenBench | `crates/xavier-wasm/` | stable | 4 tests |
| 3.10 | Docs SRS 46→52 + harness | `docs/SRS/REQUIREMENTS.md`, `.gitcore/features.json` | verified | `cargo check` 0 |

Features: 46→52 (4 promotions 55→75 + 6 new 75-100). Progress 88.27% → 100% after WAVE-4.

See `docs/ARCH_WAVE3.md`.

## WAVE-4 Mesh + IVN + Training + Curation (2026-08-31) — 10/10 verified 100%

| # | PR | Feature | Estado | Isla disjunta |
|---|----|---------|--------|---------------|
| 4.01 | #1766 | feat-training-datasets-api — datasets REST + train/eval splits JSONL | stable 100% | `src/data_commons/training.rs`, `src/adapters/.../training.rs` |
| 4.02 | #1758 | feat-mini-experts — on-demand local models registry | stable 100% | `src/data_commons/mini_experts.rs` (ya estaba en main) |
| 4.03 | #1754 | feat-mesh-service-network — INTERNAL publish/consume + PII exclusion | stable 100% | `src/mesh/mesh_service.rs` |
| 4.04 | #1753 | feat-mesh-private-wallet — cross-wallet isolation | stable 100% | `src/mesh/private_mesh.rs` |
| 4.05 | #1756 | feat-human-curation — approve/classify + history | stable 100% | `src/data_commons/curation.rs` |
| 4.06 | #1765 | feat-issue-context-packager — auto GitHub issue → context pack | stable 100% | `src/codebase/issue_context.rs` |
| 4.07 | #1767 | feat-store-path-hierarchy — preserve full store path hierarchy | stable 100% | `src/memory/store.rs` |
| 4.08 | #1759 | feat-ivn-karma — Karma rewards, sanctions, reputation | stable 100% | `src/data_commons/ivn.rs`, `src/adapters/.../ivn.rs` |
| 4.09 | #1755 | feat-wasm+rag — IndexedDB real web-sys + RAG RRF | stable 100% | `crates/xavier-wasm/` + `src/search/rerank.rs` |
| 4.10 | #1757 | feat-mesh+clearance — libp2p gossipsub wire + E2E | planned | `src/mesh/maturity.rs` (reports libp2p unavailable) + `src/security/clearance.rs` |

Verification WAVE-4 (2026-08-31):
- `CARGO_TARGET_DIR=target cargo check --all-targets` 0 (incl. fix `IvnEngineStore::derive(Default)` clippy)
- `CARGO_TARGET_DIR=target cargo clippy -- -D warnings` 0
- `cargo fmt --check` 0
- `cargo test --package xavier --lib --features ci-safe` 2009 passed, 2 ignored, 0 failed
- `cargo test -p xavier-wasm` 4 passed
- `cargo test -p code-graph --lib` 81 passed
- `cargo test -p xavier-core-logic --lib` 24 passed
- `pnpm --filter xavier-panel-ui run build` 0 (vite 8.0.16)
- `.gitcore/features.json` 52/52 stable 100%, 0 open PRs, 0 open wave-4 issues

Duplicados cerrados: #1763, #1764 (superados por PRs de WAVE-4 con islas disjuntas).
Harness: `~/.hermes/skills/xavier-jules-wave/SKILL.md` v1.0 (template canónico Rust 11 secciones)

## Historical Snapshot (WAVE-4 — 2026-08-31, Archived)

> Preserved for historical traceability only. Superseded by the sections above. The earlier `52/52 stable 100%` figure only covered the initial WAVE-4 baseline before `0.2.x` expansion and the 15 Core v1 crates.

### Definition Of `1.0` (Baseline Gate)
- One canonical server contract for CLI, HTTP, MCP, panel, and smoke scripts.
- Token and port behavior documented and consistent.
- Release smoke passes without manual patching.
- Workspace and storage isolation reproducible.
- Public docs describe the real product surface rather than aspirational plans.
