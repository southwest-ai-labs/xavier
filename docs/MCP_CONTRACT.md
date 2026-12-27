# Xavier MCP Contract (`v1.3.0+`)

**Last Updated:** 2026-12-25
**Protocol Version:** `2026-07-28` (`src/server/mcp/session.rs:22`, `tools_core.rs:440` — includes result envelope `resultType`/`ttlMs`/`cacheScope` and strict `Origin` header validation)
**Server Name:** `xavier-memory`

## Overview

Xavier exposes a unified MCP (Model Context Protocol) interface. Prefer the **JSON-RPC MCP** transport — do not confuse it with the legacy REST listing under the main HTTP API.

| Transport | How to start | Endpoint / port |
|-----------|--------------|-----------------|
| **JSON-RPC MCP (canonical)** | `xavier mcp` or `xavier serve` / `xavier http --mcp-port 8100` | Streamable HTTP+SSE on **:8100** (`POST /mcp`, `GET /mcp`) |
| **STDIO MCP** | `xavier mcp` (stdio mode for clients) | Line-delimited JSON-RPC |
| **Legacy REST (deprecated)** | Main HTTP API | `GET /mcp/tools` on **:8006** — `deprecated: true`; prefer JSON-RPC on :8100 |

Both JSON-RPC transports assemble the tool catalog dynamically in `src/server/mcp/server.rs` (`get_xavier_tools`) across modular registries: `tools_core`, `tools_secrets`, `tools_memory`, `tools_context`, `tools_expert`, `tools_wiki`, plus optional compile-time groups `tools_pageindex` (`#[cfg(feature = "pageindex")]`), `tools_audit` (`#[cfg(feature = "v1-audit")]`, 4 read-only audit tools), and `telecom_tools` (`#[cfg(feature = "experimental-telecom")]`). `health_check` reports the active runtime total as `toolsCount`.

### Transport Details

| Feature | JSON-RPC MCP (:8100) | STDIO |
|---------|----------------------|-------|
| Endpoint | `POST http://localhost:8100/mcp` | `xavier mcp` |
| JSON-RPC Batch | ✅ Yes | Line-delimited JSON |
| Session Header | `mcp-session-id` | N/A |
| Auth | `X-Xavier-Token` header | Inherits from env |

## Tool surfaces

| Tool Name | :8006 | :8100 | Purpose |
|---|---|---|---|
| `agent_heartbeat` | Yes | No | Send heartbeat for an agent |
| `agent_list` | Yes | No | List active agents |
| `agent_push_context` | Yes | No | Push context document to an agent |
| `agent_register` | Yes | No | Register a new AI agent |
| `agent_unregister` | Yes | No | Unregister an agent |
| `ask_expert` | No | Yes | Ask a local mini-expert. Routes the prompt to the active expert whose \ domai... |
| `code_context` | Yes | No | Get surrounding context for a code symbol |
| `code_find` | Yes | No | Find code symbols by name, kind, or file path |
| `code_scan` | Yes | No | Scan a codebase and index symbols into the code graph |
| `code_stats` | Yes | No | Get code graph statistics |
| `codegraph_explore` | No | Yes | Search the code graph for symbols matching a query |
| `codegraph_gods` | No | Yes | Get god/hub nodes (top structurally central and connected symbols excluding b... |
| `codegraph_route` | No | Yes | Route a search query through the code graph, combining exact matches and cent... |
| `create_memory` | No | Yes | Create a new memory document in Xavier |
| `drive_connect_status` | No | Yes | Report the Google Drive connection used for encrypted backups: whether an \ e... |
| `env_status` | No | Yes | Check systemd services, TCP network connectivity, PSI metrics, and swap memor... |
| `espacio_channel_create` | No | Yes | Post a message to a space's channel. Each call appends a new message (identic... |
| `espacio_channel_list` | No | Yes | List channels/messages for a specified space |
| `get_code_graph` | No | Yes | Get the portable code graph dump (.xavier/codegraph.json) |
| `get_memory` | No | Yes | Get a specific memory by ID |
| `get_project_context` | No | Yes | Get full context for a project with configurable limits |
| `get_recent_fragments` | No | Yes | Get recent memories for an agent |
| `health_check` | No | Yes | Report Xavier system health (status, system resources, database, embedding, m... |
| `list_projects` | No | Yes | List all projects in Xavier |
| `log_scan` | No | Yes | Scan logs under ~/.xavier/logs or fallback. Supports incremental cursor, rege... |
| `mem_context` | No | Yes | Alias of memory_context (progressive-disclosure step 2 page-in) |
| `mem_search` | No | Yes | Search memory with semantic + lexical hybrid search |
| `memory_add` | Yes | No | Add a new memory entry with metadata and zone tagging |
| `memory_context` | No | Yes | Page-in full/partial content for specific memory ids (preferred progressive-d... |
| `memory_delete` | Yes | No | Delete a memory entry by path |
| `memory_export` | Yes | No | Export all memories as JSON |
| `memory_prune` | No | Yes | Prune stale or duplicate memories by kind, age, or path prefix |
| `memory_save` | No | Yes | Save a memory document (text) with optional metadata and namespace |
| `memory_search` | Yes | Yes | [DEPRECATED — use mem_search instead] Fat index search (same structured candi... |
| `memory_stats` | Yes | No | Get memory statistics and counts |
| `memoryfragment_delete` | No | Yes | Delete a specific memory fragment by ID |
| `memoryfragment_get` | No | Yes | Get a specific memory fragment by ID |
| `memoryfragment_recent` | No | Yes | Alias for get_recent_fragments |
| `memoryfragment_save` | No | Yes | Alias for save_fragment |
| `memoryfragment_search` | No | Yes | Alias for search_fragments |
| `pageindex_browse_documents` | No | Yes | List indexed documents (newest first); optional query matches names and secti... |
| `pageindex_get_document` | No | Yes | Document status, page count and whether to read its structure first. |
| `pageindex_get_document_structure` | No | Yes | Section tree of a document (titles and page ranges, no page text); use it to ... |
| `pageindex_get_page_content` | No | Yes | Text of pages such as `5-7,12` (max 20 pages per call, 1-based). |
| `pageindex_index_document` | No | Yes | Index a document from inline content or an allowed file path (write access re... |
| `pageindex_search` | No | Yes | BM25 search across documents (or in one if doc_name is given): ranked pages w... |
| `recovery_status` | No | Yes | Report whether the memory store's encryption keys can actually be recovered. ... |
| `save_fragment` | No | Yes | Save a new memory fragment |
| `search_fragments` | No | Yes | Search memory fragments |
| `search_memory` | No | Yes | [DEPRECATED — use mem_search instead] Search memory documents in Xavier |
| `secret_exec` | No | Yes | Execute a command with an ephemeral secret injected into its environment |
| `secret_lend` | No | Yes | Lend a secret lease from the vault and return token and metadata (never value) |
| `stats` | No | Yes | Get Xavier memory statistics |
| `sync_gitcore` | No | Yes | Sync documentation from GitCore project |
| `sys_health` | No | Yes | Snapshot del HOST (guardian del nodo): PSI (cpu/memory/io avg10/60/300), swap... |
| `telecom_create_group` | No | Yes | Create a multi-peer telecom group room with specific clearance level |
| `telecom_get_chat_history` | No | Yes | Retrieve chronological chat history and delivery receipts from a telecom room |
| `telecom_list_peers` | No | Yes | List discovered and connected peer nodes in the telecom mesh |
| `telecom_send_packet` | No | Yes | Store a text message for a telecom room on this node. Payloads are saved as p... |
| `ticket_create` | No | Yes | Create GitHub issue or Maloca backlog entry safely with fingerprint-based ded... |
| `trace_path` | No | Yes | Trace the dependency path or call chain of a given symbol |
| `xavier_context_restore` | No | Yes | Retrieve an optimized context block for a session via shared `ContextRestoreService` (parity with `POST /v1/context/regenerate`; budgets: `shallow=150`, `medium=800`, `deep=2400`) |
| `xavier_context_save` | No | Yes | Save current session context as a checkpoint in Xavier |
| `xavier_context_search` | No | Yes | Search within saved session contexts |
| `xavier_dispatch_skill` | No | Yes | Dispatch a task to the best skill |
| `xavier_issue_context_package` | No | Yes | Analyze a GitHub issue (title, body, repo) and produce a PreciseChange contex... |
| `xavier_local_status` | No | Yes | Report Xavier local-first operation mode and reachability. \ Returns: mode (l... |
| `xavier_run_command` | No | Yes | Execute a shell command via Xavier RTK Kernel Proxy with output condensation ... |
| `xavier_skill_ack` | No | Yes | Acknowledge that a delivered skill was invoked or completed (idempotent) |
| `xavier_skill_list` | No | Yes | List indexed skills with costs |
| `xavier_skill_usage` | No | Yes | Read skill lifecycle counts and harness acknowledgment coverage |
| `xavier_token_savings` | No | Yes | Report token savings achieved through Xavier context regeneration |
| `wiki_get_backlinks` | No | Yes | Get outgoing and incoming backlinks for a given living wiki node |
| `wiki_lint_status` | No | Yes | Get broken links, orphan nodes, and structural hygiene report of the living wiki |
| `wiki_read_page` | No | Yes | Read markdown content and metadata of a living wiki node |
| `wiki_search_graph` | No | Yes | Hybrid search across living wiki nodes combining lexical and structural graph signals |
| `wiki_vram_search` | No | Yes | Ultra-low-latency CSR Graph-RAG traversal directly in GPU/VRAM memory |
| `wiki_vram_status` | No | Yes | Report VRAM in-memory Graph-RAG topology, CSR edge counts, and memory footprint |
| `audit_information_synthesis` | No | Yes | Read-only deterministic Information Audit report (inventory, organic classification, topology, findings) |
| `audit_list_contradictions` | No | Yes | Read-only listing of audit findings, direct contradictions, staleness, and integrity gaps |
| `audit_topology_map` | No | Yes | Read-only map of connected sources (SQLite, PageIndex, CodeGraph) and Xavier nodes by Ring |
| `audit_research_evidence_chain` | No | Yes | Read-only multi-source corroboration matrix and Claim -> Evidence chain |

The smaller subset on `:8006` is a deprecated legacy REST endpoint retained for backward compatibility with older clients. Agents and modern clients must use the JSON-RPC interface on `:8100`, assembled dynamically in `src/server/mcp/server.rs` (`get_xavier_tools`) — `pageindex_*` tools require `pageindex`, `audit_*` tools require `v1-audit` (included in `release-safe`), and `telecom_*` tools require `experimental-telecom` with an initialized telecom backend. Shell and secret tools (`xavier_run_command`, `secret_lend`, `secret_exec`) are restricted to local Stdio IPC (`STDIO_LOCAL_SUBJECT`) with admin clearance.


## Canonical agent loop

Progressive disclosure (required for agents):

1. **`mem_search`** — Fat index: structured candidates `{id,path,score,snippet,kind}` (no full body by default)
2. **`memory_context`** / **`get_memory`** — Page-in full or bounded content by ids (or query)
3. **`create_memory`** — Persist new durable knowledge

Aliases (compat, same handlers):

| Alias | Prefer instead |
|-------|----------------|
| `search_memory` | `mem_search` |
| `memory_search` | `mem_search` (now same structured fat-index path) |
| `mem_context` | `memory_context` |

## MCP Protocol Handshake

### initialize

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "initialize",
  "params": {
    "protocolVersion": "2026-07-28",
    "capabilities": {},
    "clientInfo": { "name": "...", "version": "..." }
  }
}
```

**Response** includes `serverInfo.name: "xavier-memory"` and `capabilities.tools: {}`.

### notifications/initialized

When the client has completed initialization, send as a notification (no `id` field).

## Tools — Xavier 1.0 Contract

### Canonical Memory Tools

| Tool | Description | Required Params |
|------|-------------|-----------------|
| `create_memory` | Create a new memory document | `path`, `content` |
| `mem_search` | Fat index search (progressive disclosure step 1) | `query` |
| `memory_context` | Page-in by ids or query (step 2) | `query` **or** `ids` |
| `get_memory` | Get a specific memory by ID | `id` |
| `stats` | Get Xavier memory statistics | _(none)_ |

### Deprecated / alias search tools

| Tool | Notes |
|------|-------|
| `search_memory` | Deprecated — use `mem_search` |
| `memory_search` | Deprecated — same structured handler as `mem_search` |
| `mem_context` | Alias of `memory_context` |

### Project Tools

| Tool | Description | Required Params |
|------|-------------|-----------------|
| `list_projects` | List all projects | _(none)_ |
| `get_project_context` | Get full context for a project | `project_id` |

### Utility Tools

| Tool | Description | Required Params |
|------|-------------|-----------------|
| `sync_gitcore` | Sync docs from a GitCore project | `project_path` |
| `health_check` | Structured health + `toolsCount` (core + memory + context) | _(none)_ |
| `xavier_local_status` | Report local-first operation mode and reachability | _(none)_ |

`health_check` returns a `MCPHealthResult` with `status`, `toolsCount`, `handshakeOk`, `memoryStoreOk`, `embeddingOk` and `mcpProtocol`. The two verdict fields are computed as follows:

- **`memoryStoreOk`** — the memory store answers a query (`memory.count()` succeeds) **and** no measured `sqlite_integrity` check failed. An integrity check that was not run does not flip the flag: only a measured failure does.
- **`embeddingOk`** — the embedding provider is `connected`, or the fallback embedder succeeded (`fallback_success`).

`isError` is reserved for tool *execution* failure, not host state. `health_check` sets it only when the collected health status is `unhealthy` or `critical`; `warn`/`degraded` alerts ride inside the payload with `isError: false`.

`xavier_local_status` takes no input and returns `mode` (`local-healthy` · `local-degraded` · `cloud-fallback` · `disabled`), `provider_setting` (from `XAVIER_MODEL_PROVIDER`, else the deprecated `XAVIER_PROVIDER`, else OpenRouter when its API key is set, else `models.provider`, else `local`), `llm_reachable`, `embedding_reachable`, `ollama_reachable` and an empty `fallback_chain`. `embedding_reachable` is false only when the embedding health level is `Unhealthy`; `ollama_reachable` requires an LLM that is reachable **and** a `local`/`ollama` provider. Call it before delegating reasoning to Xavier. `isError` is always `false`.

### Node Self-Management Tools

Read-only guardian of the host plus two escalation paths. All of them take an empty or near-empty `inputSchema` and return a `structuredContent` object (the same JSON is also mirrored into the text content block).

| Tool | Description | Required Params |
|------|-------------|-----------------|
| `sys_health` | Read-only host snapshot (PSI, swap, load, top processes, D-state, threshold alerts) | _(none)_ |
| `log_scan` | Scan logs under `~/.xavier/logs` (or fallback) with cursor, redaction and Telegram Polling Dead detection | _(none)_ |
| `env_status` | systemd service states, TCP connectivity probes, PSI and swap snapshot | _(none)_ |
| `ticket_create` | Create a GitHub issue or Maloca backlog entry with fingerprint dedupe and rate limiting | `title`, `body`, `severity` |

#### `sys_health`

Purpose: a read-only snapshot of the machine Xavier runs on, with no side effects. Registered description (verbatim): *"Snapshot del HOST (guardian del nodo): PSI (cpu/memory/io avg10/60/300), swap usado, load average, top 10 procesos por RSS, conteo D-state y alertas con umbrales (psi.io.full.avg10>50% critical, swap>80% critical, VmSwap>4GB warn). Read-only, sin efectos"*.

Input: none (`properties: {}`). Any argument is ignored.

Output keys:

| Key | Content |
|-----|---------|
| `overall` | The host snapshot verdict: `healthy`, `degraded` or `critical` (`SystemSnapshot.overall`). |
| `components` | The full in-process `HealthResponse` — `status`, `version`, `uptime_secs`, `system`, `database`, `embedding`, `mesh`, `telegram`, `auth`, `dependency_graph`, `checks`, `embedding_coverage`, `degraded_reasons`. |
| `active_gaps` | Gaps from `analyze_gaps` over a `BenchmarkSnapshot` synthesized from the live health response. |
| `db_integrity` | Result of the `sqlite_integrity` check. `null` when the SQLite integrity check was **not measured** on this path, otherwise a boolean. It is never a fabricated `false`. |
| `last_experiment` | First experiment of the newest non-truncated entry in `.xavier/improvement-history.json`, or `null`. Truncated improvement cycles are skipped, because such an entry accepted nothing. |
| `system_snapshot` | `SystemSnapshot`: `psi` (per-resource `some`/`full` `avg10`/`avg60`/`avg300`), `swap`, `load_avg`, `top_rss`, `d_state_count`, `alerts`, `overall`. |

Measured-vs-unmeasured discipline: the synthesized `BenchmarkSnapshot` fills `timestamp_secs`, `memory_hit_rate` (a database size proxy), `mesh_peers_reachable`, `health_status`, `db_integrity_ok` and `total_documents` from live data. `recall_at_k`, `precision`, `avg_latency_ms`, `p99_latency_ms` and `cache_hit_rate` are not measured on this path and use the `-1.0` sentinel; `test_iterations` is `0`. Because `analyze_gaps` only opens a gap for a metric `> 0.0`, a `-1.0` sentinel never produces a gap — an unmeasured benchmark cannot masquerade as degraded performance. For the same reason an unmeasured integrity check is treated as OK for gap analysis, so it never raises a `Critical` `db_integrity` gap.

`isError` is `true` only when `overall == "critical"`, i.e. at least one alert has critical severity.

#### `log_scan`

Purpose: read the host's Xavier logs, redact secrets, filter, and detect a dead Telegram poller.

| Param | Type | Required | Default | Description |
|-------|------|----------|---------|-------------|
| `since` | string | no | — | Filter logs since an RFC3339 timestamp. |
| `level_min` | string | no | — | Minimum log level to show. |
| `pattern` | string | no | — | Regex pattern to match. |
| `source` | string | no | — | `xavier` · `hermes` · `journalctl`. Accepted and carried into the scan args, but this implementation always reads the resolved log directory (see below). |
| `max_entries` | number | no | `500` | Entry cap. |

Output (`LogScanResult`): `entries` (each with `timestamp`, `level`, `message`, `source`, `count`, optional `first_seen`/`last_seen`), `truncated`, `cursor` (`last_file`, `last_line`), `histogram` (level → count), `telegram_polling_dead`, `earliest_timestamp`, `latest_timestamp`, `cursor_reset`, `cursor_reset_reason`. Lines are always read from `~/.xavier/logs` when that directory exists, otherwise from the temp-dir fallback — `source` does not currently switch the directory. Every line passes through regex secret redaction before parsing, so `bearer …`, `api_key=…`, `token=…` and `password=…` values are replaced with `[REDACTED]`.

Supplying `since` starts from a fresh cursor instead of the persisted one. Independently, the persisted cursor is dropped and reported when its file rotated away or is stale (more than one rotation behind the newest log); in that case only the newest log is scanned, so history is never replayed as if it were the current state. Both situations are explained by `cursor_reset` and `cursor_reset_reason`.

`isError` is `true` when `telegram_polling_dead` is set, which happens when at least two matched entries mention Telegram or polling **and** a failure word (`failed`, `error`, `close-wait`, `dead`, `retry`), or when any single entry mentions `close-wait`/`close_wait`.

#### `env_status`

Purpose: report the node's dependency environment rather than the host alone — service units, outbound TCP reachability, and the same PSI/swap snapshot.

| Param | Type | Required | Default | Description |
|-------|------|----------|---------|-------------|
| `include_processes` | boolean | no | — | `false` clears the process list. |
| `top_n` | number | no | — | Limit the process list; capped at 20. |

Output (`EnvStatusResult`): `psi`, `swap`, `load_avg`, `top_processes`, `services` (status per allowlisted unit — `xavier.service`, `hermes.service`, `peerjs.service`, `openclaw.service` — with the resolved systemd scope, e.g. `active (user)`, `not-found`), `connectivity` (`dns_google` probed at `8.8.8.8:53`, `telegram_api` at `api.telegram.org:443`; each 2s timeout, value `established` or `failed: …`), `alerts`, `overall`. A unit that does not exist is reported as `not-found`, never as a bare `inactive`.

`isError` is `true` only when `overall == "critical"`.

#### `ticket_create`

Purpose: let an agent escalate a finding without spamming a tracker.

| Param | Type | Required | Default | Description |
|-------|------|----------|---------|-------------|
| `title` | string | yes | — | Title (max 120 chars). |
| `body` | string | yes | — | Body/evidence (max 8KB). |
| `labels` | string[] | no | — | Optional label list. |
| `severity` | string | yes | `warn` | `critical` · `warn`. |
| `fingerprint` | string | no | derived | Override for the dedupe key. |
| `backend` | string | no | `maloca` | `github` · `maloca`. |

Output (`TicketCreateResult`): `id`, `url`, `deduplicated`, `backend`. Without an explicit `fingerprint`, one is computed as the SHA-256 of trimmed `title` + `severity`. A fingerprint already present in `<data dir>/state/tickets.json` returns the recorded `id` with `deduplicated: true` and an empty `url`. `github` shells out to `gh issue create` and falls back to the Maloca store when `gh` is missing or fails.

A `GITHUB_TOKEN` lease is taken for the duration of the call via the `KeyLendingEngine` and revoked afterwards.

`isError` is `false` on every successful call, including deduplicated hits. The anti-loop rate limit is a hard error instead: more than 3 created tickets within the trailing hour aborts the tool call.

### Code Graph Tools

| Tool | Description | Required Params |
|------|-------------|-----------------|
| `get_code_graph` | Return the portable code graph dump (`.xavier/codegraph.json`) | _(none)_ |
| `codegraph_explore` | Search the code graph for symbols matching a query | `query` |
| `codegraph_route` | Route a query through the graph with a confidence margin verdict | `query` |
| `codegraph_gods` | Top structurally central, connected symbols (gods/hubs) | _(none)_ |
| `trace_path` | Trace the dependency path or call chain from a symbol | `symbol` |

#### `get_code_graph`

Input: none. Reads the dump path from server state, falling back to `codegraph_dump_path_for(cwd)`.

Output: both branches return the same `structuredContent` shape - `source` (`"dump"` or `"live_db"`), `dump_present`, `dump_path` (always relative), `degraded`, `degraded_reason`, `warning`, `hint`, `stats` (`total_files`, `total_symbols`, `total_imports`) and up to 10 `hubs` (`name`, `file`, `incoming`, `outgoing`) - so a client can read the same keys whether or not the dump exists.

When the dump file exists, the **text content** is still the raw dump JSON and `structuredContent` carries the summary derived from it; the two differ on purpose, because the summary is small and the dump can be hundreds of megabytes. When the dump is missing, the summary comes from the live database (`source: "live_db"`, `dump_present: false`) with a `hint` to run `xavier code dump .` or `xavier code scan .`. An unreadable or malformed dump file surfaces as a tool error.

#### `codegraph_explore`

| Param | Type | Required | Default | Range |
|-------|------|----------|---------|-------|
| `query` | string | yes | — | Part of a symbol name. |
| `limit` | number | no | `20` | Clamped to 1–100. |

Output: `returned` (number of symbols in `symbols`) and `symbols` — each `Symbol` carries `id`, `stable_id`, `name`, `kind`, `lang`, `file_path`, `start_line`/`end_line`, `start_col`/`end_col`, `signature`, `parent`, `complexity`. `isError` is always `false`; a missing `query` is a validation error.

#### `codegraph_route`

| Param | Type | Required | Default | Range |
|-------|------|----------|---------|-------|
| `query` | string | yes | — | Query or symbol name. |
| `limit` | number | no | `10` | Clamped to 1–100. |

Combines exact-name matches with centrality-ranked candidates. Output: `mode` (`ExactName` when an exact hit answered the query, otherwise `GraphRanked`), `margin` (margin percentage), `confident`, `refusal` (the inverse of `confident` — read it as "this is a starting point, not a verdict"), `est_tokens`, `total`, `shown` and `hits` (`symbol`, `score`). `isError` is always `false`.

#### `codegraph_gods`

| Param | Type | Required | Default | Range |
|-------|------|----------|---------|-------|
| `limit` | number | no | `10` | Clamped to 1–100. |

Over-fetches `limit * 10` candidates (clamped to 50–200), then filters them: generic constructors — `new`, `default`, `from`, `with_capacity`, `clone`, compared case-insensitively — are excluded, and results are **deduplicated per symbol** (by `stable_id`, falling back to `file_path:start_line:name`), so identically named hubs in different modules stay distinct. Output: `returned` and `god_nodes` (each with its `symbol`, `incoming`, `outgoing`, `total`). When the filter leaves nothing, the result is `returned: 0` with an empty `god_nodes` array and a `reason` explaining that generic constructors were excluded. `isError` is always `false`.

#### `trace_path`

| Param | Type | Required | Default | Range |
|-------|------|----------|---------|-------|
| `symbol` | string | yes | — | Stable ID or symbol name. |
| `max_depth` | number | no | `3` | Clamped to 1–8. |
| `reverse` | boolean | no | `false` | `true` traces callers / reverse dependencies. |
| `edge_type` | string | no | — | Filter, e.g. `Calls`, `References`, `Imports`. |
| `limit` | number | no | `100` | Clamped to 1–1000. |

Output: `symbol`, `direction` (`callers` when `reverse` is true, `dependencies` otherwise) and `edges` — each `CodeEdge` carries `from_symbol`, `to_symbol`, `edge_type`, `file_path`, `line`, `confidence` and optional `metadata`. An unrecognized `edge_type` string is ignored rather than rejected. `isError` is always `false`; a missing `symbol` is a validation error.

### Espacio Channel Tools

`tools/list` offers the `espacio_*` tools only to a caller with the root credential on a node with spaces enabled; the local stdio transport never has it. `memoryfragment_delete` is not listed either: it only answers with the HTTP endpoint to use.

| Tool | Description | Required Params |
|------|-------------|-----------------|
| `espacio_channel_list` | List channels/messages for a specified space | `space_id` |
| `espacio_channel_create` | Create a channel within a space | `space_id`, `name` |

`espacio_channel_list` takes `space_id` (string) and returns `space_id`, `messages` and `count`. Each `ChannelMessage` carries `seq` (monotonic within the space), `space_id`, `author`, `content` and `created_at`.

`espacio_channel_create` takes `space_id` and `name` (both strings) and returns `space_id`, `channel_name`, a `status` of `created`, and the posted `message` — posted under the author `mcp_operator`, with `content` clipped to 4KB.

Both set `isError: false` on success; a missing required argument is a validation error.

### Gestalt MemoryFragment Tools

These tools provide compatibility with the Gestalt MCP protocol. Each has a canonical short name and a `memoryfragment_*` alias.

| Tool | Alias | Description | Required Params |
|------|-------|-------------|-----------------|
| `save_fragment` | `memoryfragment_save` | Save a memory fragment | `agent_id`, `content`, `context` |
| `search_fragments` | `memoryfragment_search` | Search memory fragments | `query` |
| `get_recent_fragments` | `memoryfragment_recent` | Get recent fragments for agent | `agent_id` |
| `memoryfragment_get` | — | Get a specific fragment by ID | `id` |
| `memoryfragment_delete` | — | Delete a fragment by ID | `id` |

### Gestalt Event Bus Integration Contract

Gestalt agents connect to Xavier via the `GestaltAdapter` inbound plugin (`src/adapters/inbound/gestalt/mod.rs`). The event bus bridge subscribes to `XavierEventBus` and coordinates agent lifecycle events (`AgentTaskStarted`, `AgentTaskCompleted`, `AgentTaskFailed`) with the Gestalt runtime ecosystem.

## Security Scanning

All MCP tool inputs (string arguments) are scanned for prompt injection and security threats before execution. Two scanning layers are applied:

1. **Generic pre-scan** (all tools): Every string argument is checked by `SecurityService.scan()`. Arguments named `id` are exempt (safe identifiers).
2. **Dedicated content scan** (MemoryFragment tools only): The `content` and `query` fields get a second scan via `secure_mcp_external_input()` which returns rich blocked responses with detection details.

If a security violation is detected, the tool returns an MCP error `-32000` with a description of the violation.

## Example: create_memory

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "tools/call",
  "params": {
    "name": "create_memory",
    "arguments": {
      "path": "projects/my-project/notes",
      "content": "Important observation about the architecture",
      "kind": "semantic",
      "evidence_kind": "observation",
      "namespace": {
        "project": "my-project",
        "agent_id": "agent-1"
      },
      "provenance": {
        "source_app": "my-app",
        "source_type": "chat"
      }
    }
  }
}
```

## Example: mem_search

```json
{
  "jsonrpc": "2.0",
  "id": 2,
  "method": "tools/call",
  "params": {
    "name": "mem_search",
    "arguments": {
      "query": "architecture patterns",
      "limit": 5,
      "filters": {
        "project": "my-project"
      }
    }
  }
}
```

## Example: save_fragment

```json
{
  "jsonrpc": "2.0",
  "id": 3,
  "method": "tools/call",
  "params": {
    "name": "save_fragment",
    "arguments": {
      "agent_id": "agent-1",
      "content": "Observed that the authentication module uses JWT tokens",
      "context": "observation",
      "tags": ["auth", "security"],
      "importance": 0.8
    }
  }
}
```

## Validation Rules

MemoryFragment inputs enforce strict validation:

| Field | Max Length | Allowed Characters |
|-------|-----------|-------------------|
| `agent_id` | 128 chars | ASCII alphanumeric, `.`, `_`, `-` |
| `context` | 128 chars | ASCII alphanumeric, `.`, `_`, `-` |
| Tags (each) | 64 chars | ASCII alphanumeric, `.`, `_`, `-` |
| Tags (count) | 32 tags | — |
| `repo_url` / `file_path` / `chunk_id` | 2048 chars | No control characters |
| `importance` | — | Float 0.0–1.0 (default 0.5) |
| `limit` | — | Integer 1–100 (default 10) |

## Error Handling and Codes

Xavier uses standard JSON-RPC 2.0 error codes and custom Xavier-specific codes for MCP tool calls. The channel a failure uses depends on the phase where it happens, as decided in [ADR-047](adr/ADR-047-mcp-error-channels.md) (Accepted). The numeric codes do not change.

### Channel by phase

| Phase | Examples | Channel | Code | `kind` |
|-------|----------|---------|------|--------|
| Framing | parse error, invalid request shape | JSON-RPC error | `-32700` / `-32600` | — |
| Routing | unknown method | JSON-RPC error | `-32601` | — |
| `tools/call` envelope | params not an object, missing `name`, unknown tool, `arguments` not an object | JSON-RPC error | `-32602` / `-32001` | — |
| Pre-dispatch authorization | anonymous caller, role check, local identity | JSON-RPC error | `-32000` | — |
| Argument validation | missing required argument, wrong type, invalid value | tool result, `isError: true` | `-32001` | `validation` |
| Entity absent | memory or fragment not found | tool result, `isError: true` | `-32002` | `not_found` |
| Content security policy | prompt-injection block | tool result, `isError: true` | `-32000` | `security_policy` |
| Other execution failures (in-tool clearance, rate limit, internal) | — | JSON-RPC error | `-32000` / `-32603` | — |

> **Known gaps at HEAD.** This list is not exhaustive. Known gaps include handler errors that are still untyped and go out as JSON-RPC `-32603`: a `project_path` outside the allowed roots in `sync_gitcore`, an unknown `room_id` in `telecom_send_packet`, an unknown `edge_type` in `trace_path`, and too many tags in `memoryfragment_save`. Other failures return `isError: true` with no `structuredContent` at all: argument errors in the context, espacio, `log_scan` and `ticket_create` tools, a missing saved context for a session, `memoryfragment_delete` with an absent id, and embedded-secret blocks in `memoryfragment_search` and `memoryfragment_save`, which are raised inside the handler and carry no code or `kind` (prompt-injection blocks are caught earlier by the argument pre-scan and do return `security_policy`). These are known gaps, not ADR exclusions. Separately, as ADR-047 §4 states, handlers that build their own tool-result errors with a string-valued `structuredContent.error` are not normalised by this ADR.

### Tool-result error shape

Rows that use a tool result return:

```json
{
  "content": [{ "type": "text", "text": "<message>" }],
  "structuredContent": {
    "error": { "code": -32002, "kind": "not_found", "message": "<message>" }
  },
  "isError": true
}
```

- `content[0].text` equals `structuredContent.error.message`.
- There is no top-level `error` member on this channel.
- `kind` is one of `validation`, `not_found`, `security_policy`.

### Compatibility note

Clients that treat only a top-level JSON-RPC `error` as a failure will read not-found and argument-validation failures as successful results. Check `isError` on tool results. The numeric code is preserved in `structuredContent.error.code`.

### Codes

| Code | Name | Description |
|------|------|-------------|
| `-32000` | `XAVIER_ERROR_SECURITY` | Security policy violation (for example prompt injection), or pre-dispatch authorization failure |
| `-32001` | `XAVIER_ERROR_VALIDATION` | Missing parameters or invalid argument format |
| `-32002` | `XAVIER_ERROR_NOT_FOUND` | Requested resource (memory, project) not found |
| `-32601` | `Method not found` | Standard JSON-RPC error for unknown methods |
| `-32603` | `Internal error` | Unhandled internal exception |

## Context Restoration Contract (`xavier_context_restore` & `POST /v1/context/regenerate`)

Both MCP `xavier_context_restore` and HTTP `POST /v1/context/regenerate` delegate to the shared `ContextRestoreService` (`src/context/restore_service.rs`) so both surfaces enforce identical budgets, token accounting, validation, deep-mode skill fusion, and requester clearance propagation.

### Canonical Depth-to-Budget Table

| `depth` | `ContextLevel` | Token Budget | Max Docs | Skill Fusion |
|---------|----------------|--------------|----------|--------------|
| `shallow` | `Minimal` | `150` | `2` | Disabled |
| `medium` (MCP default) | `Medium` | `800` | `5` | Disabled |
| `deep` | `Maximum` | `2400` | `10` | Enabled (`SkillDispatcher`, confidence >= `0.50`, non-trivial prompts) |

- **Token counting**: Both surfaces measure restored output with `crate::context::estimate_tokens`.
- **Validation**: Unknown `depth` values are rejected (`400 Bad Request` over HTTP, `invalid argument` tool error over MCP). Unknown `session_id` values fail fast via a bounded `session_has_context` check (`SESSION_LOOKUP_TIMEOUT = 5s`) with `404 Not Found` over HTTP and `no saved context for session <id>` over MCP.
- **Snapshots**: When `checkpoint_id` is supplied to `xavier_context_restore` with `XAVIER_CONTEXT_SNAPSHOTS=1`, the sealed snapshot is restored and clipped to the same canonical depth token budget (`4` chars/token).
- **Clearance**: Missing requester clearance fails closed to `ClearanceLevel::Unclassified` across `v1_context_regenerate`, `v1_context_assemble`, `v1_context_package`, and `xavier_context_restore` unless `XAVIER_CONTEXT_MISSING_CLEARANCE_USE_DEFAULT` is explicitly enabled (`1`/`true`/`yes`).

## Migration Guide: Deprecated `/mcp/tools` REST Endpoint -> JSON-RPC MCP (:8100)

The REST endpoint `GET /mcp/tools` on the main API port (`:8006`) is **deprecated**.

### Deprecation Response Signals

When calling `GET http://localhost:8006/mcp/tools`, Xavier emits standard deprecation headers and payload:

- **HTTP Headers:**
  - `deprecation: true`
  - `link: </mcp>; rel="successor-version"; title="JSON-RPC MCP on port 8100"`
- **Response Body:**
  ```json
  {
    "deprecated": true,
    "note": "Legacy REST /mcp/tools on the main HTTP API (:8006). Prefer JSON-RPC MCP on port 8100 via `xavier mcp` or `xavier http --mcp-port`. Canonical agent loop: mem_search → memory_context/get_memory → create_memory.",
    "tools": [ ... ]
  }
  ```

### Migrating to Canonical JSON-RPC MCP (:8100)

To migrate from the legacy REST endpoint to the full JSON-RPC MCP implementation:

1. **Connect to the MCP HTTP port** (default: `http://localhost:8100/mcp`, enabled via `xavier http --mcp-port 8100` or `xavier mcp`).
2. **Set authentication and protocol headers**:
   - `X-Xavier-Token: <XAVIER_TOKEN>`
   - `Content-Type: application/json`
   - `MCP-Protocol-Version: 2026-07-28`
3. **List available tools via `tools/list`**:
   ```bash
   curl -X POST http://localhost:8100/mcp \
     -H "Content-Type: application/json" \
     -H "X-Xavier-Token: $XAVIER_TOKEN" \
     -d '{"jsonrpc": "2.0", "id": 1, "method": "tools/list"}'
   ```
4. **Execute tool calls via `tools/call`**:
   ```bash
   curl -X POST http://localhost:8100/mcp \
     -H "Content-Type: application/json" \
     -H "X-Xavier-Token: $XAVIER_TOKEN" \
     -d '{
       "jsonrpc": "2.0",
       "id": 2,
       "method": "tools/call",
       "params": {
         "name": "mem_search",
         "arguments": { "query": "memory architecture" }
       }
     }'
   ```
