#!/usr/bin/env bash
# affected-tests-batch-test.sh — verify batching of affected lib and integration tests,
# the workspace-member mapping (cargo metadata, not a Cargo.toml member list), the lazy
# metadata load (docs-only pushes need neither cargo metadata nor jq) and the fail-closed
# paths. Every check asserts the exact command line, so the banner alone cannot satisfy
# it. A host `build-run` wrapper prefixes the dry-run line (`DRY: build-run env ...`);
# both forms are accepted, so the check tests the gate and not the host PATH.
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

# Dry-run lines go through the host's `build-run` wrapper when one is on PATH
# (`DRY: build-run env ...`). Both forms are the same command, so compare with the
# optional wrapper stripped: the check must test the gate, not the host PATH. A case
# below runs the gate with a stub wrapper on PATH to prove the wrapped form is real.
norm() { sed 's/^DRY: build-run /DRY: /'; }
has_line() { printf '%s\n' "$1" | norm | grep -qxF "$2"; }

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
has_line "$OUT4" 'DRY: env TMPDIR=/tmp cargo test --no-fail-fast -p code-graph -- --test-threads=1' \
    || fail "code-graph did not produce the exact single cargo test line" "$OUT4"
ok

# The build and the run must select the same package set.
printf '%s\n' "$OUT4" | norm | grep -qE '^DRY: .*cargo test --no-run -p code-graph$' \
    || fail "code-graph did not produce the exact cargo test --no-run line" "$OUT4"
ok

# A member bump can break the root package (a type change in crates/xavier-crypto is
# only caught by compiling xavier), so a member hit also checks the root crate.
has_line "$OUT4" 'DRY: env -u GIT_DIR -u GIT_INDEX_FILE -u GIT_WORK_TREE -u GIT_COMMON_DIR -u GIT_OBJECT_DIRECTORY -u GIT_PREFIX TMPDIR=/tmp cargo check -p xavier --features ci-safe --all-targets' \
    || fail "member change did not also schedule cargo check -p xavier (dependency-bump blind spot)" "$OUT4"
ok

# The banner for a member change must say what it is checking. A member .rs is not a
# manifest change; the old line claimed one and was false.
printf '%s\n' "$OUT4" | grep -qF 'member changed → also checking the root package' \
    || fail "member change should say it is also checking the root package" "$OUT4"
ok
printf '%s\n' "$OUT4" | grep -qF 'manifest changed' \
    && fail "member change must not claim a manifest change" "$OUT4"
ok

# The host's build-run wrapper prefixes every dry-run line; assert both forms are
# accepted, with a stub wrapper on PATH (dry-run never executes it).
mkdir -p "$STUB/bin"
printf '#!/usr/bin/env bash\nexec "$@"\n' > "$STUB/bin/build-run"
chmod +x "$STUB/bin/build-run"
OUTW="$(PATH="$STUB/bin:$PATH" dry --files code-graph/src/indexer/mod.rs)"
printf '%s\n' "$OUTW" | grep -qF 'DRY: build-run env ' \
    || fail "a build-run wrapper on PATH should prefix the dry-run command" "$OUTW"
ok
has_line "$OUTW" 'DRY: env TMPDIR=/tmp cargo test --no-fail-fast -p code-graph -- --test-threads=1' \
    || fail "the wrapped dry-run line must normalise to the same command" "$OUTW"
ok
has_line "$OUTW" 'DRY: env -u GIT_DIR -u GIT_INDEX_FILE -u GIT_WORK_TREE -u GIT_COMMON_DIR -u GIT_OBJECT_DIRECTORY -u GIT_PREFIX TMPDIR=/tmp cargo check -p xavier --features ci-safe --all-targets' \
    || fail "the wrapped root-check line must normalise to the same command" "$OUTW"
ok

# Longest-prefix mapping: code-graph/parsers/parser-rust is parser-rust, not code-graph.
OUT5="$(dry --files code-graph/parsers/parser-rust/src/main.rs)"
has_line "$OUT5" 'DRY: env TMPDIR=/tmp cargo test --no-fail-fast -p parser-rust -- --test-threads=1' \
    || fail "parser-rust change did not map to cargo test -p parser-rust" "$OUT5"
ok
echo "$OUT5" | grep -q -- '-p code-graph' \
    && fail "parser-rust change leaked into code-graph" "$OUT5"
ok

# Two affected members: ONE build and ONE run over the union, never one run per package
# (a single-package run resolves different feature unification and recompiles unlocked).
OUT6="$(dry --files code-graph/src/indexer/mod.rs code-graph/parsers/parser-rust/src/main.rs)"
has_line "$OUT6" 'DRY: env TMPDIR=/tmp cargo test --no-fail-fast -p code-graph -p parser-rust -- --test-threads=1' \
    || fail "two members were not batched into one run invocation" "$OUT6"
ok
N_RUNS="$(printf '%s\n' "$OUT6" | norm | grep -c '^DRY: env TMPDIR=/tmp cargo test ' || true)"
[ "$N_RUNS" -eq 1 ] || fail "expected exactly 1 test-run invocation for 2 members, got $N_RUNS" "$OUT6"
ok
printf '%s\n' "$OUT6" | norm | grep -qE '^DRY: .*cargo test --no-run -p code-graph -p parser-rust$' \
    || fail "run package set differs from the built package set" "$OUT6"
ok

# Implicit members: codegraph-types is a path dependency of code-graph and
# vendor/maloca-core a path dependency of xavier, so neither appears in
# [workspace] members. Both must map, and an empty mapping is the bug this guards.
OUT7="$(dry --files codegraph-types/src/lib.rs)"
has_line "$OUT7" 'DRY: env TMPDIR=/tmp cargo test --no-fail-fast -p codegraph-types -- --test-threads=1' \
    || fail "codegraph-types (implicit member) did not map to a cargo command" "$OUT7"
ok

OUT8="$(dry --files vendor/maloca-core/src/lib.rs)"
has_line "$OUT8" 'DRY: env TMPDIR=/tmp cargo test --no-fail-fast -p maloca-core -- --test-threads=1' \
    || fail "vendor/maloca-core (implicit member) did not map to a cargo command" "$OUT8"
ok

# A member's Cargo.toml (a dependency bump) runs the member's tests AND the root check.
OUT9="$(dry --files crates/xavier-crypto/Cargo.toml)"
printf '%s\n' "$OUT9" | norm | grep -qE '^DRY: .*cargo test --no-run -p xavier-crypto$' \
    || fail "member Cargo.toml did not map to cargo test -p xavier-crypto" "$OUT9"
ok
has_line "$OUT9" 'DRY: env -u GIT_DIR -u GIT_INDEX_FILE -u GIT_WORK_TREE -u GIT_COMMON_DIR -u GIT_OBJECT_DIRECTORY -u GIT_PREFIX TMPDIR=/tmp cargo check -p xavier --features ci-safe --all-targets' \
    || fail "member Cargo.toml did not also schedule cargo check -p xavier" "$OUT9"
ok

# A root Cargo.toml change is not a member change: check only, with its own accurate line.
OUTMAN="$(dry --files Cargo.toml)"
printf '%s\n' "$OUTMAN" | grep -qF 'root manifest changed → cargo check only' \
    || fail "root Cargo.toml should say the root manifest changed" "$OUTMAN"
ok
has_line "$OUTMAN" 'DRY: env -u GIT_DIR -u GIT_INDEX_FILE -u GIT_WORK_TREE -u GIT_COMMON_DIR -u GIT_OBJECT_DIRECTORY -u GIT_PREFIX TMPDIR=/tmp cargo check -p xavier --features ci-safe --all-targets' \
    || fail "root Cargo.toml should run cargo check -p xavier" "$OUTMAN"
ok
printf '%s\n' "$OUTMAN" | grep -qF 'member changed' \
    && fail "root Cargo.toml must not claim a member change" "$OUTMAN"
ok

# --quick is the pre-commit path: the member check must run AND the root package must
# still be compiled (a member bump breaks xavier's types, not its own).
OUTQ="$(dry --quick --files code-graph/src/lib.rs)"
has_line "$OUTQ" 'DRY: env -u GIT_DIR -u GIT_INDEX_FILE -u GIT_WORK_TREE -u GIT_COMMON_DIR -u GIT_OBJECT_DIRECTORY -u GIT_PREFIX TMPDIR=/tmp cargo check -p code-graph --all-targets' \
    || fail "--quick must compile the changed member" "$OUTQ"
ok
has_line "$OUTQ" 'DRY: env -u GIT_DIR -u GIT_INDEX_FILE -u GIT_WORK_TREE -u GIT_COMMON_DIR -u GIT_OBJECT_DIRECTORY -u GIT_PREFIX TMPDIR=/tmp cargo check -p xavier --features ci-safe --all-targets' \
    || fail "--quick member change must also compile the root package" "$OUTQ"
ok
printf '%s\n' "$OUTQ" | grep -qF 'cargo test' \
    && fail "--quick must not run tests" "$OUTQ"
ok

# Root .rs outside src/ and tests/ maps to no lib module: compile the root package
# instead of exiting green having run nothing.
OUTR="$(dry --files benches/api_v1.rs 2>"$STUB/bench.err")"
has_line "$OUTR" 'DRY: env -u GIT_DIR -u GIT_INDEX_FILE -u GIT_WORK_TREE -u GIT_COMMON_DIR -u GIT_OBJECT_DIRECTORY -u GIT_PREFIX TMPDIR=/tmp cargo check -p xavier --features ci-safe --all-targets' \
    || fail "benches/*.rs must run a root check instead of nothing" "$OUTR"
ok
grep -q "cannot map benches/api_v1.rs" "$STUB/bench.err" \
    && fail "benches/*.rs is a known cargo target and must not warn as unmapped" "$(cat "$STUB/bench.err")"
ok
OUTE="$(dry --files scripts/eval/legal_rag_readiness.rs 2>"$STUB/eval.err")"
has_line "$OUTE" 'DRY: env -u GIT_DIR -u GIT_INDEX_FILE -u GIT_WORK_TREE -u GIT_COMMON_DIR -u GIT_OBJECT_DIRECTORY -u GIT_PREFIX TMPDIR=/tmp cargo check -p xavier --features ci-safe --all-targets' \
    || fail "an unmapped root .rs must run a root check instead of nothing" "$OUTE"
ok
grep -q "cannot map scripts/eval/legal_rag_readiness.rs" "$STUB/eval.err" \
    || fail "an unmapped root .rs should warn on stderr" "$(cat "$STUB/eval.err")"
ok

# A docs-only change still prints nothing (no crate is silently guessed).
OUT10="$(dry --files docs/foo.md)"
[ -z "$OUT10" ] || fail "docs-only change should print nothing" "$OUT10"
ok

# The member list is lazy: a docs-only push must not run cargo metadata or need jq, so
# a half-edited manifest or a VM without jq cannot block (or exit 2) every push.
rc=0; OUTDOC="$(AFFECTED_TESTS_JQ=/nonexistent bash "$SCRIPT" --dry-run --files docs/foo.md 2>"$STUB/doc.err")" || rc=$?
[ "$rc" -eq 0 ] || fail "docs-only with a broken jq seam must exit 0, got $rc" "$OUTDOC"
ok
[ -z "$OUTDOC" ] || fail "docs-only change must print nothing on stdout" "$OUTDOC"
ok
grep -q "test seam active" "$STUB/doc.err" \
    || fail "a set test seam should warn on stderr" "$(cat "$STUB/doc.err")"
ok

# The lazy load covers src-only changes too: with both seams broken a src file must
# still map to its module instead of exiting 2 on metadata it never needed.
rc=0; OUTSRC="$(AFFECTED_TESTS_CARGO=/bin/false AFFECTED_TESTS_JQ=/nonexistent bash "$SCRIPT" --dry-run --files src/memory/access.rs 2>"$STUB/src.err")" || rc=$?
[ "$rc" -eq 0 ] || fail "src-only with broken seams must exit 0, got $rc" "$OUTSRC"
ok
printf '%s\n' "$OUTSRC" | grep -q "memory::access" \
    || fail "src-only with broken seams should still map the module" "$OUTSRC"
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
echo "$OUT12" | grep -q "'jq-not-installed' not found" \
    || fail "a missing jq should be named in the error" "$OUT12"
ok

# The same broken seam that docs-only ignores is fatal for a member path: the member
# list decides which crate's tests run, so a partial list must never pass.
rc=0; OUT12B="$(AFFECTED_TESTS_JQ=/nonexistent bash "$SCRIPT" --dry-run --files vendor/maloca-core/src/lib.rs 2>&1)" || rc=$?
[ "$rc" -eq 2 ] || fail "a member file with AFFECTED_TESTS_JQ=/nonexistent should exit 2, got $rc" "$OUT12B"
ok
echo "$OUT12B" | grep -q "'/nonexistent' not found" \
    || fail "the broken jq seam should be named in the error" "$OUT12B"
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

# --- Metadata gaps: no member outside the root package, a member outside ROOT, an empty
# --- manifest_path and an empty metadata output are all exit 2, never a silent partial
# --- gate that runs nothing for the crate the change touched.
cat > "$STUB/jq-root-only" <<EOF
#!/usr/bin/env bash
printf 'xavier\x1f$ROOT/Cargo.toml\n'
EOF
chmod +x "$STUB/jq-root-only"
rc=0; OUT15="$(AFFECTED_TESTS_JQ="$STUB/jq-root-only" bash "$SCRIPT" --dry-run --files vendor/maloca-core/src/lib.rs 2>&1)" || rc=$?
[ "$rc" -eq 2 ] || fail "metadata with zero non-root members should exit 2, got $rc" "$OUT15"
ok
echo "$OUT15" | grep -q "no workspace member outside the root package" \
    || fail "zero members should be named in the error" "$OUT15"
ok

cat > "$STUB/jq-outside" <<'EOF'
#!/usr/bin/env bash
printf 'elsewhere\x1f/elsewhere/Cargo.toml\n'
EOF
chmod +x "$STUB/jq-outside"
rc=0; OUT16="$(AFFECTED_TESTS_JQ="$STUB/jq-outside" bash "$SCRIPT" --dry-run --files vendor/maloca-core/src/lib.rs 2>&1)" || rc=$?
[ "$rc" -eq 2 ] || fail "a member outside ROOT should exit 2, got $rc" "$OUT16"
ok
echo "$OUT16" | grep -q "outside $ROOT" \
    || fail "a member outside ROOT should be named in the error" "$OUT16"
ok

cat > "$STUB/jq-empty-manifest" <<'EOF'
#!/usr/bin/env bash
printf 'maloca-core\x1f\n'
EOF
chmod +x "$STUB/jq-empty-manifest"
rc=0; OUT17="$(AFFECTED_TESTS_JQ="$STUB/jq-empty-manifest" bash "$SCRIPT" --dry-run --files vendor/maloca-core/src/lib.rs 2>&1)" || rc=$?
[ "$rc" -eq 2 ] || fail "an empty manifest_path should exit 2, got $rc" "$OUT17"
ok
echo "$OUT17" | grep -q "has no manifest_path" \
    || fail "an empty manifest_path should be named in the error" "$OUT17"
ok

cat > "$STUB/jq-empty" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
chmod +x "$STUB/jq-empty"
rc=0; OUT18="$(AFFECTED_TESTS_JQ="$STUB/jq-empty" bash "$SCRIPT" --dry-run --files vendor/maloca-core/src/lib.rs 2>&1)" || rc=$?
[ "$rc" -eq 2 ] || fail "empty metadata output should exit 2, got $rc" "$OUT18"
ok
echo "$OUT18" | grep -q "empty output" \
    || fail "empty metadata output should say the output was empty" "$OUT18"
ok

# --- Seams cannot weaken a real gate: outside --dry-run they are ignored. The defer mark
# --- keeps the case from compiling anything.
printf 'x' > "$STUB/defer"
rc=0; OUTSEAM="$(SWAL_FORCE_LOCAL=0 SWAL_DEFER_MARK="$STUB/defer" AFFECTED_TESTS_CARGO=/bin/false AFFECTED_TESTS_JQ=/bin/false bash "$SCRIPT" --files vendor/maloca-core/src/lib.rs 2>&1)" || rc=$?
[ "$rc" -eq 0 ] || fail "a real (non-dry-run) gate must ignore the seams, got exit $rc" "$OUTSEAM"
ok
echo "$OUTSEAM" | grep -q "ignoring AFFECTED_TESTS" \
    || fail "an ignored seam should say so on stderr" "$OUTSEAM"
ok

# --- Every member cargo metadata reports must map to its own package, with no member
# --- left out. This is the assertion the Cargo.toml member parser could not satisfy.
MEMBERS="$(cargo metadata --no-deps --format-version 1 --offline | jq -r '.packages[] | "\(.name)\u001f\(.manifest_path)"')"
[ -n "$MEMBERS" ] || fail "cargo metadata reported no packages; the mapping probe would prove nothing"
N_MEMBERS=0
while IFS=$'\x1f' read -r name manifest; do
    [ -n "$name" ] || fail "cargo metadata reported a package with no name; the probe would prove nothing"
    dir="${manifest%/*}"
    [ "$dir" = "$ROOT" ] && continue   # root package is not a member
    rel="${dir#"$ROOT"/}"
    probe="$rel/src/lib.rs"
    [ -f "$probe" ] || probe="$rel/Cargo.toml"
    OUTM="$(dry --files "$probe")"
    has_line "$OUTM" "DRY: env TMPDIR=/tmp cargo test --no-fail-fast -p $name -- --test-threads=1" \
        || fail "member '$name' ($rel) did not map to its own cargo test line" "$OUTM"
    N_MEMBERS=$((N_MEMBERS + 1))
done <<< "$MEMBERS"
# No fixed count: assert the mapping itself (every package above mapped), and only that
# the loop ran, so a workspace that grows or shrinks does not need this file edited.
[ "$N_MEMBERS" -gt 0 ] || fail "cargo metadata reported no non-root package; every package must map"
ok

echo "affected-tests-batch-test: PASS ($CHECKS checks, $N_MEMBERS members mapped)"
