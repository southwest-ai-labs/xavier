# Historical Waves, Issues, and Chronicles Summary

**Date**: 2026-12-26
**Scope**: Consolidated durable architectural takeaways and milestone outcomes from 132 unreferenced historical wave, issue, and chronicle files pruned from `.gitcore/waves/`, `.gitcore/issues/`, `.github/issues/`, and `.gitcore/chronicles/`.

> **Note**: Canonical specifications (`docs/SRS/REQUIREMENTS.md`, `docs/features/specs/`), active ADRs (`docs/adr/`), and actively referenced wave/chronicle documents (`.gitcore/waves/wave-26/issue-01.md`, `.gitcore/waves/wave-29/issue-01..10.md`, `.gitcore/waves/wave-pageindex/issue-15-followup-vector-leg.md`, and `.gitcore/chronicles/2026-11-14-wave-22-and-jules-decommission.md`) remain in place as primary sources of truth.

---

## 1. Wave 29 — Observability Honesty (Closed 2026-09-27)

- **Outcome**: All 10 observability-honesty features (`feat-health-truth`, `feat-mcp-health-honesty`, `feat-guardian-truth`, `feat-skill-dispatch-confidence`, `feat-doctor-bounded`, `feat-improve-bounded`, `feat-cli-health-stats-parity`, `feat-codegraph-dump-path`, `feat-memory-write-integrity`, `feat-e2e-observability-contract`; REQ-066..075) shipped and merged.
- **Durable Engineering Lessons**:
  1. **Shared Cargo target directories across git worktrees can cause false test verification**: test binaries (`xavier-<hash>`) collide across worktrees if Cargo skips recompilation. Always verify `Compiling xavier ... (<worktree>)` in logs or use isolated `CARGO_TARGET_DIR` per worktree.
  2. **Run Clippy under both default and `ci-safe` feature sets**: `cfg`-gated lints (e.g., `redundant_async_block` around `#[cfg(test)]`) may appear only under default features used by `.husky/pre-commit`.
  3. **Hermetic E2E tests**: test harnesses spawning `xavier http` must pin `XAVIER_HOME`, `XAVIER_STATE_DIR`, `XAVIER_DATA_DIR`, and `cwd` inside a temporary directory so they never mutate the developer's `~/.xavier` state or encrypted `auth.db`.
  4. **Follow-up security note**: `POST /code/dump` and `/code/load` require explicit permission checks and path containment (`#2580`).

---

## 2. Wave PageIndex — Tree-Reasoning Retrieval (ADR-036, Closed 2026-09-29)

- **Outcome**: Shipped all 14 core issues (`feat-pageindex-tree-core`, `feat-pageindex-pdf`, `feat-pageindex-hybrid`; REQ-080..084), adding `xavier-pageindex` with Markdown, plain-text, legal, and PDF tree builders, SQLite WAL tree storage, HTTP `/v1/pageindex/*` routes, MCP `tools_pageindex.rs`, and hybrid retrieval gating.
- **Durable Architectural Takeaways**:
  - Boundary pages may be shared between sibling tree nodes (`test_tree_validate_allows_shared_boundary_page`).
  - PDF ingestion uses a cascade: `lopdf` outline bookmarks → runtime-bound `pdfium` (6996) layout heading detection with glyph-level line rebuild, overprint deduplication, and running-header/page-number filtering → optional LLM ToC fallback.
  - PDFs with an empty user password open cleanly rather than failing as encrypted.
  - Shared state (`src/pageindex_glue/state.rs`) serves both MCP and HTTP `pageindex_search` without duplicating index state.
  - Follow-up vector-leg planning remains preserved at [`.gitcore/waves/wave-pageindex/issue-15-followup-vector-leg.md`](../../.gitcore/waves/wave-pageindex/issue-15-followup-vector-leg.md).

---

## 3. Wave Brain-2 (Olas 32 & 33) — Living Knowledge Engine

- **Architecture**: Evolved Xavier from stateless vector retrieval toward a compiled Markdown knowledge base (*Living Wiki / Second Brain*):
  - **Foundation (Ola 32)**: Windows `PATH` unquoting in sidecars (preventing Win32 error 123), deterministic `CodeGraphDB` loading in MCP, storage unification under `LocalAppData\xavier` on Windows, `project_root` preservation in CodeGraph SQL queries, debounced AST filesystem watcher, Git `HEAD` delta auto-sync, and core wiki schema/compiler/chronicle-log/catalog modules.
  - **Graph & Governance (Ola 33)**: Elevated Markdown parser, bi-directional wikilink graph, privacy-preserving code-doc symbol linking, LLM contradiction reconciliation (replacing conflicting facts instead of concatenating them), wiki consistency linter, stale concept pruner, compiled project dossiers (filtering out terminal/cron noise), MCP/CLI wiki tools, unified ZSTD-compressed SQLite container, and VRAM-resident graph retrieval exploration.

---

## 4. Waves 26 & 27 — P2P Encrypted Telecom Mesh & UI

- **Backend (Wave 26)**: Binary wire framing, secure P2P session handshakes, DHT routing mesh, direct and group encrypted rooms, autonomous agent responders, RBAC/case clearance gates, zero-knowledge chunked file transfer, Axum REST/WebSocket gateway, MCP telecom tools, SQLite telecom ledger, and multi-node E2E simulation. (Wave 26 issue 01 remains preserved at [`.gitcore/waves/wave-26/issue-01.md`](../../.gitcore/waves/wave-26/issue-01.md).)
- **Frontend, Operations & Hardening (Wave 27)**: Panel UI views (`TelecomHubView`, `DirectChatView`, `GroupRoomView`, `PeerDiscoveryCard`, `ClearanceBadge`, `FileTransferDrawer`, `TelecomAuditTrailView`, `VoiceNotePlayer`, OTR ephemeral toggle, WebSocket/room/agent hooks), Vitest & accessibility audits, CLI/MCP extensions, Prometheus metrics, per-Ed25519-wallet sliding-window rate limiting, STUN/UDP NAT traversal, Zstd frame compression (>1 KB), 50-client concurrency stress tests, packet fuzzing, 10 MB file transfer E2E, and ChaCha20-Poly1305 benchmarks.

---

## 5. Cloud & Multi-Device Milestones (Obsidian, Cloudflare Edge, v0.9/v1.0 Readiness)

- **Wave Obsidian & Cloud Node (2026-09-03)**: Shipped Obsidian Markdown vault import/export with YAML frontmatter and `#tags`, interactive wikilink note viewer (`PUT /v1/memories/{id}`), and offline Browser Sandbox mode in `panel-ui` for Cloudflare Pages visitors without a local daemon.
- **Cloudflare Distributed Memory & Edge Verification (2026-11-02)**:
  - Verified remote MCP Streamable HTTP gateway over Cloudflare Tunnel (`xavier-mcp.swal.network/mcp`) with `XAVIER_ALLOWED_ORIGINS` and `XAVIER_ALLOWED_HOSTS` allowlists (`src/server/mcp/auth.rs`).
  - Verified client-side encrypted Cloudflare R2 backups (`XCB1` format, Argon2id + AES-256-GCM): 42,878 records across 5 workspaces (73.50 MiB in 34 packs), 34/34 verified via `xavier cloud verify --deep`, staying well within Cloudflare free-tier quotas.
- **Pre-1.0 Stabilization & Audit (v0.9.0-rc1, 2026-11-23)**:
  - Audited P2P telecom, safe file sandbox, context sharing, and DAO governance; identified that `mesh_network_routes.rs` needed mounting in `src/cli/server.rs` and aligned DAO vote enum casing between frontend (`lowercase`) and Axum (`PascalCase`).
  - Tracked v1.0 stabilization backlog: unifying CLI/HTTP/MCP/panel runtime contracts, removing insecure `dev-token` defaults, centralizing config/secrets, and enforcing reproducible storage isolation.

---

## 6. Other Consolidated Feature Waves & Tech-Debt Notes

- **Wave Skill Injection (`wave-skill-injection`)**: Scanned canonical skill stores, added local-embedding semantic skill ranking, integrated skill context fusion into sessions, and exposed MCP skill dispatch tools.
- **Wave Theme (`wave-theme`)**: Introduced multi-theme CSS token engine, bordered icon primitives, Appearance settings view, adaptive studio app shell, quick theme switcher, responsive PWA/desktop windowing, and automated theme test suite.
- **RTK Integration (`rtk-wave`)**: Planned 1-click RTK kernel proxy setup in Panel UI and indexing failed shell command traces into memory.
- **Ola 6 (`wave-next`)**: Early specs for embeddings export, E2EE identity wallet, context regeneration engine, and MCP Tools v2.
- **Security & Deprecation Records**:
  - **RUSTSEC-2026-0543 (`chrono` → `jiff`)**: Tracked workspace-wide migration away from unmaintained `chrono` across `xavier`, `xavier-core-logic`, `xavier-crypto`, `xavier-wasm`, and `code-graph`.
  - **Legacy Agents → Skills Migration**: Deprecated legacy VS Code `.github/agents/` and `.github/prompts/` in favor of framework-agnostic modular skills (`skills/` and `~/.hermes/skills/`).
  - **Retired `cortex` Draft**: Removed `.github/issues/TASK_refine-cortex-rag-system-and-documentation.md`, an early placeholder that retained the retired `cortex` project name in its filename while referring to Xavier in its body.

---

## 7. Wave 12 — Stabilization Architecture

- **Outcomes (Issues 12.01–12.09)**:
  - **Dynamic Embedding Probing & Fallbacks**: Replaced hardcoded `embeddinggemma` assumptions with runtime model resolution (`XAVIER_EMBEDDING_MODEL`) and startup/dispatch probing (`configured model → probed Ollama model → degraded state`), eliminating 100% CPU retry loops when a model is absent.
  - **Session Sync Backoff**: Added exponential backoff and circuit breaking to `SessionSyncTask` (`src/tasks/session_sync_task.rs`) to stop tight self-invocation error loops.
  - **Alert Deduplication**: Added fingerprint-based alert suppression (`src/alerts.rs`) with a **60-second suppression window** to prevent event-bus and UI alert floods.
  - **Indexing, Diagnostics & Build Target Hygiene**: Validated embedding dimensions dynamically (768d / 1024d) in `src/memory/`, expanded `xavier doctor` and health probes to report idle CPU, alert queue length, and fallback state, and standardized persistent disk-backed Cargo target caches to avoid `tmpfs` OOM/disk exhaustion.
- **Health Baseline**: Idle CPU `<2%`, idle alert queue `0`, embedding provider `healthy`.

---

## 8. Wave 20 — Local Host Deploy Runbook (`scripts/deploy-local-xavier.sh`)

- **Purpose**: Rebuilds and redeploys the local systemd user service (`xavier.service`) with local embedding support (`cargo build --release --features local-gllm,v1-deferred-routes`; avoid `ci-safe` for host deploys and do not wipe the warm persistent target cache).
- **Automated Deploy**:
  ```bash
  [XAVIER_REPO=/path/to/repo] bash scripts/deploy-local-xavier.sh [--skip-build]
  ```
  - Serializes build+install via flock, backs up `~/.local/bin/xavier` and `~/.config/systemd/user/xavier.service.d/zzz-embeddings-ollama.conf` (if present), retains the previous binary for `scripts/guardian/local-watchdog.sh`, installs the new binary, restarts `systemctl --user restart xavier.service`, runs the `GET http://127.0.0.1:8006/health` gate, and rolls back automatically on failure. Logs write to `/tmp/xavier-deploy-<stamp>.log`.
- **Manual Rollback**:
  Use atomic `mv` (not direct `cp` over a running binary, which fails with `ETXTBSY` when `xavier mcp` holds it open):
  ```bash
  cp ~/.local/bin/xavier.bak-<stamp> ~/.local/bin/xavier.new-rollback
  mv -f ~/.local/bin/xavier.new-rollback ~/.local/bin/xavier
  # Restore drop-in backup if present:
  cp ~/.config/systemd/user/xavier.service.d/zzz-embeddings-ollama.conf.bak-<stamp> \
     ~/.config/systemd/user/xavier.service.d/zzz-embeddings-ollama.conf
  systemctl --user restart xavier.service
  ```
- **Verification**: Check `curl -s -o /dev/null -w "%{http_code} %{time_total}\n" http://127.0.0.1:8006/health`, `curl -s http://127.0.0.1:8006/memory/stats`, and note that `XAVIER_TOKEN` is enforced by the deployed binary.

