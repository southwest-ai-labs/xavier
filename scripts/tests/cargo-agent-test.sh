#!/usr/bin/env bash
# cargo-agent-test.sh — hermetic tests for scripts/cargo-agent.sh.
#
# Never runs a real cargo/rustfmt/rust-cache: every scenario runs the wrapper
# in an isolated subshell with mock binaries first in PATH, a temporary
# TMPDIR, and explicit SWAL_* overrides. Disk state is simulated through
# SWAL_TEST_FREE_KB / SWAL_TEST_FREE_PCT files so a mock `rust-cache gc`
# can "free" space by rewriting them.

set -uo pipefail

TEST_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
MAIN_SCRIPT="$(cd "$TEST_DIR/.." && pwd)/cargo-agent.sh"
ORIG_PATH="$PATH"

ROOT="$(mktemp -d "${TMPDIR:-/tmp}/cargo-agent-test.XXXXXX")"
trap 'rm -rf "$ROOT"' EXIT

unset SWAL_MIN_FREE_GB SWAL_MIN_FREE_PCT SWAL_TEST_FREE_KB SWAL_TEST_FREE_PCT \
    SWAL_DISK_CHECK_PATH SWAL_RUST_CACHE_BIN SWAL_SKIP_DISK_GC \
    SWAL_KEEP_LOGS SWAL_BUILD_SLOTS SWAL_BUILD_LOCK_DIR SWAL_FMT_BASE \
    MOCK_CARGO_EXIT MOCK_DISK_RECOVER MOCK_RUSTFMT_EXIT 2>/dev/null || true

HIGH_KB=$((60 * 1024 * 1024)) # 60 GiB free, in 1K-blocks as reported by df -Pk

pass=0
fail=0

assert_eq() {
    local name="$1" expected="$2" actual="$3"
    if [[ "$expected" == "$actual" ]]; then
        pass=$((pass + 1)); printf 'ok - %s\n' "$name"
    else
        fail=$((fail + 1)); printf 'not ok - %s (expected [%s], got [%s])\n' "$name" "$expected" "$actual"
    fi
}

assert_contains() {
    local name="$1" file="$2" needle="$3"
    if [[ -f "$file" ]] && grep -Fq -- "$needle" "$file"; then
        pass=$((pass + 1)); printf 'ok - %s\n' "$name"
    else
        fail=$((fail + 1)); printf 'not ok - %s (missing [%s] in %s)\n' "$name" "$needle" "$file"
        [[ -f "$file" ]] && sed 's/^/    | /' "$file"
    fi
}

assert_not_contains() {
    local name="$1" file="$2" needle="$3"
    if [[ ! -f "$file" ]] || ! grep -Fq -- "$needle" "$file"; then
        pass=$((pass + 1)); printf 'ok - %s\n' "$name"
    else
        fail=$((fail + 1)); printf 'not ok - %s (unexpected [%s] in %s)\n' "$name" "$needle" "$file"
        sed 's/^/    | /' "$file"
    fi
}

make_mocks() {
    local dir="$1"
    mkdir -p "$dir"
    cat > "$dir/cargo" <<'EOF'
#!/usr/bin/env bash
printf 'cargo:%s\n' "$*" >> "${MOCK_LOG:?}"
printf 'mock cargo %s\n' "$*"
exit "${MOCK_CARGO_EXIT:-0}"
EOF
    cat > "$dir/rustfmt" <<'EOF'
#!/usr/bin/env bash
printf 'rustfmt:%s\n' "$*" >> "${MOCK_LOG:?}"
printf 'mock rustfmt %s\n' "$*"
exit "${MOCK_RUSTFMT_EXIT:-0}"
EOF
    cat > "$dir/rust-cache" <<'EOF'
#!/usr/bin/env bash
printf 'rust-cache:%s\n' "$*" >> "${MOCK_LOG:?}"
if [[ "${MOCK_DISK_RECOVER:-0}" == "1" ]]; then
    if [[ -n "${SWAL_TEST_FREE_KB:-}" && -f "$SWAL_TEST_FREE_KB" ]]; then
        printf '62914560\n' > "$SWAL_TEST_FREE_KB"
    fi
    if [[ -n "${SWAL_TEST_FREE_PCT:-}" && -f "$SWAL_TEST_FREE_PCT" ]]; then
        printf '50\n' > "$SWAL_TEST_FREE_PCT"
    fi
fi
exit 0
EOF
    chmod +x "$dir/cargo" "$dir/rustfmt" "$dir/rust-cache"
}

make_fake_repo() {
    local dir="$1"
    mkdir -p "$dir/scripts"
    cp "$MAIN_SCRIPT" "$dir/scripts/cargo-agent.sh"
    chmod +x "$dir/scripts/cargo-agent.sh"
    (
        cd "$dir" || exit 1
        git init -q
        git config user.email "cargo-agent-test@example.invalid"
        git config user.name "cargo-agent-test"
        printf 'fn main() {}\n' > keep.rs
        git add .
        git commit -qm init --no-verify >/dev/null
    )
}

# ── 1. Disk OK: preflight passes and the mock cargo runs ─────────────────────
work="$ROOT/case1-ok"
mkdir -p "$work/home" "$work/tmp" "$work/locks"
make_mocks "$work/bin"
: > "$work/mock.log"
(
    export PATH="$work/bin:$ORIG_PATH" HOME="$work/home" TMPDIR="$work/tmp"
    export MOCK_LOG="$work/mock.log" MOCK_DISK_RECOVER=0
    export SWAL_RUST_CACHE_BIN="$work/bin/rust-cache"
    export SWAL_DISK_CHECK_PATH="$work/home"
    export SWAL_TEST_FREE_KB="$HIGH_KB" SWAL_TEST_FREE_PCT=50
    export SWAL_MIN_FREE_GB=30 SWAL_MIN_FREE_PCT=15
    export SWAL_BUILD_LOCK_DIR="$work/locks"
    bash "$MAIN_SCRIPT" check >"$work/out" 2>"$work/err"
    printf '%s' "$?" > "$work/rc"
)
assert_eq "disk ok: exit 0" "0" "$(cat "$work/rc")"
assert_contains "disk ok: cargo runs" "$work/mock.log" "cargo:check"
assert_contains "disk ok: OK line" "$work/out" "OK: check"
assert_not_contains "disk ok: no rust-cache gc" "$work/mock.log" "rust-cache:"

# ── 2a. Disk low, gc recovers: re-measure passes and cargo runs ──────────────
work="$ROOT/case2-gc-recovers"
mkdir -p "$work/home" "$work/tmp" "$work/locks"
make_mocks "$work/bin"
: > "$work/mock.log"
printf '1024\n' > "$work/free_kb.txt"
printf '1\n' > "$work/free_pct.txt"
(
    export PATH="$work/bin:$ORIG_PATH" HOME="$work/home" TMPDIR="$work/tmp"
    export MOCK_LOG="$work/mock.log" MOCK_DISK_RECOVER=1
    export SWAL_RUST_CACHE_BIN="$work/bin/rust-cache"
    export SWAL_DISK_CHECK_PATH="$work/home"
    export SWAL_TEST_FREE_KB="$work/free_kb.txt" SWAL_TEST_FREE_PCT="$work/free_pct.txt"
    export SWAL_MIN_FREE_GB=30 SWAL_MIN_FREE_PCT=15
    export SWAL_BUILD_LOCK_DIR="$work/locks"
    bash "$MAIN_SCRIPT" check >"$work/out" 2>"$work/err"
    printf '%s' "$?" > "$work/rc"
)
assert_eq "disk low + gc recovers: exit 0" "0" "$(cat "$work/rc")"
assert_contains "disk low + gc recovers: gc --need 50" "$work/mock.log" "rust-cache:gc --need 50"
assert_contains "disk low + gc recovers: cargo runs after gc" "$work/mock.log" "cargo:check"

# ── 2b. Disk low, gc does not recover: abort 28 without invoking cargo ───────
work="$ROOT/case2b-gc-fails"
mkdir -p "$work/home" "$work/tmp" "$work/locks"
make_mocks "$work/bin"
: > "$work/mock.log"
printf '1024\n' > "$work/free_kb.txt"
printf '1\n' > "$work/free_pct.txt"
(
    export PATH="$work/bin:$ORIG_PATH" HOME="$work/home" TMPDIR="$work/tmp"
    export MOCK_LOG="$work/mock.log" MOCK_DISK_RECOVER=0
    export SWAL_RUST_CACHE_BIN="$work/bin/rust-cache"
    export SWAL_DISK_CHECK_PATH="$work/home"
    export SWAL_TEST_FREE_KB="$work/free_kb.txt" SWAL_TEST_FREE_PCT="$work/free_pct.txt"
    export SWAL_MIN_FREE_GB=30 SWAL_MIN_FREE_PCT=15
    export SWAL_BUILD_LOCK_DIR="$work/locks"
    bash "$MAIN_SCRIPT" check >"$work/out" 2>"$work/err"
    printf '%s' "$?" > "$work/rc"
)
assert_eq "disk low persists: exit 28" "28" "$(cat "$work/rc")"
assert_contains "disk low persists: FAIL message" "$work/err" "FAIL: disk preflight"
assert_contains "disk low persists: gc attempted" "$work/mock.log" "rust-cache:gc --need 50"
assert_not_contains "disk low persists: cargo never invoked" "$work/mock.log" "cargo:"

# ── 2c. SWAL_SKIP_DISK_GC=1: no gc attempt, still abort 28 ───────────────────
work="$ROOT/case2c-skip-gc"
mkdir -p "$work/home" "$work/tmp" "$work/locks"
make_mocks "$work/bin"
: > "$work/mock.log"
(
    export PATH="$work/bin:$ORIG_PATH" HOME="$work/home" TMPDIR="$work/tmp"
    export MOCK_LOG="$work/mock.log" MOCK_DISK_RECOVER=1
    export SWAL_RUST_CACHE_BIN="$work/bin/rust-cache" SWAL_SKIP_DISK_GC=1
    export SWAL_DISK_CHECK_PATH="$work/home"
    export SWAL_TEST_FREE_KB=1024 SWAL_TEST_FREE_PCT=1
    export SWAL_MIN_FREE_GB=30 SWAL_MIN_FREE_PCT=15
    export SWAL_BUILD_LOCK_DIR="$work/locks"
    bash "$MAIN_SCRIPT" test >"$work/out" 2>"$work/err"
    printf '%s' "$?" > "$work/rc"
)
assert_eq "skip gc: exit 28" "28" "$(cat "$work/rc")"
assert_not_contains "skip gc: no rust-cache gc" "$work/mock.log" "rust-cache:"
assert_not_contains "skip gc: cargo never invoked" "$work/mock.log" "cargo:"

# ── 2d. Low disk must not block --help or pure fmt ───────────────────────────
work="$ROOT/case2d-not-blocked"
mkdir -p "$work/home" "$work/tmp" "$work/locks"
make_mocks "$work/bin"
: > "$work/mock.log"
(
    export PATH="$work/bin:$ORIG_PATH" HOME="$work/home" TMPDIR="$work/tmp"
    export MOCK_LOG="$work/mock.log" MOCK_DISK_RECOVER=0
    export SWAL_RUST_CACHE_BIN="$work/bin/rust-cache"
    export SWAL_DISK_CHECK_PATH="$work/home"
    export SWAL_TEST_FREE_KB=1024 SWAL_TEST_FREE_PCT=1
    export SWAL_MIN_FREE_GB=30 SWAL_MIN_FREE_PCT=15
    export SWAL_BUILD_LOCK_DIR="$work/locks"
    bash "$MAIN_SCRIPT" --help >"$work/out-help" 2>"$work/err-help"
    printf '%s' "$?" > "$work/rc-help"
    bash "$MAIN_SCRIPT" fmt >"$work/out-fmt" 2>"$work/err-fmt"
    printf '%s' "$?" > "$work/rc-fmt"
)
assert_eq "low disk: --help exit 0" "0" "$(cat "$work/rc-help")"
assert_contains "low disk: --help documents fmt-diff" "$work/out-help" "fmt-diff [--check|--fix]"
assert_contains "low disk: --help documents SWAL_MIN_FREE_GB" "$work/out-help" "SWAL_MIN_FREE_GB"
assert_eq "low disk: pure fmt exit 0" "0" "$(cat "$work/rc-fmt")"
assert_contains "low disk: pure fmt runs cargo fmt" "$work/mock.log" "cargo:fmt"
assert_not_contains "low disk: help/fmt never trigger gc" "$work/mock.log" "rust-cache:"

# ── 3. EXIT sentinel in log with SWAL_KEEP_LOGS=1 ────────────────────────────
work="$ROOT/case3-sentinel"
mkdir -p "$work/home" "$work/tmp" "$work/locks"
make_mocks "$work/bin"
: > "$work/mock.log"
(
    export PATH="$work/bin:$ORIG_PATH" HOME="$work/home" TMPDIR="$work/tmp"
    export MOCK_LOG="$work/mock.log" MOCK_DISK_RECOVER=0
    export SWAL_RUST_CACHE_BIN="$work/bin/rust-cache"
    export SWAL_DISK_CHECK_PATH="$work/home"
    export SWAL_TEST_FREE_KB="$HIGH_KB" SWAL_TEST_FREE_PCT=50
    export SWAL_MIN_FREE_GB=30 SWAL_MIN_FREE_PCT=15
    export SWAL_BUILD_LOCK_DIR="$work/locks" SWAL_KEEP_LOGS=1
    MOCK_CARGO_EXIT=0 bash "$MAIN_SCRIPT" check >"$work/out0" 2>"$work/err0"
    printf '%s' "$?" > "$work/rc0"
    MOCK_CARGO_EXIT=1 bash "$MAIN_SCRIPT" check >"$work/out1" 2>"$work/err1"
    printf '%s' "$?" > "$work/rc1"
)
assert_eq "sentinel: success exit 0" "0" "$(cat "$work/rc0")"
assert_eq "sentinel: failure exit propagates 1" "1" "$(cat "$work/rc1")"
log_count="$(find "$work/tmp" -maxdepth 1 -name 'cargo-agent-check.*.log' | wc -l | tr -d ' ')"
assert_eq "sentinel: SWAL_KEEP_LOGS=1 keeps both logs" "2" "$log_count"
if grep -Fxq 'EXIT:0' "$work"/tmp/cargo-agent-check.*.log; then
    pass=$((pass + 1)); printf 'ok - sentinel: EXIT:0 written to log\n'
else
    fail=$((fail + 1)); printf 'not ok - sentinel: EXIT:0 written to log\n'
fi
if grep -Fxq 'EXIT:1' "$work"/tmp/cargo-agent-check.*.log; then
    pass=$((pass + 1)); printf 'ok - sentinel: EXIT:1 written to log\n'
else
    fail=$((fail + 1)); printf 'not ok - sentinel: EXIT:1 written to log\n'
fi

# ── 3b. Without SWAL_KEEP_LOGS, a successful log is deleted ──────────────────
work="$ROOT/case3b-log-deleted"
mkdir -p "$work/home" "$work/tmp" "$work/locks"
make_mocks "$work/bin"
: > "$work/mock.log"
(
    export PATH="$work/bin:$ORIG_PATH" HOME="$work/home" TMPDIR="$work/tmp"
    export MOCK_LOG="$work/mock.log" MOCK_DISK_RECOVER=0
    export SWAL_RUST_CACHE_BIN="$work/bin/rust-cache"
    export SWAL_DISK_CHECK_PATH="$work/home"
    export SWAL_TEST_FREE_KB="$HIGH_KB" SWAL_TEST_FREE_PCT=50
    export SWAL_MIN_FREE_GB=30 SWAL_MIN_FREE_PCT=15
    export SWAL_BUILD_LOCK_DIR="$work/locks"
    unset SWAL_KEEP_LOGS
    bash "$MAIN_SCRIPT" check >"$work/out" 2>"$work/err"
    printf '%s' "$?" > "$work/rc"
)
assert_eq "log deleted on success: exit 0" "0" "$(cat "$work/rc")"
log_count="$(find "$work/tmp" -maxdepth 1 -name 'cargo-agent-check.*.log' | wc -l | tr -d ' ')"
assert_eq "log deleted on success without SWAL_KEEP_LOGS" "0" "$log_count"

# ── 4a. fmt-diff with 0 touched .rs files: OK, formatter never runs ──────────
work="$ROOT/case4a-fmt-diff-zero"
mkdir -p "$work/home" "$work/tmp"
make_mocks "$work/bin"
: > "$work/mock.log"
make_fake_repo "$work/repo"
(
    export PATH="$work/bin:$ORIG_PATH" HOME="$work/home" TMPDIR="$work/tmp"
    export MOCK_LOG="$work/mock.log" SWAL_FMT_BASE=HEAD
    bash "$work/repo/scripts/cargo-agent.sh" fmt-diff >"$work/out" 2>"$work/err"
    printf '%s' "$?" > "$work/rc"
)
assert_eq "fmt-diff 0 files: exit 0" "0" "$(cat "$work/rc")"
assert_contains "fmt-diff 0 files: OK line" "$work/out" "OK: fmt-diff (0 files)"
assert_not_contains "fmt-diff 0 files: rustfmt never runs" "$work/mock.log" "rustfmt:"
assert_eq "fmt-diff 0 files: repo untouched" "" "$(git -C "$work/repo" status --porcelain)"

# ── 4b. fmt-diff with 1 modified .rs: only that file reaches rustfmt ─────────
work="$ROOT/case4b-fmt-diff-one"
mkdir -p "$work/home" "$work/tmp"
make_mocks "$work/bin"
: > "$work/mock.log"
make_fake_repo "$work/repo"
printf '// changed\nfn main() {}\n' > "$work/repo/keep.rs"
printf 'not rust\n' > "$work/repo/notes.txt"
(
    export PATH="$work/bin:$ORIG_PATH" HOME="$work/home" TMPDIR="$work/tmp"
    export MOCK_LOG="$work/mock.log" SWAL_FMT_BASE=HEAD
    bash "$work/repo/scripts/cargo-agent.sh" fmt-diff >"$work/out" 2>"$work/err"
    printf '%s' "$?" > "$work/rc"
)
assert_eq "fmt-diff 1 file: exit 0" "0" "$(cat "$work/rc")"
assert_contains "fmt-diff 1 file: OK line" "$work/out" "OK: fmt-diff (1 files)"
assert_contains "fmt-diff 1 file: rustfmt --check gets only keep.rs" "$work/mock.log" "rustfmt:--edition 2021 --check keep.rs"
assert_not_contains "fmt-diff 1 file: non-.rs untracked ignored" "$work/mock.log" "notes.txt"

# --fix applies without --check, still only the touched .rs file.
: > "$work/mock.log"
(
    export PATH="$work/bin:$ORIG_PATH" HOME="$work/home" TMPDIR="$work/tmp"
    export MOCK_LOG="$work/mock.log" SWAL_FMT_BASE=HEAD
    bash "$work/repo/scripts/cargo-agent.sh" fmt-diff --fix >"$work/out-fix" 2>"$work/err-fix"
    printf '%s' "$?" > "$work/rc-fix"
)
assert_eq "fmt-diff --fix 1 file: exit 0" "0" "$(cat "$work/rc-fix")"
assert_contains "fmt-diff --fix: rustfmt gets keep.rs without --check" "$work/mock.log" "rustfmt:--edition 2021 keep.rs"
assert_not_contains "fmt-diff --fix: no --check flag" "$work/mock.log" "--check"

printf '\n%d passed, %d failed\n' "$pass" "$fail"
if [[ $fail -eq 0 ]]; then
    exit 0
fi
exit 1
