# AGENTS.md — `crates/xavier-retrieval`

## Propósito y Fronteras (ADR-019 & ADR-033)
- Motor puro de recuperación de alta precisión (>90% Recall@5) desacoplado de SQLite, HTTP y ONNX.
- **Cero `unsafe` (`#![forbid(unsafe_code)]`)**, cero I/O, cero `tokio`, 100% compilable offline.
- Compone tres señales deterministas y semánticas:
  1. `BM25` (léxico/identificadores exactos),
  2. `Dense` (similitud vectorial `sqlite-vec` / `pgvector`),
  3. `CodeGraph AST` (símbolos, imports y vecindad estructural 1-hop desde `<repo>/.xavier/code_graph.db`).
- El reranker externo (Cross-Encoder ONNX / SLM local) se inyecta vía `RerankerPort` envuelto en `FallbackChain<P>`, degradando de forma explícita y observable al `LexicalWindowReranker` determinista si el modelo falla o se desconecta.

## Invariantes Críticas
1. **UTF-8 Safe Windows:** `extract_query_window` jamás corta en medio de un carácter multibyte (tildes, `ñ`, emojis).
2. **Deduplicación antes de Top-K:** Reportes o fragmentos repetidos (mismo `dedupe_key` o contenido normalizado) se colapsan antes de aplicar `limit` y `max_chars_per_doc`.
3. **Resiliencia Observable:** Si el reranker primario (ONNX/LLM) dispara el circuit breaker, `HybridRetrievalPipeline` devuelve `degraded = true` y reporta `CapabilityHealth` para `/health`.

## Verificación Obligatoria
```bash
cargo test --offline -p xavier-retrieval
cargo clippy --offline -p xavier-retrieval --all-targets -- -D warnings
```
