# SPEC-002 — Bóveda Social M-de-N, Espacios Cifrados 1-a-N (Tripro) y Empresas Cortex

- **Estado:** Especificación v1.1 alineada a `ADR-055` (2026-12-18)
- **Autoridad:** Belal (BELA) — SWAL Labs
- **Alineado con:** `ADR-012`, `ADR-055`, `RFC-001`, `SPEC-003`, `PLAN-XAVIER-V1-OLAS`
- **Crates de implementación:** `xavier-spaces` (Fase 2), `xavier-net-router` (Fase 2), `xavier-audit-bridge` (Fase 2), `mesh-crypto` / Shamir (Fase 3), Cortex UCAN/BeeKEM (Fase 4).

---

## Módulo A — Mesh Personal y Bóveda de Recuperación Social (M-de-N)

- **Custodia sin confianza:** `MasterVaultKey` (256 bits) particionada por Shamir M-de-N (recomendado 3-de-5, mínimo 2-de-3) entre dispositivos de familia/amigos de confianza (Anillo 2).
- **Recuperación en app nativa o futura PWA:** Generación de par efímero `ML-KEM-768 + Ed25519`, aprobación humana fuera de banda de M guardianes, reconstrucción exclusiva en RAM, sellado en `HardwareVault` (o WebAuthn PRF en PWA) y revocación inmediata del equipo perdido vía `KeyLendingEngine`.

---

## Módulo B — Espacios Cifrados 1-a-N (Piloto Real Cali–Chile con Tripro)

Implementado en Fase 2 mediante `crates/xavier-spaces` y `crates/xavier-net-router`:

1. **Primitiva Universal `Space`:** Mismo modelo para laboratorio personal (`1-a-1`) o proyecto colaborativo (`1-a-N`, ej. `space_tripro_collab_v1` entre Belal en Cali y Leonardo en Chile).
2. **Operaciones offline-first (`SpaceOpLog`):** Mensajes, hilos, anclajes de decisiones/archivos (digest BLAKE3/SHA-256) y tareas convergen determinísticamente con orden causal HLC y sincronización por buzón ciego (`BlindMailboxQueue`) cuando los nodos no coinciden en línea.
3. **Orquestación de proyectos estilo Braid:** Tareas compartidas (`ProjectTask`) editables por humanos y agentes delegados (`ActorKind::Human | AgentDelegated`), con firma por operación, dependencias, criterios de aceptación y referencias al CodeGraph (`ast://...`).
4. **Llamadas E2EE WebRTC:** Señalización cifrada en el Espacio y vinculación a la época de clave del grupo (`key_epoch`) para cifrado por frame (SFrame).
5. **Muro de Privacidad Cognitiva (`CognitiveBoundaryGuard`):** Bloquea físicamente que registros de `Anillo 1 (Personal)` entren al Espacio sin un `ExplicitPinGrant` firmado por el propietario.
6. **Recibos Bilaterales y Puente a `xavier-audit`:** Cada entrega o decisión aceptada emite un `BilateralReceipt` y el estado del Espacio se proyecta directo a `AuditMemoryRecord` para auditar contradicciones, staleness y topología en tiempo real.

---

## Módulo C — Organizaciones y Empresas en Xavier (`Cortex Enterprise`, Fase 4)

- Jerarquía navegable: `Organización -> Área -> Proyecto/Espacio -> Empleado`.
- Delegación criptográfica acotada (UCAN), partición de trabajo cifrada con TTL corto (`KeyLendingEngine`), rotación de época offline (BeeKEM) para offboarding instantáneo y aduana DLP bidireccional (Aho-Corasick + entropía + cumplimiento Ley 1581 de 2012).
