# Xavier Architecture

- **Last updated:** `2026-12-22`
- **Current workspace version:** `1.3.0` (`v1.4.0` in progress on `integrate/v1.4-fase9-live-semantic`)
- **Architectural references:** [`docs/SWAL/v1-plan/ADR-055-XAVIER-OS-V1-KERNEL.md`](SWAL/v1-plan/ADR-055-XAVIER-OS-V1-KERNEL.md), [`RFC-001`](SWAL/v1-plan/RFC-001-MULTIPROTOCOL-RUST-WORKSPACE.md), [`SPEC-002`](SWAL/v1-plan/SPEC-002-BOVEDA-ESPACIOS-CORTEX.md), [`SPEC-003`](SWAL/v1-plan/SPEC-003-AUDITORIA-DE-LA-INFORMACION.md).
- **Implementation status:** [`docs/FEATURE_STATUS.md`](FEATURE_STATUS.md).
- **Stack:** Rust (`1.95+`, edition `2021`) · SQLite + `sqlite-vec` + FTS5 · Tree-sitter AST · Axum HTTP/WS + MCP `2026-07-28` · React 19 + Tailwind v4 + Tauri v2 (`panel-ui/`).

## 1. Runtime Modules (`src/`)

```text
src/
├── adapters/      — Inbound HTTP handlers (including Clavis) & outbound adapters
├── auth2/         — Authentication, sessions, WebAuthn/TOTP, OAuth2
├── billing/       — Plan catalog v1 and billing CLI client
├── codebase/      — Code-graph integration (Tree-sitter AST, call chains, blast radius)
├── clavis/        — Provider-key vault (`~/.xavier/vaults/xavier-clavis/`)
├── cli/           — CLI subcommands (`http`, `mcp`, `audit`, `remediate`, `wiki`, `node`, etc.)
├── context/       — Progressive disclosure, checkpoints, skill controller
├── embedding/     — Local Ollama (default), OpenAI, optional ONNX/GLLM providers
├── enterprise/    — Multi-tenant core, RBAC, audit, rate limits, API keys
├── health/        — `/health`, `/ready`, WAL checks, subsystem capability reporting
├── memory/        — `VecSqliteMemoryStore`, encrypted-at-rest (`XRK1`), quarantine, hybrid search
├── mesh/          — Node identity, P2P mesh registry, replay store, Iroh transport glue
├── pageindex_glue/— Integration layer for `xavier-pageindex`
├── retrieval/     — `HybridRetrievalPipeline`, RRF, `LexicalWindowReranker`, HyDE
├── security/      — Clearance levels, prompt-injection guard, secret redaction
├── server/        — Axum REST (`:8006`), MCP Streamable HTTP (`:8100`) & Stdio, Panel assets
├── storage/       — SQLite WAL pragmas, connection manager, migrations
└── wiki/          — Living wiki graph, linting, and optional VRAM prototype
```

## 2. Multi-Crate Workspace (`crates/` + `code-graph/`)

Xavier is organized as a multi-crate Cargo workspace (29 crates in `crates/` plus `code-graph` and 7 language parsers):

- **Core Runtime Crates (always linked):** `xavier-crypto`, `xavier-core-logic`, `xavier-retrieval`, `xavier-auth-guard`, `xavier-ports`, `code-graph`.
- **Optional Core / Retrieval Crates:** `xavier-pageindex` (`pageindex` in `default`/`release-safe`), `xavier-embed-ort` (`embed-native`), `xavier-vpack` (`data-commons`/`post-quantum`), `xavier-market`, `xavier-adapter-chain`, `xavier-adapter-remote`, `xavier-training-studio`.
- **Core v1 Additive Crates (15 crates behind `v1-*` feature flags):**
  - **Wired end-to-end (`v1-audit`, in `release-safe`):** `xavier-audit`, `xavier-audit-bridge`, `xavier-remediation`. `xavier-audit-semantic` is linked by the flag but not used from `src/` yet.
  - **Crate logic implemented, runtime wiring scheduled for `v1.5.0`–`v1.6.0`:** `xavier-spaces` (`v1-spaces`), `xavier-net-router` + `xavier-transport-iroh` (`v1-mesh`), `xavier-social-vault` (`v1-vault`), `xavier-ffi` (`v1-ffi`), `xavier-v1-contracts` + `xavier-decision-engine` + `xavier-decision-ondevice` (`v1-decision`), `xavier-cortex` (`v1-cortex`), `xavier-training-exporter` (`v1-cognitive`), `xavier-v1-runtime` (`v1-runtime`). Spaces, Iroh QUIC and 2-of-3 Shamir already run through `src/espacio/`, `src/mesh/iroh_transport.rs` and `src/node_identity/shamir.rs`; these crates are not connected to them yet.

## 3. Feature Maturity

See [Runtime wiring by layer](FEATURE_STATUS.md#runtime-wiring-by-layer).
