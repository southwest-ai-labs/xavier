---
title: "Local Operation (LLM + Embeddings via Ollama)"
description: "Local-first LLM and embedding operation via Ollama with cloud fallback and graceful degradation to memory"
---

**Status:** `stable` | **Last Tested:** 2026-08-04

## Overview
Xavier supports fully local operation for both language model inference and embeddings via Ollama, with automatic fallback to configured cloud providers and graceful degradation to memory-only retrieval when no external or local model provider is reachable.

## Architecture & Design
- **Local Provider Auto-Detection:** Probes local Ollama availability (including local embedding models such as `embeddinggemma`) and respects explicit local-first configuration signals.
- **Ordered Fallback Chain:** Prioritizes local Ollama inference and embeddings, falls back cleanly to configured cloud providers when enabled, and degrades gracefully to headless memory retrieval when no provider responds.
- **Runtime Observability & Hot-Swap:** Exposes usage counters, provider health metrics, and live Ollama model hot-swap controls in the panel and API.

## Implementation Paths
- `src/embedding/` (local Ollama probing, auto-selection, and cloud provider fallback priorities)

## Test References
- `test_auto_respects_explicit_local_signal`
- `test_auto_triggers_probe_ollama_reachable_with_embeddinggemma`
- `test_cloud_config_priorities`
- `tests/cli_provider_live_routes_e2e.rs::test_provider_live_routes`
- `tests/cli_provider_exit_codes_e2e.rs::provider_fallback_exits_unsupported_without_side_effects`

### Functional Local Operation Example
Verify Ollama is reachable locally and point Xavier at your local endpoint:

```bash
# Confirm Ollama is serving models locally
curl -s http://127.0.0.1:11434/api/tags

# Run Xavier in local-first mode
OLLAMA_HOST="http://127.0.0.1:11434" xavier serve
```
