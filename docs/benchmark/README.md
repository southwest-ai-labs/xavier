# Benchmarks

Xavier does not currently publish retrieval-quality or latency scores. Earlier
reports were removed because they could not support the claims made from them:
the hybrid-search benchmark uses 3-dimensional vectors over a handful of
records, the "LoCoMo" reports used an in-house question set, and the comparison
with other systems listed estimated scores for Xavier.

## What exists today

| Tool | What it measures | What it does not show |
|---|---|---|
| `cargo bench` (`benches/`) | Regressions in individual code paths | Latency or recall on a realistic corpus |
| `scripts/benchmarks/run_locomo_benchmark.py` | Answers on the public [LoCoMo](https://github.com/snap-research/LoCoMo) dataset | Comparable scores, until a run is published with the details below |

## Before a number is published

A score in the README, the website or a release needs a report here with:

1. the public dataset and its commit;
2. the Xavier version and commit;
3. the embedding model, its dimensions, and any LLM used for answering or judging;
4. the hardware and operating system;
5. the exact command, and the raw output;
6. the full question count, including failures.

Datasets and results must not contain names, prices or conversations from real
people or customers. Local output belongs in `benches/results/`, which is ignored.
