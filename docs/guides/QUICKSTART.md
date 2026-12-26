# Quick Start Guide

Get Xavier running and make your first authenticated CLI or HTTP call in under 5 minutes.

## Prerequisites

- **Rust** `1.95+` (`rustup install stable`) when building from source
- Or **Docker** when running the container image

## Installation

### From Source

```bash
git clone https://github.com/southwest-ai-labs/xavier.git
cd xavier
cargo build --release
./target/release/xavier http
```

For local GPU-accelerated embeddings via GLLM (`--features local-gllm`), build with:

```bash
cargo build --release --features local-gllm
```

### From Binary

Download from GitHub Releases for your platform.

### Docker

```bash
docker run -p 8006:8006 -e XAVIER_TOKEN=your-secret-token ghcr.io/southwest-ai-labs/xavier:latest
```

## Configuration

Set the core environment variables before starting the server:

| Variable | Required | Default | Description |
|----------|----------|---------|-------------|
| `XAVIER_TOKEN` | **Yes** | — | Authentication token for protected HTTP endpoints (`X-Xavier-Token`) |
| `XAVIER_HOST` | No | `127.0.0.1` | HTTP bind address |
| `XAVIER_PORT` | No | `8006` | HTTP server port |
| `XAVIER_URL` | No | `http://127.0.0.1:8006` | Client-facing base URL |
| `XAVIER_EMBEDDING_PROVIDER_MODE` | No | `auto` | Embedding mode: `local`, `cloud`, or `disabled` |

### Optional Local GLLM Embedding Configuration

When built with `--features local-gllm`, configure the local embedding model via environment variables:

```bash
export XAVIER_GLLM_MODEL="Qwen/Qwen3-Embedding-4B"   # or Qwen/Qwen3-Embedding-0.6B (1024d)
export XAVIER_GLLM_DIMENSION="2560"
export WGPU_BACKEND="vulkan"                          # optional GPU backend preference
export XAVIER_EMBED_WARMUP="true"
export XAVIER_EMBEDDING_CACHE_ENABLED="true"
```

## First Steps (CLI)

1. **Start the server:**
   ```bash
   export XAVIER_TOKEN="your-secret-token"
   xavier http
   ```

2. **Add your first memory:**
   ```bash
   xavier add "Hello Xavier!" "First Memory" --kind semantic
   ```

3. **Search and recall:**
   ```bash
   xavier search "hello"
   xavier recall "hello"
   ```

4. **Check health and stats:**
   ```bash
   xavier health
   xavier stats
   ```

## First Steps (HTTP API)

```bash
export XAVIER_URL="${XAVIER_URL:-http://localhost:8006}"
export XAVIER_TOKEN="${XAVIER_TOKEN:?set-a-long-random-token-first}"

# Health check
curl -s "$XAVIER_URL/health"

# Store a memory
curl -s -X POST "$XAVIER_URL/memory/add" \
  -H "X-Xavier-Token: $XAVIER_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"content": "Hello from Xavier!", "path": "test/intro", "metadata": {"kind": "episodic"}}'

# Search memories
curl -s -X POST "$XAVIER_URL/memory/search" \
  -H "X-Xavier-Token: $XAVIER_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"query": "hello", "limit": 5}'
```

## Preflight Check

Before working on tasks or creating releases, run the SWAL preflight runner from its repository (it is not published to npm):

```bash
# One-time setup
git clone https://github.com/southwest-ai-labs/swal-preflight
cd swal-preflight && npm install

# Check version manifest synchronization across repositories
node ./bin/swal-preflight.js check --cwd /path/to/xavier

# Run wave preflight scan with JSON output
node ./bin/swal-preflight.js preflight --wave 10 --json
```

## Next Steps

- [CLI Reference](../CLI.md) - Full CLI documentation
- [API Reference](../api/README.md) - HTTP API details
- [MCP Integration](./MCP_INTEGRATION.md) - Connect to AI clients
- [Architecture](../ARCHITECTURE.md) - System design overview
