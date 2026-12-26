#!/usr/bin/env python3
"""
zero_drift_docs_audit.py — Automated Zero-Drift Canonical Documentation Auditor (stdlib-only).

Enforces the Zero-Drift rules from TOKENOMICS_V2_SOBERANA.md and ADR-012 across active
canonical SWAL docs (skipping files marked with a DEPRECATED / OBSOLETO banner):
  1. No legacy Polygon Amoy / 100B supply / D4 sin bloqueo claims in active docs.
  2. No regulatory security-risk phrasing linking SaaS commercial revenue to token buyback/burn.
  3. No mixed Karma 0-100 scale alongside canonical 0..=10_000 bps in active specs.
  4. No overclaiming ("ISO 27001 certified", "SOC2 certified", "BFT mainnet live").
  5. No generic "AI lab" / "AI systems" wording unless the same line anchors it to
     information systems or AI agents (see docs/SWAL/BRAND_VOICE.md).

Usage:
  python3 apps/xavier/scripts/audit/zero_drift_docs_audit.py --docs-dir docs/SWAL
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path
from typing import Any


DEPRECATED_MARKERS = (
    "DEPRECATED",
    "OBSOLETO",
    "ARCHIVADO",
    "SUPERSEDIDO",
    "Superseded by",
)

# Forbidden active claims (case-insensitive)
FORBIDDEN_RULES = [
    {
        "id": "ZD-01-LEGACY-POLYGON-CANONICAL",
        "pattern": re.compile(r"ledger\s*(can[oó]nico)?\s*=\s*polygon|polygon\s+amoy\s+testnet\s+stub", re.IGNORECASE),
        "message": "Legacy Polygon canonical ledger claim found in active doc",
    },
    {
        "id": "ZD-02-SAAS-BUYBACK-SECURITY-RISK",
        "pattern": re.compile(r"ingresos\s+comerciales.{0,60}(quema|buyback|recompra)|facturaci[oó]n.{0,50}alimentan\s+recompras", re.IGNORECASE),
        "message": "Security-risk phrasing linking commercial SaaS revenue directly to $SWAL buyback/burn",
    },
    {
        "id": "ZD-03-KARMA-SCALE-DRIFT",
        "pattern": re.compile(r"KarmaSystem\s+0\s*-\s*100", re.IGNORECASE),
        "message": "Outdated Karma 0-100 scale conflicts with canonical swal-chain 0..=10_000 bps",
    },
    {
        "id": "ZD-04-OVERCLAIMING",
        "pattern": re.compile(r"\b(iso\s*27001\s+certifi|soc\s*2\s+certifi|bft\s+mainnet\s+live)\b", re.IGNORECASE),
        "message": "Unverified certification or BFT mainnet overclaim detected",
    },
    {
        "id": "ZD-05-GENERIC-AI-LAB",
        "pattern": re.compile(r"\b(laboratorio|sistemas)\s+de\s+(ia|inteligencia\s+artificial)\b", re.IGNORECASE),
        "unless": re.compile(r"sistemas\s+de\s+informaci[oó]n|agentes\s+de\s+ia", re.IGNORECASE),
        "message": "Generic AI-lab wording; anchor it to information systems or AI agents",
    },
]


def is_deprecated_doc(text: str) -> bool:
    head = "\n".join(text.splitlines()[:12])
    return any(marker in head for marker in DEPRECATED_MARKERS)


def audit_docs_directory(docs_dir: Path, target_files: list[str] | None = None) -> dict[str, Any]:
    if not docs_dir.exists():
        return {"passed": False, "error": f"Directory not found: {docs_dir}"}

    if target_files:
        candidates = [docs_dir / name for name in target_files if (docs_dir / name).exists()]
    else:
        candidates = sorted(p for p in docs_dir.glob("*.md") if p.is_file())

    scanned = 0
    skipped_deprecated = 0
    violations: list[dict[str, Any]] = []

    for path in candidates:
        # Skip patch guides themselves since they intentionally quote old strings to replace
        if path.name.startswith("PATCH_"):
            continue
        text = path.read_text(encoding="utf-8", errors="ignore")
        if is_deprecated_doc(text):
            skipped_deprecated += 1
            continue

        scanned += 1
        for line_no, line in enumerate(text.splitlines(), start=1):
            for rule in FORBIDDEN_RULES:
                unless = rule.get("unless")
                if rule["pattern"].search(line) and not (unless and unless.search(line)):
                    violations.append(
                        {
                            "file": path.name,
                            "line": line_no,
                            "rule": rule["id"],
                            "message": rule["message"],
                            "excerpt": line.strip()[:140],
                        }
                    )

    return {
        "passed": len(violations) == 0,
        "docs_dir": str(docs_dir),
        "scanned_active_docs": scanned,
        "skipped_deprecated_docs": skipped_deprecated,
        "violation_count": len(violations),
        "violations": violations,
    }


def main() -> int:
    # Windows consoles default to cp1252; the report contains non-ASCII text.
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description="SWAL Zero-Drift Canonical Docs Auditor")
    parser.add_argument("--docs-dir", type=Path, default=Path("docs/SWAL"))
    parser.add_argument("--files", nargs="*", default=None)
    args = parser.parse_args()

    report = audit_docs_directory(args.docs_dir, args.files)
    print(json.dumps(report, indent=2, ensure_ascii=False))
    return 0 if report.get("passed") else 1


if __name__ == "__main__":
    sys.exit(main())
