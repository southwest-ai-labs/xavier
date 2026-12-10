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

# Paquete objetivo. El script nació atado a `xavier`, lo que impedía correr los
# tests de los otros crates del workspace; los agentes acababan llamando a
# `cargo` directo y saltándose el semáforo. Ahora:
#   SWAL_CARGO_PACKAGE=xavier-crypto scripts/cargo-agent.sh test
PKG="${SWAL_CARGO_PACKAGE:-xavier}"
# --features ci-safe is defined only by the `xavier` package; passing it to
# other packages makes cargo fail (exit 101) before running any test.
FEATURES=()
if [[ "$PKG" == "xavier" ]]; then
    FEATURES=(--features ci-safe)
fi

# ── Semáforo de build ────────────────────────────────────────────────────────
# Comparte el MISMO semáforo que scripts/affected-tests.sh: N slots con flock
# bajo $SWAL_BUILD_LOCK_DIR. Sin esto cada agente lanzaba su propio cargo y
# todos peleaban por el lock de target/, produciendo builds de 20+ minutos que
# parecían colgados. Con 1 slot por defecto: un build a la vez, con toda la
# máquina, y los demás en cola en vez de compitiendo.
BUILD_SLOTS="${SWAL_BUILD_SLOTS:-1}"
case "$BUILD_SLOTS" in ''|*[!0-9]*|0) BUILD_SLOTS=1 ;; esac
BUILD_LOCK_DIR="${SWAL_BUILD_LOCK_DIR:-/tmp/orch-1008}"

if [[ -z "${CARGO_BUILD_JOBS:-}" ]]; then
    _jobs=$(( $(nproc) / BUILD_SLOTS ))
    (( _jobs < 2 )) && _jobs=2
    export CARGO_BUILD_JOBS="$_jobs"
fi

# Corre "$@" dentro de un slot. El fd del flock queda abierto en ESTE proceso
# mientras el hijo corre, así que el slot se libera al terminar, no antes.
with_build_slot() {
    if ! command -v flock >/dev/null 2>&1; then
        "$@"
        return $?
    fi
    mkdir -p "$BUILD_LOCK_DIR" 2>/dev/null || true

    local slot_fd="" i
    for (( i=0; i<BUILD_SLOTS; i++ )); do
        local f="$BUILD_LOCK_DIR/cargo.lock"
        (( i > 0 )) && f="${f}.${i}"
        exec {slot_fd}>"$f" || { slot_fd=""; continue; }
        if flock -n "$slot_fd" 2>/dev/null; then
            break
        fi
        exec {slot_fd}>&-
        slot_fd=""
    done

    if [[ -z "$slot_fd" ]]; then
        { printf '… sin slot libre (%s en uso), esperando turno\n' "$BUILD_SLOTS" >&"${SWAL_SLOT_NOTIFY_FD:-2}"; } 2>/dev/null || true
        exec {slot_fd}>"$BUILD_LOCK_DIR/cargo.lock" || return 1
        flock "$slot_fd"
    fi

    local rc=0
    ( exec {slot_fd}>&-; exec "$@" ) || rc=$?
    exec {slot_fd}>&-
    return "$rc"
}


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
    # Ruta UNICA por invocacion. Antes era /tmp/cargo-agent-<kind>.log, asi que
    # dos sesiones que corrian el mismo subcomando se pisaban el log y una podia
    # leer los tests de la otra creyendo que eran los suyos (paso el 2026-12-08).
    local log
    log="$(mktemp -t "cargo-agent-${kind}.XXXXXX.log" 2>/dev/null)" || log="/tmp/cargo-agent-${kind}.$$.log"
    local start end rc dur
    start=$(date +%s)
    # fd 3 conserva la terminal: el aviso de "esperando slot" no debe acabar en
    # el log, o el agente vuelve a ver el comando como si estuviera colgado.
    SWAL_SLOT_NOTIFY_FD=3
    { with_build_slot "$@" > "$log" 2>&1; } 3>&2
    rc=$?
    unset SWAL_SLOT_NOTIFY_FD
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
        rm -f "$log" 2>/dev/null || true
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
        run_step check cargo check --package "$PKG" --all-targets "${FEATURES[@]}" --message-format=short
        ;;
    clippy)
        run_step clippy cargo clippy --package "$PKG" --all-targets "${FEATURES[@]}" --message-format=short -- -D warnings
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
        run_step test cargo test --package "$PKG" --lib "${FEATURES[@]}" "${pre_args[@]}" -- "${post_args[@]}"
        ;;
    all)
        filter="${1:-}"
        run_step fmt cargo fmt --all -- --check || exit $?
        run_step check cargo check --package "$PKG" --all-targets "${FEATURES[@]}" --message-format=short || exit $?
        run_step clippy cargo clippy --package "$PKG" --all-targets "${FEATURES[@]}" --message-format=short -- -D warnings || exit $?
        if [[ -n "$filter" ]]; then
            run_step test cargo test --package "$PKG" --lib "${FEATURES[@]}" "$filter" -- --test-threads=1 || exit $?
        else
            run_step test cargo test --package "$PKG" --lib "${FEATURES[@]}" -- --test-threads=1 || exit $?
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
