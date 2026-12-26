# Xavier Architecture

- **Last updated:** `2026-12-25`
- **Current workspace version:** `1.4.0` (`ADR-056` core scope active)
- **License:** `AGPL-3.0` (commercial licensing via `Xavier-Commercial-1.0`)
- **Architectural references:** [`ADR-056 (Core Scope & Retirement of Unused Crates)`](adr/ADR-056-core-scope.md), [`ADR-019 (Plugin-First Boundary)`](adr/ADR-019-plugin-first-boundary.md).
- **Implementation status:** [`docs/FEATURE_STATUS.md`](FEATURE_STATUS.md).
- **Stack:** Rust (`1.95+`, edition `2021`) · SQLite + `sqlite-vec` + FTS5 · Tree-sitter AST · Axum HTTP/WS + MCP `2026-07-28` · React 19 + Tailwind v4 + Tauri v2 (`panel-ui/`).

## 1. Runtime Modules (`src/`)

### Core Scope (`ADR-056`)
```text
src/
├── cli/           — CLI subcommands (`http`, `mcp`, `code`, `audit`, `remediate`, `backup`, `config`)
├── codebase/      — Code-graph integration (Tree-sitter AST, call chains, blast radius; stays in-process)
├── context/       — Progressive disclosure, checkpoints, skill controller
├── embedding/     — Local Ollama (default), OpenAI, optional ONNX/GLLM providers
├── health/        — `/health`, `/readiness`, WAL checks, subsystem capability reporting
├── keystore/      — Keyring and at-rest key management
├── memory/        — `VecSqliteMemoryStore`, encrypted-at-rest (`XRK1`), quarantine, hybrid search, graph hops
├── notifications/ — SQLite-backed notification persistence and delivery channels
├── observability/ — Structured logging, panic hook, metrics
├── pageindex_glue/— Integration layer for `xavier-pageindex`
├── retrieval/     — `HybridRetrievalPipeline`, RRF, `LexicalWindowReranker`
├── search/        — Search hooks, RRF fusion, HTTP/deterministic HyDE, reranker
├── security/      — Clearance levels, prompt-injection guard, secret redaction, egress guards
├── server/        — Axum REST (`:8006`), MCP Streamable HTTP (`:8100`) & Stdio, Panel assets
├── session/       — Session persistence, export/import, compaction
├── settings/      — Canonical runtime config loader
└── storage/       — SQLite WAL pragmas, connection manager, migrations
```

### Non-Core Product Modules Still In-Tree (Candidates for Extraction/Redesign per `ADR-056`)
Modules still present inside `src/` that fall outside the lean core and are scheduled to move to separate HTTP/MCP services or be redesigned on top of core primitives: `mesh/`, `espacio/`, `agents/` (swarm/multi-spawn/hormer), `data_commons/`, `market_v2/` (actively developed; not archived), `telecom/`, `maloca/`, `auth2/`, `enterprise/`, `coordination/`, `wiki/`, `chronicle/`, `training/`, `humanchallenge/`, `auto_improvement/`, `consolidation/`, `tgd/`, `governance/`, `billing/`, `telegram/`, `drive/`, `polygon_anchor/`.

## 2. Multi-Crate Workspace (`crates/` + `code-graph/`)

Xavier is organized as a multi-crate Cargo workspace (20 workspace members: 12 crates in `crates/` plus `code-graph` and 7 language parsers; 4 additional optional crates live in `crates/` under `[workspace].exclude` as path dependencies):

- **Core Runtime Crates (always linked):** `xavier-crypto`, `xavier-core-logic`, `xavier-retrieval`, `xavier-auth-guard`, `xavier-ports`, `code-graph`.
- **Audit & Remediation Crates (`v1-audit`, in `ci-safe`/`release-safe`):** `xavier-audit`, `xavier-audit-bridge`, `xavier-remediation`.
- **Optional / Supporting Workspace Crates:** `xavier-pageindex` (`pageindex` in `default`/`release-safe`), `xavier-market` (`market-v2`, active), plus standalone crates `xavier-wasm` and `xavier-vpack`.
- **Excluded Optional Product Crates (path dependencies via feature flags):** `xavier-embed-ort` (`embed-native`), `xavier-adapter-chain` (`chain-bridge`/`market-v2`), `xavier-adapter-remote` (`byo-remote`), `xavier-training-studio` (`experimental-training`).
- **Opt-In Backends & Integrations (disabled in `default` and `release-safe`):** `postgres` (`sqlx` Postgres store & BYO `ProfileVault`), `telegram` (`teloxide`, keeps duplicate `reqwest 0.12` out of release binaries), `chronicle` (`pulldown-cmark` & `xavier chronicle`), and `mesh` (`iroh` QUIC + `mdns-sd` LAN discovery).

## 3. Hexagonal Boundaries, Memory & Retrieval

Xavier follows a hexagonal (ports and adapters) dependency rule — **Entry Points (CLI / HTTP / MCP) → Inbound Adapters (`src/adapters/inbound/`) → Ports (`src/ports/`) → Domain & App Services (`src/domain/`, `src/app/`) → Outbound Adapters (`src/adapters/outbound/`)**.

### Memory Store Backends & Adaptive Layers
- **Storage backends (`MemoryBackend`):** `Vec` (default, SQLite + `sqlite-vec` + FTS5 + entity graph), `Sqlite` (plain ACID SQLite without vectors), `File` (JSON file persistence), and `Memory` (in-memory store for testing).
- **Adaptive retrieval layers (`src/retrieval/`):** Working memory (active session context), Episodic memory (session history and threads), and Semantic memory (long-term concepts and `EntityGraph` relations), fused with weighted Reciprocal Rank Fusion (RRF, default `k=60`, weights `vector: 0.40`, `fts: 0.35`, `kg: 0.25`).
- **Search hooks (`src/search/hooks.rs`):** `HookRegistry` supports pre-query hooks (query expansion, HyDE, intent classification) and post-query hooks (reranking, filtering).

### Embedding Pipeline
Controlled by `XAVIER_EMBEDDING_PROVIDER_MODE`:
- **`local`:** Local OpenAI-compatible or Ollama endpoint (e.g. `nomic-embed-text` / `embeddinggemma` at 768d, `all-minilm` at 384d, `qwen3-embedding` at 1024d).
- **`cloud`:** OpenAI-compatible cloud endpoint (`text-embedding-3-small` at 1536d, `text-embedding-3-large` at 3072d) using `XAVIER_EMBEDDING_API_KEY` or `OPENAI_API_KEY`.
- **`disabled`:** Keyword-only (BM25/FTS5) search without vector embeddings.
- When both local and cloud configurations are present, Xavier configures a primary + fallback embedder chain automatically.

### Security Layer (`src/security/`)
Inputs across HTTP, CLI, and MCP entry points pass through `SecurityService` multi-layer scanning: prompt-injection phrase detection, Unicode homoglyph checks, mixed-encoding evasion analysis, heuristics, threat categorization, canary token detection, high-entropy secret redaction, and path-traversal guards.

## 4. Feature Maturity

See [Runtime wiring by layer](FEATURE_STATUS.md#runtime-wiring-by-layer), [SRS Architecture Map](SRS/ARCHITECTURE.md), and [GitCore Architecture Decisions](../.gitcore/ARCHITECTURE.md).
