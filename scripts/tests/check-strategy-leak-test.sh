#!/usr/bin/env bash
# check-strategy-leak-test.sh — hermetic self-test for scripts/check-strategy-leak.sh.
#
# Creates temporary git repositories with synthetic fixtures constructed dynamically
# (so this test file itself never contains literal PII patterns) and verifies:
#   - clean repos pass in full and --staged modes
#   - single-backslash Windows personal paths are blocked
#   - lowercase Windows drive letters are blocked case-insensitively
#   - WSL mount and Linux user-home personal paths are blocked
#   - non-doc locations (scripts/, src/, .gitcore/, CHANGELOG.md) are scanned for PII
#   - --staged mode blocks staged files with personal paths outside docs/
#   - scripts/check-strategy-leak.sh itself is allowlisted and does not self-trigger
set -euo pipefail

unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_PREFIX

ROOT="$(git -C "$(dirname -- "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
SCANNER="$ROOT/scripts/check-strategy-leak.sh"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/check-strategy-leak-test.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

CHECKS=0
ok() { CHECKS=$((CHECKS + 1)); }
fail() {
    echo "FAILED: $1" >&2
    shift
    [ $# -eq 0 ] || printf '%s\n' "$@" >&2
    exit 1
}

init_repo() {
    local dir="$1"
    mkdir -p "$dir/scripts" "$dir/src" "$dir/docs" "$dir/.gitcore"
    cp "$SCANNER" "$dir/scripts/check-strategy-leak.sh"
    (
        cd "$dir"
        git init -q
        git config user.email "leak-test@example.invalid"
        git config user.name "leak-test"
        printf '# Clean README\n' > README.md
        printf 'fn main() {}\n' > src/main.rs
        printf '# Clean doc\n' > docs/guide.md
        git add .
        git commit -qm init --no-verify
    )
}

run_expect_pass() {
    local name="$1" dir="$2"
    shift 2
    local out rc=0
    out="$(cd "$dir" && bash scripts/check-strategy-leak.sh "$@" 2>&1)" || rc=$?
    if [ "$rc" -ne 0 ]; then
        fail "$name: expected exit 0, got $rc" "$out"
    fi
    ok
}

run_expect_fail() {
    local name="$1" dir="$2" expect_path="$3"
    shift 3
    local out rc=0
    out="$(cd "$dir" && bash scripts/check-strategy-leak.sh "$@" 2>&1)" || rc=$?
    if [ "$rc" -eq 0 ]; then
        fail "$name: expected non-zero exit, got 0" "$out"
    fi
    if ! printf '%s\n' "$out" | grep -Fq "$expect_path"; then
        fail "$name: output did not mention $expect_path" "$out"
    fi
    ok
}

# Build synthetic PII strings dynamically so this script does not match PII_RE.
BS='\'
WIN_USER="C:${BS}Users${BS}be""lal${BS}project${BS}main.rs"
WIN_SWAL="E:${BS}proyec""tosSWAL${BS}xavier"
WIN_SWAL_LOWER="e:${BS}proyec""tosSWAL${BS}gestalt"
WIN_SCRIPTS="E:${BS}scripts-""python${BS}xavier"
WSL_MNT="/mnt/""e/proyectosSWAL/xavier"
HOME_JULES="/home/""jules/self_created_tools/audit.py"
HOME_BELAL="/home/""belal/.local/bin/rust-cache"

# 1. Clean repo (including check-strategy-leak.sh itself) passes in full and --staged modes.
R_CLEAN="$TMP/clean"
init_repo "$R_CLEAN"
run_expect_pass "clean repo full scan (self allowlisted)" "$R_CLEAN"
(
    cd "$R_CLEAN"
    printf 'pub const OK: &str = "/home/alice/project";\n' > src/clean.rs
    git add src/clean.rs
)
run_expect_pass "clean staged commit passes" "$R_CLEAN" --staged

# 2. Single-backslash Windows paths in docs/ and scripts/ are caught.
R_WIN="$TMP/win-paths"
init_repo "$R_WIN"
printf 'path: %s\n' "$WIN_USER" > "$R_WIN/docs/guide.md"
run_expect_fail "single-backslash Windows user path in docs/" "$R_WIN" "docs/guide.md"

printf 'echo "%s"\n' "$WIN_SWAL" > "$R_WIN/scripts/run.ps1"
(cd "$R_WIN" && git checkout -- docs/guide.md && git add scripts/run.ps1)
run_expect_fail "single-backslash Windows SWAL path in scripts/" "$R_WIN" "scripts/run.ps1"

printf 'root=%s\n' "$WIN_SCRIPTS" > "$R_WIN/scripts/run.ps1"
run_expect_fail "single-backslash Windows scripts path in scripts/" "$R_WIN" "scripts/run.ps1"

# 3. Lowercase drive letter is caught case-insensitively.
R_LOWER="$TMP/win-lower"
init_repo "$R_LOWER"
printf 'cd %s\n' "$WIN_SWAL_LOWER" > "$R_LOWER/scripts/start.ps1"
run_expect_fail "lowercase Windows drive path in scripts/" "$R_LOWER" "scripts/start.ps1"

# 4. WSL mount and Linux user-home paths in non-doc paths (scripts/, CHANGELOG.md, src/, .gitcore/).
R_LINUX="$TMP/linux-paths"
init_repo "$R_LINUX"
printf 'wsl cd %s\n' "$WSL_MNT" > "$R_LINUX/scripts/sync.ps1"
run_expect_fail "WSL mount path in scripts/" "$R_LINUX" "scripts/sync.ps1"

rm -f "$R_LINUX/scripts/sync.ps1"
printf 'python3 %s\n' "$HOME_JULES" > "$R_LINUX/CHANGELOG.md"
run_expect_fail "Linux agent home path in CHANGELOG.md" "$R_LINUX" "CHANGELOG.md"

rm -f "$R_LINUX/CHANGELOG.md"
printf 'const P: &str = "%s";\n' "$HOME_BELAL" > "$R_LINUX/src/leak.rs"
run_expect_fail "Linux user home path in src/" "$R_LINUX" "src/leak.rs"

rm -f "$R_LINUX/src/leak.rs"
printf 'root: %s\n' "$WIN_SWAL" > "$R_LINUX/.gitcore/note.md"
run_expect_fail "personal path in .gitcore/" "$R_LINUX" ".gitcore/note.md"

# 5. --staged mode blocks staged non-doc files with personal paths.
R_STAGED="$TMP/staged"
init_repo "$R_STAGED"
printf 'const LEAK: &str = "%s";\n' "$HOME_BELAL" > "$R_STAGED/src/staged_leak.rs"
(cd "$R_STAGED" && git add src/staged_leak.rs)
run_expect_fail "--staged blocks personal path in src/" "$R_STAGED" "src/staged_leak.rs" --staged

printf '✅ check-strategy-leak-test: %d checks passed\n' "$CHECKS"
