# ADR-056 — Core Scope and Retirement of Unused Workspace Crates

| Campo | Valor |
|-------|--------|
| **ID** | ADR-056 |
| **Estado** | Aceptado |
| **Fecha** | 2026-12-23 |
| **Autores** | SWAL / Xavier Architecture |
| **Relacionados** | ADR-019 (Plugin-First Boundary & Core Architecture) |

## Status

Accepted.

## Context

The root `xavier` crate concentrates almost all runtime code, while 12 workspace crates had no usage from `src/` and only referenced one another: `xavier-audit-semantic`, `xavier-cortex`, `xavier-decision-engine`, `xavier-decision-ondevice`, `xavier-ffi`, `xavier-net-router`, `xavier-social-vault`, `xavier-spaces`, `xavier-training-exporter`, `xavier-transport-iroh`, `xavier-v1-contracts`, and `xavier-v1-runtime`. Keeping unused crates in the root workspace adds maintenance surface, feature-flag complexity, and lockfile weight without delivering runtime functionality.

## Alternatives Considered

| Option | Description | Expected Cost / Complexity |
|--------|-------------|----------------------------|
| A — Connect them to `src/` | Wire all 12 crates into the root CLI, HTTP, and MCP runtime. | High integration, testing, and maintenance burden across features outside the core scope. |
| B — Leave them inactive | Keep the 12 crates in the workspace or behind opt-in feature flags without runtime callers. | Ongoing dependency, lockfile, and documentation drift with no user-facing benefit. |
| C — Retire them (chosen) | Remove the 12 unused crates and their opt-in feature flags from the root workspace, preserving them in git history. | Low immediate effort; keeps the core workspace focused on code actually linked and exercised by `src/`. |

## Decision

Option C is chosen.

1. **Core scope:** The Xavier core consists of storage and memory, search, embeddings, security and encryption, code graph, the HTTP/MCP server, and the basic CLI.
2. **In-process code graph (amendment to ADR-019):** `code-graph`, Xavier's own Rust AST indexer, remains **linked in-process** inside the core. This amends point C1 of [ADR-019](ADR-019-plugin-first-boundary.md) solely for `code-graph`. The external C fork remains out of scope.
3. **Out-of-core product modules:** Product modules outside the core will be extracted into separate programs that communicate with Xavier over HTTP or MCP, each with its own database, delivered at one PR per module.
4. **Retirement of unused crates:** The 12 unused crates (`xavier-audit-semantic`, `xavier-cortex`, `xavier-decision-engine`, `xavier-decision-ondevice`, `xavier-ffi`, `xavier-net-router`, `xavier-social-vault`, `xavier-spaces`, `xavier-training-exporter`, `xavier-transport-iroh`, `xavier-v1-contracts`, and `xavier-v1-runtime`) and their corresponding feature flags (`v1-decision`, `v1-spaces`, `v1-mesh`, `v1-vault`, `v1-cortex`, `v1-runtime`, `v1-ffi`, `v1-cognitive`, and `v1-all`) are removed from the workspace. Their code remains preserved in git history.
5. **Retirement of `a2a` (Phase B4):** The in-process `src/a2a` module had no production caller; only its own unit and integration tests used it. It is removed rather than extracted, and remains available in git history. Agents reach Xavier over HTTP or MCP.

## Consequences

- **Positive:**
  - The workspace manifest, dependency graph, and feature matrix reflect only crates that are actively used or tested.
  - Clear boundary between the in-process Xavier core (including the Rust `code-graph` indexer) and external product modules communicating over HTTP/MCP.
  - Reduced ambiguity in public documentation and feature flags.
- **Negative / Cost:**
  - Anyone compiling with `--features v1-all` or any of the removed `v1-*` feature flags will receive a Cargo error.
  - Reintroducing any retired capability later requires extracting or restoring code from git history and integrating it as a separate program or scoped module.
- **What would invalidate this decision:**
  - A verified product requirement that one of the retired subsystems must run in-process with direct SQLite/memory access rather than over HTTP or MCP.

## Verification

Confirm that the root workspace and `release-safe` / `ci-safe` builds succeed cleanly without any live references to the 12 retired crates or removed feature flags, while `v1-audit` (`xavier-audit`, `xavier-audit-bridge`, `xavier-remediation`) continues to operate through `xavier audit` and `xavier remediate`.
