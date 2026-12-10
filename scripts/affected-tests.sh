#!/usr/bin/env bash
# affected-tests.sh — check only what a change touches: clippy diagnostics in the
# changed files, the tests of their modules, and a warning for modules that have none.
#
# Maps each changed file to its module path and runs:
#   - clippy on the crate: a non-zero exit (the crate does not build cleanly)
#     always fails, wherever the diagnostics landed; on a clean build, warnings
#     are reported — and fail — only when they point at a changed file;
#   - a batched test run for all touched lib modules and affected integration targets
#     (using cargo-nextest if available, or a batched cargo test fallback). Integration
#     tests are grouped in tests/suite_NN.rs; scripts/xavier-test-target.sh resolves an
#     old target name to its suite, and a change to a suite file runs that whole suite;
#   - a warning for changed Rust modules with no #[test] at all (add real tests).
# The root Cargo.toml / Cargo.lock only run `cargo check`, and so does a root .rs with no
# lib module (benches/, scripts/eval/). A change under a workspace member outside the
# root package (code-graph/, crates/<member>/, codegraph-types/, vendor/maloca-core/,
# code-graph/parsers/*) also runs that member's tests. The member list and package names
# come from `cargo metadata --no-deps`, the same resolver the build uses, so implicit
# members (a path dependency outside [workspace] members) are included; any metadata
# failure or malformed row is fatal (exit 2), never a partial list. The list is loaded
# lazily, on the first path that needs it, so a docs-only or src-only push never runs
# cargo metadata and never needs jq. Such a change also sets CHECK_ONLY, because bumping
# a member can break the root package (a type change in crates/xavier-crypto). Docs,
# panel-ui, workflows and other non-Rust files run nothing.
#
# Test seams (used by scripts/tests/affected-tests-batch-test.sh; leave unset normally).
# They are honoured only with --dry-run and warn on stderr when set, so neither can make
# a real gate skip the metadata that decides which crates get tested:
#   AFFECTED_TESTS_CARGO  binary used for `cargo metadata` (default: cargo)
#   AFFECTED_TESTS_JQ     binary used to parse it (default: jq)
#   AFFECTED_TESTS_SCRIPT target of the batch-test harness, not this script
#
# Usage:
#   scripts/affected-tests.sh                      # files staged in git (pre-commit)
#   scripts/affected-tests.sh --quick              # clippy-on-changed-files only (no tests)
#   scripts/affected-tests.sh --base origin/main   # files changed vs a base (pre-push / PR)
#   scripts/affected-tests.sh --files a.rs b.rs    # explicit list (Jules bodies, gates)
#   scripts/affected-tests.sh --dry-run            # print the commands only
#   scripts/affected-tests.sh --no-clippy          # tests only
#   scripts/affected-tests.sh --no-integration     # skip integration targets (deferred to pre-push/CI)
#
# Concurrency and build locks:
#   TMPDIR is forced to /tmp. Compile steps (clippy, check, test --no-run) acquire a
#   build-slot semaphore from $SWAL_BUILD_LOCK_DIR (default: /tmp/orch-1008) with
#   SWAL_BUILD_SLOTS (default: 1 slot, where slot 0 is cargo.lock). If GameMode is
#   active (ClientCount > 0), SLOTS is forced to 1 and jobs are capped to 2. Test
#   executions run without holding the build-slot lock.
#   When a `build-run` wrapper is on PATH, compile steps run through it (it places them
#   in a throttled cgroup instead of letting the host freeze them).
#   While $SWAL_DEFER_MARK exists and is non-empty (default /tmp/game-paused.since, written
#   by the host's foreground-priority mode), cargo steps are skipped and reported as
#   deferred to CI, never as passed. SWAL_FORCE_LOCAL=1 runs them anyway. A linked
#   worktree opts in permanently with a non-empty <git-dir>/swal-defer-ci file.
set -uo pipefail

ROOT="$(git rev-parse --show-toplevel 2>/dev/null || pwd)"
cd "$ROOT" || exit 1

# Target resolver: old [[test]] name -> suite_NN (grouped) or itself (standalone).
if [ ! -f "$ROOT/scripts/xavier-test-target.sh" ]; then
    echo "affected-tests: missing scripts/xavier-test-target.sh" >&2
    exit 2
fi
# shellcheck source=xavier-test-target.sh
source "$ROOT/scripts/xavier-test-target.sh"

# Workspace members outside the root package, read from `cargo metadata --no-deps`:
# the manifest-based list misses implicit members (codegraph-types is a path dependency
# of code-graph, vendor/maloca-core of xavier) and would run no test for them.
MEMBER_DIRS=()
declare -A MEMBER_PKG=()
MEMBERS_LOADED=0

# Fills MEMBER_DIRS (repo-relative) and MEMBER_PKG (dir -> package name). Excludes the
# root package: its dir is "", which would prefix-match every path. Any doubt is fatal.
_load_workspace_members() {
    local cargo_bin="cargo" jq_bin="jq"
    local meta meta_err rows name manifest dir rel

    # The harness seams are dry-run only: a bogus cargo/jq in a real gate must be ignored,
    # never allowed to shrink the member list to nothing.
    if [ "$DRY" -eq 1 ]; then
        cargo_bin="${AFFECTED_TESTS_CARGO:-cargo}"
        jq_bin="${AFFECTED_TESTS_JQ:-jq}"
    fi

    if ! command -v "$jq_bin" >/dev/null 2>&1; then
        echo "❌ affected-tests: '$jq_bin' not found; cannot read workspace members from cargo metadata. Refusing to run a partial gate." >&2
        return 1
    fi

    meta="$(mktemp -t affected-meta.XXXXXX)" || return 1
    meta_err="$(mktemp -t affected-meta-err.XXXXXX)" || { rm -f "$meta"; return 1; }
    if ! "$cargo_bin" metadata --no-deps --format-version 1 --offline >"$meta" 2>"$meta_err"; then
        echo "❌ affected-tests: 'cargo metadata --no-deps' failed; cannot determine the workspace members. Refusing to run a partial gate (a missed member means its tests never run):" >&2
        sed -n '1,5p' "$meta_err" >&2 2>/dev/null || true
        rm -f "$meta" "$meta_err"
        return 1
    fi
    if ! rows="$("$jq_bin" -r '.packages[] | "\(.name // "")\u001f\(.manifest_path // "")"' "$meta")"; then
        echo "❌ affected-tests: cannot parse 'cargo metadata' output; refusing to run a partial gate." >&2
        rm -f "$meta" "$meta_err"
        return 1
    fi
    rm -f "$meta" "$meta_err"

    if [ -z "$rows" ]; then
        echo "❌ affected-tests: 'cargo metadata --no-deps' produced no package rows (empty output); refusing to run a partial gate." >&2
        return 1
    fi

    # Unit separator, not a tab: tab is IFS whitespace, so `read` would collapse an
    # empty name field and the missing-name guard below could never fire.
    while IFS=$'\x1f' read -r name manifest; do
        if [ -z "$name" ]; then
            echo "❌ affected-tests: a workspace package (${manifest:-unknown manifest}) has no resolvable package name; refusing to skip its tests." >&2
            return 1
        fi
        if [ -z "$manifest" ]; then
            echo "❌ affected-tests: workspace package '$name' has no manifest_path; refusing to skip its tests." >&2
            return 1
        fi
        dir="${manifest%/*}"
        case "$dir" in
            "$ROOT") continue ;;   # root package: covers the whole tree
            "$ROOT"/*) rel="${dir#"$ROOT"/}" ;;
            *)
                echo "❌ affected-tests: workspace member '$name' is outside $ROOT ($manifest); refusing to guess its paths." >&2
                return 1 ;;
        esac
        MEMBER_DIRS+=("$rel")
        MEMBER_PKG["$rel"]="$name"
    done <<< "$rows"

    if [ "${#MEMBER_DIRS[@]}" -eq 0 ]; then
        echo "❌ affected-tests: cargo metadata reported no workspace member outside the root package; refusing to run a partial gate." >&2
        return 1
    fi
}

# Prints the package name for a changed path under a member, or nothing when the path
# is not inside a member. Longest prefix wins so code-graph/parsers/parser-rust maps to
# parser-rust, not code-graph. Returns non-zero when the member has no package name.
_member_pkg_for_path() {
    local f="$1" dir best="" pkg
    for dir in "${MEMBER_DIRS[@]}"; do
        if [ "$f" = "$dir" ] || [ "${f#"$dir"/}" != "$f" ]; then
            if [ "${#dir}" -gt "${#best}" ]; then
                best="$dir"
            fi
        fi
    done
    [ -n "$best" ] || return 0
    pkg="${MEMBER_PKG[$best]-}"
    if [ -z "$pkg" ]; then
        echo "❌ affected-tests: workspace member '$best' has no package name; refusing to skip its tests." >&2
        return 1
    fi
    printf '%s\n' "$pkg"
}

MODE="staged"; BASE=""; DRY=0; CLIPPY=1; QUICK=0; NO_INTEGRATION=0; FILES=()
[ "${WI_BATCH_VALIDATE:-0}" = "1" ] && QUICK=1

while [ $# -gt 0 ]; do
    case "$1" in
        --base)            MODE="base"; BASE="$2"; shift 2 ;;
        --files)           MODE="files"; shift; while [ $# -gt 0 ] && [ "${1#--}" = "$1" ]; do FILES+=("$1"); shift; done ;;
        --dry-run)         DRY=1; shift ;;
        --no-clippy)       CLIPPY=0; shift ;;
        --quick)           QUICK=1; shift ;;
        --no-integration)  NO_INTEGRATION=1; shift ;;
        *) echo "unknown arg: $1" >&2; exit 2 ;;
    esac
done

# A set seam changes which binaries decide the member list, so say it out loud (stderr:
# docs-only runs must keep stdout empty) and never let it weaken a real gate.
if [ -n "${AFFECTED_TESTS_CARGO:-}" ] || [ -n "${AFFECTED_TESTS_JQ:-}" ]; then
    if [ "$DRY" -eq 1 ]; then
        echo "⚠  affected-tests: test seam active (AFFECTED_TESTS_CARGO=${AFFECTED_TESTS_CARGO:-unset}, AFFECTED_TESTS_JQ=${AFFECTED_TESTS_JQ:-unset}); honoured for --dry-run only" >&2
    else
        echo "⚠  affected-tests: ignoring AFFECTED_TESTS_CARGO/AFFECTED_TESTS_JQ outside --dry-run; using cargo and jq" >&2
    fi
fi

case "$MODE" in
    staged) mapfile -t FILES < <(git diff --cached --name-only --diff-filter=ACMR) ;;
    base)   mapfile -t FILES < <(git diff --name-only --diff-filter=ACMR "$BASE"...HEAD) ;;
esac
[ "${#FILES[@]}" -eq 0 ] && { echo "affected-tests: no changed files"; exit 0; }

declare -A LIB_FILTERS=() TEST_TARGETS=() AFFECTED_PKGS=(); RS_CHANGED=()
CHECK_ONLY=0
ROOT_MANIFEST_CHANGED=0

add_targets_for_module() {
    local mod="$1"
    LIB_FILTERS["$mod"]=1
    while IFS= read -r t; do
        [ -n "$t" ] && TEST_TARGETS["$(basename "$t" .rs)"]=1
    done < <(grep -l -E "xavier::${mod}\b" tests/*.rs 2>/dev/null)
}

for f in "${FILES[@]}"; do
    case "$f" in
        Cargo.toml|Cargo.lock) CHECK_ONLY=1; ROOT_MANIFEST_CHANGED=1 ;;
        tests/*.rs)
            # A file inside a directory module (tests/<dir>/mod.rs) belongs to <dir>.
            sub="${f#tests/}"; top="${sub%%/*}"
            if [ "$top" = "common" ] || [ "$top" = "fixtures" ] || [ "$top" = "bounded_cli_support" ] || [ "$top" = "router_harness" ]; then
                : # Helper module, not an executable target
            elif [ "$sub" != "$top" ] && [ -f "tests/$top.rs" ]; then
                TEST_TARGETS["$top"]=1
            elif [ "$sub" != "$top" ] && [ -f "tests/$top/mod.rs" ]; then
                TEST_TARGETS["$top"]=1
            else
                TEST_TARGETS["$(basename "$f" .rs)"]=1
            fi
            RS_CHANGED+=("$f") ;;
        src/*.rs)
            rel="${f#src/}"; rel="${rel%.rs}"; rel="${rel%/mod}"
            case "$rel" in lib|main|main_tui) continue ;; esac
            mod="${rel//\//::}"
            add_targets_for_module "$mod"
            RS_CHANGED+=("$f")
            ;;
        *)
            # Rust code or the manifest of a workspace member outside the root package.
            case "$f" in
                *.rs|*/Cargo.toml)
                    # Lazy: only a path that can belong to a member needs the metadata.
                    if [ "$MEMBERS_LOADED" -eq 0 ]; then
                        _load_workspace_members || exit 2
                        MEMBERS_LOADED=1
                    fi
                    if ! pkg="$(_member_pkg_for_path "$f")"; then
                        exit 2
                    fi
                    if [ -n "$pkg" ]; then
                        AFFECTED_PKGS["$pkg"]=1
                    else
                        case "$f" in
                            *.rs)
                                # A .rs outside every member and outside src/tests maps to
                                # no lib module: compile the root package instead of
                                # exiting green having run nothing.
                                CHECK_ONLY=1
                                case "$f" in
                                    benches/*|examples/*|build.rs) : ;;   # cargo --all-targets compiles these
                                    *) echo "⚠  affected-tests: cannot map $f to a module or workspace member; running cargo check -p xavier only" >&2 ;;
                                esac
                                ;;
                        esac
                    fi
                    ;;
            esac
            ;;   # docs, panel-ui, workflows, scripts: nothing to run
    esac
done

SORTED_PKGS=()
if [ "${#AFFECTED_PKGS[@]}" -gt 0 ]; then
    mapfile -t SORTED_PKGS < <(printf '%s\n' "${!AFFECTED_PKGS[@]}" | sort)
    # A member bump can break the root package (e.g. a type change in crates/xavier-crypto
    # that xavier uses), and that only surfaces when the root crate is compiled.
    CHECK_ONLY=1
fi

# Concurrency & slot configuration
is_gamemode_active() {
    if command -v busctl >/dev/null 2>&1; then
        local out
        out="$(busctl --user get-property com.feralinteractive.GameMode /com/feralinteractive/GameMode com.feralinteractive.GameMode ClientCount 2>/dev/null || true)"
        if [[ "$out" =~ i[[:space:]]+([1-9][0-9]*) ]]; then
            return 0
        fi
    fi
    return 1
}

NPROC=$(nproc 2>/dev/null || echo 2)
[ "$NPROC" -lt 1 ] && NPROC=2

# Default SWAL_BUILD_SLOTS=1, ensure it is a whole number of at least 1
SLOTS="${SWAL_BUILD_SLOTS:-1}"
case "$SLOTS" in
    ""|*[!0-9]*|0) SLOTS=1 ;;
esac

GAMEMODE_ACTIVE=0
if is_gamemode_active; then
    GAMEMODE_ACTIVE=1
    SLOTS=1
fi

LOCKDIR="${SWAL_BUILD_LOCK_DIR:-/tmp/orch-1008}"

if [ -z "${CARGO_BUILD_JOBS:-}" ]; then
    if [ "$GAMEMODE_ACTIVE" -eq 1 ]; then
        export CARGO_BUILD_JOBS=2
    else
        calc_jobs=$(( NPROC / (SLOTS > 0 ? SLOTS : 1) ))
        [ "$calc_jobs" -lt 2 ] && calc_jobs=2
        export CARGO_BUILD_JOBS="$calc_jobs"
    fi
fi

if [ -z "${NEXTEST_TEST_THREADS:-}" ]; then
    if [ "$GAMEMODE_ACTIVE" -eq 1 ]; then
        export NEXTEST_TEST_THREADS=2
    else
        calc_threads=$(( NPROC / 2 ))
        [ "$calc_threads" -lt 2 ] && calc_threads=2
        export NEXTEST_TEST_THREADS="$calc_threads"
    fi
fi

get_slot_file() {
    local idx="$1"
    if [ "$idx" -eq 0 ]; then
        echo "$LOCKDIR/cargo.lock"
    else
        echo "$LOCKDIR/cargo.lock.$idx"
    fi
}

run_build() {
    # Hooks export GIT_DIR/GIT_INDEX_FILE; a test that runs git in a tempdir would
    # otherwise write to this repository (its config, index and branch).
    local runner=()
    command -v build-run >/dev/null 2>&1 && runner=(build-run)
    local cmd=("${runner[@]}" env -u GIT_DIR -u GIT_INDEX_FILE -u GIT_WORK_TREE -u GIT_COMMON_DIR
        -u GIT_OBJECT_DIRECTORY -u GIT_PREFIX TMPDIR=/tmp cargo "$@")
    if [ "$DRY" -eq 1 ]; then
        printf 'DRY: %s\n' "${cmd[*]}"
        return 0
    fi

    if ! command -v flock >/dev/null 2>&1; then
        "${cmd[@]}"
        return $?
    fi

    mkdir -p "$LOCKDIR" || true

    local acquired=0
    local slot_fd=""

    # Try non-blocking acquisition across available slots
    for (( i=0; i<SLOTS; i++ )); do
        local slot_file
        slot_file="$(get_slot_file "$i")"
        exec {slot_fd}>"$slot_file"
        if flock -n "$slot_fd" 2>/dev/null; then
            acquired=1
            break
        else
            exec {slot_fd}>&-
        fi
    done

    # If no slot was immediately free, block on slot-0 (cargo.lock)
    if [ "$acquired" -eq 0 ]; then
        local slot_file
        slot_file="$(get_slot_file 0)"
        exec {slot_fd}>"$slot_file"
        flock "$slot_fd"
    fi

    local status=0
    ( exec {slot_fd}>&-; exec "${cmd[@]}" ) || status=$?

    # Release slot
    exec {slot_fd}>&-
    return "$status"
}

run_test_unlocked() {
    if [ "$DRY" -eq 1 ]; then
        printf 'DRY: env TMPDIR=/tmp'; printf ' %s' "$@"; printf '\n'
        return 0
    fi
    # Test binaries run git in tempdirs too; the hook's GIT_DIR would point that git at
    # this repository (a `git init` there flips core.bare in the shared config).
    env -u GIT_DIR -u GIT_INDEX_FILE -u GIT_WORK_TREE -u GIT_COMMON_DIR \
        -u GIT_OBJECT_DIRECTORY -u GIT_PREFIX TMPDIR=/tmp "$@"
}

DEFER_MARK="${SWAL_DEFER_MARK:-/tmp/game-paused.since}"
# A worktree can opt in for good: a non-empty <git-dir>/swal-defer-ci (per linked worktree).
WT_DEFER="$(git rev-parse --git-dir 2>/dev/null)/swal-defer-ci"
[ -s "$DEFER_MARK" ] || { [ -s "$WT_DEFER" ] && DEFER_MARK="$WT_DEFER"; }
if [ "$DRY" -eq 0 ] && [ "${SWAL_FORCE_LOCAL:-0}" != 1 ] && [ -s "$DEFER_MARK" ] \
    && { [ "${#RS_CHANGED[@]}" -gt 0 ] || [ "$CHECK_ONLY" -eq 1 ] || [ "${#SORTED_PKGS[@]}" -gt 0 ]; }; then
    echo "⏸  affected-tests: host in foreground-priority mode ($DEFER_MARK); cargo checks NOT run locally, deferred to CI (SWAL_FORCE_LOCAL=1 to run them)"
    exit 0
fi

RC=0

# 1. Clippy: whole-crate analysis (cached). Two different questions, two
# different answers:
#   * does the crate still build? -> blocking. A non-zero exit here (a compile
#     error or a clippy error anywhere in the crate) fails the hook even when
#     the diagnostic is in a file outside the diff.
#   * did this change add warnings? -> only diagnostics pointing at changed
#     files fail; pre-existing warnings elsewhere stay informative.
if [ "$CLIPPY" -eq 1 ] && [ "${#RS_CHANGED[@]}" -gt 0 ]; then
    echo "affected-tests: clippy on changed files (${#RS_CHANGED[@]})"
    if [ "$DRY" -eq 1 ]; then
        printf 'DRY: env TMPDIR=/tmp cargo clippy -p xavier --features ci-safe --all-targets --message-format=short\n'
    else
        CLOG="$(mktemp -t affected-clippy.XXXXXX)"
        CLIPPY_RC=0
        run_build clippy -p xavier --features ci-safe --all-targets --message-format=short >"$CLOG" 2>&1 || CLIPPY_RC=$?
        PAT="$(printf '%s|' "${RS_CHANGED[@]}" | sed 's/|$//; s/\./\\./g')"
        HITS="$(grep -E "^(${PAT}):[0-9]+:[0-9]+: (warning|error)" "$CLOG" || true)"
        if [ "$CLIPPY_RC" -ne 0 ]; then
            echo "❌ clippy: cargo clippy failed (exit $CLIPPY_RC); the crate must build cleanly, including outside the diff:"
            grep -E '(^error(\[|:)|: error(\[|:))' "$CLOG" | head -40 || true
            echo "--- last 40 lines of the clippy log ---"
            tail -40 "$CLOG"
            RC=1
        elif [ -n "$HITS" ]; then
            echo "❌ clippy: diagnostics in changed files:"
            printf '%s\n' "$HITS" | head -40
            RC=1
        else
            echo "✅ clippy: crate builds clean, no diagnostics in changed files"
        fi
        rm -f "$CLOG"
    fi
fi

# A root-manifest bump, a root .rs with no lib module, or a member bump all require
# compiling the root package before the hook can go green; say which one it was.
root_check_banner() {
    if [ "${#SORTED_PKGS[@]}" -gt 0 ]; then
        echo "affected-tests: member changed → also checking the root package"
    elif [ "$ROOT_MANIFEST_CHANGED" -eq 1 ]; then
        echo "affected-tests: root manifest changed → cargo check only"
    else
        echo "affected-tests: root source outside src/tests changed → cargo check only"
    fi
}

# Quick mode handling
if [ "$QUICK" -eq 1 ]; then
    if [ "$CHECK_ONLY" -eq 1 ] && [ "${#RS_CHANGED[@]}" -eq 0 ] && [ "${#SORTED_PKGS[@]}" -eq 0 ]; then
        root_check_banner
        run_build check -p xavier --features ci-safe --all-targets || RC=1
    fi
    # A member-only change must still compile before the pre-commit hook goes green, and
    # the root package it can break must be compiled too.
    if [ "${#SORTED_PKGS[@]}" -gt 0 ]; then
        root_check_banner
        run_build check -p xavier --features ci-safe --all-targets || RC=1
        echo "affected-tests: workspace member changed → cargo check ${SORTED_PKGS[*]}"
        PKG_CHECK_ARGS=()
        for pkg in "${SORTED_PKGS[@]}"; do PKG_CHECK_ARGS+=("-p" "$pkg"); done
        run_build check "${PKG_CHECK_ARGS[@]}" --all-targets || RC=1
    fi
    exit "$RC"
fi

# 2. Tests for the touched modules.
if [ "$CHECK_ONLY" -eq 1 ]; then
    root_check_banner
    run_build check -p xavier --features ci-safe --all-targets || RC=1
fi

# Collect sorted unique target and lib filter lists
SORTED_TARGETS=()
if [ "${#TEST_TARGETS[@]}" -gt 0 ]; then
    mapfile -t SORTED_TARGETS < <(printf '%s\n' "${!TEST_TARGETS[@]}" | sort)
fi

SORTED_LIB_FILTERS=()
if [ "${#LIB_FILTERS[@]}" -gt 0 ]; then
    mapfile -t SORTED_LIB_FILTERS < <(printf '%s\n' "${!LIB_FILTERS[@]}" | sort)
fi

if [ "$NO_INTEGRATION" -eq 1 ] && [ "${#SORTED_TARGETS[@]}" -gt 0 ]; then
    echo "affected-tests: deferred to pre-push/CI: ${SORTED_TARGETS[*]}"
fi

# Resolve each changed target name to the unit that actually runs it:
#   - tests/suite_NN.rs changed            -> SUITE_ALL[suite_NN] (whole suite binary)
#   - old name grouped into suite_NN       -> SUITE_FILTERS[suite_NN] += "<name>::"
#   - old name that is a standalone [[test]] -> STANDALONE[<name>]
declare -A SUITE_ALL=() SUITE_FILTERS=() STANDALONE=()
UNRESOLVED=()
for t in "${SORTED_TARGETS[@]}"; do
    if [[ "$t" =~ ^suite_[0-9]+$ ]] && [ -f "tests/$t.rs" ]; then
        SUITE_ALL["$t"]=1
        continue
    fi
    suite="$(xavier_test_suite "$t" 2>/dev/null || true)"
    if [ -z "$suite" ]; then
        UNRESOLVED+=("$t")
        continue
    fi
    filter="$(xavier_test_filter "$t" 2>/dev/null || true)"
    if [ -z "$filter" ]; then
        STANDALONE["$suite"]=1
    elif [[ " ${SUITE_FILTERS[$suite]-} " != *" $filter "* ]]; then
        SUITE_FILTERS["$suite"]+=" $filter"
    fi
done
if [ "${#UNRESOLVED[@]}" -gt 0 ]; then
    echo "❌ affected-tests: no suite or [[test]] target for: ${UNRESOLVED[*]} (add the file to a tests/suite_NN.rs #[path] module or a [[test]] entry)"
    RC=1
fi

ACTIVE_SUITES=()
ACTIVE_STANDALONE=()
if [ "$NO_INTEGRATION" -eq 0 ]; then
    map_keys() { local -n _map="$1"; local _k; for _k in "${!_map[@]}"; do printf '%s\n' "$_k"; done; }
    if [ "${#SUITE_ALL[@]}" -gt 0 ] || [ "${#SUITE_FILTERS[@]}" -gt 0 ]; then
        mapfile -t ACTIVE_SUITES < <({ map_keys SUITE_ALL; map_keys SUITE_FILTERS; } | sort -u)
    fi
    if [ "${#STANDALONE[@]}" -gt 0 ]; then
        mapfile -t ACTIVE_STANDALONE < <(map_keys STANDALONE | sort -u)
    fi
fi
# Units that get a --test argument (deduplicated: each suite once, each standalone once)
ACTIVE_UNITS=("${ACTIVE_SUITES[@]}" "${ACTIVE_STANDALONE[@]}")

# Compute the union of required-features across selected test units
declare -A FEAT_SET=( ["ci-safe"]=1 )
for t in "${ACTIVE_UNITS[@]}"; do
    rf=$(awk -v t="$t" '/^\[\[/{intest=($0=="[[test]]"); name=""} intest && /^name *=/{n=$0; gsub(/^name *= *"|".*$/,"",n); name=n} intest && name==t && /^required-features/{v=$0; gsub(/^[^[]*\[|\].*$|"| /,"",v); print v; exit}' Cargo.toml)
    if [ -n "$rf" ]; then
        IFS=',' read -ra ADDFEATS <<< "$rf"
        for feat in "${ADDFEATS[@]}"; do
            [ -n "$feat" ] && FEAT_SET["$feat"]=1
        done
    fi
done
# FEATURES="ci-safe" plus every rf, comma-joined, de-duplicated (ci-safe first)
FEATURES="ci-safe"
for feat in "${!FEAT_SET[@]}"; do
    if [ "$feat" != "ci-safe" ]; then
        FEATURES="${FEATURES},${feat}"
    fi
done

HAS_TESTS=0
if [ "${#SORTED_LIB_FILTERS[@]}" -gt 0 ] || [ "${#ACTIVE_UNITS[@]}" -gt 0 ]; then
    HAS_TESTS=1
fi

if [ "$HAS_TESTS" -eq 1 ]; then
    # Construct build args: -p xavier --features "$FEATURES" [--lib] [--test <suite|standalone> ...]
    BUILD_ARGS=("-p" "xavier" "--features" "$FEATURES")
    if [ "${#SORTED_LIB_FILTERS[@]}" -gt 0 ]; then
        BUILD_ARGS+=("--lib")
    fi
    for u in "${ACTIVE_UNITS[@]}"; do
        BUILD_ARGS+=("--test" "$u")
    done

    # Step 1 (BUILD, under the build slot): cargo test --no-run <build args>
    if ! run_build test --no-run "${BUILD_ARGS[@]}"; then
        RC=1
    else
        # Step 2 (RUN, NOT under any lock)
        if cargo nextest --version >/dev/null 2>&1; then
            # Construct nextest filter expression
            EXPR_PARTS=()
            if [ "${#SORTED_LIB_FILTERS[@]}" -gt 0 ]; then
                LIB_PARTS=()
                for m in "${SORTED_LIB_FILTERS[@]}"; do
                    LIB_PARTS+=("test(/^${m}::/)")
                done
                LIB_EXPR=$(IFS='|'; echo "${LIB_PARTS[*]}")
                EXPR_PARTS+=("(kind(lib) & (${LIB_EXPR}))")
            fi
            for s in "${ACTIVE_SUITES[@]}"; do
                if [ -n "${SUITE_ALL[$s]-}" ]; then
                    EXPR_PARTS+=("binary(=${s})")
                else
                    read -ra SUITE_NAMES <<< "${SUITE_FILTERS[$s]-}"
                    for n in "${SUITE_NAMES[@]}"; do
                        EXPR_PARTS+=("(binary(=${s}) & test(/^${n}/))")
                    done
                fi
            done
            for s in "${ACTIVE_STANDALONE[@]}"; do
                EXPR_PARTS+=("binary(=${s})")
            done
            FULL_EXPR=$(IFS='|'; echo "${EXPR_PARTS[*]}")

            run_test_unlocked cargo nextest run --profile ci --no-fail-fast --no-tests=warn "${BUILD_ARGS[@]}" -E "$FULL_EXPR" || RC=1
        else
            # Fallback without nextest: at most TWO run invocations, not under any lock
            if [ "${#SORTED_LIB_FILTERS[@]}" -gt 0 ]; then
                run_test_unlocked cargo test -p xavier --features "$FEATURES" --lib -- --test-threads=1 "${SORTED_LIB_FILTERS[@]}" || RC=1
            fi
            # One invocation per suite: whole suite if its file changed, else only the named modules.
            for s in "${ACTIVE_SUITES[@]}"; do
                FALLBACK_CMD=(cargo test -p xavier --features "$FEATURES" --test "$s" -- --test-threads=1)
                if [ -z "${SUITE_ALL[$s]-}" ]; then
                    read -ra SUITE_NAMES <<< "${SUITE_FILTERS[$s]-}"
                    FALLBACK_CMD+=("${SUITE_NAMES[@]}")
                fi
                run_test_unlocked "${FALLBACK_CMD[@]}" || RC=1
            done
            # Standalone [[test]] targets share one invocation.
            if [ "${#ACTIVE_STANDALONE[@]}" -gt 0 ]; then
                FALLBACK_TARGET_ARGS=()
                for s in "${ACTIVE_STANDALONE[@]}"; do
                    FALLBACK_TARGET_ARGS+=("--test" "$s")
                done
                run_test_unlocked cargo test -p xavier --features "$FEATURES" "${FALLBACK_TARGET_ARGS[@]}" -- --test-threads=1 || RC=1
            fi
        fi
    fi
fi

# 2b. Tests for workspace members outside the root package: a change under a member
# path runs that member's test suite (`cargo test -p <name>`), so a broken code-graph,
# xavier-crypto or parser crate can no longer pass behind a green hook.
# Build and run use ONE identical package set: running each package alone afterwards
# resolves different feature unification and recompiles outside the build slot.
if [ "${#SORTED_PKGS[@]}" -gt 0 ]; then
    echo "affected-tests: workspace member changed → cargo test -p ${SORTED_PKGS[*]}"
    PKG_ARGS=()
    for pkg in "${SORTED_PKGS[@]}"; do PKG_ARGS+=("-p" "$pkg"); done
    if run_build test --no-run "${PKG_ARGS[@]}"; then
        run_test_unlocked cargo test --no-fail-fast "${PKG_ARGS[@]}" -- --test-threads=1 || RC=1
    else
        RC=1
    fi
fi

# 3. Changed production modules with no tests at all: say so (add real tests).
for f in "${RS_CHANGED[@]}"; do
    case "$f" in src/*.rs)
        if ! grep -q '#\[test\]\|#\[tokio::test\]' "$f" 2>/dev/null; then
            rel="${f#src/}"; rel="${rel%.rs}"; mod="${rel//\//::}"
            if ! grep -l -E "xavier::${mod}\b" tests/*.rs >/dev/null 2>&1; then
                echo "⚠  sin tests: $f (añade un #[cfg(test)] mod tests con casos reales para lo que cambias)"
            fi
        fi ;;
    esac
done

exit "$RC"
