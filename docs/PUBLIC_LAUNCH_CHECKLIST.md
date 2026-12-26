# Xavier Public Launch Checklist & Measurable Quality Gates

- **Last updated:** `2026-12-25`
- **Target release line:** `v1.4.0` (`ADR-056` Core Scope)

---

## Pillar 1: Claims & Documentation Accuracy Gate

- [x] **Zero Unsubstantiated Claims**: Public docs distinguish Production Core, `v1-audit`, and opt-in/experimental flags without unmeasured percentages (`docs/FEATURE_STATUS.md`, `docs/adr/ADR-056-core-scope.md`):
  - Codebase Indexing is documented as **AST Symbol Reference Indexing** (Tree-sitter + SQLite FTS5 + Edge relationships), NOT vector-based GraphRAG.
  - Knowledge / Memory Graph is documented as **Belief Graph (`EntityGraph`)** for conceptual relationship mapping.
- [x] **MCP Documentation**: Tool catalog (`mem_search`, `memory_save`, `create_memory`, `codegraph_route`, `codegraph_explore`, `sys_health`, and `v1-audit` tools) and Protocol `2026-07-28` documented in [`docs/MCP_CONTRACT.md`](MCP_CONTRACT.md), [`docs/guides/MCP_INTEGRATION.md`](guides/MCP_INTEGRATION.md), and [`docs/manual/MCP_INTEGRATION.md`](manual/MCP_INTEGRATION.md).
- [x] **Context Hygiene**: Obsolete wave plans and contradictory internal roadmaps removed from the public repository.

---

## Pillar 2: Security & Authentication Gate

- [x] **No Default Token Fallback**: Running `xavier http` without `XAVIER_TOKEN` fails fast; origin-bound panel credentials and desktop token scoping landed in `v0.2.31` (`#4320`).
- [x] **Prompt Guard Sanitization**: `SecurityService` prompt-injection pre-scanning applied uniformly across MCP tool calls (`src/server/mcp/server.rs`).
- [x] **Secret Redaction**: Sensitive structs, `/health` capabilities, and `semantic-audit` hashes redact plaintext secrets.
- [ ] **RustSec Advisory Cleanup**: Resolve 11 ignored RustSec advisories before `2027-03-31` (`docs/KNOWN_VULNERABILITIES.md`).

---

## Pillar 3: Code Graph & Query Gate (`/code/find` & MCP `codegraph_*`)

- [x] **Symbol Kind Filtering**: Tree-sitter multi-language indexer (Rust, TS, Python, Go, Java, C, C++) filters by `SymbolKind` variants.
- [x] **Multi-Parameter Coherence**: Queries combining `query`, `name`, `kind`, and `pattern` filter deterministically.
- [x] **Standalone Indexing**: `xavier mcp` and `xavier code scan` index repositories without requiring a running daemon (`#4358`).
- [ ] **Production Code-Graph Link Quality (`REM-004`)**: Validate tightened `match_memory_to_symbols` filter (`--max-links-per-memory 5`) in dry-run before applying to production.

---

## Pillar 4: MCP Protocol & Stdio/Streamable HTTP Gate

- [x] **Stdio Interface**: `xavier mcp` handles JSON-RPC 2.0 requests over stdio with local-only enforcement for shell/secret tools (`STDIO_LOCAL_SUBJECT`) and hides unusable tools (`#4358`).
- [x] **Streamable HTTP / SSE Interface**: Native MCP endpoint on `:8100` (`POST /mcp`, `GET /mcp`) implements Protocol `2026-07-28` (`Origin` validation + result envelope).
- [x] **Schema Compliance**: Input schemas verified for `mem_search`, `memory_save`, `create_memory`, `codegraph_route`, `sys_health`, and `v1-audit` tools.

---

## Pillar 5: Test Suite & CI/CD Gate

- [x] **Remediation & Quarantine (`#4349`)**: `xavier-remediation` tests (22/22), `xavier-audit` (1/1), `xavier-audit-bridge` (2/2), and `quarantine_*` tests merged to `main`.
- [x] **3/3 Cross-Platform CI Matrix**: Linux (`x86_64` & `aarch64`), macOS, and Windows MSVC checks verified green on PR `#4364`.
- [x] **Frontend Unit Suite & Build**: `panel-ui` passes `tsc --noEmit`, `vite build`, and Vitest (`523/523`).
- [ ] **Playwright Auth E2E (`#2547`)**: Un-fixme 5 Playwright auth tests (`decentralized-node-login.spec.ts`, `webauthn-prf.spec.ts`).
- [ ] **Non-Core Extraction (`ADR-056`)**: Move non-core in-tree modules out of the root crate before cutting a fresh clean repository.
