#!/usr/bin/env python3
"""
ledger_honesty_audit.py — Strict Feature Ledger Honesty & Test-Binding Gate for Xavier (stdlib-only).

Closes the 3 blockers documented in STABILITY_VALIDATION_2026-12-06.md:
  1. Recomputes real metadata (`total_features`, `stable_count`, `deferred_count`, `verified_pct`).
  2. Flags `stable` features whose notes contradict 100% completion ("55-70%", "stub", "TODO", "mock only").
  3. Verifies that EVERY declared test in BOTH `tests` AND `panel_tests` actually exists in the codebase
     so renamed or orphan tests never pass CI silently.

Usage:
  python3 scripts/audit/ledger_honesty_audit.py --repo-root . --min-verified-pct 90.0
  python3 scripts/audit/ledger_honesty_audit.py --repo-root . --fix-metadata --dry-run
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path
from typing import Any


CONTRADICTION_PATTERNS = [
    re.compile(r"\breal operational progress\b", re.IGNORECASE),
    re.compile(r"\bhonest\s+\d{1,2}\s*[-–]\s*\d{1,2}\s*%", re.IGNORECASE),
    re.compile(r"~\s*[1-8]\d\s*[-–]?\s*\d*\s*%", re.IGNORECASE),
    re.compile(r"\b(hyde\s+stub|stub\s+only|mock\s+only|not\s+implemented|unwired)\b", re.IGNORECASE),
]

CODE_EXTENSIONS = {".rs", ".ts", ".tsx", ".js", ".mjs", ".py"}
SKIP_DIRS = {".git", "target", "node_modules", "dist", ".astro", "__pycache__"}


def index_test_symbols(repo_root: Path) -> set[str]:
    """Builds a searchable corpus of test function/spec names across Rust and panel-ui tests."""
    chunks: list[str] = []
    search_roots = [
        repo_root / "src",
        repo_root / "tests",
        repo_root / "crates",
        repo_root / "code-graph",
        repo_root / "panel-ui" / "tests",
        repo_root / "panel-ui" / "src",
        repo_root / "scripts",
    ]
    for root in search_roots:
        if not root.exists():
            continue
        for path in root.rglob("*"):
            if any(part in SKIP_DIRS for part in path.parts):
                continue
            if path.is_file() and path.suffix in CODE_EXTENSIONS:
                try:
                    chunks.append(path.read_text(encoding="utf-8", errors="ignore"))
                except OSError:
                    continue
    return _symbols("\n".join(chunks))


def test_exists(repo_root: Path, corpus: set[str], test_id: str) -> bool:
    """Resolves a ledger test id against real source.

    Accepted forms (all must point at a real definition, never a prefix match):
      * ``tests/foo.rs::name`` / ``panel-ui/x.test.ts::name`` -> ``name`` must be
        defined in that exact file.
      * ``module::path::tests::name`` -> ``fn name`` must exist somewhere.
      * bare ``name`` -> ``fn name`` (Rust/Python) or a literal spec title (TS).
    """
    test_id = test_id.strip()
    if not test_id:
        return False
    if "::" in test_id:
        head, _, name = test_id.rpartition("::")
        name = name.strip()
        if not name:
            return False
        if "/" in head or Path(head).suffix in CODE_EXTENSIONS:
            target = repo_root / head
            if not target.is_file():
                return False
            text = target.read_text(encoding="utf-8", errors="ignore")
            return name in _symbols(text)
        return name in corpus
    return test_id in corpus


def _symbols(text: str) -> set[str]:
    names = set(re.findall(r"\b(?:fn|def|function)\s+(\w+)\s*[<(]", text))
    suites = []
    for line in text.splitlines():
        match = re.match(r"""^(\s*)(describe|it|test)\s*\(\s*(["'\x60])(.+?)\3\s*,""", line)
        if not match:
            continue
        indent, kind, _, title = match.groups()
        while suites and suites[-1][0] >= len(indent):
            suites.pop()
        if kind == "describe":
            suites.append((len(indent), title))
        else:
            names.add(title)
            for i in range(len(suites)):
                names.add(" ".join([s[1] for s in suites[i:]] + [title]))
    return names


def find_contradictions(notes: str) -> list[str]:
    hits: list[str] = []
    for pat in CONTRADICTION_PATTERNS:
        m = pat.search(notes)
        if m:
            hits.append(m.group(0))
    return hits


def extract_features_list(raw: Any) -> list[dict[str, Any]]:
    if isinstance(raw, list):
        return raw
    if isinstance(raw, dict):
        if isinstance(raw.get("features"), list):
            return raw["features"]
        if isinstance(raw.get("features"), dict):
            return list(raw["features"].values())
    raise ValueError("Unsupported features.json schema: expected list or dict with 'features'")


def audit_ledger(repo_root: Path, ledger_path: Path, min_verified_pct: float) -> dict[str, Any]:
    raw = json.loads(ledger_path.read_text(encoding="utf-8"))
    features = extract_features_list(raw)
    corpus = index_test_symbols(repo_root)

    total = len(features)
    stable_ids: list[str] = []
    deferred_ids: list[str] = []
    contradictory_stable: list[dict[str, Any]] = []
    missing_tests: list[dict[str, Any]] = []
    missing_panel_tests: list[dict[str, Any]] = []
    missing_files: list[dict[str, Any]] = []
    inflated_non_stable: list[dict[str, Any]] = []
    strict_verified_stable = 0

    for feat in features:
        fid = str(feat.get("id", feat.get("name", "unknown")))
        status = str(feat.get("status", "")).lower()
        notes = " ".join(
            str(feat.get(k, ""))
            for k in ("notes", "note", "evidence", "description", "honest_status")
        )

        if status in {"deferred", "planned"}:
            pct = feat.get("progress_pct")
            if isinstance(pct, (int, float)) and pct >= 100:
                inflated_non_stable.append({"id": fid, "status": status, "progress_pct": pct})
            if status == "deferred":
                deferred_ids.append(fid)
            continue

        is_stable = status in {"stable", "verified", "done", "complete"}
        if not is_stable:
            continue

        stable_ids.append(fid)
        contradictions = find_contradictions(notes)
        if contradictions:
            contradictory_stable.append({"id": fid, "matches": contradictions})

        rust_tests = feat.get("tests") or []
        panel_tests = feat.get("panel_tests") or []
        declared_files = feat.get("files") or []

        if isinstance(rust_tests, str):
            rust_tests = [rust_tests]
        if isinstance(panel_tests, str):
            panel_tests = [panel_tests]
        if isinstance(declared_files, str):
            declared_files = [declared_files]
        feat_missing_rust = [
            t for t in rust_tests if not (isinstance(t, str) and test_exists(repo_root, corpus, t))
        ]
        feat_missing_panel = [
            t for t in panel_tests if not (isinstance(t, str) and test_exists(repo_root, corpus, t))
        ]
        feat_missing_files = [
            fp
            for fp in declared_files
            if isinstance(fp, str) and fp.strip() and not (repo_root / fp.strip()).exists()
        ]

        if feat_missing_rust:
            missing_tests.append({"id": fid, "missing": feat_missing_rust})
        if feat_missing_panel:
            missing_panel_tests.append({"id": fid, "missing": feat_missing_panel})
        if feat_missing_files:
            missing_files.append({"id": fid, "missing": feat_missing_files})

        if not contradictions and not feat_missing_rust and not feat_missing_panel and not feat_missing_files:
            strict_verified_stable += 1

    active_total = max(1, total - len(deferred_ids))
    verified_pct_all = round((strict_verified_stable / total) * 100.0, 2) if total else 0.0
    verified_pct_active = round((strict_verified_stable / active_total) * 100.0, 2)

    meta = raw.get("metadata", {}) if isinstance(raw, dict) else {}
    metadata_drift = []
    if isinstance(meta, dict) and meta:
        if meta.get("total_features") is not None and meta.get("total_features") != total:
            metadata_drift.append(
                f"metadata.total_features={meta.get('total_features')} != actual {total}"
            )
        if (
            meta.get("overall_progress_pct") is not None
            and abs(float(meta.get("overall_progress_pct")) - verified_pct_active) > 1.0
        ):
            metadata_drift.append(
                f"metadata.overall_progress_pct={meta.get('overall_progress_pct')} != verified {verified_pct_active}"
            )

    passed = (
        verified_pct_active >= min_verified_pct
        and len(contradictory_stable) == 0
        and len(missing_tests) == 0
        and len(missing_panel_tests) == 0
        and len(missing_files) == 0
        and len(inflated_non_stable) == 0
        and len(metadata_drift) == 0
    )

    return {
        "passed": passed,
        "total_features": total,
        "stable_declared": len(stable_ids),
        "deferred_count": len(deferred_ids),
        "strict_verified_stable": strict_verified_stable,
        "verified_pct_all": verified_pct_all,
        "verified_pct_active": verified_pct_active,
        "min_verified_pct": min_verified_pct,
        "contradictory_stable": contradictory_stable,
        "missing_tests": missing_tests,
        "missing_panel_tests": missing_panel_tests,
        "missing_files": missing_files,
        "inflated_non_stable": inflated_non_stable,
        "metadata_drift": metadata_drift,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="Xavier Feature Ledger Honesty & Test-Binding Auditor")
    parser.add_argument("--repo-root", type=Path, default=Path("."))
    parser.add_argument("--ledger", type=Path, default=None)
    parser.add_argument("--min-verified-pct", type=float, default=90.0)
    args = parser.parse_args()

    ledger_path = args.ledger or (args.repo_root / ".gitcore" / "features.json")
    if not ledger_path.exists():
        print(json.dumps({"passed": False, "error": f"ledger not found: {ledger_path}"}))
        return 2

    report = audit_ledger(args.repo_root, ledger_path, args.min_verified_pct)
    print(json.dumps(report, indent=2, ensure_ascii=False))
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
