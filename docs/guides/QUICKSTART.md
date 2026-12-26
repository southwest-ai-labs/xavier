# Quick Start Guide

## Installation

### From Source

```bash
git clone https://github.com/southwest-ai-labs/xavier.git
cd xavier
cargo build --release
./target/release/xavier http
```

### From Binary

Download from GitHub Releases for your platform.

### Docker

```bash
docker run -p 8006:8006 ghcr.io/southwest-ai-labs/xavier:latest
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

## First Steps

1. **Start the server:**
   ```bash
   xavier http
   ```

2. **Add your first memory:**
   ```bash
   xavier add "Hello Xavier!" "First Memory"
   ```

3. **Search:**
   ```bash
   xavier search "hello"
   ```

4. **Check stats:**
   ```bash
   xavier stats
   ```

## Next Steps

- [CLI Reference](./CLI_REFERENCE.md) - Full CLI documentation
- [API Reference](../api/README.md) - HTTP API details
- [MCP Integration](./MCP_INTEGRATION.md) - Connect to AI clients
