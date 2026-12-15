#!/usr/bin/env python3
"""Self-test for zero_drift_docs_audit.py (positive, deprecated skip, and adversarial detection)."""

from __future__ import annotations

import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from zero_drift_docs_audit import audit_docs_directory


def run_tests() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        d = Path(tmp)

        # 1. Clean canonical doc + deprecated legacy doc -> PASS
        (d / "ADR-010.md").write_text(
            "# ADR-010\nKarma en 0..=10_000 bps. Separación SWAL Labs vs SWAL Network.\n",
            encoding="utf-8",
        )
        (d / "LEGACY.md").write_text(
            "> ⚠️ DEPRECATED — Superseded by ADR-010\nLedger canónico = Polygon\n",
            encoding="utf-8",
        )
        res_ok = audit_docs_directory(d)
        assert res_ok["passed"] is True, f"Expected pass, got {res_ok}"
        assert res_ok["skipped_deprecated_docs"] == 1

        # 2. Active doc with contradictory SaaS buyback + Karma 0-100 -> FAIL
        (d / "BAD_ACTIVE.md").write_text(
            "# Active Spec\nKarmaSystem 0 - 100\nIngresos comerciales alimentan quema 80%.\n",
            encoding="utf-8",
        )
        res_bad = audit_docs_directory(d)
        assert res_bad["passed"] is False
        rules = {v["rule"] for v in res_bad["violations"]}
        assert "ZD-02-SAAS-BUYBACK-SECURITY-RISK" in rules
        assert "ZD-03-KARMA-SCALE-DRIFT" in rules

    print("test_zero_drift_docs_audit: ALL PASSED (clean=PASS, deprecated=SKIP, drift=FAIL)")


if __name__ == "__main__":
    run_tests()
