# MCP Integration Guide

Xavier supports the Model Context Protocol (MCP) for seamless integration with AI clients.

## Supported Clients

- **Claude Desktop** (Windows, macOS, Linux)
- **Cursor**
- **Windsurf**
- **OpenCode**
- **Hermes Agent**
- **VSCode** (via Claude / Cline extensions)
- **Other MCP-compatible clients**

## Transport Modes

Xavier supports two MCP transport modes:
- **Stdio Transport:** Started via `xavier mcp`. Reads standard input/output using JSON-RPC 2.0 (recommended for local IDE integrations; no running HTTP daemon required).
- **Streamable HTTP / SSE Transport:** Served via `xavier http` on `:8100` (`POST /mcp`, `GET /mcp`, Protocol `2026-07-28`).

## RAG Capabilities

AI agents can use Xavier via MCP as a Retrieval-Augmented Generation (RAG) backend. For detailed information on tools and strategies, see the [RAG Usage Guide](./RAG_USAGE_GUIDE.md).

## Ports — do not confuse

| Service | Port | Notes |
|---------|------|-------|
| Main HTTP API (REST memory, health) | **:8006** | `POST /memory/search`, etc. |
| **JSON-RPC MCP (canonical)** | **:8100** | `xavier mcp` / `xavier http --mcp-port` — `POST /mcp` |
| Legacy REST tool list | `:8006/mcp/tools` | **Deprecated** — response includes `deprecated: true`; use JSON-RPC on :8100 |

See also [MCP Contract](../MCP_CONTRACT.md).

## Setup

### 1. Configure Claude Desktop

Add to your MCP settings file:

**Windows:** `%APPDATA%\Claude\claude_desktop_config.json`
**macOS:** `~/Library/Application Support/Claude/claude_desktop_config.json`

```json
{
  "mcpServers": {
    "xavier": {
      "command": "xavier",
      "args": ["mcp"],
      "env": {
        "XAVIER_TOKEN": "your-secret-token",
        "XAVIER_DATA_DIR": "~/.local/share/xavier"
      }
    }
  }
}
```

The same `command` and `args` work on Windows, macOS and Linux, and no daemon has to be running (`XAVIER_DATA_DIR` is optional).

`xavier mcp` indexes the Git repository it is started in: the first index runs in the background, and later commits are applied within 30 seconds. It writes to `<repo>/.xavier/`, which ignores its own files in Git. Uncommitted edits are not picked up until they are committed. A repository rooted at the home directory is skipped. Set `XAVIER_MCP_CODEGRAPH_SYNC=0` to turn this off and use `xavier code scan .` instead.

### 2. Cursor (`.cursor/mcp.json`)

```json
{
  "mcpServers": {
    "xavier-memory": {
      "command": "xavier",
      "args": ["mcp"]
    }
  }
}
```

### 3. Hermes Agent (`~/.hermes/config.yaml`)

```yaml
memory:
  provider: "xavier"
  endpoint: "http://localhost:8006"
  token: "${XAVIER_TOKEN}"
```

### 4. Automated Onboarding Snippet Generator

Generate client-specific MCP config snippets (Claude, Codex, OpenCode, or generic) without exposing secrets:

```bash
xavier agent onboard --client claude --json
xavier agent onboard --client codex
xavier agent onboard --client opencode --json
```

### 5. Session Context Hook (Claude Code, Codex)

`xavier hook session-start` gives a new session the latest memories of the
repository it opens in: up to five records stored under `projects/<repository>/`.
Linked worktrees use the name of the main repository.

Claude Code, in `~/.claude/settings.json`; Codex, in `~/.codex/hooks.json` with
`--client codex`:

```json
{
  "hooks": {
    "SessionStart": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "xavier hook session-start --client claude",
            "timeout": 10
          }
        ]
      }
    ]
  }
}
```

The hook reads `XAVIER_URL` and `XAVIER_TOKEN`. If Xavier is stopped, slow (over
5 seconds) or rejects the token, the session starts without the extra context.
Memories are quoted as untrusted evidence, and the hook stores nothing.

### 6. Restart Your Client

After saving the configuration, restart Claude Desktop, Cursor, or your MCP host.

## Available MCP Tools (canonical)

Agent loop: **`mem_search` → `memory_context` / `get_memory` → `create_memory`**

| Tool | Description |
|------|-------------|
| `mem_search` | Fat index search (structured candidates; prefer over aliases) |
| `memory_context` | Page-in full/partial content by ids or query |
| `get_memory` | Fetch one memory by id |
| `create_memory` | Persist a new memory document |
| `memory_save` | Save free-form text with optional namespace |
| `health_check` | Structured health + tool count |

Deprecated aliases (still listed for compat): `search_memory`, `memory_search`. Alias: `mem_context` → `memory_context`.

## Usage

Once configured, you can ask Claude things like:

- "Search my memory for architecture decisions"
- "Remember that I prefer tabs over spaces"
- "Find the code that handles authentication"

Xavier will be consulted automatically for relevant context.

## Security

All MCP requests are subject to the same security scanning as HTTP requests. Prompt injection attempts will be blocked automatically.


## Contract smoke

Run the contractual MCP/HTTP smoke (stdio JSON purity, required tools, `/memory/search` auth, optional `:8100` Origin):

```bash
./scripts/smoke/mcp_contract.sh
```

See also `scripts/smoke/README.md`. Sources repo `.env` for `XAVIER_TOKEN` (never prints secrets). Exit code is non-zero on failure.

## Troubleshooting

### Connection Issues

1. Verify main API health: `curl http://localhost:8006/health`
2. Verify MCP JSON-RPC: `curl -X POST http://localhost:8100/mcp -H 'Content-Type: application/json' -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'`
3. Check token matches between config and environment

### Performance

- Vector search is ~7ms average
- First request may be slower due to connection initialization
