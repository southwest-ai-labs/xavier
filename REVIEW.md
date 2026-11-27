# Review instructions — `xavier`

> This file is read by the local reviewer (`co-agent-review.sh`) and by the Code Review gate.
> Rules enter here only when the same issue has appeared in **≥ 2 PRs**. Delete rules that
> no longer apply. Keep the list under 15 bullets; prefer precision over volume.

## What severity means here

- **Blocking** — wrong results, data loss, panics, security holes, or anything that blocks a rollback.
- **Minor** — correctness issue that is tolerable short-term but must be fixed before next wave.
- Style, naming, and doc-only issues are **at most Nit** (report at most 3 Nits; skip the rest).

## Always check

- **Rayon inside Tokio:** Every `.par_iter()` / `rayon::` call that runs in an async context must
  be wrapped with `tokio::task::spawn_blocking`. Direct calls are a Blocking issue.
- **Clippy `-D warnings`:** `cargo clippy --package xavier --all-targets --features ci-safe -- -D warnings`
  must pass clean. Any introduced warning is Blocking.
- **New `std::env::var` → `.env.example`:** Any env var introduced in `src/**` or `crates/**`
  that is not already in `.env.example` must be added in the same PR. Missing entry is Blocking.
- **New `tests/*.rs` → suite registration:** Files added under `tests/` that are not included in a
  `tests/suite_NN.rs` root fail `scripts/check-test-suites.sh`. Blocking.
- **Secret scan:** `scripts/check-secrets.sh` (gitleaks) must report zero findings across the
  pushed range. Any finding is Blocking.
- **panel-ui — no fake DOM / fake backend:** No `page.setContent`, `innerHTML` injection, or
  invented API endpoints. UI tests must load real app routes. Blocking.
- **panel-ui — package manager:** Only `pnpm`. Never `npm install` / `npx` installs that write
  `package-lock.json`. Minor per occurrence, Blocking if `package-lock.json` is committed.
- **Files that set rules:** `.github/**`, `AGENTS.md`, `REVIEW.md`, `.swal/**`, `.husky/**`,
  `CODEOWNERS` — changes to these files must be committed manually; `/ship` and automated
  commit scripts must NOT touch them. Blocking if an agent-generated commit modifies them.

## Keep it quiet

- Report at most **5 Minor** findings; stop listing after that.
- Skip generated files (`panel-ui/dist/**`, `*.lock`, `*.snap`, `panel-ui/.next/**`).
- Every behavioral claim must cite a **file and line number** from the diff or the surrounding code.
- Do NOT report Nits on files the PR did not touch.

## Patterns that are NOT issues here

- `unsafe` blocks in `crates/xavier-core-logic/` with an existing `// SAFETY:` comment.
- Clippy `allow` attributes that already existed on the unchanged parent scope.
