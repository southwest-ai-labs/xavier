#!/usr/bin/env bash
# affected-tests-batch-test.sh — verify batching of affected lib and integration tests,
# the workspace-member mapping (cargo metadata, not a Cargo.toml member list) and the
# fail-closed paths. Every check asserts the exact command line, so the banner alone
# cannot satisfy it.
#
# NOTE: not wired into .github/workflows/ci.yml yet on purpose. That file is being
# changed by another PR; the CI step lands after it merges. Run it by hand:
#   bash scripts/tests/affected-tests-batch-test.sh
# Mutation check (must fail on the previous gate):
#   AFFECTED_TESTS_SCRIPT=/tmp/old/affected-tests.sh bash scripts/tests/affected-tests-batch-test.sh
set -euo pipefail

ROOT="$(git rev-parse --show-toplevel 2>/dev/null || pwd)"
cd "$ROOT"

SCRIPT="${AFFECTED_TESTS_SCRIPT:-scripts/affected-tests.sh}"
CHECKS=0
ok() { CHECKS=$((CHECKS + 1)); }
fail() {
    echo "FAILED: $1"
    shift
    [ $# -eq 0 ] || printf '%s\n' "$@"
    exit 1
}
dry() { bash "$SCRIPT" --dry-run "$@"; }

STUB="$(mktemp -d)"
trap 'rm -rf "$STUB"' EXIT

OUT1="$(dry --files src/memory/access.rs src/memory/repo_store.rs tests/access_flush_drain.rs)"

# Check batched test commands
# Under nextest or fallback cargo test:
# 1) Build step or test invocation includes --lib and multiple targets
# 2) Both memory::access and memory::repo_store are passed (either in filter or -E expr)
# 3) Both integration targets access_flush_drain and tgd_prune_gate_test are passed

echo "$OUT1" | grep -q "memory::access.*memory::repo_store" \
    || fail "lib filters not batched together in command" "$OUT1"
ok

# Integration targets are grouped into tests/suite_NN.rs: both suite binaries must be
# built by one cargo invocation, and both module filters must appear in the run stage.
S1="$(source scripts/xavier-test-target.sh && xavier_test_suite access_flush_drain)"
S2="$(source scripts/xavier-test-target.sh && xavier_test_suite tgd_prune_gate_test)"
BUILD_LINE="$(echo "$OUT1" | grep -- '--no-run' | head -1)"
if ! echo "$BUILD_LINE" | grep -q -- "--test ${S1}" || ! echo "$BUILD_LINE" | grep -q -- "--test ${S2}"; then
    fail "integration suites not batched in single build invocation" "$OUT1"
fi
ok

if ! echo "$OUT1" | grep -q "access_flush_drain::" || ! echo "$OUT1" | grep -q "tgd_prune_gate_test::"; then
    fail "integration module filters missing from run stage" "$OUT1"
fi
ok

# Check --no-integration flag
OUT2="$(dry --no-integration --files src/memory/access.rs src/memory/repo_store.rs tests/access_flush_drain.rs)"
if echo "$OUT2" | grep -F " --test " | grep -q "cargo test"; then
    fail "--no-integration should not produce integration test commands" "$OUT2"
fi
ok
echo "$OUT2" | grep -q "deferred to pre-push/CI: access_flush_drain tgd_prune_gate_test" \
    || fail "--no-integration should report deferred targets" "$OUT2"
ok

# Check WI_BATCH_VALIDATE=1 env var (implies --quick equivalent behavior)
OUT3="$(WI_BATCH_VALIDATE=1 dry --files src/memory/access.rs src/memory/repo_store.rs tests/access_flush_drain.rs)"
echo "$OUT3" | grep -q "cargo test" \
    && fail "WI_BATCH_VALIDATE=1 should not produce test commands" "$OUT3"
ok

# --- Workspace members: the gate must run the member's tests, exactly once, with the
# --- same package set it built, and must also compile the root package.
OUT4="$(dry --files code-graph/src/indexer/mod.rs)"

# Exact run line: one cargo test for the whole package set, not one per package.
echo "$OUT4" | grep -qxF 'DRY: env TMPDIR=/tmp cargo test --no-fail-fast -p code-graph -- --test-threads=1' \
    || fail "code-graph did not produce the exact single cargo test line" "$OUT4"
ok

# The build and the run must select the same package set.
echo "$OUT4" | grep -qE '^DRY: .*cargo test --no-run -p code-graph$' \
    || fail "code-graph did not produce the exact cargo test --no-run line" "$OUT4"
ok

# A member bump can break the root package (a type change in crates/xavier-crypto is
# only caught by compiling xavier), so a member hit also checks the root crate.
echo "$OUT4" | grep -qxF 'DRY: env -u GIT_DIR -u GIT_INDEX_FILE -u GIT_WORK_TREE -u GIT_COMMON_DIR -u GIT_OBJECT_DIRECTORY -u GIT_PREFIX TMPDIR=/tmp cargo check -p xavier --features ci-safe --all-targets' \
    || fail "member change did not also schedule cargo check -p xavier (dependency-bump blind spot)" "$OUT4"
ok

# Longest-prefix mapping: code-graph/parsers/parser-rust is parser-rust, not code-graph.
OUT5="$(dry --files code-graph/parsers/parser-rust/src/main.rs)"
echo "$OUT5" | grep -qxF 'DRY: env TMPDIR=/tmp cargo test --no-fail-fast -p parser-rust -- --test-threads=1' \
    || fail "parser-rust change did not map to cargo test -p parser-rust" "$OUT5"
ok
echo "$OUT5" | grep -q -- '-p code-graph' \
    && fail "parser-rust change leaked into code-graph" "$OUT5"
ok

# Two affected members: ONE build and ONE run over the union, never one run per package
# (a single-package run resolves different feature unification and recompiles unlocked).
OUT6="$(dry --files code-graph/src/indexer/mod.rs code-graph/parsers/parser-rust/src/main.rs)"
echo "$OUT6" | grep -qxF 'DRY: env TMPDIR=/tmp cargo test --no-fail-fast -p code-graph -p parser-rust -- --test-threads=1' \
    || fail "two members were not batched into one run invocation" "$OUT6"
ok
N_RUNS="$(echo "$OUT6" | grep -c '^DRY: env TMPDIR=/tmp cargo test ' || true)"
[ "$N_RUNS" -eq 1 ] || fail "expected exactly 1 test-run invocation for 2 members, got $N_RUNS" "$OUT6"
ok
echo "$OUT6" | grep -qE '^DRY: .*cargo test --no-run -p code-graph -p parser-rust$' \
    || fail "run package set differs from the built package set" "$OUT6"
ok

# Implicit members: codegraph-types is a path dependency of code-graph and
# vendor/maloca-core a path dependency of xavier, so neither appears in
# [workspace] members. Both must map, and an empty mapping is the bug this guards.
OUT7="$(dry --files codegraph-types/src/lib.rs)"
echo "$OUT7" | grep -qxF 'DRY: env TMPDIR=/tmp cargo test --no-fail-fast -p codegraph-types -- --test-threads=1' \
    || fail "codegraph-types (implicit member) did not map to a cargo command" "$OUT7"
ok

OUT8="$(dry --files vendor/maloca-core/src/lib.rs)"
echo "$OUT8" | grep -qxF 'DRY: env TMPDIR=/tmp cargo test --no-fail-fast -p maloca-core -- --test-threads=1' \
    || fail "vendor/maloca-core (implicit member) did not map to a cargo command" "$OUT8"
ok

# A member's Cargo.toml (a dependency bump) runs the member's tests AND the root check.
OUT9="$(dry --files crates/xavier-crypto/Cargo.toml)"
echo "$OUT9" | grep -qE '^DRY: .*cargo test --no-run -p xavier-crypto$' \
    || fail "member Cargo.toml did not map to cargo test -p xavier-crypto" "$OUT9"
ok
echo "$OUT9" | grep -qxF 'DRY: env -u GIT_DIR -u GIT_INDEX_FILE -u GIT_WORK_TREE -u GIT_COMMON_DIR -u GIT_OBJECT_DIRECTORY -u GIT_PREFIX TMPDIR=/tmp cargo check -p xavier --features ci-safe --all-targets' \
    || fail "member Cargo.toml did not also schedule cargo check -p xavier" "$OUT9"
ok

# A docs-only change still prints nothing (no crate is silently guessed).
OUT10="$(dry --files docs/foo.md)"
[ -z "$OUT10" ] || fail "docs-only change should print nothing" "$OUT10"
ok

# --- Fail closed: no metadata, no parser, or a row without a package name is an exit 2,
# --- never a partial member list that silently skips a crate's tests.
rc=0; OUT11="$(AFFECTED_TESTS_CARGO=/bin/false bash "$SCRIPT" --dry-run --files vendor/maloca-core/src/lib.rs 2>&1)" || rc=$?
[ "$rc" -eq 2 ] || fail "a failing cargo metadata should exit 2, got $rc" "$OUT11"
ok
echo "$OUT11" | grep -q "cargo metadata --no-deps' failed" \
    || fail "a failing cargo metadata should say why it gave up" "$OUT11"
ok

rc=0; OUT12="$(AFFECTED_TESTS_JQ=jq-not-installed bash "$SCRIPT" --dry-run --files vendor/maloca-core/src/lib.rs 2>&1)" || rc=$?
[ "$rc" -eq 2 ] || fail "a missing jq should exit 2, got $rc" "$OUT12"
ok

# A member row whose name cannot be resolved must stop the gate, not drop the member.
printf '#!/usr/bin/env bash\nprintf "\\x1f%s/vendor/maloca-core/Cargo.toml\\n"\n' "$ROOT" > "$STUB/jq-nameless"
chmod +x "$STUB/jq-nameless"
rc=0; OUT13="$(AFFECTED_TESTS_JQ="$STUB/jq-nameless" bash "$SCRIPT" --dry-run --files vendor/maloca-core/src/lib.rs 2>&1)" || rc=$?
[ "$rc" -eq 2 ] || fail "a member without a resolvable package name should exit 2, got $rc" "$OUT13"
ok
echo "$OUT13" | grep -q "no resolvable package name" \
    || fail "a nameless member should be named in the error" "$OUT13"
ok

# Unparseable metadata output is also fatal.
printf '#!/usr/bin/env bash\nexit 5\n' > "$STUB/jq-broken"
chmod +x "$STUB/jq-broken"
rc=0; OUT14="$(AFFECTED_TESTS_JQ="$STUB/jq-broken" bash "$SCRIPT" --dry-run --files vendor/maloca-core/src/lib.rs 2>&1)" || rc=$?
[ "$rc" -eq 2 ] || fail "unparseable metadata should exit 2, got $rc" "$OUT14"
ok

# --- Every member cargo metadata reports must map to its own package, with no member
# --- left out. This is the assertion the Cargo.toml member parser could not satisfy.
MEMBERS="$(cargo metadata --no-deps --format-version 1 --offline | jq -r '.packages[] | "\(.name)\u001f\(.manifest_path)"')"
N_MEMBERS=0
while IFS=$'\x1f' read -r name manifest; do
    [ -n "$name" ] || continue
    dir="${manifest%/*}"
    [ "$dir" = "$ROOT" ] && continue   # root package is not a member
    rel="${dir#"$ROOT"/}"
    probe="$rel/src/lib.rs"
    [ -f "$probe" ] || probe="$rel/Cargo.toml"
    OUTM="$(dry --files "$probe")"
    echo "$OUTM" | grep -qxF "DRY: env TMPDIR=/tmp cargo test --no-fail-fast -p $name -- --test-threads=1" \
        || fail "member '$name' ($rel) did not map to its own cargo test line" "$OUTM"
    N_MEMBERS=$((N_MEMBERS + 1))
done <<< "$MEMBERS"
[ "$N_MEMBERS" -ge 17 ] || fail "expected every workspace member (>= 17) to be probed, probed $N_MEMBERS"
ok

echo "affected-tests-batch-test: PASS ($CHECKS checks, $N_MEMBERS members mapped)"
