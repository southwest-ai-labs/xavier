#!/usr/bin/env bash
# cargo-agent.sh — low-noise Cargo wrapper for AI agents.
#
# Runs fmt, check, clippy, or test with full output saved to /tmp/cargo-agent-<cmd>.log,
# while printing only a 1-line OK or compact error/failure diagnostics to stdout.
#
# Usage:
#   scripts/cargo-agent.sh fmt
#   scripts/cargo-agent.sh fmt-diff [--check|--fix]
#   scripts/cargo-agent.sh check
#   scripts/cargo-agent.sh clippy
#   scripts/cargo-agent.sh test [filter] [-- extra_test_args...]
#   scripts/cargo-agent.sh test-package|clippy-package [-p OTHER_PACKAGE]
#   scripts/cargo-agent.sh all [test_filter]
#
# Env (disk preflight gates check/clippy/test/all; fmt, fmt-diff and --help are not blocked):
#   SWAL_MIN_FREE_GB=<GiB>     Minimum free disk for preflight (default 30)
#   SWAL_MIN_FREE_PCT=<pct>    Minimum free disk percent for preflight (default 15)
#   SWAL_BUILD_SLOTS=<n>       Parallel cargo slots via flock (default 1)
#   SWAL_FMT_BASE=<ref>        Base ref for fmt-diff (default origin/main)

set -uo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_DIR"

if [[ $# -lt 1 ]]; then
    sed -n '2,19p' "${BASH_SOURCE[0]}" >&2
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

# ── Preflight de disco ───────────────────────────────────────────────────────
# Nunca compilar con el disco al límite: un ENOSPC a mitad de build deja
# target/ corrupto y quema minutos. Para check/clippy/test/all exigimos un
# mínimo libre (GiB y %); si estamos bajo el umbral intentamos liberar con
# `rust-cache gc` y re-medimos antes de abortar con 28 (ENOSPC).
# Override de test: SWAL_DISK_CHECK_PATH (default $HOME) y
# SWAL_TEST_FREE_KB / SWAL_TEST_FREE_PCT (solo si están seteados). Cada uno
# puede ser un número o una ruta a un archivo con el número en su primera
# línea, para que un mock de `rust-cache gc` pueda simular la liberación.
MIN_FREE_GB="${SWAL_MIN_FREE_GB:-30}"
MIN_FREE_PCT="${SWAL_MIN_FREE_PCT:-15}"
case "$MIN_FREE_GB" in ''|*[!0-9]*) MIN_FREE_GB=30 ;; esac
case "$MIN_FREE_PCT" in ''|*[!0-9]*) MIN_FREE_PCT=15 ;; esac
DISK_CHECK_PATH="${SWAL_DISK_CHECK_PATH:-$HOME}"
[[ -e "$DISK_CHECK_PATH" ]] || DISK_CHECK_PATH="$HOME"
DISK_FREE_KB=0
DISK_FREE_PCT=0

_disk_test_value() {
    local v="$1" out=""
    if [[ -n "$v" && -f "$v" ]]; then
        IFS= read -r out < "$v" || true
        out="${out//[^0-9-]/}"
    else
        out="$v"
    fi
    printf '%s' "$out"
}

measure_disk() {
    local kb="" pct=""
    if [[ -n "${SWAL_TEST_FREE_KB:-}" ]]; then
        kb="$(_disk_test_value "$SWAL_TEST_FREE_KB")"
    fi
    if [[ -n "${SWAL_TEST_FREE_PCT:-}" ]]; then
        pct="$(_disk_test_value "$SWAL_TEST_FREE_PCT")"
    fi
    case "$kb" in ''|*[!0-9-]*) kb="" ;; esac
    case "$pct" in ''|*[!0-9-]*) pct="" ;; esac
    if [[ -z "$kb" || -z "$pct" ]]; then
        local total="" avail="" use_pct=""
        read -r total avail use_pct < <(df -Pk "$DISK_CHECK_PATH" 2>/dev/null | awk 'NR==2 {print $2, $4, $5}')
        use_pct="${use_pct//%}"
        case "$kb" in ''|*[!0-9]*) kb="$avail" ;; esac
        case "$pct" in ''|*[!0-9]*)
            if [[ "$total" =~ ^[0-9]+$ && "$total" -gt 0 && "$avail" =~ ^[0-9]+$ ]]; then
                pct=$(( avail * 100 / total ))
            elif [[ "$use_pct" =~ ^[0-9]+$ ]]; then
                pct=$(( 100 - use_pct ))
            fi
            ;;
        esac
    fi
    case "$kb" in ''|*[!0-9]*) kb=0 ;; esac
    case "$pct" in ''|*[!0-9]*) pct=0 ;; esac
    DISK_FREE_KB="$kb"
    DISK_FREE_PCT="$pct"
}

disk_below_threshold() {
    local need_kb=$(( MIN_FREE_GB * 1024 * 1024 ))
    (( DISK_FREE_KB < need_kb || DISK_FREE_PCT < MIN_FREE_PCT ))
}

disk_preflight() {
    measure_disk
    if ! disk_below_threshold; then
        return 0
    fi
    local need_gb=$(( MIN_FREE_GB + 20 ))
    local free_gib=$(( DISK_FREE_KB / 1024 / 1024 ))
    local bin=""
    if [[ -n "${SWAL_RUST_CACHE_BIN:-}" ]]; then
        bin="$SWAL_RUST_CACHE_BIN"
    elif [[ -x /home/belal/.local/bin/rust-cache ]]; then
        bin="/home/belal/.local/bin/rust-cache"
    elif command -v rust-cache >/dev/null 2>&1; then
        bin="$(command -v rust-cache)"
    fi
    if [[ "${SWAL_SKIP_DISK_GC:-}" != "1" && -n "$bin" && -x "$bin" ]]; then
        echo "WARN: disk preflight: ${DISK_FREE_KB} KiB free (${free_gib} GiB, ${DISK_FREE_PCT}%) below ${MIN_FREE_GB} GiB / ${MIN_FREE_PCT}% at ${DISK_CHECK_PATH} — running: ${bin} gc --need ${need_gb}" >&2
        "$bin" gc --need "$need_gb" >&2 || true
        measure_disk
        if ! disk_below_threshold; then
            return 0
        fi
        free_gib=$(( DISK_FREE_KB / 1024 / 1024 ))
    fi
    echo "FAIL: disk preflight: only ${DISK_FREE_KB} KiB free (${free_gib} GiB, ${DISK_FREE_PCT}%) at ${DISK_CHECK_PATH}; need >= ${MIN_FREE_GB} GiB and >= ${MIN_FREE_PCT}%. Free space first (e.g. /home/belal/.local/bin/rust-cache gc --need ${need_gb}) or lower SWAL_MIN_FREE_GB/SWAL_MIN_FREE_PCT deliberately." >&2
    exit 28
}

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
        local wait_start waited
        wait_start=$(date +%s)
        { printf '… sin slot libre (SWAL_BUILD_SLOTS=%s en uso), esperando turno\n' "$BUILD_SLOTS" >&"${SWAL_SLOT_NOTIFY_FD:-2}"; } 2>/dev/null || true
        exec {slot_fd}>"$BUILD_LOCK_DIR/cargo.lock" || return 1
        flock "$slot_fd"
        waited=$(( $(date +%s) - wait_start ))
        { printf 'slot adquirido tras %ss (SWAL_BUILD_SLOTS=%s)\n' "$waited" "$BUILD_SLOTS" >&"${SWAL_SLOT_NOTIFY_FD:-2}"; } 2>/dev/null || true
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
            # Both runners close a failed run with an "error: test ... failed"
            # line, which is not a compile error.
            local errors
            errors="$(grep -E '(^error(\[|:)|: error(\[|:))' "$log" \
                | grep -vE '^error: (test (run )?failed|[0-9]+ targets? failed)' || true)"
            if [[ -n "$errors" ]]; then
                head -n 40 <<< "$errors"
            else
                # nextest: one line per failed test, repeated after the summary.
                grep -E '^[[:space:]]+(FAIL|TIMEOUT|LEAK-FAIL|ABORT|SIG[A-Z]+) \[' "$log" \
                    | sed -E 's/^[[:space:]]+//' | sort -u -k 4 | head -n 20 || true
                # libtest details; nextest prints one such block per failed test.
                awk '
                    { line = $0; sub(/^[[:space:]]+/, "", line) }
                    line ~ /^failures:$/ || line ~ /^---- .* stdout ----$/ { in_fail=1 }
                    in_fail { print line }
                    line ~ /^test result: FAILED/ { in_fail=0 }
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
    # Sentinel final en el log: el resultado real queda junto a la salida
    # completa aunque el wrapper imprima solo una línea compacta.
    printf 'EXIT:%s\n' "$rc" >> "$log"

    if [[ $rc -eq 0 ]]; then
        local ok_msg="OK: ${kind} (${dur}s)"
        if [[ "$kind" == "test" ]]; then
            local summary
            summary="$(grep -E '(^test result:|^[[:space:]]*Summary \[)' "$log" | tail -n 1 || true)"
            [[ -n "$summary" ]] && ok_msg="${ok_msg} — ${summary}"
        fi
        if [[ "${SWAL_KEEP_LOGS:-}" == "1" ]]; then
            echo "${ok_msg} — log: ${log}"
        else
            echo "$ok_msg"
            rm -f "$log" 2>/dev/null || true
        fi
        return 0
    fi

    echo "FAIL: ${kind} (exit ${rc}, ${dur}s) — full log: ${log}"
    extract_diagnostics "$kind" "$log" | sed 's/^/  /'
    return "$rc"
}

fmt_diff() {
    local mode="--check"
    local arg
    for arg in "$@"; do
        case "$arg" in
            --fix) mode="--fix" ;;
            --check) mode="--check" ;;
            *) echo "FAIL: fmt-diff: unknown argument '$arg' (expected [--check|--fix])" >&2; return 2 ;;
        esac
    done

    local base="${SWAL_FMT_BASE:-origin/main}"
    if ! git rev-parse --verify "${base}^{commit}" >/dev/null 2>&1; then
        echo "WARN: fmt-diff: base ref '$base' not found, using HEAD" >&2
        base="HEAD"
    fi

    local -a files=()
    local -A seen=()
    local f
    while IFS= read -r f; do
        [[ -n "$f" ]] || continue
        [[ "$f" == *.rs ]] || continue
        [[ -f "$REPO_DIR/$f" ]] || continue
        if [[ -z "${seen[$f]:-}" ]]; then
            seen["$f"]=1
            files+=("$f")
        fi
    done < <(
        git diff --name-only --diff-filter=ACMR "$base" -- '*.rs' 2>/dev/null || true
        git diff --name-only --cached --diff-filter=ACMR "$base" -- '*.rs' 2>/dev/null || true
        git ls-files --others --exclude-standard -- '*.rs' 2>/dev/null || true
    )

    if [[ ${#files[@]} -eq 0 ]]; then
        echo "OK: fmt-diff (0 files)"
        return 0
    fi

    local rc=0
    if [[ "$mode" == "--fix" ]]; then
        rustfmt --edition 2021 "${files[@]}" || rc=$?
    else
        rustfmt --edition 2021 --check "${files[@]}" || rc=$?
    fi
    if [[ $rc -ne 0 ]]; then
        echo "FAIL: fmt-diff (exit ${rc})" >&2
        return "$rc"
    fi
    echo "OK: fmt-diff (${#files[@]} files)"
}

case "$CMD" in
    test-package|clippy-package)
        disk_preflight || exit $?
        if [[ "$CMD" == test-package ]]; then
            with_build_slot cargo test --offline --package "$PKG" "$@"
        else
            with_build_slot cargo clippy --offline --package "$PKG" "$@" --all-targets -- -D warnings
        fi
        ;;
    fmt)
        run_step fmt cargo fmt --all -- --check
        ;;
    fmt-diff)
        fmt_diff "$@"
        ;;
    check)
        disk_preflight
        run_step check cargo check --package "$PKG" --all-targets "${FEATURES[@]}" --message-format=short
        ;;
    clippy)
        disk_preflight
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
        disk_preflight
        if [[ "${SWAL_USE_NEXTEST:-1}" != "0" && $seen_sep -eq 0 ]] && command -v cargo-nextest >/dev/null 2>&1; then
            run_step test cargo nextest run --package "$PKG" --lib "${FEATURES[@]}" --profile ci "${pre_args[@]}"
        else
            run_step test cargo test --package "$PKG" --lib "${FEATURES[@]}" "${pre_args[@]}" -- "${post_args[@]}"
        fi
        ;;
    all)
        disk_preflight
        filter="${1:-}"
        run_step fmt cargo fmt --all -- --check || exit $?
        run_step check cargo check --package "$PKG" --all-targets "${FEATURES[@]}" --message-format=short || exit $?
        run_step clippy cargo clippy --package "$PKG" --all-targets "${FEATURES[@]}" --message-format=short -- -D warnings || exit $?
        if [[ "${SWAL_USE_NEXTEST:-1}" != "0" ]] && command -v cargo-nextest >/dev/null 2>&1; then
            if [[ -n "$filter" ]]; then
                run_step test cargo nextest run --package "$PKG" --lib "${FEATURES[@]}" --profile ci "$filter" || exit $?
            else
                run_step test cargo nextest run --package "$PKG" --lib "${FEATURES[@]}" --profile ci || exit $?
            fi
        else
            if [[ -n "$filter" ]]; then
                run_step test cargo test --package "$PKG" --lib "${FEATURES[@]}" "$filter" -- --test-threads=1 || exit $?
            else
                run_step test cargo test --package "$PKG" --lib "${FEATURES[@]}" -- --test-threads=1 || exit $?
            fi
        fi
        ;;
    -h|--help|help)
        sed -n '2,19p' "${BASH_SOURCE[0]}"
        exit 0
        ;;
    *)
        echo "unknown subcommand: $CMD (expected: fmt, fmt-diff, check, clippy, test, all)" >&2
        exit 2
        ;;
esac
