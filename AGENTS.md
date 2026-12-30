# AGENTS.md — Xavier

> Antes de trabajar, lee `../../AGENTS.md` (fuente única de verdad para el protocolo de delegación: conductor único, contrato de 4 líneas `OWNS / MUST NOT TOUCH / DONE MEANS / HANDS BACK TO`, corte a 25 min, evidencia cruda de 20 líneas, coexistencia de builds/colas y gate final GPT-6.2 Sol low).

Xavier is a **high-performance vector memory runtime for AI agents**, written in
Rust. It provides persistent, searchable, interpretable memory with native HTTP,
CLI, and MCP entry points (SQLite + `sqlite-vec`, BM25, hybrid search).

This file is a contract for anyone — human or AI agent — working on this repo.

## 🌐 SWAL Ecosystem Integration Block

- **GOAL:** Defined in `.gitcore/docs/SWAL_GOAL.md`. Decoupled, local-first, privacy-preserving AI context & memory architecture.
- **PROJECT MAP:**
  - `src/` — Main Rust domain logic, HTTP/MCP servers, security, and storage adapters.
  - `crates/xavier-core-logic/` — Core vector store & embedding calculation primitives.
  - `code-graph/` — Static AST code indexer & symbol graph engine.
  - `panel-ui/` — React frontend presentation layer & Maloca web portal.
  - `.gitcore/` — GitCore protocol ledger (`features.json`, `MANIFEST.json`, `AGENT_INDEX.md`).
  - `docs/` — SRS requirements (`docs/SRS/REQUIREMENTS.md`), design ADRs, and operational guides.
- **Xavier Namespace:** `swal/{app_id}/{instance_id}` for workspace isolation across multi-instance agent nodes.
- **SWAL Mesh & Node Identity:** Node identity authenticated via Ed25519 BIP39-24 keypair (`src/node_identity/`) with zero central user accounts. Pro features gated by SWAL active node state (`pro_gate.rs`), never Stripe or paywalls.
- **Protocol Reference:** GitCore v4.0.0 Lean compliant (`.git-core-protocol-version`, `gitcore` CLI).

## 1. Purpose & vision

Xavier is the cognitive memory brain of the SWAL ecosystem. The repo is built
in **waves** (sprints) with a **verifiable feature ledger**: nothing is "done"
by declaration, only by a green verification run.

For T3 tasks, keep the Xavier PRE result available across tool calls. At a scope change or after a handoff, use one `xavier_query` with `memory.search`, `path_prefix: "projects/xavier/decisions/"`, a concrete query, limit 3 and a 1200-character budget (ADR-057).
On older MCP servers use `mem_search` with the same prefix in `filters`. Reuse the returned IDs, fetch only a needed record, and verify against the checkout. Keep empty results empty. Save durable decisions with evidence and the next step, never raw sessions.

## 2. Setup commands

```bash
# Install deps (NixOS): nix-shell (see shell.nix) — needs openssl + pkg-config
cargo build --release --features local-gllm   # or: --features ci-safe for CI
cargo test --workspace                         # full suite
cargo clippy --all-targets -- -D warnings      # warnings are errors
```

### Execution & pre-push checks

Agent routing, multi-agent delegation (T3 `delegate_task`, Codex, agy, Ember / `llm-routing`), and the mandatory adversarial final review (**GPT-6.2 Sol low**) are governed centrally by `../../AGENTS.md` and the `llm-routing` / `swal-t3-orchestration` skills.

Prior to pushing changes or opening PRs, all changes must pass the standard pre-push checks (always through `scripts/cargo-agent.sh` to respect the shared build semaphore):
- Code formatting: `scripts/cargo-agent.sh fmt` (or `fmt-diff` for targeted fixes)
- Compiler & type checks: `scripts/cargo-agent.sh check` (`cargo check --package xavier --all-targets --features ci-safe`)
- Linter verification: `scripts/cargo-agent.sh clippy` (`cargo clippy --package xavier --all-targets --features ci-safe -- -D warnings`)
- Workflow security lint: `uvx zizmor==1.33.1 --offline .github/workflows/` (or `pipx run zizmor==1.33.1 --offline .github/workflows/`)
- Static CI checks (matches `Hooks Self-Test` and `.husky/pre-push`): `bash scripts/ci-fast.sh --static`
- Ledger honesty audit: `python3 scripts/audit/ledger_honesty_audit.py --repo-root . --min-verified-pct 90.0`
- Test validation: `scripts/cargo-agent.sh test [filter]` (`cargo test --package xavier --lib --features ci-safe -- --test-threads=1`, requiring `N passed > 0` and raw last 20 lines pasted)
- Workspace member crate tests: `cargo nextest run --profile ci --no-tests=fail -p code-graph -p xavier-pageindex -p xavier-core-logic -p xavier-remediation -p xavier-wasm -p xavier-audit-bridge -p xavier-audit --features xavier-remediation/sqlite,xavier-audit-bridge/sqlite`
- Workspace member crate Clippy: `cargo clippy -p code-graph -p xavier-pageindex -p xavier-core-logic -p xavier-remediation -p xavier-wasm -p xavier-audit-bridge -p xavier-audit --features xavier-remediation/sqlite,xavier-audit-bridge/sqlite --all-targets -- -D warnings`

### panel-ui / UI tasks (owner rule, 2026-11-06)

- Package manager is **pnpm** (`pnpm install`, `pnpm --filter xavier-panel-ui exec biome lint <touched-files>`, `pnpm run build`, `pnpm exec vitest run`, `pnpm exec playwright test`). Never `npm install` / `npx` installs that write a `package-lock.json`.
- Base branch for UI work is **`main`** (unless the task names another); open the PR against it.
- One task = one outcome: touch only the files the task needs, one PR per gap, no drive-by refactors.
- No fake DOM: never `page.setContent`, `innerHTML` or `page.evaluate` that injects markup to make a locator pass. Tests load the real route of the real app.
- No invented backend: mock only endpoints that exist in the daemon (`src/**` routes) with their real response shapes (see the Rust structs / `panel-ui/src/api`, `panel-ui/src/types.ts`). If the UI needs an endpoint that does not exist, say so in the PR instead of inventing one.
- No fake behaviour in app code: no `setTimeout`-simulated ping, progress, latency, hashes or "LIVE" data. Show an honest empty/unavailable state instead.
- Playwright: web-first assertions (`await expect(locator).toBeVisible()/toHaveText()/toHaveAttribute()`), `expect.poll` for non-DOM state, `page.routeWebSocket` for sockets. Never `page.waitForTimeout`. Collect `pageerror`s into an array and assert it is empty; do not throw inside the handler.
- Screenshots go to `testInfo.outputPath(...)`; never commit screenshots or write to absolute/home paths.
- Never weaken or delete an assertion to get green. Do not touch auth/session/crypto/WebAuthn code; stop and say so if a task needs it.
- Validation to paste in the PR body: `pnpm --filter xavier-panel-ui exec biome lint <touched-files>`, `pnpm --filter xavier-panel-ui run typecheck`, `pnpm run build`, vitest for touched files, and `pnpm exec playwright test --project=chromium` counts.

## 3. Development by waves

- Work is organized in waves: research → issues → execution → verification.
- Full protocol: `docs/protocol/` (README first).
- A new wave does not open until the previous one's features are `stable`.

## 4. Feature verification

- `.gitcore/features.json` is the source of truth (status, tests, files).
- Run `scripts/verify-pipeline.sh` to see the real state — it EXECUTES the
  declared tests. The pipeline is the judge; status is never hand-promoted.
  `planned` tests run in a non-gating candidate lane (failures never fail the
  run); their results feed the promoter as marked candidate evidence.
- **Post-merge lane** — the Ledger Promoter runs only on manual dispatch, is disabled until the owner sets `LEDGER_PROMOTER_ENABLED=true`, and defaults to dry run. It uses full verifier evidence from `main` to propose (a) beta → stable promotions only for entries with numeric progress_pct ≥ 100, no step marked pending/unbuilt, and no open honesty notes or open_gaps (honesty_reviewed never bypasses these blockers); and (b) planned/in_progress → beta promotions for entries whose declared tests are all green on main evidence with integration/E2E linkage and the required green streak — progress_pct < 100, pending steps and honesty notes do NOT block beta (beta means 'built, tested, incomplete'; malformed steps and any non-empty open_gaps block, and incompleteness is listed in the report). Status is still never raised by hand; promotion lands only when the bot PR merges through normal checks.

## 5. Modifying features.json

- Never change `status` to a higher value by hand — only the Ledger Promoter may propose planned/in_progress → beta (built and tested, still incomplete) and beta → stable (complete) on green main evidence; a green run promotes it.
- New feature: PR that adds the spec (`docs/features/specs/FEATURE-*.md`) +
  the ledger entry (`status: planned`) + implementation + tests.

## 6. Architecture decisions

- Non-obvious decisions become ADRs in `docs/adr/`
  (numbered, context → decision → consequences). Debates happen in public.
- A change that contradicts an ADR must update it or open a new one.

## 7. Configuration & secrets (12-factor)

- All configuration lives in environment variables. No hardcoded credentials,
  environment endpoints, or personal paths in the code.
- `.env` is never committed. `.env.example` documents every variable with
  placeholder values — if you add a `std::env::var`, add the key to
  `.env.example` in the same PR.
- Secrets are scanned by `scripts/check-secrets.sh` (gitleaks) before merge.

## 8. Code style

- `cargo fmt` required; clippy must be warning-free (`-D warnings`).
- Errors: `thiserror` in libs, `anyhow` in binaries (follow existing patterns).
- Golden rule (Tokio + Rayon): never call Rayon `.par_iter()` directly inside
  a Tokio worker — wrap in `tokio::task::spawn_blocking`.
- Comments in English, minimal density.

## 9. Pull requests

- **3-lane sprint workflow** (avoid piling micro-PRs directly onto `main`):
  - **Inner loop (local):** iterate with `scripts/cargo-agent.sh check` and `scripts/cargo-agent.sh test <module>` (uses `cargo-nextest` automatically when installed); run `clippy --all-targets` and full `--lib` once at batch close.
  - **Sprint batches (`integration/v1.x`):** group cohesive fixes/features into PRs targeting `integration/<version>` so `.github/workflows/ci.yml` runs the fast lane and skips heavy suites until milestone close.
  - **Milestone merge (`integration/v1.x → main`):** one consolidated PR with the `full-ci` label per release/sprint milestone; urgent security or broken-`main` hotfixes still target `main` directly.
  - **Feature `%` cadence:** never hand-promote `status` in `.gitcore/features.json`, and recalculate internal maturity `%` once per milestone merge rather than per PR.
- **PR lane**: `bash scripts/ci-fast.sh --static` (includes `python3 scripts/audit/ledger_honesty_audit.py --repo-root . --min-verified-pct 90.0`), `cargo fmt --all -- --check`, `cargo check --package xavier --all-targets --features ci-safe`, `cargo clippy --package xavier --all-targets --features ci-safe -- -D warnings`, `cargo test --package xavier --lib --features ci-safe -- --test-threads=1`, `cargo nextest run --profile ci --no-tests=fail -p code-graph -p xavier-pageindex -p xavier-core-logic -p xavier-remediation -p xavier-wasm -p xavier-audit-bridge -p xavier-audit --features xavier-remediation/sqlite,xavier-audit-bridge/sqlite`, `cargo clippy -p code-graph -p xavier-pageindex -p xavier-core-logic -p xavier-remediation -p xavier-wasm -p xavier-audit-bridge -p xavier-audit --features xavier-remediation/sqlite,xavier-audit-bridge/sqlite --all-targets -- -D warnings`, plus the secret scan.
- Never commit: session state, output artifacts, `.env`, logs, databases.

## 10. Canonical Directory Protocol & Agent Hygiene

All autonomous agents (Google Antigravity, Hermes, Claude, etc.) MUST strictly respect directory boundaries. **DO NOT invent arbitrary root-level dot-directories or config folders.**
- **Git Hooks**: The repository strictly uses `.husky/` via Husky 9. Never create or restore `.githooks/`. `core.hooksPath` is `.husky`, not `.husky/_`: `_` is generated and untracked, so a new worktree would skip every hook without a warning.
- **GitCore Ledger**: All wave management, issue definitions, chronicles, and specs live under `.gitcore/`. Do not create competing tracking directories.
- **Skills**: Global skills reside in `~/.hermes/skills/` (authoritative canonical store until migration completes) and project skills in `skills/` (never commit ephemeral skill files directly to repo root). The canonical store is configurable via `XAVIER_SKILL_STORE` (e.g. `$HOME/.local/share/xavier/skill-store`); Hermes remains authoritative until an approved migration completes (docs/design/skill-controller/05-DECISIONS-AND-SCOPE.md D1, D5).
- **Runtime databases and caches**: `.xavier/`, `data/`, `*.db`, `*.sqlite*`, `metrics.db*`, `xavier_memory.db*` are strictly runtime caches. Never commit SQLite database files, WAL files, or SHM files. Only static configuration fixtures (such as `.xavier/maturity-anchors.json`) are tracked under `.xavier/`.
- **Cargo & Compiler Settings**: `.cargo/` is the canonical Rust compiler configuration directory and must remain clean.

## Build and verify — read this before running cargo

This repo is large; a `cargo test` on it routinely outruns any pipe buffer.
Audited failure: one agent ran the same `cargo test … | tail -N` **22 times**,
changing `-N` each time (`-35 → -60 → -25`), and 15 of 22 runs returned empty
output. Every one of those turns was wasted.

**Use the low-noise agent wrappers by default** (full logs go to `/tmp/`, stdout stays compact):

```bash
scripts/cargo-agent.sh check              # cargo check --all-targets --features ci-safe (--message-format=short)
scripts/cargo-agent.sh clippy             # cargo clippy -D warnings (--message-format=short)
scripts/cargo-agent.sh test [filter]      # cargo test --lib --features ci-safe [filter] -- --test-threads=1
scripts/cargo-agent.sh fmt                # cargo fmt --all -- --check
scripts/cargo-agent.sh all [test_filter]  # fmt -> check -> clippy -> test (stops on first failure)
scripts/verify-rust.sh --agent            # full pipeline summary with compact error extraction
```

If you ever invoke `cargo` directly, redirect full output to a file first instead of piping to `tail`:

```bash
# WRONG — discards the error when the build outlasts the buffer
cargo test --features ci-safe 2>&1 | tail -30

# RIGHT — full output on disk, then read the file
cargo test --features ci-safe > /tmp/check.log 2>&1
```

- `PKG_CONFIG_PATH=$HOME/.nix-profile/lib/pkgconfig` is needed on NixOS.
- Fast inner loop: `scripts/cargo-agent.sh test <module_or_test>`.
  Single integration target: `source scripts/xavier-test-target.sh; xavier_cargo_test ci-safe <name>`, or nextest `-E 'test(/^<name>::/)'`. Never run a `suite_NN` unfiltered with default threads. Never `--release`.
  Segmented E2E wave reproduction: `source scripts/e2e-wave-target.sh && run_wave_target <target> 240 ci-safe` (defaults to `cargo test` for local debugging). To execute against prebuilt nextest archives matching CI (`e2e-segmented.yml`), set `E2E_ARCHIVE_FILE=<path.tar.zst>` (and, for feature-gated targets, `E2E_ARCHIVE_EXPERIMENTAL_TELECOM`, `E2E_ARCHIVE_EXPERIMENTAL_HUMANCHALLENGE`, or `E2E_ARCHIVE_POSTGRES`).
- Integration tests are grouped into `tests/suite_NN.rs` roots (`autotests = false`); a new `tests/*.rs` file must be added as a `#[path]` module of a suite root.
- `scripts/check-test-suites.sh` (CI hygiene step) fails on unincluded or doubly-included test files and on `name::` collisions inside a suite.
- Runs over ~30s: launch in background with completion notification, keep
  working, read the log when it lands. Do not block on repeated `wait` polls.
- **A retry is only justified when the error message changes.** Identical error
  twice means the same bug — change strategy or ask, do not run it a third time.
- A `count: 0` or empty result is a hypothesis, not a finding. Confirm on disk.

### Test discipline (avoid test bloat)

- **Implement first, test second:** in the initial pass, get `scripts/cargo-agent.sh check` and existing affected tests (`scripts/affected-tests.sh` or `scripts/cargo-agent.sh test <module>`) green before writing new tests.
- **Minimal, targeted tests:** write only the smallest test(s) needed to cover new logic or a bug regression; do not add speculative tests or touch unrelated suites.
- **Reuse existing helpers:** use `src/test_support.rs` (`isolate_test_process!`, existing tempdir/DB fixtures) instead of duplicating setup/mock boilerplate.

## Symbol map — verified 2026-12-11 (generated from source, not prose)

An audit of 10 agent sessions found **0 of 15** searched symbols documented
anywhere in this repo's entry docs. This table is the fix. Grep here first.

| Symbol | Defined at |
|---|---|
| `record_accesses` | `src/memory/sqlite_vec_store/store_impl.rs:1363` |
| `flush_pending` | `src/memory/access.rs:734` |
| `maybe_flush` | `src/memory/access.rs:370` |
| `RECORDER` (`static`) | `src/memory/access.rs:122` |
| `MemoryStore` | `src/memory/sqlite_vec_store/store_impl.rs:77` |
| `MemoryDaemon` | `src/scheduler/daemon.rs:26` |
| `qmd_memory` | `src/memory/qmd_memory.rs:9` |
| `resolve_data_dir` | `src/settings/serialization.rs:203` |
| `XavierSettings` | `src/settings/mod.rs:143` |
| `code_graph_db_path_for` | `src/codebase/codegraph_paths.rs:20` |
| `open_code_graph_db` | `src/server/headless/routes.rs:260` |
| `execute_code_tool` | `src/server/headless/routes.rs:205` |
| `register_project` | `code-graph/src/db/mod.rs:2431` |
| `QueryEngine` | `code-graph/src/query/mod.rs:434` |
| `CodeGraphDB` | `code-graph/src/db/mod.rs:92` |

`src/memory/access_tests.rs` is a **file**, not a symbol. Largest files by
module: `memory` (51 files / 25.2k lines), `server` (12k), `cli` (6.1k),
`codebase` (5.8k).

### Do not trust the code graph yet (known defects, verified 2026-10-02)

- `code_stats` **ignores its `path` argument** — two different repos return
  identical numbers. The values describe the server's single shared DB.
- `project_root` is **NULL for all 24,708 indexed symbols** and appears in no
  `WHERE` clause, so there is no per-project isolation. `Symbol` has no
  `project_root` field and neither INSERT writes it.
- Consequence: `code_scan` of any repo overwrites the previous repo's index in
  the shared `data/code_graph.db`. **Confirm the target DB path before a write
  scan.**
- Only `apps/xavier/data/code_graph.db` holds symbols; 18 of 19 `code_graph.db`
  files on disk are 4 KB stubs with 0 rows.
- A `count: 0` from `code_find` is not proof a symbol is absent — the index is
  import-saturated (13.6k Variable / 3.2k Import vs 2.4k Function).

## Decision rights (agent panel)

- An independent agent panel decides reversible designs, ADR acceptance, Ask-class PR approval, and task plans after deterministic gates pass. Two independent models, neither the author, must approve; store their verdicts and an auditable report tied to the reviewed revision.
- The owner alone gives final product acceptance through the Product Acceptance Package. Agents prepare credentials, paid capacity, branch rules, public releases, and production data migrations for that acceptance; they do not activate them silently.
- Branch rules on `main` (owner-authorized 2026-10-15, ADR-035 activation record): PRs need the required check `Shadow Fast Gate`; deletion and force-push are blocked; auto-merge is allowed for eligible Ship/Show PRs only. The Admin bypass is the emergency owner path, not a routine agent route: agents open PRs and never push directly to `main`, even though their credentials could bypass the rule.

<!-- SWAL-ROUTING-START -->
## SWAL Routing Minimalista (SDD Hibrido F1)
> Antes de crear `.gitcore/sdd/` aplica routing organico (gentle-ai v2.3.0).
> - **Direct inline**: 1-3 files trivial -> inline sin delegar, sin SDD
> - **Delegated direct**: 4+ files o 2+ non-trivial -> delegate_task con Xavier skill search, sin SDD
> - **Optional SDD**: ambiguedad alta -> proponer SDD opcional, si SI crear `.gitcore/sdd/specs/###-feat/onepage.md` (1 pagina spec P1 + plan HOW minimo + tasks [P])
> Ver skill `sdd-hibrido` (`~/.hermes/skills/sdd-hibrido/references/routing.md`). `rm -rf .gitcore/sdd` limpia sin tocar features.json.
<!-- SWAL-ROUTING-END -->

<!-- SWAL-REGISTRY-START -->
## Skill Registry + Xavier Indexer (F1b)
> Skills viven en `skills/` dentro del proyecto y global en `~/.hermes/skills`. GitCore referencia via `.atl/skill-registry.md` + cache `.skill-registry.cache.json`.
>
> ### 📁 Canonical Project Skills (`skills/`)
> - [`xavier-cognitive-memory`](skills/xavier-cognitive-memory/SKILL.md): Memory, CodeGraph, and MCP protocol integration.
> - [`xavier-rtk-execution`](skills/xavier-rtk-execution/SKILL.md): High-performance CLI execution & token compression via `rtk-kernel` proxy.
> - [`xavier-code-graph-analysis`](skills/xavier-code-graph-analysis/SKILL.md): AST navigation, symbol lookup, and blast-radius impact analysis.
> - [`xavier-wave-verification`](skills/xavier-wave-verification/SKILL.md): Feature verification ledger & test pipeline execution.
> - [`xavier-maintenance-hygiene`](skills/xavier-maintenance-hygiene/SKILL.md): Anti-sprawl repo hygiene, database cache quarantine, and deprecation policy.
>
> - Refresh: `~/.hermes/scripts/skill-registry-refresh.sh --cwd <proyecto>`
> - Index: `~/.hermes/scripts/xavier-index-skills.sh --cwd <proyecto>` (Xavier tags [skill])
> - Antes de delegar: `mem_search` en Xavier para ubicar la skill y luego `skill_view` para leerla
> Ver skills `skill-registry` y `xavier-skill-indexer`.
<!-- SWAL-REGISTRY-END -->

<!-- SWAL-SDD-START -->
## SDD One-Page + SRS Mapping
> Spec efimero `.gitcore/sdd/specs/###-feat/onepage.md` referencia `REQ-xxx` durable de `docs/SRS/REQUIREMENTS.md` (IEEE 830 reduced). Drift detector `srs-src-drift-detector` mantiene traceabilidad. Docs humanos estables en `docs/`, specs AI en `.gitcore/sdd/` aislado.
<!-- SWAL-SDD-END -->

<!-- SWAL-ZERO-HANDOFF-START -->
## Protocolo Zero-Handoff Continuation (T3 / Xavier SSoT)
> Cuando una sesión larga de T3 acumula alta densidad de contexto (>250k–300k tokens o >750 pasos):
> 1. **Detección proactiva**: El agente verifica la salud del contexto ejecutando:
>    `python3 ~/.hermes/scripts/t3-context-monitor.py --check`
> 2. **Cápsula inmutable en Xavier**: Si el estado es `CRITICAL` o `needs_handoff: true`:
>    `python3 ~/.hermes/scripts/t3-context-monitor.py --capsule`
> 3. **Alerta y consulta obligatoria al usuario**:
>    El agente debe avisar al usuario de la saturación crítica y preguntarle explícitamente (usando `ask_question`) si desea abrir una ventana limpia con el Seed Prompt generado o continuar en la actual.
> 4. **Traspaso sin pérdida**:
>    Al migrar, la nueva ventana consulta la cápsula en Xavier vía `xavier search "<capsule_id>"` y retoma el trabajo con contexto limpio (<1k tokens) sin arrastrar histórico degradado.
<!-- SWAL-ZERO-HANDOFF-END -->

## Reglas de Flujo Ágil y Control de Cuota (Obligatorias)

- **Cero watchers de CI** (`Watching pull request` o polling): al abrir un PR, activar `gh pr merge <PR> --auto --squash` y terminar la sesión.
- **Autorización por política**: si el PR pasa checks locales y no toca `apps/xavier/data/`, `release/0.2.x` ni secretos, activar `--auto --squash` sin pedir confirmación manual por cada PR.
- **1 sesión = 1 PR (<60k tokens)**: no mezclar auditorías, refactors y fases nuevas en un mismo hilo; cerrar con resumen de máximo 8 líneas.
- **Compilación siempre en WSL ext4** con `CARGO_TARGET_DIR=$HOME/.cache/xavier-target` (nunca compilar `target/` en `/mnt/e`).
- **Sin ping-pong humano**: tareas de 1 PR (≤500 líneas) las resuelve completas un solo agente con terminal; fases multi-PR leen su spec en `docs/SRS/REQUIREMENTS.md` y `docs/adr/`.
- **GitCore en modo cero-fricción**: nunca leer `.gitcore/features.json` (296 KB) ni `.gitcore/skill-registry.json` (100 KB) completos en contexto (usar `jq`/`rg` puntual solo si se toca un feature). Omitir specs SDD, chronicles y ceremonia de waves en fixes, refactors y PRs de 1 sesión.

