# ADR-052: V1 HTTP route surface

| Campo | Valor |
|-------|--------|
| **ID** | ADR-052 |
| **Estado** | Aceptado |
| **Fecha** | 2026-11-30 |
| **Autores** | Xavier architecture contributors |
| **Relacionados** | #4112 (v1.0 audit M-15) |

## Context

`.gitcore/features.json` marks 16 features as `deferred` to V1.1 (mesh
network federation, data-node consent, marketplace, identity verification
network, Maloca governance and others), but `build_app` mounted their routes
unconditionally. Shipping routes for features the release does not support
widens the attack surface of every default and packaged build.

## Decision

1. A new cargo feature, `v1-deferred-routes`, gates the route groups of
   deferred features that no V1 client uses:
   - marketplace (`/v1/marketplace/*`) and identity verification
     (`/v1/identity/*`, `/v1/ivn/karma/*`);
   - workspace federation, consent and bridges (`/v1/mesh/workspaces/*`,
     `/v1/mesh/consent/*`, `/v1/mesh/bridges*`).
2. The feature is **off** in the default and `release-safe` builds and **on**
   in `ci-safe` (their tests keep running) and in the owner's node build
   (`scripts/deploy-local-xavier.sh`: `--features local-gllm,v1-deferred-routes`).
3. Maloca (`/maloca/*`) and mesh peering (`/v1/mesh/peers*`) stay mounted in
   V1: the panel uses them. Their exposure is covered by the authorization
   fixes of the same audit (#4118 grant-bound workspace queries, #4125
   deny-by-default role checks).

## Consequences

- Default and packaged builds return 404 for the gated groups.
- Nodes that need them build with `--features v1-deferred-routes`.
- `.gitcore/features.json` statuses do not change by hand; a green pipeline
  still promotes them.
- When a deferred feature ships in V1.1, its group moves out of the gate.
