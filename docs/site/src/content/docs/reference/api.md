---
title: API Reference
description: Complete API endpoints for Xavier
---

# API Reference

Complete reference for the Xavier HTTP endpoints implemented by the Rust server.

This page describes the broader HTTP surface implemented in the repository. The current `xavier http` entry point is still converging toward this full contract, so some routes should be treated as beta or conditional until the `1.0` stabilization pass is complete.

## Base URL

```text
http://localhost:8006
```

## Authentication

Xavier supports two active authentication mechanisms in the live server router (`src/cli/server.rs`):

1. **Server Token (`X-Xavier-Token`)**: Required for direct CLI, script, and agent calls against protected endpoints (all routes except unauthenticated probes such as `GET /health`, `GET /readiness`, and public `/auth/*` login/registration endpoints).

```bash
curl -H "X-Xavier-Token: <your-token>" ...
```

2. **Session-based JWT + 2FA (`/auth/*`)**: Mounted at `/auth/*` (backed by `.xavier/auth.db` and `src/auth2/`, rate-limited by `XAVIER_AUTH_RATE_LIMIT`, default 20 req/min). Includes `POST /auth/register`, `POST /auth/login`, `POST /auth/refresh`, `POST /auth/logout`, `POST /auth/2fa/setup`, `POST /auth/2fa/verify`, `POST /auth/recovery`, `GET /auth/check-users`, `GET /auth/status`, and OAuth routes. Root-token session management is available at `POST /v1/auth/session`, `GET /v1/auth/sessions`, and `DELETE /v1/auth/sessions/{id}`.

All responses include an `X-Request-Id` header for operational tracing.

## Endpoints Overview

| Method | Endpoint | Description |
|--------|----------|-------------|
| GET | `/health` | Health check |
| GET | `/readiness` | Runtime and dependency readiness (`GET /ready`, `GET /v1/health/ready`) |
| GET | `/build` | Build and provider metadata |
| POST | `/auth/register` | Register local user account (Argon2id + 24-word BIP39 recovery phrase) |
| POST | `/auth/login` | Authenticate user and issue JWT `access_token` + `refresh_token` |
| POST | `/auth/refresh` | Rotate refresh token and issue a fresh JWT pair |
| POST | `/auth/logout` | Revoke a refresh token |
| POST | `/auth/2fa/setup` | Enroll TOTP 2FA (JWT-protected) |
| POST | `/auth/2fa/verify` | Verify TOTP enrollment code (JWT-protected) |
| POST | `/auth/recovery` | Recover account with 24-word BIP39 seed phrase |
| GET | `/auth/status` | Introspect active JWT session |
| POST | `/memory/add` | Add memory |
| POST | `/memory/delete` | Delete memory by `id` or `path` |
| POST | `/memory/search` | Search memories |
| POST | `/memory/query` | Query through runtime |
| POST | `/memory/consolidate` | Trigger memory consolidation |
| GET | `/memory/stats` | Memory statistics (`GET /v1/stats`) |
| GET | `/memory/graph/entities` | List `EntityGraph` entities |
| GET | `/memory/graph/entities/{entity_id}` | Fetch one `EntityGraph` entity |
| GET | `/memory/graph/relations` | List `EntityGraph` relations |
| GET | `/memory/graph/view` | Graph view projection |
| GET | `/v1/account/usage` | Authenticated usage, quotas, and optimization counters |
| POST | `/v1/context/package` | One-shot token-budgeted context packaging |
| POST | `/code/scan` | Index a source tree |
| POST | `/code/find` | Search indexed symbols |
| GET | `/code/stats` | Code index statistics |
| GET/POST/DELETE | `/mcp` | MCP Streamable HTTP / SSE transport (default port `8100`) |
| GET | `/panel` | Panel shell when frontend assets are built |
| GET/POST/DELETE | `/panel/api/*` | Panel API when panel support is enabled |
| GET/POST/PUT/DELETE | `/v1/memories*` | V1 memory API |

## Health

### GET /health

Returns a minimal service health payload.

### GET /readiness

Returns readiness information for workspace, memory store, code graph, embeddings, and configured model provider.

### GET /build

Returns build metadata plus memory-store and provider details when the active server surface exposes the route.

## Memory

### POST /memory/add

```json
{
  "content": "Memory content",
  "path": "project/context",
  "metadata": {
    "tags": ["tag1", "tag2"]
  }
}
```

### POST /memory/search

```json
{
  "query": "search term",
  "limit": 10
}
```

### POST /memory/query

```json
{
  "query": "What is Xavier?",
  "limit": 10
}
```

### POST /memory/delete

Delete by `id` or `path`.

### GET /memory/graph/entities & /memory/graph/relations

Returns entities (`GET /memory/graph/entities`, `GET /memory/graph/entities/{entity_id}`), relations (`GET /memory/graph/relations`), and graph view projections (`GET /memory/graph/view`) from `EntityGraph`.

## Panel

Panel APIs are authenticated with the same Xavier token middleware as the rest of the protected HTTP surface.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/panel/api/threads` | List saved panel threads |
| POST | `/panel/api/threads` | Create a panel thread from an optional title/message |
| GET | `/panel/api/threads/{thread_id}` | Fetch one thread and its messages |
| DELETE | `/panel/api/threads/{thread_id}` | Delete a saved thread |
| POST | `/panel/api/chat` | Append a user message and return deterministic structured assistant output for panel rendering |

By default panel thread data is stored under the workspace data directory. Set `XAVIER_PANEL_STORE_DIR` to override the storage path for tests or deployments.

## Release Notes

- The current release line is `1.4.0` (`ADR-056` core scope).
- CLI memory commands talk to the running HTTP server and fall back to local storage for selected commands.
- Panel shell availability depends on built frontend assets.

## Account and Workspace

### GET /v1/account/usage

Returns workspace usage, request units, and optimization counters.

### POST /v1/context/package

One-shot context packaging endpoint for external agents (Hermes/Gestalt). Runs a ranked snippet-mode search within token budget limits:

```json
{
  "query": "rust memory architecture",
  "max_tokens_budget": 1024,
  "limit": 10,
  "kinds": ["decision", "document"],
  "path_prefix": "features/"
}
```

Response:

```json
{
  "snippets": [
    {
      "id": "01J...",
      "path": "features/core/architecture",
      "kind": "decision",
      "score": 0.89,
      "snippet": "Architecture decisions regarding memory layers..."
    }
  ],
  "total_tokens_estimate": 240,
  "truncated": false,
  "ranking_meta": {
    "total_candidates": 5,
    "included_count": 1
  }
}
```

## Model Context Protocol (MCP)

Xavier provides native MCP over STDIO and HTTP SSE at port `8100` (`/mcp`):

### JSON-RPC `server/discover`

Returns the full server capabilities, tool counts, and prompt catalog for standard MCP clients:

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "server/discover",
  "params": {}
}
```

Response headers emit `mcp-session-id: <ulid>` for streamable-HTTP protocol compatibility.

## Public Dataset Export

Generated `xavier-dataset/` exports (`xavier export --public`) provide immutable, read-only NDJSON snapshots (`dataset_manifest.json`, `memories.ndjson`, `entities.ndjson`, `entity_edges.ndjson`, `timeline_events.ndjson`, `git_commits.ndjson`, `code_symbols.ndjson`, `code_relations.ndjson`, `ck_metrics.ndjson`) that can be served from GitHub raw, object storage, or a CDN. For live mesh peer discovery on the HTTP server, use `GET /mesh/public/nodes` or `GET /v1/mesh/public/nodes`.

## Code Index

### POST /code/scan

Rebuilds the code index for a target path.

### POST /code/find

Searches indexed symbols with optional kind filtering.

### GET /code/stats

Returns indexed file and symbol counts.

## Environment Variables

| Variable | Default | Description |
|----------|---------|-------------|
| `XAVIER_URL` | from `config/xavier.config.json` | Canonical client base URL for HTTP API calls |
| `XAVIER_TOKEN` | required | Auth token for protected routes |
| `XAVIER_PORT` | `8006` | HTTP bind port |
| `XAVIER_HOST` | `0.0.0.0` | Bind address |
| `XAVIER_CONFIG_PATH` | `config/xavier.config.json` | Path to runtime JSON config |
| `XAVIER_LOG_LEVEL` | `info` | Log verbosity |

## Errors

Auth failures return status `401` with:

```text
Unauthorized: Invalid or missing X-Xavier-Token
```
