## Summary

Describe the changes in this pull request and why they are needed.

- Feature ID:
- Maintenance / GitHub issue:

## Validation Output

Paste raw validation command invocations and outputs (at least the final 20 lines of each command run, e.g. `scripts/cargo-agent.sh fmt`, `scripts/cargo-agent.sh clippy`, `scripts/cargo-agent.sh test`, `bash scripts/ci-fast.sh --static`, or `uvx zizmor==1.33.1 --offline .github/workflows/`).

```text
<!-- paste raw validation commands and outputs here -->
```

## SWAL Governance Checklist

- [ ] **500-line diff cap**: Diff is <= 500 lines (or explain why an exception is required below).
- [ ] **Open-PR deduplication**: Checked open PRs and confirmed no existing PR duplicates or overlaps this scope.
- [ ] **`NEEDS-LABEL: full-ci` notice**: Added `NEEDS-LABEL: full-ci` below if this PR touches CI-gated/high-risk paths or requires the full CI lane (otherwise N/A).
- [ ] **`features.json` status immutability**: Confirmed `.gitcore/features.json` feature `status` was not hand-promoted.
- [ ] **Failing-first test notes**: Documented failing-first or regression test behavior below (or N/A for docs-only/governance changes).
- [ ] **Benchmark notes**: Documented benchmark results below if performance-sensitive paths changed (or N/A).

### Additional Notes (Diff Cap / `NEEDS-LABEL: full-ci` / Failing-First Tests / Benchmarks)

- Diff cap exception (if > 500 lines): N/A
- `NEEDS-LABEL: full-ci`: N/A
- Failing-first test notes: N/A
- Benchmark notes: N/A

## Classification

This PR is classified automatically into one of the following flows:
- `flow:ship`
- `flow:show`
- `flow:ask`

The class is computed from the diff; an author label cannot downgrade it.
