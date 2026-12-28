---
title: CLI Reference
description: Command line interface for Xavier
---

# CLI Reference

The canonical Xavier CLI reference is maintained in **[`docs/CLI.md`](https://github.com/southwest-ai-labs/xavier/blob/main/docs/CLI.md)**.

## Command Model

Xavier combines server, HTTP client, and local/offline commands in a single binary:

- **Server & service commands** (`xavier http`, `xavier mcp`, `xavier service`) run or manage local Xavier services. `xavier http` binds to `XAVIER_HOST` (default `127.0.0.1`) and `XAVIER_PORT` (default `8006`).
- **HTTP client commands with local fallback** use `XAVIER_URL` (falling back to `XAVIER_HOST` + `XAVIER_PORT` or settings default `http://127.0.0.1:8006`) and `XAVIER_TOKEN`. Memory commands such as `xavier search`, `xavier recall` (including `--json`), and `xavier stats` fall back to the local SQLite store when the daemon is unreachable and accept `--offline-ok` to permit local fallback on HTTP `401`/`403`.
- **Additional CLI workflows** — including `xavier add --path`, `xavier hook session-start --client <claude|codex>`, `xavier code` subcommands, `xavier doctor`, `xavier config`, and `xavier backup` — are documented in full in [`docs/CLI.md`](https://github.com/southwest-ai-labs/xavier/blob/main/docs/CLI.md).

## Full Reference

- [Xavier CLI Reference (`docs/CLI.md`)](https://github.com/southwest-ai-labs/xavier/blob/main/docs/CLI.md)
