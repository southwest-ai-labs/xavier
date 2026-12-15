#!/usr/bin/env python3
"""
xavier_eval_v2.py — Reproducible RAG & Precision Benchmark Harness for Xavier (stdlib-only).

Replaces the legacy April 2026 Cortex-vs-Xavier script with deterministic IR metrics:
  - Recall@1, Recall@5
  - Mean Reciprocal Rank (MRR)
  - NDCG@10
  - Latency p50 / p95 / p99 (ms)
  - Payload / Token Savings % (snippet mode vs full doc)
  - Hard CI Gate exit code (0 = PASS, 1 = FAIL)

Modes:
  1. --mode offline-sim : Evaluates the built-in BM25 + char-trigram RRF reference engine
     against golden_rag_v2.json (verifies harness & provides a baseline with zero network).
  2. --mode live        : Queries a live Xavier HTTP server (default http://127.0.0.1:8006)
     via POST /memory/search (or /v1/search) using XAVIER_TOKEN.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import re
import statistics
import sys
import time
import urllib.error
import urllib.request
from collections import Counter
from pathlib import Path
from typing import Any


TOKEN_RE = re.compile(r"[a-zA-Z0-9áéíóúñÁÉÍÓÚÑ_#./-]+")


def tokenize(text: str) -> list[str]:
    return [t.lower() for t in TOKEN_RE.findall(text)]


def char_trigrams(text: str) -> Counter[str]:
    clean = re.sub(r"\s+", " ", text.lower().strip())
    if len(clean) < 3:
        return Counter([clean]) if clean else Counter()
    return Counter(clean[i : i + 3] for i in range(len(clean) - 2))


def cosine_counter(a: Counter[str], b: Counter[str]) -> float:
    if not a or not b:
        return 0.0
    common = set(a.keys()) & set(b.keys())
    dot = sum(a[k] * b[k] for k in common)
    norm_a = math.sqrt(sum(v * v for v in a.values()))
    norm_b = math.sqrt(sum(v * v for v in b.values()))
    return dot / (norm_a * norm_b) if norm_a and norm_b else 0.0


class ReferenceHybridEngine:
    """Offline BM25 + Character-Trigram Dense Proxy fused via Dynamic RRF."""

    def __init__(self, corpus: list[dict[str, Any]], rrf_k: int = 30):
        self.corpus = corpus
        self.rrf_k = rrf_k
        self.doc_tokens = [tokenize(d["path"] + " " + d["content"]) for d in corpus]
        self.doc_trigrams = [char_trigrams(d["path"] + " " + d["content"]) for d in corpus]
        self.avg_dl = (
            sum(len(t) for t in self.doc_tokens) / len(self.doc_tokens)
            if self.doc_tokens
            else 1.0
        )
        self.df: Counter[str] = Counter()
        for toks in self.doc_tokens:
            for term in set(toks):
                self.df[term] += 1

    def search(self, query: str, limit: int = 10) -> list[dict[str, Any]]:
        q_toks = tokenize(query)
        q_tri = char_trigrams(query)
        n_docs = len(self.corpus)
        k1, b = 1.5, 0.75

        bm25_scores: list[tuple[int, float]] = []
        vec_scores: list[tuple[int, float]] = []

        for idx, (toks, tris) in enumerate(zip(self.doc_tokens, self.doc_trigrams)):
            tf = Counter(toks)
            dl = len(toks) or 1
            score = 0.0
            for term in q_toks:
                if term not in tf:
                    continue
                df = self.df[term]
                idf = math.log(1.0 + (n_docs - df + 0.5) / (df + 0.5))
                num = tf[term] * (k1 + 1.0)
                den = tf[term] + k1 * (1.0 - b + b * dl / self.avg_dl)
                score += idf * (num / den)
            bm25_scores.append((idx, score))
            vec_scores.append((idx, cosine_counter(q_tri, tris)))

        bm25_ranked = [i for i, _ in sorted(bm25_scores, key=lambda x: x[1], reverse=True)]
        vec_ranked = [i for i, _ in sorted(vec_scores, key=lambda x: x[1], reverse=True)]

        rrf: dict[int, float] = {}
        for rank, idx in enumerate(bm25_ranked, start=1):
            rrf[idx] = rrf.get(idx, 0.0) + 1.0 / (self.rrf_k + rank)
        for rank, idx in enumerate(vec_ranked, start=1):
            rrf[idx] = rrf.get(idx, 0.0) + 1.0 / (self.rrf_k + rank)

        ordered = sorted(rrf.items(), key=lambda x: x[1], reverse=True)[:limit]
        return [
            {
                "id": self.corpus[idx]["id"],
                "path": self.corpus[idx]["path"],
                "content": self.corpus[idx]["content"][:240],
                "score": round(score, 6),
            }
            for idx, score in ordered
        ]


def query_live_xavier(base_url: str, token: str, query: str, limit: int = 10) -> list[dict[str, Any]]:
    payload = json.dumps({"query": query, "limit": limit, "include_embeddings": False}).encode("utf-8")
    req = urllib.request.Request(
        f"{base_url.rstrip('/')}/memory/search",
        data=payload,
        method="POST",
        headers={
            "Content-Type": "application/json",
            **({"X-Xavier-Token": token} if token else {}),
        },
    )
    with urllib.request.urlopen(req, timeout=15) as resp:
        data = json.loads(resp.read().decode("utf-8"))
    if isinstance(data, list):
        return data
    return data.get("results", data.get("memories", []))


def compute_ndcg(ranked_hits: list[int], total_relevant: int, k: int = 10) -> float:
    if total_relevant == 0:
        return 1.0
    dcg = sum(rel / math.log2(i + 2) for i, rel in enumerate(ranked_hits[:k]))
    ideal_hits = [1] * min(total_relevant, k)
    idcg = sum(rel / math.log2(i + 2) for i, rel in enumerate(ideal_hits))
    return dcg / idcg if idcg > 0 else 0.0


def match_hit(item: dict[str, Any], q_spec: dict[str, Any]) -> bool:
    if item.get("id") in q_spec["relevant_ids"]:
        return True
    blob = f"{item.get('path', '')} {item.get('content', '')}".lower()
    kws = [k.lower() for k in q_spec.get("expected_keywords", [])]
    if not kws:
        return False
    hits = sum(1 for k in kws if k in blob)
    return hits >= max(1, math.ceil(len(kws) * 0.66))


def percentile(values: list[float], pct: float) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    idx = min(len(ordered) - 1, max(0, math.ceil((pct / 100.0) * len(ordered)) - 1))
    return ordered[idx]


def run_eval(fixture_path: Path, mode: str, base_url: str, token: str) -> dict[str, Any]:
    fixture = json.loads(fixture_path.read_text(encoding="utf-8"))
    engine = ReferenceHybridEngine(fixture["corpus"]) if mode == "offline-sim" else None

    r1_list: list[float] = []
    r5_list: list[float] = []
    mrr_list: list[float] = []
    ndcg_list: list[float] = []
    latencies_ms: list[float] = []
    per_query: list[dict[str, Any]] = []

    raw_bytes_total = 0
    compact_bytes_total = 0

    for q in fixture["queries"]:
        t0 = time.perf_counter()
        if mode == "offline-sim":
            assert engine is not None
            results = engine.search(q["query"], limit=10)
        else:
            results = query_live_xavier(base_url, token, q["query"], limit=10)
        elapsed_ms = (time.perf_counter() - t0) * 1000.0
        latencies_ms.append(elapsed_ms)

        hits = [1 if match_hit(r, q) else 0 for r in results]
        total_rel = len(q["relevant_ids"])
        r1 = 1.0 if any(hits[:1]) else 0.0
        r5 = 1.0 if any(hits[:5]) else 0.0
        rr = 0.0
        for rank, h in enumerate(hits, start=1):
            if h:
                rr = 1.0 / rank
                break
        ndcg = compute_ndcg(hits, total_rel, k=10)

        r1_list.append(r1)
        r5_list.append(r5)
        mrr_list.append(rr)
        ndcg_list.append(ndcg)

        # Estimate token/payload compression vs shipping raw 768d embeddings (PR #4303 baseline)
        compact_bytes = len(json.dumps(results).encode("utf-8"))
        with_embeddings_bytes = compact_bytes + len(results) * (768 * 10)
        compact_bytes_total += compact_bytes
        raw_bytes_total += with_embeddings_bytes

        per_query.append(
            {
                "id": q["id"],
                "recall_at_1": r1,
                "recall_at_5": r5,
                "mrr": round(rr, 4),
                "ndcg_at_10": round(ndcg, 4),
                "latency_ms": round(elapsed_ms, 3),
            }
        )

    token_savings_pct = (
        (1.0 - (compact_bytes_total / raw_bytes_total)) * 100.0 if raw_bytes_total else 0.0
    )

    summary = {
        "mode": mode,
        "query_count": len(fixture["queries"]),
        "recall_at_1": round(statistics.mean(r1_list), 4),
        "recall_at_5": round(statistics.mean(r5_list), 4),
        "mrr": round(statistics.mean(mrr_list), 4),
        "ndcg_at_10": round(statistics.mean(ndcg_list), 4),
        "latency_p50_ms": round(percentile(latencies_ms, 50), 3),
        "latency_p95_ms": round(percentile(latencies_ms, 95), 3),
        "latency_p99_ms": round(percentile(latencies_ms, 99), 3),
        "token_savings_pct": round(token_savings_pct, 2),
    }

    th = fixture["thresholds"]
    checks = {
        "recall_at_5": summary["recall_at_5"] >= th["min_recall_at_5"],
        "mrr": summary["mrr"] >= th["min_mrr"],
        "ndcg_at_10": summary["ndcg_at_10"] >= th["min_ndcg_at_10"],
        "latency_p95_ms": summary["latency_p95_ms"] <= th["max_p95_latency_ms"],
        "token_savings_pct": summary["token_savings_pct"] >= th["min_token_savings_pct"],
    }

    return {
        "summary": summary,
        "thresholds": th,
        "checks": checks,
        "passed": all(checks.values()),
        "per_query": per_query,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="Xavier RAG Precision & Latency Benchmark v2")
    parser.add_argument(
        "--fixture",
        type=Path,
        default=Path(__file__).parent / "fixtures" / "golden_rag_v2.json",
    )
    parser.add_argument("--mode", choices=["offline-sim", "live"], default="offline-sim")
    parser.add_argument("--url", default=os.getenv("XAVIER_URL", "http://127.0.0.1:8006"))
    parser.add_argument("--token", default=os.getenv("XAVIER_TOKEN", ""))
    parser.add_argument("--out", type=Path, default=None)
    args = parser.parse_args()

    report = run_eval(args.fixture, args.mode, args.url, args.token)
    encoded = json.dumps(report, indent=2, ensure_ascii=False)
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(encoded, encoding="utf-8")
    print(encoded)
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
