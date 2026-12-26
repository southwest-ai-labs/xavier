# ADR-035 acceptance panel — 2026-09-27

Rule: two independent models that did not author the ADR (AGENTS.md "Decision rights (agent panel)"). Codex gpt-6-sol co-authored ADR-035, so its rounds are recorded as advisory reviews; the deciding panel is deepseek-v4.1-flash + agy gemini-3.8-flash-medium.

| Round | Reviewer | Verdict | Main blocking defects |
|---|---|---|---|
| 1 | Codex gpt-6-sol (advisory) | REJECT | acceptance/activation cycle, missing simulation, Ask approver inconsistent, rollback/publishing auto-merge, unreproducible facts |
| 2 | Codex gpt-6-sol (advisory) | REJECT | clippy scope claim, missing per-run evidence, DAG assigned ADR acceptance to owner |
| 3 | Codex gpt-6-sol (advisory) | REJECT | residual owner fields in DAG, clippy wording, conflicting frontend median |
| 4 | deepseek / agy | REJECT / ACCEPT | deepseek: DAG decision fields T01/T08/P03 still named the owner |
| 5 | deepseek / agy | REJECT / **ACCEPT** (at ccff27f2) | deepseek: epic P3 summary still said owner approval |
| 6 | deepseek | **ACCEPT** (at cd4809dd) | none |

Delta between agy's ACCEPT (ccff27f2) and deepseek's final ACCEPT (cd4809dd): one-line epic P3 summary fix plus the new, out-of-claim 09-DECISION-TRACE-DASHBOARD.md.

## Final deepseek verdict (round 6)

VERDICT: ACCEPT

EVIDENCE:
- docs/design/trunk-based/facts/FACTS.md:2,16-17 — ruleset claim (only deletion/non-fast-forward, no required checks/reviews/bypass) is backed by the in-repo captured JSON; FACTS.md:4-5,21-22,39 back the p50 9.4/p90 11.1 and job medians (rust-test 9.7, clippy 3.2, frontend 2.9, etc.). ADR-035:13,42-43 and 00-ANALYSIS.md:14 cite those exact lines/values.
- FACTS.md:6 vs .husky/pre-commit:19,25,36,51,67-69 — hook description matches actual code: `cargo fmt --all -- --check`, `cargo clippy -p xavier -p code-graph --all-targets -- -D warnings` (package-scoped, not staged-scoped), conditional panel-ui build, secret scan, plus the chained `scripts/pre-commit-chronicle.sh` "docs/RAG step". `.husky/pre-push:3-5` matches the "silently skips without Node" claim.
- `.github/workflows/ci.yml:14-292` — grep confirms no `verify-pipeline.sh` invocation in CI; only `scripts/verify-pipeline.sh` self-references. 00-ANALYSIS.md:15/ADR-035:13 "verify-pipeline gap" holds. ci.yml:69-92 is indeed `--package xavier` only (01-DESIGN.md:17); ci.yml:198-204 is the "frontend runs on every PR" comment; ci.yml:184-196/271-292 are secret-scan/version-gate as cited.
- pr-gate.yml:1-13,23-52; jules-ci-feedback.yml:22-40; rust-coverage.yml:16-53; deploy-docs.yml:3-12,53-63; release.yml:3-8,132-191; README.md:139 — all match the citations in 00-ANALYSIS.md:13,17,18 and 07-ROLLBACK-GUARDIAN.md:10-12.
- AGENTS.md:96-99 (Decision rights) matches 02-AUTONOMOUS-PIPELINE.md:50-52 verbatim in substance: panel decides reversible designs/ADR acceptance/Ask/task plans with two non-author approvals; owner alone final acceptance; agents prepare but never silently activate irreversible/outward actions. 01-DESIGN.md:33,39 and ADR-035:52 align.
- Fail-closed gate: 01-DESIGN.md:7,15 (failure on unknown path/failed/cancelled, never treat skip as success). No agent direct pushes: 01-DESIGN.md:31,41; 02:7. Rollback reversible-only + escalation: 07-ROLLBACK-GUARDIAN.md:24,31-33. No auto-merge of rollbacks: 01-DESIGN.md:35; 03-DONE-PROTOCOL.md:29; 07:32; DAGs T09/P11/R09.
- Phase 1 prerequisites specified and task-backed: 01-DESIGN.md:53 (staged Husky, shadow gate, full post-merge ledger); tasks T01-T04 in 05-TBD-DAG.json and P08-P10 (scripts/done-check.sh) in 06-PIPELINE-DAG.json; Phase 3 activation owner-gated (01-DESIGN.md:39,55; ADR-035:62; P13 agent=human).
- Round-4/5 residuals verified fixed: 05-TBD-DAG.json:23 epic P3 says "keep Ask approval by the agent panel"; T01:66 and T08:312 name the panel; 06-PIPELINE-DAG.json:144-147,539 name the panel in P03/P13; 00-ANALYSIS.md:3 says FACTS.md is "tracked", and `git ls-files` confirms it is tracked.

RISKS:
- Minor internal inconsistency: AGENTS.md:99 says "Agents prepare ... branch rules ... [and] credentials", but 05-TBD-DAG T08 (agent=human, reason "reserved for the human owner") and 08-GUARDIAN-DAG R11 (agent=human, credential creation) assign that preparation to the owner, while 01-DESIGN.md:39 says "Agents prepare a single active main ruleset". This is more restrictive than AGENTS.md, so it does not create an unsafe path, but the wording should be reconciled to avoid a Phase-3 ownership dispute.
- Citation imprecision, not a factual error: 00-ANALYSIS.md:16 says the tracked-file secret scan runs "when related files are staged", but `.husky/pre-commit:49-55` runs it unconditionally; 07:12 cites deploy-docs.yml:13 for "checks out the default branch" (line 13 is `workflow_dispatch:`, the checkout is the default-branch checkout in the build job). Cosmetic only.
- `.husky/pre-commit:67-69` invokes `scripts/pre-commit-chronicle.sh`, whose line 69 auto-stages `docs/devlog/ docs/auto-docs/ public/devlog/ public/maloca`; 01-DESIGN.md:45 mandates "Never auto-stage changes in a hook". This is an existing hook behavior (mitigated by planned task T03), but until T03 lands the principle and the hook disagree.
- Facts from GitHub (rulesets, run timings, 30/30 success) are captured `gh` output inside FACTS.md; they are "supported by the cited file" but cannot be independently re-verified offline. The ADR correctly labels simulation inputs as ASSUMPTION except timings/no-required-checks (ADR-035:36,40-48) and defers real validation to Phase 1-2 shadow measurements (ADR-035:36).
- Out of scope but noted: 09-DECISION-TRACE-DASHBOARD.md:48 contains an illustrative "docs-site build time still 4m12s p90" figure not anchored in FACTS.md; it is inside a clearly marked sample payload and the claim does not include 09, but it should not be cited as evidence.

## agy verdict (round 5)

VERDICT: ACCEPT

### EVIDENCE

- **Current repository state & citations (Claim 1)**:
  - [`AGENTS.md:44-49`](../../../../AGENTS.md#L44-L49) and [`AGENTS.md:81-83`](../../../../AGENTS.md#L81-L83) state that PR CI must run feature verification via [`scripts/verify-pipeline.sh`](../../../../scripts/verify-pipeline.sh), yet [`.github/workflows/ci.yml:14-293`](../../../../.github/workflows/ci.yml#L14-L293) contains zero invocations of `verify-pipeline.sh`, validating the documented gap ([`docs/design/trunk-based/00-ANALYSIS.md:15`](../00-ANALYSIS.md#L15)).
  - [`docs/design/trunk-based/facts/FACTS.md:2`](../facts/FACTS.md#L2) and [`FACTS.md:11-20`](../facts/FACTS.md#L11-L20) document that `main` has no classic protection (HTTP 404) and only two rulesets (`r1`, `ruleone`) restricting deletions and non-fast-forwards, with zero required status checks or reviews.
  - [`docs/design/trunk-based/facts/FACTS.md:4-5`](../facts/FACTS.md#L4-L5) and [`FACTS.md:21-41`](../facts/FACTS.md#L21-L41) ground the 30-run sample (p50 9.4 min, p90 11.1 min) and the 10 Rust runs with per-job run IDs and durations (tests median 9.7 min, integration 6.0 min, clippy 3.2 min).
  - [`.husky/pre-commit:24-28`](../../../../.husky/pre-commit#L24-L28) runs `cargo clippy -p xavier -p code-graph --all-targets -- -D warnings`, while [`.github/workflows/ci.yml:92`](../../../../.github/workflows/ci.yml#L92) checks only `--package xavier`, matching [`FACTS.md:6`](../facts/FACTS.md#L6) and [`docs/design/trunk-based/01-DESIGN.md:17`](../01-DESIGN.md#L17).
  - [`.husky/pre-push:3-5`](../../../../.husky/pre-push#L3-L5) silently skips without Node, matching [`00-ANALYSIS.md:16`](../00-ANALYSIS.md#L16).
  - `.github/workflows/jules-ci-feedback.yml:30-33` (historical workflow removed during Wave 22 Jules decommissioning) skips main failures (`exit 0`), and [`.github/workflows/deploy-docs.yml:3-12`](../../../../.github/workflows/deploy-docs.yml#L3-L12) automatically triggers public Pages deployment on `main` pushes for `docs/**` and `panel-ui/**`, confirming [`00-ANALYSIS.md:17-18`](../00-ANALYSIS.md#L17-L18).

- **Internal consistency with owner decision rights (Claim 2)**:
  - [`AGENTS.md:96-99`](../../../../AGENTS.md#L96-L99) defines that an independent two-model agent panel decides reversible matters (designs, ADR acceptance, Ask PR approval, task DAG planning), while the owner alone exercises final product acceptance and authorizes outward/irreversible actions (branch rules, public releases, credentials, data migrations).
  - [`docs/adr/ADR-035-trunk-based-ship-show-ask.md:52`](../../../adr/ADR-035-trunk-based-ship-show-ask.md#L52) and [`ADR-035:62`](../../../adr/ADR-035-trunk-based-ship-show-ask.md#L62) specify Option B subject to agent-panel acceptance for policy direction, reserving branch-rule activation to owner final product acceptance.
  - [`docs/design/trunk-based/01-DESIGN.md:3`](../01-DESIGN.md#L3), [`01-DESIGN.md:33`](../01-DESIGN.md#L33), [`01-DESIGN.md:39`](../01-DESIGN.md#L39), [`docs/design/trunk-based/02-AUTONOMOUS-PIPELINE.md:52`](../02-AUTONOMOUS-PIPELINE.md#L52), and [`docs/design/trunk-based/03-DONE-PROTOCOL.md:3`](../03-DONE-PROTOCOL.md#L3) consistently maintain this boundary.
  - In [`docs/design/trunk-based/05-TBD-DAG.json`](../05-TBD-DAG.json), tasks `T01`, `T07`, and `T11` designate `agent-panel` for reversible review ([`05-TBD-DAG.json:65-66`](../05-TBD-DAG.json#L65-L66), [`L303-304`](../05-TBD-DAG.json#L303-L304), [`L452-453`](../05-TBD-DAG.json#L452-L453)), while `T08` explicitly assigns main ruleset configuration to `human` ([`05-TBD-DAG.json:332-333`](../05-TBD-DAG.json#L332-L333)).
  - In [`docs/design/trunk-based/06-PIPELINE-DAG.json`](../06-PIPELINE-DAG.json), `P03` names agent-panel acceptance ([`06-PIPELINE-DAG.json:146`](../06-PIPELINE-DAG.json#L146), [`L167`](../06-PIPELINE-DAG.json#L167)), while `P13` (branch-rules activation) and `P14` (product acceptance) designate `human` ([`06-PIPELINE-DAG.json:521-522`](../06-PIPELINE-DAG.json#L521-L522), [`L552-553`](../06-PIPELINE-DAG.json#L552-L553), [`L580-581`](../06-PIPELINE-DAG.json#L580-L581)).
  - In [`docs/design/trunk-based/08-GUARDIAN-DAG.json:173-175`](../08-GUARDIAN-DAG.json#L173-L175), `R11` (credential creation and live target enablement) is strictly assigned to `human`.

- **Safety for autonomous agents (Claim 3)**:
  - Fail-closed fast gate: [`01-DESIGN.md:7-15`](../01-DESIGN.md#L7-L15) and [`01-DESIGN.md:19`](../01-DESIGN.md#L19) require an `if: always()` final job that fails on any upstream failure, cancellation, timeout, unclassified path, or zero selected tests.
  - Zero direct agent pushes to `main`: [`01-DESIGN.md:31-33`](../01-DESIGN.md#L31-L33), [`01-DESIGN.md:41`](../01-DESIGN.md#L41), and [`02-AUTONOMOUS-PIPELINE.md:7`](../02-AUTONOMOUS-PIPELINE.md#L7) restrict agents exclusively to gated PRs with auto-merge only for eligible non-publishing, non-rollback Ship/Show.
  - Rollback guardian constraints: [`docs/design/trunk-based/07-ROLLBACK-GUARDIAN.md:24-32`](../07-ROLLBACK-GUARDIAN.md#L24-L32) limits recovery strictly to reversible restores with verified prior good targets, enforces cooldowns and one attempt per deployment, explicitly halts and escalates on data/schema/security incidents, never rewinds databases, and forbids silent auto-merges of git rollback PRs (mandating pre-merge panel review).
  - Outward publishing restrictions: [`01-DESIGN.md:33-35`](../01-DESIGN.md#L33-L35) forces Pages-triggering changes (`docs/**`, `panel-ui/**`) to Ask status, blocking agent Ship auto-merge.

- **Phase 1 readiness & DAG validity (Claim 4)**:
  - All three DAG files ([`05-TBD-DAG.json`](../05-TBD-DAG.json), [`06-PIPELINE-DAG.json`](../06-PIPELINE-DAG.json), [`08-GUARDIAN-DAG.json`](../08-GUARDIAN-DAG.json)) are structurally valid: 0 cycles, 0 orphaned dependencies, all file lists `<= 4` items, and all task definitions conform to the max 400-line budget.
  - Phase 1 tasks (`T01-T04` and `P01-P09`) operate entirely in shadow mode without modifying GitHub branch rulesets ([`05-TBD-DAG.json:178`](../05-TBD-DAG.json#L178), [`L224`](../05-TBD-DAG.json#L224), [`L267`](../05-TBD-DAG.json#L267), [`L299`](../05-TBD-DAG.json#L299)), maintaining full backward visibility on existing CI jobs.
  - Simulation results cited in [`ADR-035:28-34`](../../../adr/ADR-035-trunk-based-ship-show-ask.md#L28-L34) exactly match [`docs/design/trunk-based/facts/ADR-035-simulation-report.md:14-45`](../facts/ADR-035-simulation-report.md#L14-L45) across all runs, seeds, metrics, scenarios, and sensitivity tests.

### BLOCKING DEFECTS

None.

### NON-BLOCKING NOTES

1. **Untracked Dashboard in Worktree**: Notice that [`docs/design/trunk-based/09-DECISION-TRACE-DASHBOARD.md`](../09-DECISION-TRACE-DASHBOARD.md) remains untracked in the git worktree (`xavier-wt-tbd`). While it is not part of the committed ADR claim or DAG definitions, it can be committed or cleaned up during Phase 1 hygiene without affecting the policy verdict.
2. **Phase 1 Shadow Window Discipline**: As noted in [`docs/design/trunk-based/01-DESIGN.md:53`](../01-DESIGN.md#L53) and [`05-TBD-DAG.json:277-292`](../05-TBD-DAG.json#L277-L292), the `< 3 min` fast-gate target remains an assumption until validated by the two-week shadow measurement cohort. Phase 3 branch protection must not be accelerated if shadow data reveals unclassified PRs or missed failures.
