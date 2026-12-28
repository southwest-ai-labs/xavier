#!/usr/bin/env bash
# ci-fast.sh - checks that must pass before a push spends cloud minutes.
#
#   scripts/ci-fast.sh --static       repository checks, no compilation (~15 s)
#   scripts/ci-fast.sh --push [BASE]  static checks, then clippy and the affected
#                                     tests (Rust) and build and tests (panel-ui)
#                                     for what changed against BASE (origin/main)
#
# Same commands as .github/workflows/ci.yml. A missing tool is a failure, never
# a skip. CI stays authoritative: hooks can be bypassed.
set -uo pipefail
# Git exports these to hooks; harnesses that create their own repos must not inherit them.
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_PREFIX

RUST_TOOLCHAIN="1.101.0" # keep in sync with ci.yml
ROOT="$(git -C "$(dirname -- "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)" || exit 1
cd "$ROOT" || exit 1

MODE="${1:---static}"
BASE="${2:-origin/main}"
case "$MODE" in --static|--push) ;; *) echo "usage: $0 --static | --push [BASE]" >&2; exit 2 ;; esac

LOGS="$(mktemp -d)"
trap 'rm -rf "$LOGS"' EXIT
FAILED=0

need() {
    command -v "$1" >/dev/null 2>&1 && return 0
    printf '❌ ci-fast: missing tool: %s\n' "$1" >&2
    return 1
}

run() { # run <name> <command...>: prints the log tail only on failure
    local name="$1" start=$SECONDS
    shift
    if "$@" >"$LOGS/$name" 2>&1; then
        printf '✅ %s (%ss)\n' "$name" "$((SECONDS - start))"
    else
        printf '❌ %s (%ss): %s\n%s\n' "$name" "$((SECONDS - start))" "$*" "$(tail -n 40 "$LOGS/$name")"
        return 1
    fi
}

sandbox_audit() {
    local missing
    missing="$(grep -L 'isolate_test_process!' tests/*.rs benches/*.rs || true)"
    [ -z "$missing" ] || { printf 'missing xavier::isolate_test_process!():\n%s\n' "$missing"; return 1; }
}

for tool in git python3 jq; do need "$tool" || FAILED=1; done
if [ "$MODE" = --push ]; then need cargo || FAILED=1; fi
[ "$FAILED" -eq 0 ] || exit 1

PIDS=()
run env-vars python3 scripts/check-env-vars.py & PIDS+=($!)
run version-sync bash scripts/check-version-sync.sh & PIDS+=($!)
run suite-grouping bash scripts/check-test-suites.sh & PIDS+=($!)
run module-reachability python3 scripts/check-module-reachability.py & PIDS+=($!)
run sandbox-audit sandbox_audit & PIDS+=($!)
run strategy-leak bash scripts/check-strategy-leak.sh & PIDS+=($!)
run strategy-leak-test bash scripts/tests/check-strategy-leak-test.sh & PIDS+=($!)
run affected-harness bash scripts/tests/affected-tests-batch-test.sh & PIDS+=($!)
run ledger-tests python3 -m unittest discover -s scripts/tests -p 'test_ledger_*.py' & PIDS+=($!)
run ledger-honesty python3 scripts/audit/ledger_honesty_audit.py --repo-root . --min-verified-pct 90.0 & PIDS+=($!)
# CI formats in its own job.
if [ "$MODE" = --push ]; then
    run fmt cargo "+$RUST_TOOLCHAIN" fmt --all -- --check & PIDS+=($!)
fi
for pid in "${PIDS[@]}"; do wait "$pid" || FAILED=1; done
[ "$FAILED" -eq 0 ] || exit 1
[ "$MODE" = --push ] || exit 0

MERGE_BASE="$(git merge-base "$BASE" HEAD)" || {
    echo "❌ ci-fast: no merge base with $BASE; run: git fetch origin main" >&2
    exit 1
}
CHANGED="$(git diff --name-only "$MERGE_BASE" HEAD)"
changed() { grep -qE "$1" <<<"$CHANGED"; }

# Compilation is sequential: both steps share the target dir lock.
if changed '\.rs$|(^|/)Cargo\.(toml|lock)$|^\.cargo/|^\.config/nextest\.toml$'; then
    export CARGO_INCREMENTAL=0
    run clippy cargo "+$RUST_TOOLCHAIN" clippy --package xavier --all-targets --features ci-safe -- -D warnings || exit 1
    run parsers cargo "+$RUST_TOOLCHAIN" check -p codegraph-parser-common -p parser-rust -p parser-ts -p parser-python \
        -p parser-go -p parser-java -p parser-c -p parser-cpp --all-targets || exit 1
    run affected-tests env RUSTUP_TOOLCHAIN="$RUST_TOOLCHAIN" \
        bash scripts/affected-tests.sh --base "$BASE" --no-clippy || exit 1
fi

# suite_01::ci_version_gate reads these files, so a change without Rust can break it.
if changed '^(CHANGELOG\.md|README\.md|package\.json|Cargo\.toml)$|^\.github/workflows/'; then
    run ci-version-gate cargo "+$RUST_TOOLCHAIN" test -p xavier --features ci-safe \
        --test suite_01 ci_version_gate || exit 1
fi

if changed '^panel-ui/|^pnpm-(lock|workspace)\.yaml$|^package\.json$'; then
    need node && need pnpm || exit 1
    run panel-install pnpm install --frozen-lockfile || exit 1
    PANEL_BIOME_FILES=()
    while IFS= read -r f; do
        [ -z "$f" ] && continue
        PANEL_BIOME_FILES+=("${f#panel-ui/}")
    done < <(git diff --name-only --diff-filter=ACMR "$MERGE_BASE" HEAD -- 'panel-ui/src/' | grep -E '^panel-ui/src/.*\.(tsx?|css)$' || true)
    L=""
    if [ "${#PANEL_BIOME_FILES[@]}" -gt 0 ]; then
        run panel-biome pnpm --filter xavier-panel-ui exec biome lint "${PANEL_BIOME_FILES[@]}" & L=$!
    fi
    run panel-build pnpm --filter xavier-panel-ui run build & B=$!
    run panel-types pnpm --filter xavier-panel-ui run typecheck & T=$!
    if [ -n "$L" ]; then wait "$L" || FAILED=1; fi
    wait "$B" || FAILED=1
    wait "$T" || FAILED=1
    run panel-tests pnpm --filter xavier-panel-ui run test || FAILED=1
fi
exit "$FAILED"
