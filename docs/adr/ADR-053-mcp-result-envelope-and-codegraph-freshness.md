# ADR-053: MCP 2026-07-28 result envelope and CodeGraph freshness

| Campo | Valor |
|-------|--------|
| **ID** | ADR-053 |
| **Estado** | Aceptado |
| **Fecha** | 2026-12-06 |
| **Autores** | Xavier architecture contributors |
| **Relacionados** | XAV-01 (per-repo CodeGraph), ADR-052 |

## Context

**MCP envelope.** Xavier advertises protocol `2026-07-28` (`server/discover`)
and echoes it from `initialize`. In that revision every result carries
`resultType`, and the cacheable list/read results also carry `ttlMs` and
`cacheScope`. Xavier returned `{"tools": [...]}` only. The Python MCP SDK
(`mcp` 2.0, `mcp_types._v2026_07_28.ListToolsResult`) therefore rejected
`tools/list` with `cacheScope / resultType / ttlMs: Field required`, which is
the error the Hermes gateway reported. The fields are part of the standard
protocol, not a Hermes extension.

**CodeGraph freshness.** `<repo>/.xavier/code_graph.db` only changed on an
explicit `xavier code scan` / `code sync --git`, so a running daemon reported
an index that went stale with every edit. Two watchers existed with no caller:
`code_graph::indexer::watcher::CodeGraphWatcher` (notify, 500 ms debounce,
incremental `Indexer::apply_paths`) and `xavier::codebase::sync::GitHeadWatcher`
(HEAD polling, calls `sync_codegraph_from_git`).

## Options

| Option | Description |
|---|---|
| A | Add the envelope fields to every result in the shared dispatcher (`dispatch_mcp_message`). |
| B | Add them only when the client negotiated `2026-07-28`. |
| C | Leave Xavier as is and patch Hermes to default the fields. |

For freshness: wire `CodeGraphWatcher` (opt-in), wire `GitHeadWatcher`, or both.

## Decision

**Envelope: option A.** `apply_result_envelope` adds `resultType: "complete"` to
every object result and `ttlMs: 0`, `cacheScope: "private"` to `tools/list`,
`resources/list`, `resources/templates/list`, `prompts/list`, `resources/read`
and `server/discover`, keeping any value a handler already set. Earlier
revisions allow extra keys on any `Result`, so Cursor, Claude Desktop and older
SDKs ignore them. Option B needs per-request version state that the stateless
2026-07-28 transport does not give the dispatcher. Option C leaves Xavier
non-compliant with the version it advertises. `ttlMs: 0` / `private` are the
conservative defaults: the tool list depends on the caller's workspace and
enabled features, so nothing is shared or cached.

**Freshness: `CodeGraphWatcher` only, opt-in.** `XAVIER_CODEGRAPH_WATCH=1` makes
the HTTP daemon watch its workspace repository and apply changes to that repo's
own `<repo>/.xavier/code_graph.db`. It never creates an index (the repo must
have been scanned) and never touches the shared `<data dir>/code_graph.db`.
Indexing runs on the blocking pool, and events under ignored directories are
dropped on the notify thread.

`GitHeadWatcher` is **not** wired. Its sync path
(`cli::codegraph_sync::sync_codegraph_from_git`) opens
`cli::config::code_graph_db_path()`, which resolves to the daemon's shared
default graph, not the repo's own one, so wiring it would write into the wrong
database. The delta to make it usable: switch `sync_codegraph_from_git` to
`code_graph_db_path_for_root(repo_root)`, then start it next to the file
watcher under the same flag. File events already cover edits, checkouts and
pulls inside the repo; HEAD polling would only add the indexed-commit marker.

**Amendment (2026-12-23).** `sync_codegraph_from_git` now opens
`code_graph_db_path_for_root(repo_root)`, so the reason above no longer holds.
`xavier mcp` (stdio) starts `GitHeadWatcher` for the repository it is launched
in, every 30 s, and creates the index when it is missing. An agent that only
speaks stdio had no other way to get one. A per-repo lock keeps a single
indexer when several MCP servers share a checkout. A repository rooted at the
home directory is skipped, and `XAVIER_MCP_CODEGRAPH_SYNC=0` disables the sync.
The HTTP daemon keeps the opt-in described above.

## Consequences

- Strict 2026-07-28 clients (Hermes) can list and call tools.
- With the watcher off (default) nothing changes at runtime.
- With it on, the index stays fresh but `indexed_commit`
  (`.xavier/codegraph-sync-commit`) is not advanced by the watcher, so
  `/code/stats` can still flag the index as stale by commit after a checkout
  until `xavier code sync --git` runs.
