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

    # 3. ZD-05: generic AI-lab wording fails unless the same line anchors it
    for line, expected in (
        ("SWAL es un laboratorio de IA.", False),
        ("Construimos sistemas de inteligencia artificial.", False),
        ("Sistemas de IA que mantienen sistemas de información.", True),
        ("SWAL construye sistemas de información para personas y agentes de IA.", True),
        ("SouthWest AI Labs (SWAL) es un laboratorio independiente.", True),
    ):
        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp) / "DOC.md").write_text(f"# Doc\n{line}\n", encoding="utf-8")
            res = audit_docs_directory(Path(tmp))
            assert res["passed"] is expected, f"{line!r}: {res}"
            if not expected:
                assert [v["rule"] for v in res["violations"]] == ["ZD-05-GENERIC-AI-LAB"]

    print("test_zero_drift_docs_audit: ALL PASSED (clean=PASS, deprecated=SKIP, drift=FAIL)")


if __name__ == "__main__":
    run_tests()
