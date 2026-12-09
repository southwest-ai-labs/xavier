#!/usr/bin/env bash
# affected-tests-batch-test.sh — verify batching of affected lib and integration tests
set -euo pipefail

ROOT="$(git rev-parse --show-toplevel 2>/dev/null || pwd)"
cd "$ROOT"

CHECKS=0
ok() { CHECKS=$((CHECKS + 1)); }

OUT1="$(scripts/affected-tests.sh --dry-run --files src/memory/access.rs src/memory/repo_store.rs tests/access_flush_drain.rs)"

# Check batched test commands
# Under nextest or fallback cargo test:
# 1) Build step or test invocation includes --lib and multiple targets
# 2) Both memory::access and memory::repo_store are passed (either in filter or -E expr)
# 3) Both integration targets access_flush_drain and tgd_prune_gate_test are passed

if ! echo "$OUT1" | grep -q "memory::access.*memory::repo_store"; then
    echo "FAILED: lib filters not batched together in command"
    echo "$OUT1"
    exit 1
fi
ok

# Integration targets are grouped into tests/suite_NN.rs: both suite binaries must be
# built by one cargo invocation, and both module filters must appear in the run stage.
S1="$(source scripts/xavier-test-target.sh && xavier_test_suite access_flush_drain)"
S2="$(source scripts/xavier-test-target.sh && xavier_test_suite tgd_prune_gate_test)"
BUILD_LINE="$(echo "$OUT1" | grep -- '--no-run' | head -1)"
if ! echo "$BUILD_LINE" | grep -q -- "--test ${S1}" || ! echo "$BUILD_LINE" | grep -q -- "--test ${S2}"; then
    echo "FAILED: integration suites not batched in single build invocation"
    echo "$OUT1"
    exit 1
fi
ok

if ! echo "$OUT1" | grep -q "access_flush_drain::" || ! echo "$OUT1" | grep -q "tgd_prune_gate_test::"; then
    echo "FAILED: integration module filters missing from run stage"
    echo "$OUT1"
    exit 1
fi
ok

# Check --no-integration flag
OUT2="$(scripts/affected-tests.sh --dry-run --no-integration --files src/memory/access.rs src/memory/repo_store.rs tests/access_flush_drain.rs)"
if echo "$OUT2" | grep -F " --test " | grep -q "cargo test"; then
    echo "FAILED: --no-integration should not produce integration test commands"
    echo "$OUT2"
    exit 1
fi
ok
if ! echo "$OUT2" | grep -q "deferred to pre-push/CI: access_flush_drain tgd_prune_gate_test"; then
    echo "FAILED: --no-integration should report deferred targets"
    echo "$OUT2"
    exit 1
fi
ok

# Check WI_BATCH_VALIDATE=1 env var (implies --quick equivalent behavior)
OUT3="$(WI_BATCH_VALIDATE=1 scripts/affected-tests.sh --dry-run --files src/memory/access.rs src/memory/repo_store.rs tests/access_flush_drain.rs)"
if echo "$OUT3" | grep -q "cargo test"; then
    echo "FAILED: WI_BATCH_VALIDATE=1 should not produce test commands"
    echo "$OUT3"
    exit 1
fi
ok

# A change under a workspace member outside the root package runs that crate's tests.
OUT4="$(scripts/affected-tests.sh --dry-run --files code-graph/src/indexer/mod.rs)"
if ! echo "$OUT4" | grep -q "cargo test -p code-graph"; then
    echo "FAILED: code-graph change did not map to cargo test -p code-graph"
    echo "$OUT4"
    exit 1
fi
ok

# A docs-only change still prints nothing (no crate is silently guessed).
OUT5="$(scripts/affected-tests.sh --dry-run --files docs/foo.md)"
if [ -n "$OUT5" ]; then
    echo "FAILED: docs-only change should print nothing"
    echo "$OUT5"
    exit 1
fi
ok

# A member's Cargo.toml maps to that member, not to a root-package check.
OUT6="$(scripts/affected-tests.sh --dry-run --files crates/xavier-crypto/Cargo.toml)"
if ! echo "$OUT6" | grep -q "cargo test -p xavier-crypto"; then
    echo "FAILED: member Cargo.toml did not map to cargo test -p xavier-crypto"
    echo "$OUT6"
    exit 1
fi
ok

echo "affected-tests-batch-test: PASS ($CHECKS checks)"
