#!/usr/bin/env bash
# cargo-agent.sh — low-noise Cargo wrapper for AI agents.
#
# Runs fmt, check, clippy, or test with full output saved to /tmp/cargo-agent-<cmd>.log,
# while printing only a 1-line OK or compact error/failure diagnostics to stdout.
#
# Usage:
#   scripts/cargo-agent.sh fmt
#   scripts/cargo-agent.sh check
#   scripts/cargo-agent.sh clippy
#   scripts/cargo-agent.sh test [filter] [-- extra_test_args...]
#   scripts/cargo-agent.sh all [test_filter]

set -uo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_DIR"

if [[ $# -lt 1 ]]; then
    sed -n '2,13p' "${BASH_SOURCE[0]}" >&2
    exit 2
fi

CMD="$1"
shift

FEATURES=(--features ci-safe)

extract_diagnostics() {
    local kind="$1"
    local log="$2"
    case "$kind" in
        fmt)
            grep -E '^Diff in ' "$log" | head -n 30 || true
            echo "  hint: run 'cargo fmt --all' to fix"
            ;;
        check|clippy)
            grep -E '(^error(\[|:)|: error(\[|:)|^warning:|\| )' "$log" | head -n 40 || tail -n 25 "$log"
            ;;
        test)
            if grep -qE '^error(\[|:)|: error(\[|:)' "$log"; then
                grep -E '(^error(\[|:)|: error(\[|:))' "$log" | head -n 40
            else
                awk '
                    /^failures:$/ { in_fail=1 }
                    /^---- .* stdout ----$/ { in_fail=1 }
                    in_fail { print }
                    /^test result: FAILED/ { exit }
                ' "$log" | head -n 60
            fi
            ;;
    esac
}

run_step() {
    local kind="$1"
    shift
    local log="/tmp/cargo-agent-${kind}.log"
    local start end rc dur
    start=$(date +%s)
    "$@" > "$log" 2>&1
    rc=$?
    end=$(date +%s)
    dur=$((end - start))

    if [[ $rc -eq 0 ]]; then
        if [[ "$kind" == "test" ]]; then
            local summary
            summary="$(grep -E '^test result:' "$log" | tail -n 1 || true)"
            if [[ -n "$summary" ]]; then
                echo "OK: ${kind} (${dur}s) — ${summary}"
            else
                echo "OK: ${kind} (${dur}s)"
            fi
        else
            echo "OK: ${kind} (${dur}s)"
        fi
        return 0
    fi

    echo "FAIL: ${kind} (exit ${rc}, ${dur}s) — full log: ${log}"
    extract_diagnostics "$kind" "$log" | sed 's/^/  /'
    return "$rc"
}

case "$CMD" in
    fmt)
        run_step fmt cargo fmt --all -- --check
        ;;
    check)
        run_step check cargo check --package xavier --all-targets "${FEATURES[@]}" --message-format=short
        ;;
    clippy)
        run_step clippy cargo clippy --package xavier --all-targets "${FEATURES[@]}" --message-format=short -- -D warnings
        ;;
    test)
        # Split optional filter args before '--' and extra libtest args after '--'
        pre_args=()
        post_args=(--test-threads=1)
        seen_sep=0
        for arg in "$@"; do
            if [[ "$arg" == "--" ]]; then
                seen_sep=1
                continue
            fi
            if [[ $seen_sep -eq 0 ]]; then
                pre_args+=("$arg")
            else
                post_args+=("$arg")
            fi
        done
        run_step test cargo test --package xavier --lib "${FEATURES[@]}" "${pre_args[@]}" -- "${post_args[@]}"
        ;;
    all)
        filter="${1:-}"
        run_step fmt cargo fmt --all -- --check || exit $?
        run_step check cargo check --package xavier --all-targets "${FEATURES[@]}" --message-format=short || exit $?
        run_step clippy cargo clippy --package xavier --all-targets "${FEATURES[@]}" --message-format=short -- -D warnings || exit $?
        if [[ -n "$filter" ]]; then
            run_step test cargo test --package xavier --lib "${FEATURES[@]}" "$filter" -- --test-threads=1 || exit $?
        else
            run_step test cargo test --package xavier --lib "${FEATURES[@]}" -- --test-threads=1 || exit $?
        fi
        ;;
    -h|--help|help)
        sed -n '2,13p' "${BASH_SOURCE[0]}"
        exit 0
        ;;
    *)
        echo "unknown subcommand: $CMD (expected: fmt, check, clippy, test, all)" >&2
        exit 2
        ;;
esac
