#!/usr/bin/env python3
"""
verify_fase4_contracts.py — Offline Contract & SQL/Schema Verifier for Fase 4 (stdlib-only).
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path


def verify_repo(repo_root: Path) -> dict[str, object]:
    checks: dict[str, bool] = {}

    # 1. FSL-1.1 anti-resale license present
    lic = repo_root / "cores/xavier-cloud/LICENSE-FSL-1.1-ALv2.md"
    lic_txt = lic.read_text(encoding="utf-8") if lic.exists() else ""
    checks["fsl_license_present"] = "FSL-1.1-ALv2" in lic_txt and "competing hosted SaaS" in lic_txt

    # 2. Cloudflare CORS fix handles OPTIONS and forbids wildcard
    cors = repo_root / "cores/xavier-cloud/src/cors.ts"
    cors_txt = cors.read_text(encoding="utf-8") if cors.exists() else ""
    checks["cf_cors_preflight_fixed"] = (
        "maybeHandlePreflight" in cors_txt
        and "Access-Control-Allow-Origin" in cors_txt
        and 's !== "*"' in cors_txt
    )

    # 3. Neon pgvector SQL blocks sync_scope='secret' at DB constraint level
    sql = repo_root / "cores/xavier-byo-neon/migrations/001_xavier_byo_pgvector.sql"
    sql_txt = sql.read_text(encoding="utf-8") if sql.exists() else ""
    checks["neon_sql_blocks_secret"] = (
        "CREATE EXTENSION IF NOT EXISTS vector" in sql_txt
        and "CHECK (sync_scope IN ('public', 'project', 'private'))" in sql_txt
        and "USING hnsw" in sql_txt
    )

    # 4. cPanel dead-drop Node & PHP both enforce constant-time SHA-256 auth
    cpanel_js = (repo_root / "cores/xavier-byo-cpanel/server.mjs").read_text(encoding="utf-8")
    cpanel_php = (repo_root / "cores/xavier-byo-cpanel/index.php").read_text(encoding="utf-8")
    checks["cpanel_node_constant_time_auth"] = "timingSafeEqual" in cpanel_js and "SAFE_HASH_RE" in cpanel_js
    checks["cpanel_php_constant_time_auth"] = "hash_equals" in cpanel_php and "LOCK_EX" in cpanel_php

    # 5. Chain adapter enforces Ed25519AccountId (P0 fix) & FailClosedNoDowngrade
    rpc_rs = (repo_root / "apps/xavier/crates/xavier-adapter-chain/src/rpc_adapter.rs").read_text(encoding="utf-8")
    gate_rs = (repo_root / "apps/xavier/crates/xavier-adapter-chain/src/market_gate.rs").read_text(encoding="utf-8")
    checks["chain_p0_ed25519_enforced"] = (
        "buyer: &Ed25519AccountId" in rpc_rs
        and "buyer_x25519" not in rpc_rs
        and "FailClosedNoDowngrade" in gate_rs
    )

    # 6. Zero unsafe code across both new Rust crates
    rem_lib = (repo_root / "apps/xavier/crates/xavier-adapter-remote/src/lib.rs").read_text(encoding="utf-8")
    ch_lib = (repo_root / "apps/xavier/crates/xavier-adapter-chain/src/lib.rs").read_text(encoding="utf-8")
    checks["rust_forbid_unsafe"] = "#![forbid(unsafe_code)]" in rem_lib and "#![forbid(unsafe_code)]" in ch_lib

    return {"passed": all(checks.values()), "checks": checks}


def main() -> int:
    root = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(".")
    res = verify_repo(root)
    print(json.dumps(res, indent=2))
    return 0 if res["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
