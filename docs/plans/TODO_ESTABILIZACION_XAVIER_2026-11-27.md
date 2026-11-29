# Checklist para estabilizar Xavier y preparar el próximo tag

Base de la auditoría `989f696e5`, con tres commits locales sobre `b521f727d`. El candidato de trabajo vive en `/tmp/xavier-stabilization.D5OaSsVB/candidate`. El [plan de cierre](PLAN_CIERRE_AUDITORIA_ANTIGRAVITY_2026-11-27.md) conserva el historial y las fuentes de Antigravity.

## P0 · Preservar e integrar

- [x] Guardar el SHA base, el parche de los 142 archivos modificados y el archivo con los tres archivos nuevos de la auditoría. Aplicarlos en un worktree aislado.
- [x] Asignar Rust, Mesh y Panel a tres subagentes con áreas de edición independientes.
- [x] Incorporar las correcciones validadas por frente (incluidos `tests/mesh_multi_owner_e2e.rs`, `panel-ui/src/config/cloud.ts`, `panel-ui/tests/QrCodeDisplay.test.tsx`, Modalidad B y `[C-1]` en `AuthProvider.tsx`) sobre `main` local (`f27d80576` + working tree).
- [ ] Resolver la base de integración de UI (`integration/core-100` no aparece en el remoto consultado) y agrupar los cambios en commits/PRs antes de hacer push.

## P0 · Rust y fallbacks

- [x] Ejecutar el filtro de regresiones históricas en el binario recién compilado. Pasaron 48 pruebas, incluidos los 36 fallos históricos y los dos casos de context fusion.
- [x] Completar `cargo test --package xavier --lib --features ci-safe,mesh -- --test-threads=1` y `scripts/swal-gate.sh` (`4418/0/5` en `ci-safe`; `4448/0/5` con `mesh`), con `run_gate` usando `</dev/null` para evitar `SIGTTIN` en segundo plano.
- [x] Verificar fallbacks y justificar los `#[ignore]` vigentes (`5` en `--lib` y `33` preexistentes en suites de integración que requieren daemon en `8006`, LLMs externos, CLIs locales o keyrings).
- [x] `cargo fmt --all -- --check` y Clippy estricto `--all-targets --features ci-safe` (y `suite_07/08 --features ci-safe,mesh`) pasaron.
- [x] `cargo check --package xavier --no-default-features` pasó (`0` errores).
- [x] Completar Clippy estricto para `--all-targets --all-features` bajo `nix-shell` (`0` warnings/errores); falta repetir los gates en CI sobre el SHA/PR que vaya a integrarse.
- [x] Corregir regresiones en `mesh`, `adversarial_challenge_2_stress`, `marketplace.rs` (Ed25519 sin `post-quantum`), `WebhookProvider`, `headless`, `maloca_wiring`, `xtsp`/`memory_prune` y `lexical_score`, dejando las 13 suites (`suite_01..suite_13`), los 3 tests standalone, `market_v2` y todos los crates del workspace en verde.

## P0 · Mesh y permisos

- [x] `suite_07` con `ci-safe,mesh` ejecutó las seis pruebas de federación, sincronización HTTP, `private_mesh_p2p_e2e` y `mesh_multi_owner_e2e` (`83 passed; 0 failed`).
- [x] `tests/mesh_multi_owner_e2e.rs` levanta procesos hijo reales `xavier http` para Owner A, B y C con `HOME`/`XDG_*`/`XAVIER_*`/`XAVIER_MESH_LOCALHOST_ONLY=1` aislados y `VecSqliteMemoryStore`.
- [x] Verificados `CrossGrant` válido/expirado/revocado, techo de `ClearanceLevel`, búsqueda vectorial KNN persistente tras reinicio sobre distractor léxico, transferencia real de `/v1/context/package`, `kill` del receptor -> `OfflineQueue` -> reinicio -> drenado, y `FallbackMeshTransport` (Iroh -> HTTP -> ambos caídos).

## P1 · Panel, Edge y Tauri

- [x] `tsc --noEmit`, `pnpm run build` y Vitest (`72/72` archivos, `432/432` tests — incluyendo 19 pruebas unitarias en `panel-ui/tests/webauthn-prf.test.ts` para `isWebAuthnPrfSupported`, `deriveHardwareSeedWithPrf`, `getOrCreateNodeIdentity` y `performNodeLogin`) en verde.
- [x] El build con el marcador sintético de CI confirmó que la variable y su valor no se incluyeron en los archivos JavaScript generados.
- [x] Playwright Chromium pasó tras `[C-1]` (`97 passed, 5 skipped, 0 failed`, incluyendo caso positivo y negativo de `#/session?token=` contra `/auth/status`).
- [ ] Aceptar explícitamente o resolver en hito posterior los 5 `fixme` de Chromium (1 `decentralized-node-login.spec.ts` pendiente de UI Sovereign Node Vault / `wave-theme` en `LoginPage.tsx` y pill `KARMA` en `TopStatusBar`; 4 `webauthn-prf.spec.ts` `#2547` por imports `/src/` bajo `vite preview` + mock obsoleto pre-`[C-1]`).
- [x] Revisadas rutas Edge (`panel-ui/functions/[[path]].ts`: Turnstile fail-closed + CORS sin inyectar `XAVIER_API_TOKEN`), Service Worker (`panel-ui/public/sw.js`) y `cargo check --manifest-path panel-ui/src-tauri/Cargo.toml` en `nix-shell`.
- [ ] Verificar app Tauri nativa y flujo 2FA en vivo contra backend real (no cubierto por `vite preview`).
- [x] Remediado `[C-1]` en `panel-ui/src/auth/AuthProvider.tsx` y `panel-ui/src/App.tsx` con autorización del owner (cero auto-autenticación ni `role: "admin"` sin confirmación backend).
- [x] `pnpm --dir panel-ui audit --audit-level=moderate` reportó `No known vulnerabilities found`; falta correr `scripts/audit-cargo.sh` (`cargo-audit` no instalado en este host).

## P1 · Actualización, empaquetado y CI

- [x] Documentadas todas las variables de entorno en `.env.example`, `docs/reference/env_vars.toml` y `docs/reference/ENV_VARS.md` (incluidas `XAVIER_UPDATE_HOOK`, `XAVIER_SWAL_WORKSPACE` y `SWAL_REPOS_DIR`; `check-env-vars.py` en verde).
- [x] Modalidad B falla cerrado si faltan slots o supervisor, siembra Slot A antes del primer swap a B, difiere notificación y `save_last_known_sha` hasta `HealthGateDecision::Committed`, respeta `XAVIER_PORT` en sentinel y valida versión exacta en `matches_versioned_target_asset` (`mesh::auto_update` `27/27`, `auto_update_tests` `1/1`).
- [x] `XAVIER_AUTO_UPDATE` alineado por defecto en `false` entre `src/scheduler/daemon.rs`, docs y unidades systemd (`Restart=always` tanto en `xavier.service` como en `xavier-user.service`).
- [x] `scripts/install.ps1` corregido y verificado frente a `.github/workflows/release.yml` (`xavier-v*-x86_64-pc-windows-msvc.zip` + `.sha256`).
- [x] Prueba aislada en Linux (`make-tarball.sh` + `sha256sum -c` + `install.sh --archive ... --user --no-start` en `HOME` temporal sin `git`/`cargo`/`rustc` en `PATH`) ejecutó `xavier 0.2.25`, creó `xavier.env` e instaló `xavier.service` con `Restart=always`.
- [x] Agregado `xavier::isolate_test_process!();` en `tests/mesh_multi_owner_e2e.rs` para cumplir el gate `rust-test-hygiene` de `.github/workflows/ci.yml`.
- [ ] Resolver decisión de arquitectura Modalidad B antes de habilitar `XAVIER_AUTO_UPDATE=true` en paquetes/servicios: `SlotManager` opera sobre `$XAVIER_DATA_DIR/xavier` mientras systemd (`ExecStart=/usr/bin/xavier` con `ProtectSystem=strict` / `%h/.local/bin/xavier`) y Windows (`%LOCALAPPDATA%\Xavier\bin\xavier.exe`) arrancan otra ruta; adicionalmente `packaging/linux/xavier.env.example` deja `XAVIER_UPDATE_CHANNEL=server` comentado (sin override explícito en `x86_64`, `auto_update.rs` prefiere `xavier-v*` `ci-safe` sobre `xavier-server-v*`).
- [ ] Validar en runner Windows real `scripts/install.ps1` + dry-run del workflow de release (nota menor en `release.yml:111` y `windows-installers.yml:79`: fallback manual hardcoded `"0.2.20"` fuera de tags `v*`) y ejecutar `gitleaks` completo en CI.
- [x] `verify-pipeline.sh --check-only --strict` (`129 features`: `113 stable`, `0 beta`, `0 planned`, `16 deferred`, `real%=100.0`), `check-test-suites.sh`, `check-strategy-leak.sh`, `check-version-sync.sh` (`0.2.25`) y `git diff --check` en verde.

## P1 · Alcance y aceptación

- [x] Confirmado montaje de `mesh_network_routes::router` en `src/cli/server.rs:593` (`1/1` test) y aceptación de variantes `for`/`For`/`against`/`Against`/`abstain`/`Abstain` en `src/server/mesh_governance_routes.rs:17-24` (`1/1` test).
- [x] Confirmado en `Cargo.toml` que `experimental-telecom`, `experimental-tokenomics`, `experimental-humanchallenge`, `experimental-training` y `experimental-wiki-vram` siguen fuera de `default` (V1.0 Core).
- [ ] Confirmar por el owner que las 3 mejoras residuales de `ISSUE-V1-RELEASE-READINESS-TELECOM-SANDBOX.md` (`/v1/telecom/socket`, confirmación WebAuthn `Secret`/`TopSecret`, relay QUIC WAN) quedan fuera del corte V1.0.

## P2 · Brain-2 y ledger (target `v1.1.0`)

- [ ] Reconciliar las 21 especificaciones de `.gitcore/issues/wave-brain2/` (`Target Release: Xavier v1.1.0`) con el ledger cuando se abra V1.1.
- [x] `wiki::` (`26/26`) y `context::dossier` (`1/1`) pasan en `--lib`; queda para V1.1 implementar `--force` en `src/cli/commands/wiki.rs:25` (`_force`), la paridad completa de `wiki show` y la conexión de `GitHeadWatcher` (`src/codebase/sync.rs:17`) y `CodeGraphWatcher` (`code-graph/src/indexer/watcher.rs:72`) al arranque en producción.

## Tag y Secuencia Exacta de Cierre V1.0

- [ ] **Paso 1 — Separar cambios en 4 Lotes / PRs limpias:**
  1. **Lote A (Gobernanza y Workflows — commit/PR manual por el owner, `human_required: true` en `.swal/policy.yml`):** commit `f27d80576`, los 16 `.github/workflows/*.yml` y `scripts/tests/atlas-review-adapter-test.sh`.
  2. **Lote B (Rust Core, Mesh, Auto-Update y Packaging -> `main`):** commits `14a61cde9` + `989f696e5`, `src/**` (con revisión humana para `src/auth2/jwt.rs` y `src/security/*` por Regla 2 de `.swal/policy.yml`), `crates/**`, `tests/**`, `benches/**`, `packaging/**`, `docker*`, `scripts/{deploy-local-xavier.sh,guardian/local-watchdog.sh,install.ps1,systemd/zzz-auto-update.conf}`, `.env.example` y `docs/reference/{env_vars.toml,ENV_VARS.md}`.
  3. **Lote C (`panel-ui`, Edge Proxy y Tauri -> crear/usar `integration/core-100` o apuntar a `main`):** commit `8580b7562` y los archivos de `panel-ui/**` (revisando explícitamente `panel-ui/wrangler.toml`, `functions/[[path]].ts` y `AuthProvider.tsx`).
  4. **Lote D (Docs y Planes -> `main`):** `CHANGELOG.md`, `README.md` (sincronizado con URLs reales al etiquetar), `docs/ARCHITECTURE/CLOUDFLARE_ZERO_TRUST_PARTNERSHIP.md` y `docs/plans/*`.
- [ ] **Paso 2 — Limpiar tag temporal y pasar CI completo:** retirar `v0.2.25-test` local cuando ya no haga falta, abrir PRs hacia `main` y confirmar verde en GitHub (`Shadow Fast Gate`, Rust/UI CI, `gitleaks`, `cargo-audit` y matriz Windows/macOS/Linux).
- [ ] **Paso 3 — Bump de versión (`0.2.25` -> `1.0.0`):** solo con aprobación explícita del owner, actualizar `Cargo.toml`, `panel-ui/src-tauri/Cargo.toml`, `panel-ui/package.json`, `panel-ui/src-tauri/tauri.conf.json`, `Cargo.lock` y `CHANGELOG.md`, validando `bash scripts/check-version-sync.sh`.
- [ ] **Paso 4 — Tag anotado y verificación de Release:** crear y empujar el tag `v1.0.0` sobre el SHA integrado, confirmar la publicación de artefactos/checksums de `.github/workflows/release.yml` y validar una actualización real desde `v0.2.24` / `v0.2.25`.

## Evidencia de esta ejecución

- `rust-historical-selection.log`, `rust-updater-fusion.log` y `rust-clippy-ci-safe.log` guardan resultados dirigidos y Clippy.
- `panel.md` y `panel-chromium.junit.xml` guardan los resultados del Panel y los casos omitidos.
- `mesh.md`, `mesh-suite07-cached.log`, `brain2.md` y `packaging.md` documentan resultados, límites de cobertura y criterios de aceptación. Los logs y el parche de recuperación están en el directorio local que contiene el worktree del candidato.
