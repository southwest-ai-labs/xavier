# ADR-057: Compact MCP Surface & Declarative Multi-Tool Query Pipeline (`xavier_query`)

| Campo | Valor |
|-------|-------|
| **ID** | ADR-057 |
| **Estado** | Propuesto |
| **Fecha** | 2026-12-29 |
| **Relacionados** | ADR-053, ADR-056 |

## Context

Eager clients may load redundant aliases on every turn. Deferred clients have different costs. Composing reads in process lets both share a response budget. The server never evaluates scripts or SQL.

## Decision

Run up to eight independent reads via `join_all`. Memory search uses `MemorySearchCoordinator`. Memory lookup uses `memory_service`. Both apply caller clearance and the standard MCP quotation boundary. PageIndex, CodeGraph and audit reuse their original handlers and feature gates. The dispatcher scans nested arguments.
Memory results default to snippets of 240 characters (60 to 1000 before quotation). Use `ids` for references or `full` for selected records. The shared budget defaults to 6000 characters (256 to 16384).
`XAVIER_MCP_SURFACE=compact` advertises `xavier_query`, `mem_search`, `get_memory`, `memory_save`, `xavier_context_save` and `xavier_context_restore`. This changes discovery only. Legacy dispatch and permission checks remain active.

## T3 retrieval protocol

Start a task or a scope change with one call. Reuse the IDs already in context for subsequent tool calls. Save a short decision with its project namespace, evidence and next action when work changes state. Do not store transcripts. Discovery alone cannot force a client to invoke a tool.

```json
{"budget_chars":1200,"steps":[{"as":"prior","op":"memory.search","path_prefix":"projects/xavier/decisions/","query":"MCP compact surface","anchor":"ADR-057","limit":3}]}
```

`project` filters the memory namespace. For earlier CLI decisions without a project field, use a separate step with `path_prefix` such as `projects/xavier/decisions/`. Specifying both requires both to match. Optional `anchor` requires a literal case-insensitive match in the path or body of a retrieved candidate. Empty results mean no matching candidate in the retrieval window. Never retry globally without explicitly choosing a wider scope. Search omits execution telemetry under `gestalt/bus/executions/`. Memory formats only affect memory operations. Other sources return native data.
The budget measures the serialized `results` object including keys and escaping, excluding outer metadata and the MCP text fallback. Overflow drops trailing hits, then reports a step error if it fits. Search uses the same 8 KiB query limit and 30 s wait limit as `mem_search`. Check `truncated` and `ok` before using results.

## Rollout

Keep `full` as default until client trials verify exact recall, empty results, schema size and response cost. Bindings between steps and SQL are outside this decision.
