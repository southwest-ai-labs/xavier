#!/usr/bin/env bash
# swal-swarm.sh — run shell tasks in parallel, each in its own detached git
# worktree, with a hard concurrency cap and the SWAL build env exported.
#
# Why this exists (verified 2026-12-08, gestalt 1.0.0):
#   - `gestalt swarm` does NOT execute commands. It writes task_manifest.json /
#     notes.md through OverlayFs, calls MCP `analyze_project`, and reports
#     SUCCESS unconditionally (gestalt_cli/src/main.rs:795-900, 1458).
#   - `gestalt run` does execute subprocesses, but it ignores `--max-parallel`
#     (gestalt-router/src/router.rs:564 "No Semaphore"; the semaphore in
#     process.rs:186 belongs to an unused ProcessManager), clears the
#     environment (gestalt-router/src/agent.rs:324), always reports
#     `success: true` (gestalt-router/src/router.rs:979), and on file changes
#     moves the local `main` ref (gestalt-router/src/router.rs:1395-1412).
#   This wrapper is the safe alternative: detached worktrees, no shared branch
#   is ever moved, and every task's exit code is reported.
#
# Usage:
#   scripts/swal-swarm.sh [options] "command 1" "command 2" ...
#   scripts/swal-swarm.sh --tasks-file tasks.txt
#
# Options:
#   --tasks-file FILE   One shell command per line (blank and # lines ignored).
#                       Repeatable; commands also come from positional args.
#   --base-ref REF      Git ref the task worktrees are detached at (default: HEAD).
#   --timeout SECONDS   Per-task timeout (default: 1800; 0 disables it).
#   --patch-dir DIR     Save each task's diff (committed + staged + untracked)
#                       as DIR/task-N-<slug>.patch before removing its worktree.
#   --keep-worktrees    Keep task worktrees and the run directory.
#   --no-worktree       Run tasks in the current directory (no isolation).
#   --verbose           Print each task's full log instead of only failures.
#   -h, --help          Show this help.
#
# Environment:
#   SWAL_SWARM_CONCURRENCY  Max simultaneous tasks (default: 2).
#   SWAL_BUILD_SLOTS        Build slots exported to tasks (default: 1).
#   CARGO_BUILD_JOBS        Cargo jobs per build (default: nproc / concurrency,
#                           min 2) so parallel builds cannot exceed the box.
#   SWAL_BUILD_LOCK_DIR     Shared flock dir (default: /tmp/orch-1008).
#   SWAL_SWARM_BASE_REF     Same as --base-ref.
#
# The environment is inherited normally (unlike `gestalt run`, which calls
# env_clear). Tasks that run `scripts/affected-tests.sh` therefore share the
# machine-wide flock slot. NOTE: `scripts/cargo-agent.sh` as of origin/main does
# NOT take that flock; it only honours CARGO_BUILD_JOBS. Use affected-tests.sh
# (or your own flock) inside swarm tasks when builds must serialise.
#
# Exit code: 0 if every task exited 0, 1 otherwise (124 timeout, 125 setup).
#
# Worktrees are created serially before the first task starts; with many tasks
# prefer --no-worktree (read-only jobs) or split the run into batches.

set -uo pipefail

CONCURRENCY="${SWAL_SWARM_CONCURRENCY:-2}"
SLOTS="${SWAL_BUILD_SLOTS:-1}"
LOCKDIR="${SWAL_BUILD_LOCK_DIR:-/tmp/orch-1008}"
BASE_REF="${SWAL_SWARM_BASE_REF:-HEAD}"
TIMEOUT_SECS=1800
KEEP_WORKTREES=0
USE_WORKTREE=1
VERBOSE=0
PATCH_DIR=""
TASKS=()

usage() {
    awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "${BASH_SOURCE[0]}"
}

die() { echo "swal-swarm: $*" >&2; exit 2; }

while [[ $# -gt 0 ]]; do
    case "$1" in
        --tasks-file)
            [[ $# -ge 2 ]] || die "--tasks-file needs a path"
            [[ -r "$2" ]] || die "cannot read tasks file: $2"
            while IFS= read -r line || [[ -n "$line" ]]; do
                [[ "$line" =~ ^[[:space:]]*(#|$) ]] && continue
                TASKS+=("$line")
            done < "$2"
            shift 2
            ;;
        --base-ref)
            [[ $# -ge 2 ]] || die "--base-ref needs a value"
            BASE_REF="$2"; shift 2
            ;;
        --timeout)
            [[ $# -ge 2 ]] || die "--timeout needs a value"
            TIMEOUT_SECS="$2"; shift 2
            ;;
        --patch-dir)
            [[ $# -ge 2 ]] || die "--patch-dir needs a value"
            PATCH_DIR="$2"; shift 2
            ;;
        --keep-worktrees) KEEP_WORKTREES=1; shift ;;
        --no-worktree) USE_WORKTREE=0; shift ;;
        --verbose) VERBOSE=1; shift ;;
        -h|--help) usage; exit 0 ;;
        --) shift; while [[ $# -gt 0 ]]; do TASKS+=("$1"); shift; done ;;
        -*) die "unknown option: $1 (use --help)" ;;
        *) TASKS+=("$1"); shift ;;
    esac
done

[[ ${#TASKS[@]} -gt 0 ]] || die "no tasks given (use --help)"
[[ "$CONCURRENCY" =~ ^[1-9][0-9]*$ ]] || die "SWAL_SWARM_CONCURRENCY must be >= 1"
[[ "$SLOTS" =~ ^[1-9][0-9]*$ ]] || SLOTS=1
[[ "$TIMEOUT_SECS" =~ ^[0-9]+$ ]] || die "--timeout must be a non-negative integer"

# bash 5.1+ gives `wait -n -p <pid>`, which maps a finished job to its task.
(( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 1) )) \
    || die "bash >= 5.1 required (wait -n -p); found $BASH_VERSION"

ORIG_PWD="$(pwd)"
REPO_DIR="$(git rev-parse --show-toplevel 2>/dev/null || true)"
BASE_SHA=""
if (( USE_WORKTREE )); then
    [[ -n "$REPO_DIR" ]] || die "--no-worktree is required outside a git repository"
    BASE_SHA="$(git -C "$REPO_DIR" rev-parse --verify "${BASE_REF}^{commit}" 2>/dev/null)" \
        || die "cannot resolve --base-ref '$BASE_REF' to a commit"
fi

# Size each build so that even tasks that bypass the flock (cargo-agent.sh as
# of origin/main does) cannot exceed the box: NPROC / concurrency.
NPROC="$(nproc 2>/dev/null || echo 2)"
(( NPROC >= 1 )) || NPROC=2
if [[ -z "${CARGO_BUILD_JOBS:-}" ]]; then
    JOBS=$(( NPROC / CONCURRENCY ))
    (( JOBS < 2 )) && JOBS=2
    export CARGO_BUILD_JOBS="$JOBS"
fi
export SWAL_BUILD_SLOTS="$SLOTS"
export SWAL_BUILD_LOCK_DIR="$LOCKDIR"
mkdir -p "$LOCKDIR" 2>/dev/null || true
[[ -n "$PATCH_DIR" ]] && mkdir -p "$PATCH_DIR"

RUN_DIR="$(mktemp -d "${TMPDIR:-/tmp}/swal-swarm.XXXXXX")" || die "mktemp failed"
TOTAL="${#TASKS[@]}"
declare -a PID_TASK=()
declare -a RESULT=()
declare -a DURATION_MS=()
declare -a START_MS=()
declare -a WT_PATH=()
declare -a TASK_LOG=()
WORKTREES=()
ALL_OK=1

log_line() { printf '%s\n' "$*"; }

cleanup_worktrees() {
    (( KEEP_WORKTREES )) && return 0
    local wt
    for wt in ${WORKTREES[@]+"${WORKTREES[@]}"}; do
        [[ -n "$wt" ]] || continue
        git -C "$REPO_DIR" worktree remove --force "$wt" >/dev/null 2>&1 || true
    done
    [[ -n "$REPO_DIR" ]] && git -C "$REPO_DIR" worktree prune >/dev/null 2>&1 || true
    WORKTREES=()
}

cleanup() {
    local rc=$?
    trap - EXIT INT TERM
    local pid
    for pid in ${!PID_TASK[@]+"${!PID_TASK[@]}"}; do
        [[ -n "$pid" ]] || continue
        kill "$pid" >/dev/null 2>&1 || true
    done
    if (( ${#PID_TASK[@]} > 0 )); then
        wait >/dev/null 2>&1 || true
    fi
    cleanup_worktrees
    if (( ALL_OK )) && (( ! KEEP_WORKTREES )); then
        rm -rf "$RUN_DIR"
    else
        log_line "swal-swarm: logs kept in $RUN_DIR"
    fi
    exit "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

export SWAL_SWARM_ACTIVE=1

log_line "swal-swarm: $TOTAL task(s), concurrency=$CONCURRENCY, slots=$SLOTS, cargo_jobs=$CARGO_BUILD_JOBS"
log_line "swal-swarm: base=${BASE_SHA:-<cwd>}, lock=$LOCKDIR, run_dir=$RUN_DIR"

# Create the worktrees serially before any task starts. Doing this lazily
# inside the scheduler blocks reaping and inflates the measured durations.
if (( USE_WORKTREE )); then
    for ((i = 0; i < TOTAL; i++)); do
        wt="$RUN_DIR/wt-task-$i"
        if git -C "$REPO_DIR" worktree add --detach "$wt" "$BASE_SHA" \
                >"$RUN_DIR/worktree-$i.log" 2>&1; then
            WORKTREES+=("$wt")
            WT_PATH[i]="$wt"
        else
            log_line "  [FAIL(setup)] task $((i + 1)): worktree add failed"
            tail -n 10 "$RUN_DIR/worktree-$i.log" 2>/dev/null | sed 's/^/    | /'
            RESULT[i]=125
            DURATION_MS[i]=0
            ALL_OK=0
        fi
    done
fi

export_patch() {
    local idx="$1" wt="$2" slug patch
    [[ -n "$PATCH_DIR" ]] || return 0
    (( USE_WORKTREE )) || return 0
    slug="$(printf '%s' "${TASKS[$idx]}" | tr -cs 'A-Za-z0-9._-' '-' | cut -c1-40)"
    patch="$PATCH_DIR/task-$((idx + 1))-${slug:-task}.patch"
    git -C "$wt" add -A >/dev/null 2>&1 || true
    if git -C "$wt" diff --binary "$BASE_SHA" >"$patch" 2>/dev/null; then
        log_line "  patch: $patch ($(wc -l <"$patch") lines)"
    else
        rm -f "$patch"
        log_line "  patch: FAILED for task $((idx + 1))"
    fi
}

finish_task() {
    local idx="$1" rc="$2" dir="$3" started="$4" now dur status
    now="$(date +%s%N)"
    dur=$(( (now - started) / 1000000 ))
    DURATION_MS[idx]="$dur"
    RESULT[idx]="$rc"

    if (( rc == 0 )); then
        status="OK"
    elif (( rc == 124 || rc == 137 )); then
        status="TIMEOUT"
        ALL_OK=0
    else
        status="FAIL(exit $rc)"
        ALL_OK=0
    fi
    log_line "  [$status] task $((idx + 1)) ${dur}ms: ${TASKS[$idx]}"

    if (( rc != 0 )); then
        log_line "  log: ${TASK_LOG[$idx]}"
        tail -n 15 "${TASK_LOG[$idx]}" 2>/dev/null | sed 's/^/    | /'
    elif (( VERBOSE )); then
        sed 's/^/    | /' "${TASK_LOG[$idx]}" 2>/dev/null
    fi

    if [[ -n "${WT_PATH[$idx]:-}" ]]; then
        export_patch "$idx" "$dir"
        if (( USE_WORKTREE && ! KEEP_WORKTREES )); then
            git -C "$REPO_DIR" worktree remove --force "$dir" >/dev/null 2>&1 || true
        fi
    fi
}

next=0
running=0
while (( next < TOTAL || running > 0 )); do
    while (( running < CONCURRENCY && next < TOTAL )); do
        idx=$next
        cmd_file="$RUN_DIR/task-$idx.cmd"
        printf '%s\n' "${TASKS[$idx]}" >"$cmd_file"
        TASK_LOG[idx]="$RUN_DIR/task-$idx.log"

        if [[ "${RESULT[$idx]:-}" == "125" ]]; then
            next=$((next + 1))
            continue
        fi
        dir="${WT_PATH[$idx]:-$ORIG_PWD}"
        WT_PATH[idx]="$dir"
        started="$(date +%s%N)"
        log_line "  [start] task $((idx + 1)): ${TASKS[$idx]}"

        (
            cd "$dir" || exit 97
            if (( TIMEOUT_SECS > 0 )); then
                timeout --signal=TERM --kill-after=10 "$TIMEOUT_SECS" bash "$cmd_file"
            else
                bash "$cmd_file"
            fi
        ) >"${TASK_LOG[$idx]}" 2>&1 &
        PID_TASK[$!]="$idx"
        START_MS[$idx]="$started"
        running=$((running + 1))
        next=$((next + 1))
    done

    if (( running > 0 )); then
        done_pid=""
        if wait -n -p done_pid; then
            rc=0
        else
            rc=$?
        fi
        if [[ -z "$done_pid" || -z "${PID_TASK[$done_pid]:-}" ]]; then
            log_line "swal-swarm: internal error: finished job without task mapping"
            ALL_OK=0
            break
        fi
        idx="${PID_TASK[$done_pid]}"
        unset 'PID_TASK[$done_pid]'
        running=$((running - 1))
        finish_task "$idx" "$rc" "${WT_PATH[$idx]}" "${START_MS[$idx]}"
    fi
done

ok=0
failed=0
for ((i = 0; i < TOTAL; i++)); do
    if [[ "${RESULT[$i]:-125}" == "0" ]]; then
        ok=$((ok + 1))
    else
        failed=$((failed + 1))
    fi
done
log_line "swal-swarm: $ok/$TOTAL ok, $failed failed"
(( ALL_OK )) && exit 0
exit 1
