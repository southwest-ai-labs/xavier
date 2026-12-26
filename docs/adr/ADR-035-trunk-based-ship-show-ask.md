# ADR-035 — Protected trunk-based integration with Ship / Show / Ask

| Campo | Valor |
|-------|--------|
| **ID** | ADR-035 |
| **Estado** | Aceptado (panel de agentes, 2026-09-27) |
| **Fecha** | 2026-09-27 |
| **Autores** | Xavier maintainers |
| **Relacionados** | `docs/design/trunk-based/00-ANALYSIS.md`; `docs/design/trunk-based/01-DESIGN.md`; `AGENTS.md:44-49`, `AGENTS.md:80-90` |

## Context

Xavier's stated process uses waves, a feature ledger and one PR per feature (`AGENTS.md:25-27`, `AGENTS.md:38-55`, `AGENTS.md:80-84`). Recent CI wall time is p50 9.4 minutes, with root Rust tests at 9.7 minutes median when run (`facts/FACTS.md:4-5`, Evidence (reproducible, captured 2026-09-27), lines 21-22). `main` currently has no required status checks or review rule (`facts/FACTS.md:2`, Evidence (reproducible, captured 2026-09-27), lines 11-20), while most contributors are agents with observed scope and evidence errors (`facts/FACTS.md:7-8`). The current CI has no ledger verifier invocation, despite the written PR rule (`AGENTS.md:44-49`; `.github/workflows/ci.yml:14-292`). The owner's proposal seeks faster integration through a short gate, post-merge verification and Ship/Show/Ask review timing. Binary deployment is local, not continuous; release is tag-driven (`facts/FACTS.md:9`; `.github/workflows/release.yml:3-8`).

## Competing options

| Option | Description | Expected cost / complexity |
| --- | --- | --- |
| **A — Keep current PR flow** | Continue current CI and informal review, repair the missing ledger invocation, and add branch protection without test impact selection. | Least policy change; measured PR latency remains around current CI time and direct pushes still need restriction. |
| **B — Protected trunk with PR Ship/Show/Ask** | Required always-run fast gate, scoped PR checks, auto-merge for eligible non-publishing, non-rollback Ship/Show PRs, independent agent-panel approval for Ask, full async `main` verification and tracked failure response. Agents never push directly to `main`. | CI/path-classification work, ruleset administration, and possible post-merge reverts; smaller expected wait if impact selection proves sound. |
| **C — Literal proposal, direct Ship/Show pushes** | Let authors push Ship/Show directly to `main`, run only local hooks before push, and rely on async CI for remaining failures. | Fastest nominal integration but no server-side check before an agent push under present rules; highest recovery burden and conflicts with one-PR-per-feature policy. |

## Simulation (REQUIRED)

The `trunk_based_flow` model compares A/B/C across bull, base, bear, and worst scenarios. The verified report was independently reproduced by the orchestrator with the same result.

- **Engine:** `$HOME/proyectosSWAL/periferia/swal-sim/adr_sim.py`, model `trunk_based_flow` (`iberi22/swal-sim`, branch `feat/adr-034-skill-controller-model`, commit `ddbd8f9`).
- **Reproduction command** (from the simulator directory): `python3 adr_sim.py --model trunk_based_flow --runs 5000 --seed 42`.
- **Runs / seed:** 5000 / 42.
- **Composite result:** **B (`tbd_panel`) wins with 1.000**, followed by A (`current`) at 0.433 and C (`direct_push`) at 0.163.
- **Primary metric:** `change_failure_rate` (lower is better): **B 0.07477**, A 0.2485, C 0.5735. Primary-only winner: **B**.
- **Agreement:** Yes; the composite and primary-only winners are both B.
- **Sensitivity:** Leaving out bull, base, bear, or worst separately leaves B as the winner in every case.
- **Report:** `docs/design/trunk-based/facts/ADR-035-simulation-report.md`.

B's composite of 1.000 means it dominates every metric **under the model's assumptions**. Most model inputs are labeled **ASSUMPTION**; only CI timings and the absence of required checks are anchored to observed facts. The simulation supports the direction but is not evidence of real-world performance. Phase 1-2 shadow measurements are the real validation before rollout.

## Assumptions and anchors

| Parameter | Value used | Source |
| --- | --- | --- |
| Existing CI wall time | p50 9.4 min, p90 11.1 min across 30 recent runs | `facts/FACTS.md:4`; Evidence (reproducible, captured 2026-09-27), line 21 |
| Root tests / Clippy time | Median 9.7 min / 3.2 min on Rust runs | `facts/FACTS.md:5`; Evidence (reproducible, captured 2026-09-27), line 22 |
| Direct-push protection | No required check/review on `main` | `facts/FACTS.md:2`; Evidence (reproducible, captured 2026-09-27), lines 11-20 |
| Agent share and error modes | Mostly agents; scope/path/evidence mistakes observed | `facts/FACTS.md:7-8` |
| Fast gate under 3 min | Target, **ASSUMPTION** pending shadow measurement | `docs/design/trunk-based/00-ANALYSIS.md` |
| Test impact sensitivity | **ASSUMPTION**; selected tests might miss cross-layer regressions | `.github/workflows/ci.yml:198-204` |
| Binary rollback | **ASSUMPTION** that a Git revert does not change an installed local binary | `facts/FACTS.md:9`; `.github/workflows/release.yml:3-8` |

## Decision

**Proposed option B, subject to independent agent-panel acceptance.** Acceptance decides the policy direction after deterministic gates, review of the completed simulation and its assumptions, two independent model approvals (neither the author), and an auditable report tied to the reviewed revision; it does not activate branch rules. Keep the feature ledger and bounded PR convention, use Ship/Show/Ask for review timing, require a server-side gate before agent merges, and run full verification after merge with incident tracking. Ask PRs require pre-merge approval by the independent agent panel. Rollback revert PRs always require pre-merge panel review and guardian evidence, regardless of class; they never auto-merge. Changes that trigger outward publication, including `docs/**` and `panel-ui/**` Pages deployment, require pre-merge panel review and cannot use agent Ship auto-merge. Public docs publication is reversible and appears in the next Product Acceptance Package; if the owner has not pre-authorized that publication class, merge waits. Do not permit routine direct agent pushes. Until ADR acceptance, existing PR verification obligations remain in force (`AGENTS.md:44-49`, `AGENTS.md:80-84`); any later change distinguishing structural PR ledger checks from full post-merge verification needs a separate policy edit. A measured fast-gate miss or impact-selection miss delays protection changes rather than being waived to meet the schedule.

## Consequences

- **Positive:** consistent server-side evidence for agent changes, short no-review path for bounded low-risk work, explicit visibility of red `main` runs.
- **Negative / cost:** impact-map maintenance, CI duplication during rollout, agent-panel review and incident response, and temporary regressions on `main` if async checks find a miss.
- **Invalidation:** selected PR checks miss failures found by full checks; `main` incidents exceed the change-failure target; median recovery exceeds target; or fast-gate p90 stays above target without a safe way to split tests. In those cases restore the prior required check set and reassess the option.

## Follow-up verification

Before Phase 1 rollout, record deterministic gate results and two independent model approvals in this ADR alongside the simulator report; the independent agent panel may then change Estado to Aceptado. Phase 1-2 shadow measurements validate the modeled direction before rollout. Phase 3 branch-rule activation requires its separate rollout gates and owner authorization in final product acceptance. After Phase 3, review four weekly cohorts of GitHub Actions and PR/issue data using the definitions in `docs/design/trunk-based/00-ANALYSIS.md`. Confirm fast-gate p50/p90, lead time, MTTR, change-failure rate, direct-push rejection and incident closure as rollout evidence, not ADR acceptance conditions. The owner reviews the resulting product through the Product Acceptance Package.

## Acceptance record

Accepted 2026-09-27 by the agent review panel (deepseek-v4.1-flash round 6 ACCEPT at cd4809dd; agy gemini-3.8-flash-medium round 5 ACCEPT). Acceptance sets the policy direction only; Phase 3 branch-rule activation and any production automation remain owner-authorized outward steps. Record: `docs/design/trunk-based/panel/ADR-035-panel.md`.

## Activation record (Phase 3, owner-authorized)

On 2026-10-15 the owner authorized the outward branch-rule activation for T08 (#2648) and P13 (#2664), and nothing more. Applied state on `main` (ruleset `r1`, `active`):

- Kept: no branch deletion, no force-push (`deletion`, `non_fast_forward`).
- Added: required status check `Shadow Fast Gate` (GitHub Actions app). That is the job name the fast gate reports; the workflow is named `Fast Gate (Shadow)`, but a required check must match the job name or every PR blocks. `strict` (up-to-date branch) is off.
- Bypass: the repository Admin role, always, on `r1`. This is the emergency owner path. A second active ruleset, `ruleone`, also blocks deletion and force-push on `main` and has no bypass, so those two stay blocked even for Admin.
- Repository setting: auto-merge allowed (`allow_auto_merge: true`). Eligibility for agent auto-merge still follows the Decision section above: Ask, rollback, and publication-triggering PRs wait for panel review.

Out of scope for this first authorization: a required review rule, requiring `CI Gate`, and the strict up-to-date policy (all three activated later; see "Second activation" below), plus server-side rejection of direct pushes by agents. Agents currently push under the owner's admin identity, which the bypass covers, so "agents never push directly to `main`" is enforced by policy (AGENTS.md) and PR workflow, not by the ruleset. The template `.github/rulesets/main.json` now uses the job name `Shadow Fast Gate` too; it previously named the workflow.

Rollback: the operator kept the pre-activation `GET` output of both rulesets. `PUT /repos/{owner}/{repo}/rulesets/{id}` it back, trimmed to the writable fields (`name`, `target`, `enforcement`, `bypass_actors`, `conditions`, `rules`), and set `allow_auto_merge` to false.

### Second activation (owner-authorized 2026-10-15)

The owner then authorized the remaining rules. Ruleset `r1` on `main` keeps `deletion` and `non_fast_forward` and now also has:

- `pull_request`: changes reach `main` through a PR. Required approvals are 0, and code-owner review, last-push approval, thread resolution and extra approval for unattributed changes are all off. A rule requiring 1 or more approvals could not be satisfied without bypassing it on every merge: agents open and merge PRs under the owner's admin identity, and GitHub does not let an author approve their own PR. Ask-class review stays with the independent agent panel, recorded on the PR, as the Decision section says.
- `required_status_checks`: `Shadow Fast Gate` and `CI Gate` (the job name in `ci.yml`; it runs on every PR to `main`, with no path filter). `strict` is on, so a PR must be up to date with `main` before it merges.
- Bypass: the Admin role, always (emergency owner path), unchanged. Agents merge with plain `gh pr merge`, never `--admin`, so the rules apply to them; under strict mode a branch that is behind `main` is updated (`gh pr update-branch`) and its CI re-runs before merging.

A rollback snapshot of both rulesets was taken before this change. Restore it as described in the rollback note above.

### Third change: strict off, no merge queue (owner-authorized 2026-10-16)

Strict mode did not scale. With three agent lanes opening PRs at once, every merge sent every other open PR back through `gh pr update-branch` and a full CI re-run. On 2026-10-16 the Actions queue backed up (about 70 runs by the operator's count) and no PR merged for over an hour.

The owner authorized two things: turn on the GitHub merge queue and drop the up-to-date requirement. What was applied to ruleset `r1`:

- `required_status_checks`: `strict_required_status_checks_policy` is now `false`. `Shadow Fast Gate` and `CI Gate` are still required. Other rules and the Admin bypass did not change, and `ruleone` was not touched.
- Merge queue: **not enabled**. GitHub only offers merge queues on repositories owned by an organization. `iberi22/xavier` is owned by a user, and creating a `merge_queue` rule returns `422 Invalid rule 'merge_queue'`. To get a queue later, move the repository into an organization, add `merge_group:` to the workflows that report the required checks, and add the `merge_queue` rule (squash, ALLGREEN).
- Agent merge flow: agents merge with `gh pr merge --squash` once the required checks are green, or arm `gh pr merge --squash --auto`. They no longer run `gh pr update-branch`, and they still never use `--admin`.
- Trade-off: a PR can now merge while it is behind `main`. Its CI ran against an older base, so two PRs that are each green can still break `main` when combined. `ci.yml` also runs on `push` to `main`, and that run is the backstop. Revert a red `main` at once instead of waiting for a forward fix.

Rollback: before this change the operator saved a `GET` of both rulesets. To restore strict mode, `PUT` the saved `GET` body for `r1` (writable fields only), not a partial `rules` array: a ruleset `PUT` replaces every rule.
