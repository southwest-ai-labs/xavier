#!/usr/bin/env python3
"""
mutation_gate_fase3.py — Automated Non-Destructive Mutation Control Runner for Fase 3.

Verifies that Fase 3 security and retrieval tests truly detect regressions by applying
targeted mutations one-by-one (and always restoring the original file in finally:).

Usage:
  python3 scripts/tests/mutation_gate_fase3.py --repo-root .
  python3 scripts/tests/mutation_gate_fase3.py --repo-root . --run-cargo
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path


MUTATIONS = [
    {
        "id": "M1_TOKEN_EMPTY_ALLOW",
        "crate": "xavier-auth-guard",
        "file": "crates/xavier-auth-guard/src/token_cache.rs",
        "find": "let Some(expected) = &self.inner else {\n            return false;",
        "replace": "let Some(expected) = &self.inner else {\n            return true;",
        "description": "Fail-open bug when XAVIER_TOKEN is unset must break security_hardening tests",
    },
    {
        "id": "M2_ALLOWLIST_TRAVERSAL_BYPASS",
        "crate": "xavier-auth-guard",
        "file": "crates/xavier-auth-guard/src/public_allowlist.rs",
        "find": "if is_suspicious_path(path_only) {\n            return RouteAccessDecision::RejectMalformedPath;",
        "replace": "if false && is_suspicious_path(path_only) {\n            return RouteAccessDecision::RejectMalformedPath;",
        "description": "Disabling path-traversal guard must break security_hardening tests",
    },
    {
        "id": "M3_RETRIEVAL_DEDUPE_OFF",
        "crate": "xavier-retrieval",
        "file": "crates/xavier-retrieval/src/rrf.rs",
        "find": "if !seen_dedupe.insert(key) {\n            continue;",
        "replace": "if false && !seen_dedupe.insert(key) {\n            continue;",
        "description": "Disabling pre-top-K deduplication must break precision_and_fallback tests",
    },
]


def verify_mutation_targets(repo_root: Path) -> list[dict[str, object]]:
    results = []
    for m in MUTATIONS:
        target = repo_root / m["file"]
        exists = target.exists()
        matched = False
        if exists:
            content = target.read_text(encoding="utf-8")
            matched = m["find"] in content
        results.append(
            {
                "id": m["id"],
                "crate": m["crate"],
                "file": m["file"],
                "exists": exists,
                "anchor_matched": matched,
                "description": m["description"],
            }
        )
    return results


def _cargo_test(repo_root: Path, crate: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["bash", "scripts/cargo-agent.sh", "test-package"],
        env={**os.environ, "SWAL_CARGO_PACKAGE": crate},
        cwd=repo_root,
        capture_output=True,
        text=True,
    )


def _classify(proc: subprocess.CompletedProcess[str]) -> str:
    """'passed', 'test_failed' or 'build_failed'.

    A mutant that does not compile proves nothing about the tests, so a build
    failure must never be counted as a kill (anti-anomaly rule 2).
    """
    out = proc.stdout + proc.stderr
    if proc.returncode == 0 and re.search(r"test result: ok\. [1-9]\d* passed", out):
        return "passed"
    if proc.returncode != 0 and re.search(r"test result: FAILED\..* [1-9]\d* failed", out):
        return "test_failed"
    return "build_failed"


def run_baseline(repo_root: Path) -> list[dict[str, object]]:
    results = []
    for crate in sorted({m["crate"] for m in MUTATIONS}):
        proc = _cargo_test(repo_root, crate)
        results.append({"crate": crate, "status": _classify(proc), "exit_code": proc.returncode})
    return results


def run_cargo_mutations(repo_root: Path) -> list[dict[str, object]]:
    outcomes = []
    for m in MUTATIONS:
        target = repo_root / m["file"]
        saved = target.read_bytes()
        original = saved.decode("utf-8").replace("\r\n", "\n")
        assert m["find"] in original, f"Anchor missing for {m['id']} in {target}"
        mutated = original.replace(m["find"], m["replace"], 1)
        try:
            target.write_text(mutated, encoding="utf-8")
            proc = _cargo_test(repo_root, m["crate"])
            status = _classify(proc)
            outcomes.append(
                {
                    "id": m["id"],
                    "crate": m["crate"],
                    "mutant_killed": status == "test_failed",
                    "status": status,
                    "exit_code": proc.returncode,
                }
            )
        finally:
            target.write_bytes(saved)
    return outcomes


def main() -> int:
    parser = argparse.ArgumentParser(description="Xavier Fase 3 Mutation Control Gate")
    parser.add_argument("--repo-root", type=Path, default=Path("."))
    parser.add_argument("--run-cargo", action="store_true")
    args = parser.parse_args()

    anchors = verify_mutation_targets(args.repo_root)
    anchors_ok = all(a["exists"] and a["anchor_matched"] for a in anchors)
    if not anchors_ok:
        print(json.dumps({"ok": False, "phase": "anchor_check", "anchors": anchors}, indent=2))
        return 1

    if not args.run_cargo:
        print(json.dumps({"ok": True, "mode": "dry-run", "anchors": anchors}, indent=2))
        return 0

    baseline = run_baseline(args.repo_root)
    if not all(b["status"] == "passed" for b in baseline):
        print(json.dumps({"ok": False, "phase": "baseline", "baseline": baseline}, indent=2))
        return 1

    outcomes = run_cargo_mutations(args.repo_root)
    all_killed = all(o["mutant_killed"] for o in outcomes)
    print(json.dumps({"ok": all_killed, "mode": "cargo-live", "baseline": baseline, "mutants": outcomes}, indent=2))
    return 0 if all_killed else 1


if __name__ == "__main__":
    sys.exit(main())
