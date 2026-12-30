# Architecture Decision Records (ADR)

**Proyecto:** Xavier

---

## Índice de ADRs

*Lista completa de decisiones de arquitectura (generada automáticamente desde `docs/adr/*.md` por `scripts/ledger-docs-sync.py`; no editar a mano).*

<!-- adr:index:start -->
Total ADRs: 44 (0 ID collisions). Generated from `docs/adr/*.md` by `scripts/ledger-docs-sync.py`; do not edit by hand.

| ID | Título | Estado | Fecha |
|---|---|---|---|
| [ADR-057](ADR-057-mcp-compact-query-pipeline.md) | Compact MCP Surface & Declarative Multi-Tool Query Pipeline (`xavier_query`) | Propuesto | 2026-12-29 |
| [ADR-056](ADR-056-core-scope.md) | Core Scope and Retirement of Unused Workspace Crates | Aceptado | 2026-12-23 |
| [ADR-054](ADR-054-swal-chain-dek-gate.md) | Sovereign DEK gate: on-chain receipt before releasing a wrapped key | Propuesto | 2026-12-07 |
| [ADR-053](ADR-053-mcp-result-envelope-and-codegraph-freshness.md) | MCP 2026-07-28 result envelope and CodeGraph freshness | Aceptado | 2026-12-06 |
| [ADR-052](ADR-052-v1-route-surface.md) | V1 HTTP route surface | Aceptado | 2026-11-30 |
| [ADR-051](ADR-051-release-signing-and-update-trust.md) | Release signing and update trust | Aceptado | 2026-11-30 |
| [ADR-050](ADR-050-cloud-2fa-and-zero-loss-sync.md) | Cloud 2FA, Multi-Tenant Persistence & Zero-Loss Context Capsule Sync | Aceptado (2026-11-05) | 2026-11-05 |
| [ADR-049](ADR-049-multimodal-embeddings.md) | Multimodal In-Process Embeddings (SigLIP Vision 768d & CLAP Audio 512d) | Aceptado (2026-11-03) | 2026-11-03 |
| [ADR-048](ADR-048-cloudflare-passwordless-auth.md) | Cloudflare-Hosted Passwordless Authentication for SWAL / Xavier (swal.network) | Propuesto | 2026-11-02 |
| [ADR-047](ADR-047-mcp-error-channels.md) | MCP error channels by phase | Aceptado (Brahyan, 2026-10-23) | 2026-10-23 |
| [ADR-046](ADR-046-marketplace-currency-settlement-licensing.md) | Marketplace currency, settlement and licensing | Propuesto | 2026-10-16 |
| [ADR-046-ADDENDUM](ADR-046-ADDENDUM-swal-chain-v2.md) | Desbloqueo de `xavier-market` v2 sobre `swal-chain v0.5.0` (ADR-009) | Propuesto (en validación offline. Sin despliegue ni cobros habilitados.) | 2026-12-14 |
| [ADR-045](ADR-045-compaction-opt-in-and-ingestion-cursors.md) | Compaction opt-in and ingestion cursors | Aceptado | 2026-10-12 |
| [ADR-044](ADR-044-skill-adapter-discovery-matrix.md) | Skill adapter discovery matrix | Propuesto | 2026-10-11 |
| [ADR-043](ADR-043-master-key-init-fail-closed.md) | Master key initialization fails closed on ambiguous state | Propuesto | 2026-10-08 |
| [ADR-042](ADR-042-native-embeddinggemma2.md) | Native in-process embedding (EmbeddingGemma 2 via ONNX Runtime) | Aceptado (2026-10-07) | 2026-10-07 |
| [ADR-041](ADR-041-durable-event-store.md) | Durable event store in the core database (`crates/xavier-events`, `/v1/events`) | Aceptado con condiciones (2026-10-07) | 2026-10-07 |
| [ADR-039](ADR-039-per-repo-memory-stores.md) | Per-repo memory stores, on-demand and interconnected | Aceptado | 2026-10-15 |
| [ADR-038](ADR-038-key-recovery-record-key.md) | Key recovery protects `record.key`, not `master.key` | Aceptado | 2026-10-04 |
| [ADR-037](ADR-037-rate-limiting-semantics.md) | Rate limiting — fixed window, keyed by provider, not by IP | Aceptado (T5 de la mitigación de seguridad) | 2026-10-01 |
| [ADR-036](ADR-036-tree-reasoning-retrieval.md) | Tree-reasoning retrieval (PageIndex idea) as an independent crate | Aceptado (2026-09-29, wave-pageindex closed) | 2026-09-28 |
| [ADR-035](ADR-035-trunk-based-ship-show-ask.md) | Protected trunk-based integration with Ship / Show / Ask | Aceptado (panel de agentes, 2026-09-27) | 2026-09-27 |
| [ADR-034](ADR-034-skill-controller.md) | Canonical Skill Sources and Declarative Tool Views | Aceptado (panel de agentes, 2026-09-27) | 2026-09-27 |
| [ADR-033A](033-incremental-ids.md) | IDs multi-proyecto + incremental por hash de contenido (O4) | Aceptado | 2026-09-18 |
| [ADR-033B](ADR-033-hexagonal-crates-and-fallback.md) | Hexagonal crates for agent isolation, with explicit fallback chains | Aceptado | 2026-09-29 |
| [ADR-032A](032-unified-confidence-honesty.md) | Rúbrica única de confidence + honestidad etiquetada (O1) | Aceptado | 2026-09-18 |
| [ADR-032B](ADR-032-stability-wave-s1.md) | Estrategia de corrección de la tormenta de embeddings (Wave S1) | Aceptado (implementado en v0.2.6, medido en producción) | 2026-09-23 |
| [ADR-031](ADR-031-swal-versioning-gate.md) | SWAL Versioning Gate and Preflight Release Verification | Aceptado | 2026-09-01 |
| [ADR-030](ADR-030-panel-browser-compat.md) | Panel-UI Dual-Mode Browser Compatibility Pattern | Aceptado | 2026-09-01 |
| [ADR-019](ADR-019-plugin-first-boundary.md) | Plugin-First Boundary & Core Architecture | Aceptado | 2026-09-16 |
| [ADR-018](ADR-018-espacio-architecture.md) | Espacio Architecture — Namespaces vs Mesh Isolation Model | Aceptado (2026-10-16; proposed 2026-09-02) | 2026-10-16 |
| [ADR-017](ADR-017-first-class-mesh-networks.md) | Redes privadas de primera clase + GRANT cruzado granular | Aceptado | 2026-08-26 |
| [ADR-016](016-canonical-data-dir.md) | Canonical Data Directory | Aceptado | 2026-08-17 |
| [ADR-015](ADR-015-node-provisioning.md) | SWAL Node Provisioning — BaaS tokens + SSH keys (Olas M6/M7) | Propuesto (DISEÑO) | 2026-08-14 |
| [ADR-014](ADR-014-governance-dao-onchain.md) | Arquitectura de Gobernanza DAO On-Chain — Polygon Amoy Testnet Stub | Reemplazado por ADR-009, ADR-012 y TOKENOMICS_V2_SOBERANA.md (Deprecado; originalmente Aceptado) | 2026-07-28 |
| [ADR-013](ADR-013-compute-node-market-clavis-v2.md) | Rediseño de la Arquitectura de Cómputo Distribuido — Enfoque Sidecar + Fallback HTTP | Aceptado parcialmente (REWRITTEN) | 2026-07-18 |
| [ADR-009](009-codegraph-maturity-bridge.md) | Codegraph to Maturity and Documentation Bridge | Aceptado | 2026-07-29 |
| [ADR-007](007-codegraph-native-vs-colby.md) | Code Graph Native-Only Canonical Engine (Colby Sidecar Disabled/Stubbed) | Aceptado | 2026-08-01 |
| [ADR-006](006-vector-store-local-sqlite-vec.md) | 100% Local Vector Store with SQLite-Vec | Aceptado | 2026-05-10 |
| [ADR-005](005-multi-crate-migration.md) | Multi-Crate Workspace Migration | Propuesto | 2026-04-26 |
| [ADR-004](004-cortex-plugin.md) | Cortex Enterprise Cloud Plugin | Propuesto | 2026-04-25 |
| [ADR-003](003-agent-state.md) | Estado compartido — statics vs CliState | Aceptado | 2026-04-25 |
| [ADR-002](002-ports-when.md) | Cuándo crear un port | Aceptado | 2026-04-25 |
| [ADR-001](001-memory-domain.md) | QmdMemory como dominio central | Aceptado | 2026-04-25 |
<!-- adr:index:end -->

---

Para agregar un nuevo ADR, usar la plantilla [`TEMPLATE-ADR.md`](TEMPLATE-ADR.md) con la tabla canónica de metadatos (`ID`, `Estado`, `Fecha`, `Autores`, `Relacionados`) y ejecutar:

```bash
python3 scripts/ledger-docs-sync.py --write
```
