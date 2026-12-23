# Xavier Public Launch Checklist & Measurable Quality Gates

- **Last updated:** `2026-12-22`
- **Target release line:** `v1.3.0` (published) → `v1.4.0` (Fase 9 + Fase A1 in progress)

---

## Pillar 1: Claims & Documentation Accuracy Gate

- [x] **Zero Unsubstantiated Claims**: Public docs distinguish Production Core, Core v1 Opt-In crates, and experimental flags without completion percentages (`docs/FEATURE_STATUS.md`):
  - Codebase Indexing is documented as **AST Symbol Reference Indexing** (Tree-sitter + SQLite FTS5 + Edge relationships), NOT vector-based GraphRAG.
  - Knowledge / Memory Graph is documented as **Belief Graph (`EntityGraph`)** for conceptual relationship mapping.
- [x] **MCP Documentation**: Tool catalog (`mem_search`, `memory_save`, `create_memory`, `codegraph_route`, `codegraph_explore`, `sys_health`, and `v1-audit` tools) and Protocol `2026-07-28` documented in [`docs/MCP_CONTRACT.md`](MCP_CONTRACT.md), [`docs/guides/MCP_INTEGRATION.md`](guides/MCP_INTEGRATION.md), and [`docs/manual/MCP_INTEGRATION.md`](manual/MCP_INTEGRATION.md).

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
- [ ] **Production Code-Graph Link Quality (`REM-004`)**: Validate tightened `match_memory_to_symbols` filter (`--max-links-per-memory 5`) in dry-run before applying to production.

---

## Pillar 4: MCP Protocol & Stdio/Streamable HTTP Gate

- [x] **Stdio Interface**: `xavier mcp` handles JSON-RPC 2.0 requests over stdio with local-only enforcement for shell/secret tools (`STDIO_LOCAL_SUBJECT`).
- [x] **Streamable HTTP / SSE Interface**: Native MCP endpoint on `:8100` (`POST /mcp`, `GET /mcp`) implements Protocol `2026-07-28` (`Origin` validation + result envelope).
- [x] **Schema Compliance**: Input schemas verified for `mem_search`, `memory_save`, `create_memory`, `codegraph_route`, `sys_health`, and `v1-audit` tools.

---

## Pillar 5: Test Suite & CI/CD Gate (for `v1.4.0` cut)

- [ ] **Fase A1 & `v1.4.0` Rust Tests**: Re-verify `cargo test -p xavier-remediation --features sqlite`, `cargo test --lib quarantine_`, and `cargo clippy -- -D warnings` on `integrate/v1.4-fase9-live-semantic` (`PR #4349`).
- [ ] **3/3 Release Matrix**: Confirm green Linux GNU, macOS Apple Silicon, and Windows MSVC builds with `v1-audit` in `release-safe`.
- [ ] **Frontend Panel UI & Auth E2E**: `pnpm run test` green and resolve 5 Playwright `fixme` auth tests (`#2547`).
