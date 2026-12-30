# ADR-057: Compact MCP Surface & Declarative Multi-Tool Query Pipeline (`xavier_query`)

- **Status:** Accepted (Phase 1 implemented; Phase 2 default switch pending validation)
- **Date:** 2026-12-29
- **Related:** `ADR-053` (MCP envelope), `ADR-056` (Core scope), `#4494`/`#4500`/`#4507` (Unified memory/search services)

## Context

Xavier registers **65 MCP tools** across 8 registries (`tools_core`, `tools_memory`, `tools_context`, `tools_secrets`, `tools_expert`, `tools_wiki`, `tools_pageindex`, `tools_audit`), including overlapping aliases (`search_memory`/`mem_search`/`memory_search`/`search_fragments`, `create_memory`/`memory_save`/`save_fragment`).
In real multi-session agent workflows (T3 Code, Claude Code, Cursor), this creates three issues:
1. **Schema token bloat:** advertising 65 JSON tool schemas consumes thousands of context tokens every turn and increases tool-selection ambiguity.
2. **Multi-round-trip latency:** one engineering question often requires 3–4 sequential MCP calls (hybrid search + document tree + code-graph + full record fetch).
3. **Inconsistent budgeting:** each tool truncates independently instead of packing cross-source results into one character budget.
Executing arbitrary scripts (JS/Python/shell) to compose tools would widen the RCE surface and risk bypassing `ClearanceLevel` and `RedactionEngine`.

## Decision

1. **In-process declarative pipeline (`xavier_query`):**
   Add a read-only composite MCP tool `xavier_query` (`src/server/mcp/tools_query.rs`) executing up to `8` bounded read steps concurrently via `futures_util::future::join_all` against Xavier's unified in-process Rust services (zero HTTP loopback):
   - `memory.search` → `MemorySearchCoordinator::search` (`hybrid` | `bm25` | `semantic`, clearance)
   - `memory.get` → `memory_service::get_memory` (ID validation + clearance)
   - `pageindex.search` → `tools_pageindex::handle_pageindex_tool` (`pageindex` feature)
   - `codegraph.explore` → `tools_core::handle_core_tool`
   - `audit.contradictions` → `tools_audit::handle_audit_tool` (`v1-audit` feature)
2. **Snippet-first progressive disclosure (`src/memory/snippet.rs`):**
   Project step outputs through `extract_query_window` + `clip_smart_boundary` under shared `budget_chars` (`256..=16384`, default `6000`), `snippet_chars` (`60..=1000`, default `240`), and `format` (`ids` | `snippet` | `full`, default `snippet`). Callers inspect snippets + IDs first and page in full records with `get_memory(id)` only when needed.
3. **Compact MCP surface (`XAVIER_MCP_SURFACE=compact`):**
   Filter `advertised_tools()` to **6 core tools** (~90% fewer advertised schemas): `xavier_query`, `memory_save`, `get_memory`, `xavier_context_save`, `secret_exec`, `xavier_run_command`. `handle_tool_call()` keeps dispatching all legacy tool names for full backward compatibility.

## Security & Bounds Invariants

- **Injection pre-scan:** `handle_tool_call` recursively scans all strings in `steps[]` via `scan_json_value_for_injection`.
- **Fail-closed clearance:** `memory.search` and `memory.get` enforce `caller_clearance()` before snippet projection.
- **Hard caps:** `1..=8` steps, `budget_chars` in `256..=16384`, `snippet_chars` in `60..=1000`, read-only operators only.

## Rollout Plan

- **Phase 1 (this PR):** Ship `xavier_query` + `XAVIER_MCP_SURFACE=full|compact` (default `full`), documented in `.env.example`, with unit tests for multi-step execution, clearance isolation, snippet budgeting, and compact surface filtering.
- **Phase 2 (follow-up):** Validate in T3 Code / IDE sessions, add optional cross-step `$steps.<alias>` bindings or read-only `sql.select` views if needed, and consider flipping `xavier mcp` default to `compact` with `XAVIER_MCP_SURFACE=full` as opt-in fallback.
