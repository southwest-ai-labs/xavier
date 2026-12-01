# Workflows

GitHub Actions is enabled for this repository. The workflows in this directory are
the merge gates (CI Gate, Shadow Fast Gate), the main-branch ledger verification, the
E2E suites, release packaging and the Ledger Promoter.

This is a deliberate exception to the GitCore 3.8 default of disabled workflows.
The exception and its conditions are recorded in `.gitcore/ARCHITECTURE.md`.

CI Gate includes `secret-scan` (Gitleaks), `dependency-audit` (both Rust
lockfiles and the pnpm workspace), and `dependency-review` (pull requests).
Gitleaks scans the incoming commits on pushes and pull requests. Manual runs
scan commits since the branch diverged from `main`, or the tip on `main`.
Rust advisory exceptions live in `.cargo/audit_ignore.txt` and stop applying
on their expiry date in UTC.
