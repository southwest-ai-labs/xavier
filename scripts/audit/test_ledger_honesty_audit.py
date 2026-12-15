#!/usr/bin/env python3
"""Self-test for ledger_honesty_audit.py (positive + negative/adversarial controls)."""

from __future__ import annotations

import json
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from ledger_honesty_audit import audit_ledger, _symbols


def run_tests() -> None:
    nested = _symbols('describe("login", () => {\n  it("rejects", () => {});\n});\nit("outside", () => {});')
    assert "login rejects" in nested
    assert "login outside" not in nested
    assert "wrong rejects" not in nested
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / ".gitcore").mkdir()
        (root / "tests").mkdir()
        (root / "panel-ui" / "tests").mkdir(parents=True)

        (root / "tests" / "core_tests.rs").write_text(
            "fn test_hybrid_rrf_precision() {}\nfn test_token_cache_once() {}\n",
            encoding="utf-8",
        )
        (root / "panel-ui" / "tests" / "edge.test.ts").write_text(
            'it("turnstile_captcha_blocks_missing_token", () => {});\n',
            encoding="utf-8",
        )

        # Case 1: Clean honest ledger -> PASS (>= 90%)
        clean_ledger = {
            "metadata": {"total_features": 2, "overall_progress_pct": 100.0},
            "features": [
                {
                    "id": "feat-hybrid-rrf",
                    "status": "stable",
                    "notes": "Verified with cargo test and golden_rag_v3.",
                    "tests": ["test_hybrid_rrf_precision"],
                    "panel_tests": [],
                },
                {
                    "id": "feat-turnstile",
                    "status": "stable",
                    "notes": "Verified with panel vitest suite.",
                    "tests": ["test_token_cache_once"],
                    "panel_tests": ["turnstile_captcha_blocks_missing_token"],
                },
            ],
        }
        ledger_path = root / ".gitcore" / "features.json"
        ledger_path.write_text(json.dumps(clean_ledger), encoding="utf-8")
        res_clean = audit_ledger(root, ledger_path, min_verified_pct=90.0)
        assert res_clean["passed"] is True, f"Expected pass, got {res_clean}"

        # Case 2: Adversarial — contradictory note + renamed orphan panel_test + stale metadata -> FAIL
        dirty_ledger = {
            "metadata": {"total_features": 99, "overall_progress_pct": 100.0},
            "features": [
                {
                    "id": "feat-hyde-fake",
                    "status": "stable",
                    "notes": "HyDE stub — Real operational progress ~55-70%",
                    "tests": ["test_hybrid_rrf_precision"],
                    "panel_tests": ["renamed_orphan_panel_test"],
                }
            ],
        }
        ledger_path.write_text(json.dumps(dirty_ledger), encoding="utf-8")
        res_dirty = audit_ledger(root, ledger_path, min_verified_pct=90.0)
        assert res_dirty["passed"] is False
        assert len(res_dirty["contradictory_stable"]) == 1
        assert len(res_dirty["missing_panel_tests"]) == 1
        assert len(res_dirty["metadata_drift"]) == 2

    print("test_ledger_honesty_audit: ALL PASSED (clean=PASS, adversarial=FAIL)")


if __name__ == "__main__":
    run_tests()
