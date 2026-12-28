# Xavier CLI Reference

Version: `1.4.1` (`AGPL-3.0`)

```bash
xavier [COMMAND]
```

The CLI talks to the local HTTP server for most remote operations and falls back to local storage for selected memory commands.

## Global Configuration

The `Cli` parser accepts `--json` globally before or after any subcommand, and `--agent` as a top-level alias before any subcommand (subcommands such as `chat`, `ask`, `token issue`, and `agent` retain their own `--agent <NAME>` option):

| Flag | Status | Description |
|---|---|---|
| `--json` | active (global) | Emit machine-readable JSON on stdout (accepted before or after any subcommand). |
| `--agent` | active (top-level alias) | Agent-mode alias for `--json` before any subcommand (e.g. `xavier --agent search "query"`). |
| `--config <path>` | planned convention | Use an explicit Xavier config file. Equivalent environment pattern: `XAVIER_CONFIG_PATH=<path>`. |
| `--verbose` | planned convention | Enable verbose logs. Equivalent environment pattern: `RUST_LOG=debug` or `XAVIER_LOG_LEVEL=debug`. |

### Uniform JSON Envelope

Core memory and navigation commands (`search`, `add`, `stats`, `ls`) and startup/runtime error paths emit a single JSON envelope on stdout when `--json` (or `--agent`) is active, routing any offline fallback warnings or diagnostics to stderr:

```json
{
  "status": "ok",
  "command": "search",
  "duration_ms": 14,
  "data": { "query": "event bus", "offline": false, "results": [] }
}
```

On error, stdout contains a structured error envelope while preserving the standard CLI exit codes below:

```json
{
  "status": "error",
  "command": "search",
  "duration_ms": 4,
  "error": {
    "code": "AUTH_FAILED",
    "message": "AUTH_FAILED (HTTP 401): ...",
    "exit_code": 3
  }
}
```

Subcommands with established machine-readable schemas (`recall --json`, `service --json`, `logs --json` NDJSON, `doctor --json`, etc.) preserve their existing payload shapes.

Important environment variables:

| Variable | Description |
|---|---|
| `XAVIER_TOKEN` | Token sent to HTTP endpoints as `X-Xavier-Token`. |
| `XAVIER_URL` | Canonical base URL used by HTTP-backed CLI commands. Falls back to `XAVIER_HOST` + `XAVIER_PORT` or settings default (`http://127.0.0.1:8006`). |
| `XAVIER_HOST` | HTTP server bind address. Defaults to `127.0.0.1`. |
| `XAVIER_PORT` | HTTP server port. Defaults to `8006`. |
| `XAVIER_WORKSPACE_DIR` | Workspace data directory. |
| `XAVIER_ENV_FILE` | Explicit path to shared `KEY=VALUE` env contract (otherwise discovers `~/.config/xavier/env` or `$XDG_CONFIG_HOME/xavier/env`). |

### Shared Daemon Configuration

The CLI reads `XAVIER_ENV_FILE`, or discovers `~/.config/xavier/env` (`$XDG_CONFIG_HOME/xavier/env` when set), before loading settings. Point both `xavier http` and CLI invocations at the same contract (for systemd, use that file as `EnvironmentFile`). Only `XAVIER_*` keys are loaded; existing process variables win. Values are literal (no shell execution, interpolation, or inline comments). An explicitly selected missing or malformed contract fails startup with exit `2`; an absent discovered file is allowed.

Precedence: process environment > env contract > runtime state > config defaults > compiled defaults. Relative `memory.data_dir` / `XAVIER_DATA_DIR` resolves relative to `$HOME`; other relative storage paths resolve relative to the effective data directory (with a leading `data/` stripped for compatibility).

### Standard Exit Codes

| Code | Meaning |
|---|---|
| `0` | Success (or `doctor` overall `Ok`/`Warn`). |
| `1` | Operation, validation, or protocol failure. |
| `2` | Invalid CLI usage or missing required flags. |
| `3` | Authentication or authorization failure (HTTP `401`/`403`). |
| `4` | Unreachable daemon or provider connection timeout. |
| `5` | Command exists but is not supported on this version (e.g., `xavier space lock`). |
| `124` | Bounded cycle deadline exceeded (e.g., `xavier improve run`). |

## Core Commands

### `xavier http [PORT]`

Start the Xavier HTTP server. `PORT` is **positional** (not a flag) and falls back to settings/`XAVIER_PORT`, then `8006`. The `serve` alias is equivalent.

Flags:

| Flag | Default | Description |
|---|---|---|
| `--mcp-port <port>` | `8100` | MCP HTTP+SSE port. `0` disables it. |
| `--no-ui` | off | Serve only the REST/MCP API, without the admin web panel. |
| `--host <addr>` | `XAVIER_HOST` (`127.0.0.1`) | Host binding address, e.g. `127.0.0.1` or `0.0.0.0`. Overrides `XAVIER_HOST` for this process. |
| `--http` | — | Compatibility flag for HTTP server start. |

```bash
xavier http
xavier http 8006
xavier http --mcp-port 8100 --host 127.0.0.1
```

### `xavier service` / `xavier logs`

Manage the systemd user unit `xavier.service` with `service status`, `start`,
`stop`, `reload`, or `restart`. Reload falls back to restart if reload is
unavailable or fails. Restart polls `/ready` using the CLI URL configuration
(`XAVIER_URL`, otherwise `XAVIER_HOST` / `XAVIER_PORT` and settings).
`--timeout <seconds>` bounds the readiness wait, including each HTTP request
(default: 120 seconds).

Each service subcommand accepts `--json` and emits one JSON object. Failures
return exit code 1; status also returns 1 when the unit is inactive. Reload's
JSON status is `restarted` when the fallback was used.

Logs support `--since`, `--grep`, `-n` / `--lines`, `-f` / `--follow`, and
`--json` (newline-delimited journal JSON records). Both commands disable pagers.
`XAVIER_SYSTEMCTL_CMD` and `XAVIER_JOURNALCTL_CMD` can override the executables.

```bash
xavier service status --json
xavier service restart --timeout 30 --json
xavier service reload
xavier logs --since "1 hour ago" --grep "error" -n 100 --json
xavier logs --follow
```

### `xavier mcp`

Start the stdio MCP server.

```bash
xavier mcp
```

### `xavier hook session-start`

Lifecycle hook for agent CLIs (reads optional JSON hook payload from stdin and writes JSON to stdout). Injects up to five recent memories stored under `projects/<repository>/` for the current repository; linked git worktrees resolve to their main repository name.

Flags:

| Flag | Default | Description |
|---|---|---|
| `--client <claude\|codex>` | required | Target agent CLI envelope format (`claude` or `codex`). |

Behavior:
- Reads `XAVIER_URL` (falling back to `XAVIER_HOST` / `XAVIER_PORT` and settings) and `XAVIER_TOKEN`.
- Enforces a 5-second total deadline so the hook never stalls agent startup.
- Fails open: if Xavier is stopped, times out, lacks `XAVIER_TOKEN`, or rejects the request, the command exits `0` with empty stdout and a single diagnostic line on stderr. Resumed sessions (`"source": "resume"` on stdin) emit nothing.
- Memories are quoted as untrusted evidence, and the hook stores nothing.

```bash
xavier hook session-start --client claude
xavier hook session-start --client codex
```

For full Claude Code (`~/.claude/settings.json`) and Codex (`~/.codex/hooks.json`) hook configuration snippets, see the [MCP Integration Guide](./guides/MCP_INTEGRATION.md#5-session-context-hook-claude-code-codex).

### `xavier health`

Print the node's system health: status, version, and — whenever the status is not `healthy` — the degraded reasons.

Flags:

| Flag | Description |
|---|---|
| `--cloud` | Report cloud backend health instead of the node (`/health/cloud`). |

The report always shows the version reported by the server payload; when the payload carries no `version`, the CLI fills in its own and says so inline, because a version string from the other process is not the same fact as one from this one. When the status is not `healthy`, each entry of `degraded_reasons` is printed, prefixed by its class: `host:<check>` for resource pressure on the machine, `subsystem:<check>` for a failing Xavier component.

The command exits non-zero when the node is unhealthy, so it can gate a script or a CI job. An HTTP error, or a missing `XAVIER_TOKEN`, also aborts non-zero.

```bash
xavier health
xavier health --cloud
```

### `xavier doctor`

Diagnose the local-first stack (Ollama, models, database, config, vector store, mesh, HTTP/LLM services, security posture, scheduler).

Flags:

| Flag | Default | Description |
|---|---|---|
| `--format <format>` | `table` | `table`, `json`, or `markdown`. |
| `--json` | `false` | Shorthand to emit the diagnostic report as JSON on stdout. |
| `--verbose` | `false` | Include soft/warning checks in the output. |

Doctor's JSON object has `checks` (each with `name`, `status`, `detail`, `hint`, `timed_out`) and `overall`. The `CLI/daemon config agreement` check compares resolved `data_dir` and `code_graph_db_path` against `GET /v1/system/health`; an unreachable daemon is `Skip`, disagreement is `Fail`, and HTTP `401`/`403` exits `3`.

Every probe is individually bounded, so no single hanging check can stall the run: each database, embedding, memory, mesh, HTTP, security and scheduler probe gets its own timeout (`5s` per check), the system scan is separately bounded (`5s`), and the whole diagnostic is wrapped in an overall safety-net deadline (`25s`). Blocking probes run on `spawn_blocking` so the timeout can actually fire.

A timed-out probe is not silence: it is recorded as a check with `timed_out` set and status `Warn`, so a hung check surfaces as a warning rather than vanishing. Exceeding the overall deadline yields a single `Fail` check instead. The report is therefore **always** printed, even when the total deadline is exceeded. Exit code is `1` when some check is `Fail`, `3` on HTTP `401`/`403` during the agreement probe, and `0` when overall is `Ok` or `Warn`.

```bash
xavier doctor
xavier doctor --format json
xavier doctor --verbose
```

### `xavier add <content> [title]`

Add a memory.

Flags:

| Flag | Description |
|---|---|
| `-k, --kind <kind>` | Memory type, such as `episodic`, `semantic`, `procedural`, `fact`, or `decision`. |
| `--cluster <id>` | Cluster ID. |
| `--level <level>` | Memory level. |
| `--relation <relation>` | Relation name. |
| `--path <path>` | Relative memory path (e.g. `projects/xavier/decisions/mesh.md`). Cannot be empty, start with `/`, or contain `..`. |
| `--json` | Emit uniform JSON envelope (`{"status":"ok","command":"add","duration_ms":...,"data":{"id":"...","path":"...","offline":false}}`) on stdout (global flag). |

```bash
xavier add "Use signed manifests for mesh sync" "mesh decision" --kind decision --cluster mesh --level semantic --path projects/xavier/decisions/mesh.md --json
```

### `xavier search <query> [limit]`

Search memories via the HTTP API, falling back to the local SQLite store when the daemon is unreachable or returns a non-auth HTTP error.

Flags:

| Flag | Description |
|---|---|
| `-n, --max-results <n>` | Preferred result count. Overrides positional `limit`. |
| `--cluster <id>` | Filter by cluster. Can be repeated. |
| `--level <level>` | Filter by level. Can be repeated. |
| `--offline-ok` | Allow offline local fallback even when the HTTP server returns `401`/`403`. |

```bash
xavier search "mesh sync" --max-results 5 --cluster mesh
xavier search "mesh sync" --offline-ok
```

### `xavier recall <query>`

Recall memories with score-oriented display. Falls back to the local SQLite store when the daemon is unreachable or returns a non-auth HTTP error.

Flags:

| Flag | Default | Description |
|---|---|---|
| `-l, --limit <n>` | `10` | Result count. |
| `--json` | `false` | Emit structured JSON (`query`, `count`, `offline`, `results`) to stdout. |
| `--offline-ok` | `false` | Allow offline local fallback even when the HTTP server returns `401`/`403`. |

```bash
xavier recall "Data Commons encryption" --limit 8
xavier recall "Data Commons encryption" --json --offline-ok
```

### `xavier stats`

Show Xavier statistics. Falls back to local offline store statistics when the daemon is unreachable or returns a non-auth HTTP error.

Flags:

| Flag | Default | Description |
|---|---|---|
| `--offline-ok` | `false` | Allow offline local fallback even when the HTTP server returns `401`/`403`. |

```bash
xavier stats
xavier stats --offline-ok
```

### `xavier export`

Export memories to JSON.

Flags:

| Flag | Description |
|---|---|
| `--public` | Export only public memories. |
| `-o, --output <path>` | Write output to a file. |
| `-l, --limit <n>` | Limit exported memories. |

```bash
xavier export --public --output public-memories.json --limit 1000
```

### `xavier export-pack`

Export a structured context pack.

Flags:

| Flag | Default | Description |
|---|---|---|
| `-t, --topic <topic>` | required | Topic to retrieve. |
| `-m, --max-level <n>` | `3` | Max context level. |
| `-o, --out <path>` | required | Output `.xcp` file. |

```bash
xavier export-pack --topic "mesh roadmap" --max-level 3 --out mesh-roadmap.xcp
```

### `xavier session-save <session_id> <content>`

Save session context to Xavier.

```bash
xavier session-save session-001 "Summary of current work"
```

## Billing

Xavier never talks to a payment provider. Plans and checkout come from
**swal-billing** (Polar as merchant of record); your plan and usage come from
**xavier-cloud**. Every value printed comes from those servers: if a server is
unreachable or rejects your key, the command fails with a clear message instead
of showing defaults.

| Variable | Used by | Default |
|---|---|---|
| `XAVIER_BILLING_URL` | `plans`, `checkout`, `status` | `http://127.0.0.1:8787` (`pnpm dev` in swal-billing; there is no public deployment yet) |
| `PGHEART_URL` (alias `XAVIER_PGHEART_URL`) | `checkout` | `https://xavier-cloud.swal.network` |
| `PGHEART_TOKEN` (alias `XAVIER_PGHEART_TOKEN`) | `checkout` | none: your xavier-cloud tenant API key, sent as `Authorization: Bearer` |

The `PGHEART_*` names win over the `XAVIER_PGHEART_*` aliases when both are set.

### `xavier billing plans [--json]`

Lists the plan catalog served by swal-billing (`GET /v1/xavier/plans`): status,
price, storage, AI tokens per day and devices. It warns if the server catalog
version differs from the one this CLI was built with, and says which paid plans
are on sale right now.

### `xavier billing checkout <plan> [--email <email>] [--tenant <tenant>] [--json]`

Asks swal-billing for a checkout (`POST /v1/xavier/checkout`). The tenant is the
one xavier-cloud reports for `PGHEART_TOKEN`, unless `--tenant` is given. While
a plan is on the waitlist, coming soon or contact-only, swal-billing answers 409
and the CLI explains that nothing was charged. If a plan is on sale, the CLI
prints the payment link. With a configured cloud token, a failed tenant lookup
stops checkout unless `--tenant` was given explicitly. The CLI warns when the
vendored catalog does not mark the plan as purchasable. Payment links and
cloud URLs receiving a Bearer token must use HTTPS; HTTP is allowed only for
loopback hosts. Checkout error response bodies are withheld.

### `xavier billing status [--json]` (default for `xavier billing`)

Prints the resolved billing URL, whether it came from the environment or the built-in
default, and performs a reachability probe against the public plan catalog endpoint
(`GET /v1/xavier/plans`) with a 5s timeout. Exits with 0 when reachable, or 2 when unreachable.

```bash
export PGHEART_TOKEN=...            # your tenant API key
xavier billing                      # = xavier billing status
XAVIER_BILLING_URL=http://127.0.0.1:8787 xavier billing plans
xavier billing checkout fundador --email you@example.com
```

## Code Graph

### `xavier code install`

Install the direct CodeGraph binary / sidecar. Runs locally, no HTTP server required.

Flags:

| Flag | Default | Description |
|---|---|---|
| `--from-source` | off | Build/install from the local source repository instead of the pre-built release binary. |
| `--force` | off | Force re-installation even when already present and up to date. |
| `--json` | off | Emit progress and status as JSON (`status`, `installed_path`, `chosen_binary`, `version`, `verified`, `message`, `invalid_candidates`). |

`code install` builds from local source when `code-graph/Cargo.toml` is present or `--from-source` is specified; otherwise it downloads the precompiled sidecar and verifies its `.sha256` checksum. Before installation, the binary must be a regular executable file (with an ELF header on Linux) and return success from `--version` within three seconds; it is staged to a private temporary file and atomically renamed to `~/.local/bin/codegraph` (`0755`). Existing installed files are preserved on failure.

```bash
xavier code install
xavier code install --from-source --json
```

### `xavier code scan <path>`

Scan and index a codebase path.

> **Note:** The native AST-backed tree-sitter parser/indexer is the canonical code graph engine. Although previous designs referenced an external "Colby" sidecar, this sidecar is currently **mock-disabled / stubbed out** and is not active in this release (the runtime sidecar loader is a stub). All Colby configuration parameters and prompts are stubbed out to bypass the installer and always use the native indexer directly.

On first scan of a workspace, Xavier does not ask to install the optional Colby CodeGraph sidecar since it is currently disabled. It always executes the native tree-sitter graph indexer directly.

Every successful index or scan operation automatically triggers an asynchronous, soft-fail dump of the full code graph to `.xavier/codegraph.json` (unless the graph contains more than 25,000 symbols). This portable JSON dump is used for lightweight offline parsing, while downstream assessors (such as Layer 1 Maturity Scanning) and document harvesters prioritize direct, fast querying against the live SQLite index (`.xavier/code_graph.db`).

Flags:

| Flag | Default | Description |
|---|---|---|
| `--reprompt-codegraph` | off | *(Stub/Ignored)* Ask again even if previously declined/skipped. |

Env:

| Variable | Values | Description |
|---|---|---|
| `XAVIER_CODEGRAPH_INSTALL` | `ask` · `yes` · `no` · `auto` | *(Stub/Ignored)* Consent policy. |
| `XAVIER_CODEGRAPH_REPROMPT` | `1` | *(Stub/Ignored)* Same as `--reprompt-codegraph`. |
| `XAVIER_CODE_GRAPH_NATIVE_ONLY` | `1` | *(Stub/Always Active)* Always runs native-only code-graph parsing. |
| `XAVIER_CODEGRAPH_BIN` | path | *(Stub/Ignored)* Path to Colby launcher. |

When no daemon is running, `code scan` and `code reindex` index in the CLI process and write the same `<repo>/.xavier/code_graph.db` (`"mode": "local"` in the output). The other `code` queries still need the daemon or the MCP server.

```bash
xavier code scan .
```

See `docs/adr/007-codegraph-native-vs-colby.md`.

### `xavier code sync --git`

Incremental CodeGraph update from git deltas (no full tree walk):

```
git diff → affected paths → AST reparse → symbols/edges patch → dump JSON
```

Flags:

| Flag | Default | Description |
|---|---|---|
| `--git` | required | Enable git-driven sync. |
| `--base <commit>` | checkpoint / `HEAD~1` | Diff base commit-ish. |
| `--staged` | off | Diff staged changes (`git diff --cached`). |
| `--memory` | `false` | Upsert short symbol summaries into Xavier memory (`code/{repo}/{stable_id}`). |

Checkpoint: `.xavier/codegraph-sync-commit` (updated to `HEAD` after sync).
If the CodeGraph DB is empty, performs one full scan of the repo root first.

Runs **locally** against `data/code_graph.db` (no HTTP server required). Soft-dumps `.xavier/codegraph.json`.

```bash
xavier code sync --git
xavier code sync --git --base HEAD~5
xavier code sync --git --staged
```

Optional post-commit hook (not installed by default):
`scripts/hooks/post-commit-codegraph.sh` — see `docs/guides/CODEGRAPH_GIT_SYNC.md`.

### `xavier code find <query>`

Find symbols by name.

Flags:

| Flag | Default | Description |
|---|---|---|
| `-l, --limit <n>` | `10` | Max results. |
| `-k, --kind <kind>` | none | Symbol kind filter. |

```bash
xavier code find "MemoryManager" --kind struct --limit 10
```

### `xavier code dependencies <query>`

Find outgoing dependencies.

Flags:

| Flag | Default | Description |
|---|---|---|
| `-d, --depth <n>` | `3` | Traversal depth. |
| `-l, --limit <n>` | `50` | Max results. |
| `-e, --edge-type <type>` | none | Edge type filter. |

```bash
xavier code dependencies "v1_memories_add" --depth 2
```

### `xavier code reverse-dependencies <query>`

Find incoming dependencies.

| Flag | Default | Description |
|---|---|---|
| `-d, --depth <n>` | `3` | Traversal depth. |
| `-l, --limit <n>` | `50` | Max results. |
| `-e, --edge-type <type>` | none | Edge type filter. |

```bash
xavier code reverse-dependencies "MemoryRecord" --depth 3 --limit 50
```

### `xavier code call-chain <query>`

Trace a basic call chain (`Calls` edges only).

| Flag | Default | Description |
|---|---|---|
| `-d, --depth <n>` | `3` | Traversal depth. |
| `-l, --limit <n>` | `50` | Max results. |

```bash
xavier code call-chain "search_handler" --depth 3
```

### `xavier code blast-radius <query>`

Calculate the blast radius of a symbol by BFS over incoming `Calls` edges.

| Flag | Default | Description |
|---|---|---|
| `-d, --depth <n>` | `3` | Maximum caller depth. |

```bash
xavier code blast-radius "handle_core_tool" --depth 3
```

### `xavier code hubs`

Show highly connected symbols.

### `xavier code hotspots`

Show complexity hotspots.

### `xavier code stats`

Show code graph stats.

### `xavier code dump [PATH]`

Dump the portable code graph to `<root>/.xavier/codegraph.json`.

`PATH` is optional and positional. Resolution is explicit path → this process's working directory → the daemon default (`.`), so a bare `xavier code dump` always targets where you are standing, not the daemon's startup workspace. The CLI makes the path absolute before sending it, and the daemon canonicalizes it again against its own cwd; both steps are reported back in the response as `requested_path` (what you typed) and `resolved_path` (what was actually used), on success and on failure alike. The response also carries `path`, the dump file written.

Dumping a target outside the daemon workspace is blocked — targets must reside within the workspace root.

```bash
xavier code dump
xavier code dump /home/user/other-repo
```

### `xavier code load [PATH]`

Load a portable code graph dump back into the server. Resolves `PATH` with the same explicit → cwd → daemon default chain and reports `requested_path` / `resolved_path` in the same way as `dump`.

```bash
xavier code load
xavier code load /home/user/other-repo
```

## Data Commons

### `xavier data-commons export-training-bundle`

Export anonymized telemetry to a training bundle.

Flags:

| Flag | Default | Description |
|---|---|---|
| `-o, --output <path>` | required | Output directory. |
| `-s, --seed <n>` | `42` | Deterministic split/anonymization seed. |
| `-e, --eval-ratio <ratio>` | `0.2` | Eval split ratio from `0.0` to `1.0`. |

```bash
xavier data-commons export-training-bundle --output ./bundle --seed 42 --eval-ratio 0.2
```

### `xavier data-commons validate <bundle_path>`

Validate a training bundle for fine-tuning readiness.

```bash
xavier data-commons validate ./bundle
```

## Mesh

### `xavier mesh id`

Show this node's identity.

### `xavier mesh add-peer <node_id> <endpoint>`

Add a trusted peer.

Flags:

| Flag | Description |
|---|---|
| `--alias <name>` | Friendly peer alias. |
| `--cloud` | Mark peer as cloud-backed. |

```bash
xavier mesh add-peer node_abc http://peer:8006 --alias lab-node
```

### `xavier mesh list`

List known peers.

### `xavier mesh remove-peer <node_id>`

Remove a peer.

### `xavier mesh ping <node_id>`

Run a handshake test with a peer.

### `xavier mesh sync <node_id>`

Sync memories with a peer.

Flags:

| Flag | Default | Description |
|---|---|---|
| `--mode <mode>` | `bidirectional` | `pull`, `push`, or `bidirectional`. |

```bash
xavier mesh sync node_abc --mode bidirectional
```

### `xavier mesh pairing-code`

Generate a temporary pairing code.

Flags:

| Flag | Description |
|---|---|
| `--endpoint <url>` | Public endpoint to embed in the pairing code. |

```bash
xavier mesh pairing-code --endpoint http://localhost:8006
```

### `xavier mesh join <code>`

Join a mesh using a pairing code.

```bash
xavier mesh join "<PAIRING_CODE>"
```

### `xavier mesh status`

Show mesh status.

## Navigation

Top-level aliases:

```bash
xavier ls [path]
xavier cd <path>
xavier pwd
```

Grouped commands:

```bash
xavier nav ls [path]
xavier nav cd <path>
xavier nav pwd
```

### `xavier nav affected <path>`

Show nodes affected by a change.

Flags:

| Flag | Default | Description |
|---|---|---|
| `-d, --depth <n>` | `2` | BFS traversal depth. |
| `-f, --format <format>` | `table` | `table` or `json`. |
| `--exclude-file-type <type>` | none | Filter, for example `code`. |

```bash
xavier nav affected docs/API.md --depth 2 --format json
```

### `xavier nav visualize`

Render the memory graph.

Flags:

| Flag | Default | Description |
|---|---|---|
| `-f, --format <format>` | `text` | `text` or `json`. |

## Provider

### `xavier provider status`

Show current provider status.

### `xavier provider list`

List providers and strategies.

| Flag | Default | Description |
|---|---|---|
| `--json` | off | Emit the provider list as a single JSON object. |

### `xavier provider set <name>`

Manually switch provider.

```bash
xavier provider set openai
```

### `xavier provider auto <strategy>`

(Unsupported) This command is not supported on this daemon version and will exit non-zero.

```bash
xavier provider auto balanced
```

### `xavier provider fallback <providers...>`

Declare a fallback chain. The current handler reports intent; full HTTP fallback persistence is not yet implemented.

```bash
xavier provider fallback local groq openai
```

## Secrets and Vault

Secret values are never accepted as command-line arguments: they would land in
shell history and agent transcripts. `xavier vault set` and `xavier secrets put`
read the value from a hidden interactive prompt when stdin is a TTY, and from
stdin when it is piped.

### `xavier keys`

Manage API keys in the hardware vault. Secret plaintext is never printed during generation or listing; you must explicitly export it.

#### `xavier keys generate`

Generate a new API key and store it in the hardware vault. The value is never printed: only the name, the sha256 fingerprint, the expiry and the rotation count are shown. Retrieve the plaintext with `xavier keys export --name <NAME>` or use `xavier secrets exec`.

| Flag | Default | Description |
|---|---|---|
| `--name <name>` | required | Logical name for the key (1-64 chars of `[A-Za-z0-9_-]`). |
| `--ttl-secs <secs>` | none | Key lifetime in seconds (`0` = use `XAVIER_DEFAULT_KEY_TTL_SECS`). |
| `--test` | `false` | Issue a test-scope key (`xavier_test_...`) instead of live. |

#### `xavier keys export`

Print the plaintext of an existing key to stdout. Refuses to run when stdout is not a TTY unless `--yes` is passed, and masks the value from the log stream.

| Flag | Default | Description |
|---|---|---|
| `--name <name>` | required | Name of the key to export. |
| `--yes` | `false` | Skip the interactive confirmation (required for non-TTY stdout). |

#### `xavier keys list`

Show the metadata (fingerprint, expiry, rotations) of an issued key, without revealing any value.

| Flag | Default | Description |
|---|---|---|
| `--name <name>` | required | Name of the key to inspect. |

#### `xavier keys revoke`

Revoke a key and its metadata from the vault.

| Flag | Default | Description |
|---|---|---|
| `--name <name>` | required | Name of the key to revoke. |


### `xavier secrets put <name>`

Store one secret in the hardware vault, reading the value from the hidden
prompt or from stdin.

```bash
xavier secrets put OPENAI_API_KEY
printf '%s' "$VALUE" | xavier secrets put OPENAI_API_KEY
```

### `xavier secrets import-env --from <file> --dry-run|--apply`

Import secrets from a `.env` file into the hardware vault. Exactly one of
`--dry-run` or `--apply` is required.

Flags:

| Flag | Default | Description |
|---|---|---|
| `--from <file>` | — | Path to the `.env` file to import. Required. |
| `--dry-run` | — | Parse and validate the file, print the plan, store nothing. |
| `--apply` | — | Store every parsed entry in the hardware vault. |

```bash
xavier secrets import-env --from .env --dry-run
xavier secrets import-env --from .env --apply
```

### `xavier secrets lend <secret_name> <agent>`

Lend a secret to an agent.

Flags:

| Flag | Default | Description |
|---|---|---|
| `-t, --ttl <seconds>` | `3600` | Lease lifetime. |

```bash
xavier secrets lend OPENAI_API_KEY agent-1 --ttl 900
```

### `xavier secrets list-leases`

List active leases.

### `xavier secrets revoke <token>`

Revoke a lease.

### `xavier secrets status <token>`

Check lease status.

### `xavier vault set|get|delete`

Manage secrets in the hardware vault. `set` takes no value argument: the value
comes from the hidden prompt, or from stdin when it is piped.

```bash
xavier vault set OPENAI_API_KEY
printf '%s' "$VALUE" | xavier vault set OPENAI_API_KEY
xavier vault get OPENAI_API_KEY
xavier vault delete OPENAI_API_KEY
```

## Session

### `xavier session export <session_id>`

Export a session bundle.

Flags:

| Flag | Description |
|---|---|
| `-o, --output <path>` | Write bundle to file. |

```bash
xavier session export session-001 --output session-001.json
```

### `xavier session import <input>`

Import a session bundle.

```bash
xavier session import session-001.json
```

### `xavier session share <session_id>`

Share a session with a mesh peer.

Flags:

| Flag | Description |
|---|---|
| `-p, --peer <node_id>` | Target peer node ID. |

```bash
xavier session share session-001 --peer node_abc
```

## Spawn and Swarm

### `xavier spawn`

Spawn one or more agents.

Flags:

| Flag | Default | Description |
|---|---|---|
| `--count <n>` | `1` | Agent count. |
| `-p, --provider <name>` | `local` | Provider. Can be repeated. |
| `-m, --model <name>` | default | Model. Can be repeated. |
| `-s, --skill <name>` | none | Skill to load. Can be repeated. |
| `-x, --context <k=v>` | none | Custom context. Can be repeated. |
| `-t, --task <task>` | none | Task to execute. |

```bash
xavier spawn --count 3 --provider local --skill research --task "summarize mesh roadmap"
```

### `xavier multi-spawn`

Batch spawn agents.

Flags:

| Flag | Default | Description |
|---|---|---|
| `--agents <n>` | `10` | Total agents. |
| `--batch <n>` | `4` | Batch size. |
| `-p, --provider <name>` | `local` | Provider. Can be repeated. |
| `-m, --model <name>` | default | Model. Can be repeated. |
| `-s, --skills <name>` | none | Skill. Can be repeated. |
| `-t, --task <task>` | none | Task to execute. |

### `xavier swarm`

Launch agents from a JSON config.

Flags:

| Flag | Default | Description |
|---|---|---|
| `-c, --config <path>` | required | Swarm JSON config. |
| `-p, --parallel <n>` | `4` | Max parallel agents. |

```bash
xavier swarm --config swarm.json --parallel 4
```

## Tasks

### `xavier tasks list`

List tasks.

Flags:

| Flag | Description |
|---|---|
| `-p, --project <project>` | Project filter. |
| `-s, --status <status>` | Status filter. |
| `-q, --search <query>` | Search filter. |

```bash
xavier tasks list --project xavier --status open
```

### `xavier tasks sync`

Synchronize tasks with configured backends.

## Token

### `xavier token new`

Generate a random token for `XAVIER_TOKEN`.

### `xavier token gen <user_id>`

Generate a signed HMAC token for a user. Requires `XAVIER_TOKEN_SECRET`.

```bash
xavier token gen user_admin
```

### `xavier token issue`

Issue an expiring scoped REST token through `/security/tokens`.

| Flag | Default | Description |
|---|---|---|
| `--agent <name>` | required | Target agent identifier. |
| `--scope <scope>` | required | `read` (read/search) or `write` (mutations; does not implicitly grant `read`). Neither grants root-only operations. |
| `--ttl <duration>` | required | Positive integer with `s`, `m`, `h`, `d`, or `w` suffix (bare integer = seconds). |
| `--out-file <path>` | none | Creates a new `0600` file (never overwrites or follows symlinks); required with `--json`. |
| `--json` | off | Emit metadata (`schema_version`, `status`, `metadata`, `out_file`) on stdout. |
| `--i-understand-output-is-not-a-tty` | off | Required when printing a token to non-terminal stdout without `--out-file`. |

Without `--name`, `xavier keys list --json` lists persistent scoped REST token metadata from the server (never token values or hashes). With `--name`, it inspects the local hardware vault entry.

```bash
xavier token issue --agent indexer --scope write --ttl 2h --out-file ./indexer.key --json
xavier keys list --json
```

## Usage

### `xavier usage status`

Show usage status for known providers.

### `xavier usage update <provider> <percentage>`

Manually update provider usage percentage.

```bash
xavier usage update openai 73.5
```

### `xavier usage cooldown <provider> <minutes>`

Set provider cooldown.

```bash
xavier usage cooldown openai 30
```

## Verify

### `xavier verify scan`

Run system verification.

Flags:

| Flag | Default | Description |
|---|---|---|
| `-f, --format <format>` | `table` | `table`, `json`, or `markdown`. |
| `-d, --detailed` | false | Include detailed masked API key status. |

```bash
xavier verify scan --format markdown --detailed
```

### `xavier verify health`

Run the full system health check.

| Flag | Default | Description |
|---|---|---|
| `-f, --format <format>` | `table` | `table`, `json`, or `markdown`. |

### `xavier verify save`

Verify a memory save/retrieve round-trip.

| Flag | Default | Description |
|---|---|---|
| `-c, --content <text>` | `xavier verification test content` | Content to verify with. |

### `xavier verify features`

Scan `.gitcore/features.json` and calculate the real implementation percentage.

| Flag | Default | Description |
|---|---|---|
| `-p, --path <path>` | cwd, walking up | Project root to scan. |
| `-f, --format <format>` | `table` | `table` or `json`. |

## Onboarding

### `xavier init`

Initialize Xavier onboarding and the interactive RAG installer wizard.

| Flag | Default | Description |
|---|---|---|
| `-p, --profile <list>` | none | Data modality profiles to initialize (comma-separated), e.g. `legal,code,video,image,audio`. |
| `--storage-quota-gb <gb>` | none | Maximum storage quota to allocate. |
| `--local-only` | off | Restrict the system to local-only operation, without cloud backends. |
| `-o, --output-path <path>` | none | Output path for the generated configuration file. |
| `--non-interactive` | off | Headless mode, using defaults or the flags above. |

```bash
xavier init --profile code,docs --local-only --non-interactive
```

## Auto-Improvement

### `xavier improve run`

Run the auto-improvement loop: benchmark → gaps → experiments → (optionally) validate. Runs against the locally-loaded memory store.

Flags — these three only:

| Flag | Default | Description |
|---|---|---|
| `--autonomous` | off | Let the engine validate experiments autonomously (re-benchmark and accept beneficial changes). Without it, experiments are proposed but not executed. |
| `--json` | off | Emit the cycle result as JSON, for scripting or scheduler capture. Progress lines are suppressed so stdout stays pure JSON. |
| `--ci` | off | Autonomous and non-interactive; fails when a regression or a critical gap is present. |

The cycle is bounded, not open-ended. Every stage runs under a per-stage deadline, and the whole cycle under an overall deadline:

| Variable | Default | Description |
|---|---|---|
| `XAVIER_IMPROVE_STAGE_TIMEOUT_SECS` | `120` | Per-stage deadline for stages that can perform unbounded work. |
| `XAVIER_IMPROVE_TOTAL_TIMEOUT_SECS` | `300` | Overall deadline for one full cycle. Each stage effectively gets `min(stage, remaining overall)`. |

Out-of-range values are capped rather than rejected.

Exit codes:

| Code | Outcome |
|---|---|
| `0` | Cycle completed. |
| `124` | Cycle truncated by a deadline. The partial report is printed, the stage that did not finish is named, and partial progress is persisted to `.xavier/improvement-history.json`. |
| non-zero (`1`) | Genuine failure, e.g. partial progress could not be persisted. |

A truncated cycle is a timeout, not a success: it is reported and persisted rather than silently swallowed, and it does not exit `0`.

### `xavier improve status`

Show the last improvement cycle and the benchmark history.

```bash
xavier improve run --autonomous --json
xavier improve status
```

## Retrieval Regeneration

### `xavier regen benchmark`

Measure recall@k against a benchmark dataset and print the metrics.

| Flag | Default | Description |
|---|---|---|
| `--dataset <path>` | bundled dataset | Benchmark dataset JSON. |
| `--json` | off | Emit metrics as JSON. |

### `xavier regen tune`

Run the RRF tuner over the benchmark dataset and print the proposal. Proposals are persisted to `.xavier/tuning-history.json` so later runs can detect recall drift against the last baseline.

| Flag | Default | Description |
|---|---|---|
| `--dataset <path>` | bundled dataset | Benchmark dataset JSON. |
| `--json` | off | Emit the tuning proposal as JSON. |

### `xavier regen history`

Print the recent tuning history from `.xavier/tuning-history.json`.

| Flag | Default | Description |
|---|---|---|
| `-l, --limit <n>` | `5` | Number of recent proposals to show, newest last. |
| `--json` | off | Emit the history as JSON. |

```bash
xavier regen benchmark --json
xavier regen tune
xavier regen history --limit 10
```

## Skills

Skills allow extending Xavier with structured workflows. Note that audit/usage are read-only and that the HTTP routes (`/api/skill/audit`, `/api/skill/usage`) require authentication and never accept a client path.

### `xavier skills usage`

Shows read-only skill usage counts and harness acknowledgment coverage. Corresponds to `GET /api/skill/usage` and the MCP tool `xavier_skill_usage`.

```bash
xavier skills usage
```

### `xavier skills audit --manifest <path>`

Runs a read-only drift audit of skill packages (D02). Corresponds to `GET /api/skill/audit` (server-side `XAVIER_SKILL_MANIFEST`).

| Flag | Default | Description |
|---|---|---|
| `--manifest <path>` | required | Path to the skill manifest TOML. |

```bash
xavier skills audit --manifest skills.toml
```

### `xavier skills plan --manifest <path>`

Builds a projection plan from a manifest; writes nothing (D4).

| Flag | Default | Description |
|---|---|---|
| `--manifest <path>` | required | Path to the skill manifest TOML. |

```bash
xavier skills plan --manifest skills.toml > plan.json
```

### `xavier skills apply --manifest <path> --plan <path> [--apply]`

Applies a saved plan; only mutates the filesystem when `--apply` is set (D4).

| Flag | Default | Description |
|---|---|---|
| `--manifest <path>` | required | Path to the skill manifest TOML. |
| `--plan <path>` | required | Path to a plan JSON file previously saved from `xavier skills plan`. |
| `--apply` | `false` | Actually write changes (default is dry-run). |

```bash
xavier skills apply --manifest skills.toml --plan plan.json --apply
```

### `xavier skills rollback --manifest <path> --tx-id <id> [--apply]`

Rolls back one journaled transaction by id; conflicts are left untouched (D14).

| Flag | Default | Description |
|---|---|---|
| `--manifest <path>` | required | Path to the skill manifest TOML. |
| `--tx-id <id>` | required | Transaction id returned by a previous `xavier skills apply`. |
| `--apply` | `false` | Actually write changes (default is dry-run). |

```bash
xavier skills rollback --manifest skills.toml --tx-id 12345 --apply
```

## Maintenance

### `xavier cleanup`

Clean up empty conversation databases and the legacy store. Purges empty `*.db` files (4KB or smaller) older than `--days` in `<data dir>/conversations` and in the former `~/.xavier/conversations`, reports the legacy sqlite store, and removes it under `--apply`.

| Flag | Default | Description |
|---|---|---|
| `--dry-run` | on unless `--apply` | Report only; no file is deleted. |
| `--apply` | off | Actually delete the files. |
| `-d, --days <n>` | `0` | Only purge empty databases older than N days. |

`--dry-run` and `--apply` are not exclusive: dry run wins unless `--apply` is explicitly passed.

```bash
xavier cleanup
xavier cleanup --apply --days 30
```

### `xavier encrypt-records`

Encrypt legacy plaintext memory records at rest, per record.

| Flag | Default | Description |
|---|---|---|
| `--dry-run` | on unless `--apply` | Report only. |
| `--apply` | off | Actually encrypt the rows. |

### `xavier mirror-export`

Export a neutral mirror package (JSONL) carrying content and graph but no embeddings. Embeddings are intentionally excluded: different models live in different vector spaces, and each side recomputes its own.

| Flag | Default | Description |
|---|---|---|
| `-o, --out <path>` | required | Output JSONL file. |
| `-l, --limit <n>` | none | Limit the number of exported memory records. |
| `--since <date>` | none | Only memories created at/after this ISO-8601 date (e.g. `2026-09-01`). The graph follows the window: an edge is exported only when both endpoints are inside it, so no dangling references travel. |

### `xavier mirror-import`

Import a neutral mirror package (JSONL) with content-hash dedupe.

| Flag | Default | Description |
|---|---|---|
| `-i, --in <path>` | required | Input JSONL package file. |

```bash
xavier mirror-export --out package.jsonl --since 2026-09-01
xavier mirror-import --in package.jsonl
```

## Air Gap

Offline storage capsule protocol for USB transport. Capsules are `.swal_capsule` files encrypted with AES-256-GCM under an Argon2id-derived key.

### `xavier airgap detect`

Detect removable USB storage devices and show mount points and capacity.

| Flag | Default | Description |
|---|---|---|
| `--json` | off | Emit the device list as JSON. |

### `xavier airgap pack`

Capsule creation is disabled pending a format redesign. The subcommand remains parseable and exits non-zero; see [the capsule protocol](ARCHITECTURE/AIRGAP_CAPSULE_PROTOCOL.md).

### `xavier airgap unpack`

Decrypt and authenticate an existing capsule in memory before writing its contents. Single-file capsules write only to a user-selected output path or a name derived from the capsule file path; header filenames are display metadata only.

| Flag | Default | Description |
|---|---|---|
| `-c, --capsule <path>` | required | Path to the `.swal_capsule` file. |
| `--output <file>` | none | Explicit relative output file for a single-file capsule; mutually exclusive with `--output-dir`. |
| `-o, --output-dir <path>` | none | Relative destination directory. Single files use `<capsule-file-stem>.out` inside an existing directory. Directory capsules require a new directory created by unpack. |
| `--passphrase-file <path>` | prompt | Read the passphrase from a file; otherwise prompt interactively. |

Choose exactly one destination option. Absolute output paths, `..` components, symlinks, existing destination files, protected Xavier key areas, and `record.key`/`master.key` names (matched case-insensitively) are refused. Unpack also refuses to run when the home directory cannot be resolved, because the `~/.xavier` key area cannot then be checked. Directory entries must remain within the new extraction directory and obey the same key-name and symlink restrictions. There is no overwrite option. Passphrases on argv (`-p`/`--passphrase`) are not accepted.

Capsule key derivation uses Argon2id with 19,456 KiB memory, 2 iterations, and parallelism 1. These parameters are pinned in the code and do not change with dependency updates.

### `xavier airgap inspect`

Inspect the unencrypted header metadata of a capsule.

| Flag | Default | Description |
|---|---|---|
| `-c, --capsule <path>` | required | Path to the `.swal_capsule` file. |
| `--json` | off | Emit the header as JSON. |

```bash
xavier airgap detect
xavier airgap unpack --capsule ./backup.db.swal_capsule --output ./restored.db --passphrase-file ./capsule-passphrase.txt
xavier airgap inspect --capsule ./backup.db.swal_capsule --json
```

## Recovery

### `xavier recovery status`

Report the local recovery directory, key source, resolved key path, key fingerprint, KCV, seals, and recovery gaps without creating a record key or contacting the daemon.

| Flag | Default | Description |
|---|---|---|
| `--json` | off | Emit schema version 1 status object (`schema_version`, `recovery_dir`, `key_source`, `key_path`, `key_fingerprint`, `manifest`, `kcv`, `mnemonic_seal`, `passphrase_seal`, `seals`, `crypt_passphrase_backed_up`, `recoverable`, `warnings`). |
| `--crypt-passphrase-backed-up` | off | Operator assertion that the crypt passphrase is backed up. |

### `xavier recovery seal`

Seal the local record key using a mnemonic (`--mnemonic --words-out <path>`) or passphrase (`--passphrase --passphrase-file <path>`). Before sealing, Xavier verifies the key fingerprint against the running daemon (`GET /admin/recovery/key`); a mismatch aborts. If the daemon is unreachable, pass `--offline-i-know-the-key-is-live` after independently verifying the live key. Existing `--rekey`, `--replace-mnemonic`, and `--replace-passphrase` flows are supported. Keys, passphrases, and recovery words are never accepted as argv values.

Exit codes: `0` success; `1` failed operation or key mismatch; `2` missing non-interactive file flags or invalid CLI syntax; `3` daemon HTTP `401`/`403`; `4` unreachable daemon without offline acknowledgement.

```bash
xavier recovery status --json
xavier recovery seal --mnemonic --words-out /secure/recovery-words.txt
xavier recovery seal --passphrase --passphrase-file /secure/passphrase.txt
```

### `xavier recovery disconnect`

Disconnect the local Google Drive credential.

```bash
xavier recovery disconnect
```

## Local Users

Manages local accounts directly in `<state>/.xavier/auth.db` — the same database the HTTP server uses — so no server has to be running.

### `xavier users list`

List local accounts (id, email, role). Never prints password hashes.

### `xavier tenants list` and `xavier tenants show <id>`

Manage multi-tenant configurations. The `list` command retrieves all tenants available on the server. The `show <id>` command retrieves details of a specific tenant by its ID. Both commands support the `--json` flag to return a JSON document representing the data.

| Flag | Default | Description |
|---|---|---|
| `--json` | `false` | Emit JSON instead of a table. |

### `xavier users set-role <email> <role>`

Change the role of an account. `role` is `user` or `admin`.

| Flag | Default | Description |
|---|---|---|
| `--json` | `false` | Emit JSON instead of human-readable text. |

### `xavier users reset-password <email>`

Reset an account password: generates a strong random password, stores it with the standard Argon2id hash, and prints it **once**.

| Flag | Default | Description |
|---|---|---|
| `--json` | `false` | Emit JSON instead of human-readable text. |

### `xavier users create --email <email>`

Create a local account interactively: hidden double password prompt, the same validation and Argon2id hashing as `POST /auth/register`, plus a 24-word Spanish BIP39 recovery phrase printed **once**.

| Flag | Default | Description |
|---|---|---|
| `--email <email>` | required | Normalized to lowercase; must be unique. |
| `--role <role>` | `user` | `user` or `admin`. |
| `--name <name>` | the email | Display name. |
| `--i-understand-output-is-not-a-tty` | `false` | Allow printing the recovery phrase when stdout is not a TTY. Off by default so secrets are never dumped to a redirected stdout. |

### `xavier users totp-enroll --email <email>`

Enroll TOTP 2FA: prints a scannable Unicode QR plus the base32 secret, asks for a 6-digit confirmation code, then shows the 10 one-time backup codes. Compatible with Google and Microsoft Authenticator (SHA1, 6 digits, 30s step, issuer `Xavier`). Uses the same secret/QR generation and code verification as `POST /auth/2fa/setup` + `/auth/2fa/verify`, with no server required.

| Flag | Default | Description |
|---|---|---|
| `--email <email>` | required | Account email (case-insensitive). |
| `--i-understand-output-is-not-a-tty` | `false` | Allow printing the QR, secret and backup codes to a non-TTY stdout. |

### `xavier users totp-disable --email <email>`

Disable TOTP 2FA. Requires a valid current TOTP code or an unused backup code (consumed on use); refuses to disable otherwise.

| Flag | Default | Description |
|---|---|---|
| `--email <email>` | required | Account email (case-insensitive). |
| `--code <code>` | prompt | TOTP code or backup code; prompted interactively (hidden) when omitted. |

```bash
xavier users list --json
xavier users set-role admin@example.com admin
xavier users totp-enroll --email admin@example.com
```

## Other Commands

| Command | Description |
|---|---|
| `xavier setup` | Run interactive system detection and setup. Supports `--local` (Ollama), `--model <id>`, `--yes`, and `--json` for unattended local setup without prompts or `.env` edits. |
| `xavier quota` | Show provider quotas and limits. |
| `xavier chronicle <subcommand>` | Manage Chronicle docs/devlog workflows. |
| `xavier chat [prompt]` / `xavier ask <prompt>` | Conversational chat with memory retrieval. `-a, --agent`, `-i, --interactive`, `--json`, `-l, --limit` (default `5`), `-m, --model`. |
| `xavier exec <command...>` | Run a shell command through the RTK kernel proxy with token reduction. `-s, --session`, `-C, --cwd`. |
| `xavier reindex` | Re-index all memories missing embeddings. |
| `xavier issue pack <id>` | Package context for a GitHub issue. `-r, --repo`. |
| `xavier license <status\|accept\|show>` | Show, accept (enables mesh features), or print the license terms. |
| `xavier memory <subcommand>` | `index-self`, `consolidate` (`--start`/`--stop`/`--status`/`--nightly`), `import-markdown <dir>`, `export-markdown <dir>` (`--public-only`), `prune` (`--prefix`, `--older-than-days`, `--dry-run`, `-y`, `--json`). |
| `xavier sync <subcommand>` | `status`, `now` (`-m, --mode`, default `bidirectional`), `check`. |
| `xavier scan <subcommand>` | `system` (`-f, --format`, `-d, --detailed`) and `security` (`-f, --format`). |
| `xavier task <subcommand>` | `list` (`-p`, `-s`, `--search`, `-f`), `create <title>` (`-p`, `-d`), `run <id>`, `move <id> <status>`. |
| `xavier agent <subcommand>` | `scan`, `index`, `push`, `pull`, `chat`, `converse`, and `onboard` (`--client claude\|codex\|opencode\|generic`, `--json`, `--reveal --i-understand-output-is-not-a-tty` for non-TTY token export). `index` also takes `--codex`, `--jules`, `--antigravity`, `--opencode`. |
| `xavier cloud <subcommand>` | `status`, `set-backend <backend>`, `backup` (alias `sync`: client-side encrypted upload of every memory to Xavier Cloud, needs `PGHEART_URL`/`PGHEART_TOKEN` and `XAVIER_CLOUD_BACKUP_PASSPHRASE`), `restore [--instance]`, `verify [--deep]` (manifest, packs present, tenant usage) — each with `--json`. |
| `xavier plugin <subcommand>` | `install <name>`, `list`. |
| `xavier mini-expert <subcommand>` | `add` (`--name`, `--segment`, `--domain`, `--language`, `--clearance`, `--source-dataset`, `--model-gguf-path`, `--provider`, `--endpoint`, `--version`, `--metrics-file`, `--candidate`; all stored in the SQLite registry), `list`, `activate <name> <version>`, `retire <name> [--version]`, `serve` (`--name`; makes sure active experts exist in Ollama, whose address comes from `XAVIER_LOCAL_LLM_URL`; `--port` is rejected). Only `local`/`ollama` providers are served by the expert router and `ask_expert`; other providers are honoured only by the legacy HTTP invoke route. `XAVIER_EXPERT_THRESHOLD` is clamped to [-1, 1] (NaN/inf use the default 0.6). |
| `xavier node <subcommand>` | SWAL node identity: `create`, `recover`, `status`, `anchor`, `anchor-pack`. |
| `xavier nodes <subcommand>` | Node provisioning: `add`, `list`, `show`, `rotate`, `remove`, `status`. |
| `xavier governance <subcommand>` | `list`, `create <title> <description>`, `status <id>`, `vote <id>`, `council`. |
| `xavier tenants <subcommand>` | `list` (`--json`), `show <id>` (`--json`). |
| `xavier wallet <subcommand>` | `balance`, `transactions` (`-l, --limit`, default `10`). Skeleton. |
| `xavier maturity <subcommand>` | Feature maturity scan and reporting. |
| `xavier telecom <subcommand>` | Private node-to-node telecom. |
| `xavier index-self` | Index foundational documentation into the memory store. |
| `xavier nav telemetry [kind]` | Navigation telemetry; pass `hotspots` for the top-10 visited nodes. |

## Configuration (`xavier config`)

Inspect effective settings and edit runtime overrides without contacting the daemon or loading a vault. Keys use dotted `XavierSettings` paths. Every subcommand accepts `--json` (`schema_version: 1`, `ok`).

- `xavier config list [--json]` — List effective values with `source` (`default`, `config-file`, `runtime-state`, `env`) and `env_var`.
- `xavier config get <key> [--json]` — Show one key's effective value and source.
- `xavier config explain <key> [--json]` — Show value, source, config/runtime file paths, and `restart_required: true`.
- `xavier config path [--json]` — Print config and runtime-state paths.
- `xavier config set <key> <value> [--json]` — Validate and atomically write (`0600`) a runtime override. Sensitive fields require `--value-file <path>` or `--value-stdin` (never positional argv); vault-managed credentials are rejected with a vault/env hint.
- `xavier config unset <key> [--json]` — Remove a runtime override.
- `xavier config validate [--json]` — Check for malformed JSON, unknown keys, type errors, invalid local model config, and relative paths. Exits `1` on problems.

```bash
xavier config list --json
xavier config get memory.data_dir --json
xavier config set server.port 8200 --json
xavier config validate --json
```

## Language Models (`xavier llm` & `xavier models`)

### `xavier llm`

Configure and probe the general language model or explanation model (`--scope general|explain`, default `general`). Every subcommand accepts `--json`.

- `xavier llm status [--scope general|explain] [--json]` — Report effective provider, model, base URL, sources, API key presence (`set`/`unset`), and daemon `/health` status.
- `xavier llm set --provider <local|openai|openrouter|groq|anthropic> --model <id> [--url <url>] [--api-key-file <path> | --api-key-stdin] [--scope general|explain] [--json]` — Save runtime LLM settings and store API keys in the encrypted provider vault (never argv or runtime JSON).
- `xavier llm list-models [--scope general|explain] [--timeout-secs <1-120>] [--json]` — Query the provider's `/models` endpoint directly.
- `xavier llm test [--scope general|explain] [--timeout-secs <1-120>] [--json]` — List models and run a one-token completion probe (exit codes: `0` ok, `1` failure, `2` invalid input, `3` HTTP 401/403, `4` connection/timeout).

```bash
xavier llm status --json
xavier llm set --provider local --model llama3.2 --url http://127.0.0.1:11434/v1 --json
xavier llm test --scope explain --json
```

### `xavier models`

Manage and fetch local/offline embedding models (ADR-042).

- `xavier models fetch --model <name>` — Fetch and verify an embedding model asset (e.g. `embeddinggemma`) into the local model store.
- `xavier models list [--json]` — List configured local model directories and asset status.

## Cloud Authentication (`xavier login`, `xavier auth`, `xavier logout`)

Authenticate the CLI against Xavier Cloud (SWAL Mesh) via browser/1-click magic link or direct token, saving the session token into the hardware vault.

### `xavier login`

| Flag | Default | Description |
|---|---|---|
| `-e, --email <email>` | none | Account email to authenticate with. |
| `--cloud-url <url>` | `https://xavier-cloud.swal.network` | Xavier Cloud endpoint URL. |
| `--token <token>` | none | Direct session token login (bypasses browser magic link). |
| `--totp-code <code>` | `XAVIER_TOTP_CODE` | 6-digit TOTP 2FA code for headless/automated login. |
| `--no-browser` | `false` | Do not automatically open the default web browser. |
| `--status` | `false` | Show current authentication status instead of logging in. |
| `--json` | `false` | Output results in JSON format. |

### `xavier auth`

Grouped authentication subcommands:
- `xavier auth login [LoginArgs]` — Same flags as `xavier login`.
- `xavier auth status [--json]` — Show current Xavier Cloud authentication status.
- `xavier auth logout [--json]` — Log out from Xavier Cloud.

### `xavier logout [--json]`

Top-level alias for `xavier auth logout [--json]`.

## Audit & Remediation (`xavier audit` & `xavier remediate`)

Requires compiling with `--features v1-audit` (included in `ci-safe` and `release-safe`).

### `xavier audit`

Read-only Information Audit & Data Research (SPEC-003).

- `xavier audit run [--scope <scope>] [--mode enterprise|research|personal] [--format md|json|both] [--out <path>] [--data-dir <path>] [--code-graph <path>]` — Run a read-only information audit.
- `xavier audit contradictions [--severity critical|high|medium|low|all] [--json] [--data-dir <path>] [--code-graph <path>]` — List detected contradictions, staleness, and structural gaps.
- `xavier audit topology [--json] [--data-dir <path>] [--code-graph <path>]` — Show the topology map of local sources and connected Xavier nodes.
- `xavier audit verify-claim --subject <subject> [--json] [--data-dir <path>] [--code-graph <path>]` — Query the Claim → Evidence corroboration matrix for a subject.

### `xavier remediate`

Local CLI-admin quarantine and remediation. Intentionally restricted to local CLI administration and never exposed via MCP. Mutating subcommands default to dry-run and require `--apply --backup-receipt <path>`.

- `xavier remediate status [--data-dir <path>] [--code-graph <path>] [--json]` — Read-only pre-remediation snapshot (FTS5, embeddings, quarantine, CodeGraph).
- `xavier remediate semantic-audit [--data-dir <path>] [--batch-size <n>] [--out <path>]` — Bounded-RAM live semantic audit (read-only) with automatic secret redaction.
- `xavier remediate quarantine-scan [--data-dir <path>] [--apply] [--backup-receipt <path>]` — Scan unreadable `memory_records` into `memory_quarantine`.
- `xavier remediate apply --step <rem001|rem002|rem003|rem004|rem005|all> [--data-dir <path>] [--code-graph <path>] [--max-links-per-memory <n>] [--apply] [--backup-receipt <path>]` — Execute controlled remediation steps under `BackupGate` (`all` runs REM-001, REM-002, REM-003, REM-005; REM-004 must be requested explicitly).
- `xavier remediate link-code-graph [--data-dir <path>] [--code-graph <path>] [--max-links-per-memory <n>] [--apply] [--backup-receipt <path>]` — Dedicated `REM-004` linker populating `memory_symbol_links`.
- `xavier remediate restore-quarantine --id <id>... [--data-dir <path>] [--apply] [--backup-receipt <path>]` — Restore quarantined memory IDs back to pending.

## Workspaces, Indexing & Repositories (`xavier index`, `xavier projects`, `xavier repo`)

### `xavier index [--json]`

- `xavier index add <path>` — Add a path to the index.
- `xavier index status` — Show index status.

### `xavier projects`

- `xavier projects list [--json] [--all]` — List Xavier projects (workspaces); `--all` includes scratch/temp workspaces.

### `xavier repo`

Manage the per-repo Xavier memory package (`<repo>/.xavier/config.toml`).

- `xavier repo config init [--force] [-C, --root <path>] [--json]` — Create a commented `config.toml` (refuses to clobber unless `--force`).
- `xavier repo config show [-C, --root <path>] [--json]` — Show effective repo config and project ID provenance.
- `xavier repo config set <key> <value> [-C, --root <path>] [--json]` — Set `project_id`, `name`, `clearance`, `sync_codegraph`, `embedding_dimensions`, or `retention_days`.
- `xavier repo pack [-C, --root <path>] [--memory] [--json]` — Encrypt `code_graph.db` (and optionally memory DB snapshot) into `code_graph.db.enc`.
- `xavier repo unpack [-C, --root <path>] [--memory] [--json]` — Decrypt `code_graph.db.enc` back into `code_graph.db` and show its header.
- `xavier repo adopt [-C, --root <path>] [--global-db <path>] --dry-run` — Dry-run adoption of memories from the global DB into the repo store.

## Spaces (`xavier space`)

Manage isolated Xavier spaces.

- `xavier space create <id> [--label <label>...] [--local]` — Create a new space.
- `xavier space delete <id> [--json] [--local]` — Delete a space.
- `xavier space use <id> [--json]` — Set the active space.
- `xavier space list [--json] [--local]` — List all spaces.
- `xavier space unlock <id> --mode <mode>` — Unlock a space.
- `xavier space status <id> [--json]` — Check space lock status.
- `xavier space members <id> [action]` — Manage space members.
- `xavier space invites <id> [action]` — Manage space invites.
- `xavier space accept <invite_id> <display>` — Accept a space invite.
- `xavier space lock [--json]` — Currently unsupported on this version; exits with code `5` (distinct from `1` for a failed operation) and prints an error to stderr (or `{"ok": false, ...}` with `--json`).

## Zero-Handoff Capsules (`xavier capsule`)

Encrypted context capsule storage backed by Cloudflare R2.

- `xavier capsule push <capsule_id> [-f, --file <path>] [-d, --data <payload>] [--json]` — Push an encrypted context capsule to R2.
- `xavier capsule pull <capsule_id> [-o, --output <path>] [--json]` — Pull and decrypt a context capsule (`<id>` or `swal-capsule://<id>`).

## Living Knowledge Wiki (`xavier wiki`)

- `xavier wiki compile [path] [-f, --force]` — Compile codebase AST and docs into living wiki markdown dossiers.
- `xavier wiki lint [path] [--json]` — Run integrity linter over the living wiki (detects broken links, orphans, drift).
- `xavier wiki status [path] [--json]` — Display living wiki health, entity counts, hubs, and status.
- `xavier wiki export [-o, --out <path>]` — Export wiki from SQLite container to flat Markdown files (defaults to `.xavier/wiki`).

## `xavier backup`

`xavier backup create [--out DIR] [--json]`

Creates a local snapshot of the Xavier data directory. 

* The backup process uses SQLite's backup API to snapshot all `*.db` and `*.sqlite3` SQLite files to the output directory to ensure consistent backups.
* Regular files are copied as-is. 
* A `manifest.json` file is written out that records file hashes, sizes, the creation time and Xavier version. 
* If `--out` is not specified, it defaults to `<data_dir>/backups/<UTC timestamp>` (with a numeric suffix if already taken). An explicit `--out` must not already exist.
