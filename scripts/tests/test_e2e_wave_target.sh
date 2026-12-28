#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

# Create mock cargo binary that records arguments and emits scripted output/exit code.
MOCK_CARGO="$TMP_DIR/mock-cargo"
cat > "$MOCK_CARGO" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" > "$MOCK_ARGS_FILE"
printf '%b\n' "${MOCK_OUTPUT:-}"
exit "${MOCK_EXIT:-0}"
EOF
chmod +x "$MOCK_CARGO"

# Create dummy archive files.
BASE_ARCHIVE="$TMP_DIR/e2e-ci-safe.tar.zst"
TELECOM_ARCHIVE="$TMP_DIR/e2e-ci-safe-experimental-telecom.tar.zst"
HC_ARCHIVE="$TMP_DIR/e2e-ci-safe-experimental-humanchallenge.tar.zst"
PG_ARCHIVE="$TMP_DIR/e2e-ci-safe-postgres.tar.zst"
: > "$BASE_ARCHIVE"
: > "$TELECOM_ARCHIVE"
: > "$HC_ARCHIVE"
: > "$PG_ARCHIVE"

cd "$TMP_DIR"
# shellcheck source=../e2e-wave-target.sh
source "$REPO_ROOT/scripts/e2e-wave-target.sh"

export CARGO="$MOCK_CARGO"
export MOCK_ARGS_FILE="$TMP_DIR/args.txt"

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

assert_contains() {
  local haystack="$1" needle="$2" msg="$3"
  if [[ "$haystack" != *"$needle"* ]]; then
    fail "$msg (expected '$needle' in '$haystack')"
  fi
}

echo "1. Fallback cargo test mode (no archive configured)"
unset E2E_ARCHIVE_FILE E2E_ARCHIVE_EXPERIMENTAL_TELECOM E2E_ARCHIVE_EXPERIMENTAL_HUMANCHALLENGE E2E_ARCHIVE_POSTGRES
MOCK_EXIT=0 MOCK_OUTPUT="running 3 tests\ntest result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out" \
  run_wave_target server_e2e 240 ci-safe >/dev/null
args="$(cat "$MOCK_ARGS_FILE")"
assert_contains "$args" "test --package xavier --features ci-safe --test suite_10 -- --test-threads=1 server_e2e::" "fallback args"

echo "2. Fallback cargo test mode appends extra feature"
MOCK_EXIT=0 MOCK_OUTPUT="running 2 tests\ntest result: ok. 2 passed; 0 failed; 0 ignored" \
  run_wave_target profile_vault_e2e 240 ci-safe >/dev/null
args="$(cat "$MOCK_ARGS_FILE")"
assert_contains "$args" "--features ci-safe,postgres --test suite_08 -- --test-threads=1 profile_vault_e2e::" "fallback extra feature"

echo "3. Archive mode for grouped target"
export E2E_ARCHIVE_FILE="$BASE_ARCHIVE"
MOCK_EXIT=0 MOCK_OUTPUT="    Summary [   0.420s] 4 tests run: 4 passed, 0 skipped" \
  run_wave_target server_e2e 240 ci-safe >/dev/null
args="$(cat "$MOCK_ARGS_FILE")"
assert_contains "$args" "nextest run --archive-file $BASE_ARCHIVE --workspace-remap . --extract-to . --extract-overwrite --no-fail-fast --no-tests=pass --color never -E binary(=suite_10) & test(/^server_e2e::/) --test-threads=1" "grouped nextest args"

echo "4. Archive mode for standalone target"
MOCK_EXIT=0 MOCK_OUTPUT="    Summary [   0.150s] 1 test run: 1 passed, 0 skipped" \
  run_wave_target mcp_session_edge_test 240 ci-safe >/dev/null
args="$(cat "$MOCK_ARGS_FILE")"
assert_contains "$args" "-E binary(=mcp_session_edge_test) --test-threads=1" "standalone nextest args"

echo "5. Archive mode handles ANSI-colored summary output"
MOCK_EXIT=0 MOCK_OUTPUT="    \x1b[1;32mSummary\x1b[0m [   0.300s] \x1b[1m2\x1b[0m tests run: \x1b[1;32m2\x1b[0m passed, 0 skipped" \
  run_wave_target server_e2e 240 ci-safe >/dev/null

echo "6. Archive mode selects companion archives for extra-feature targets"
export E2E_ARCHIVE_EXPERIMENTAL_TELECOM="$TELECOM_ARCHIVE"
export E2E_ARCHIVE_EXPERIMENTAL_HUMANCHALLENGE="$HC_ARCHIVE"
export E2E_ARCHIVE_POSTGRES="$PG_ARCHIVE"

MOCK_EXIT=0 MOCK_OUTPUT="    Summary [   0.100s] 2 tests run: 2 passed, 0 skipped" \
  run_wave_target telecom_file_transfer_e2e_test 240 ci-safe >/dev/null
assert_contains "$(cat "$MOCK_ARGS_FILE")" "--archive-file $TELECOM_ARCHIVE" "telecom archive"

MOCK_EXIT=0 MOCK_OUTPUT="    Summary [   0.100s] 2 tests run: 2 passed, 0 skipped" \
  run_wave_target test_hc_e2e 240 ci-safe >/dev/null
assert_contains "$(cat "$MOCK_ARGS_FILE")" "--archive-file $HC_ARCHIVE" "humanchallenge archive"

MOCK_EXIT=0 MOCK_OUTPUT="    Summary [   0.100s] 2 tests run: 2 passed, 0 skipped" \
  run_wave_target profile_vault_e2e 240 ci-safe >/dev/null
assert_contains "$(cat "$MOCK_ARGS_FILE")" "--archive-file $PG_ARCHIVE" "postgres archive"

echo "7. Archive mode fails fast when companion archive env var is unset"
unset E2E_ARCHIVE_POSTGRES
if MOCK_EXIT=0 MOCK_OUTPUT="" run_wave_target profile_vault_e2e 240 ci-safe >/dev/null 2>&1; then
  fail "expected failure when E2E_ARCHIVE_POSTGRES is unset under archive mode"
fi
export E2E_ARCHIVE_POSTGRES="$PG_ARCHIVE"

echo "8. Archive mode fails fast when archive file does not exist"
if E2E_ARCHIVE_FILE="$TMP_DIR/missing.tar.zst" MOCK_EXIT=0 MOCK_OUTPUT="" \
    run_wave_target server_e2e 240 ci-safe >/dev/null 2>&1; then
  fail "expected failure for missing archive file"
fi

echo "9. Archive mode allows zero-test targets in E2E_ZERO_TEST_ALLOWLIST"
for allowed_target in quick_embed_test tui_screenshot_e2e e2e_chat_local; do
  MOCK_EXIT=0 MOCK_OUTPUT="    Summary [   0.000s] 0 tests run: 0 passed, 1 skipped" \
    run_wave_target "$allowed_target" 240 ci-safe >/dev/null
done

echo "10. Archive mode rejects zero-test target not in allowlist"
if MOCK_EXIT=0 MOCK_OUTPUT="    Summary [   0.000s] 0 tests run: 0 passed, 0 skipped" \
    run_wave_target server_e2e 240 ci-safe >/dev/null 2>&1; then
  fail "expected failure for non-allowlisted zero-test target"
fi

echo "11. Archive mode rejects missing summary line"
if MOCK_EXIT=0 MOCK_OUTPUT="unexpected output without summary" \
    run_wave_target server_e2e 240 ci-safe >/dev/null 2>&1; then
  fail "expected failure when summary line is missing"
fi

echo "12. Archive mode propagates non-zero exit code"
set +e
MOCK_EXIT=100 MOCK_OUTPUT="    Summary [   0.100s] 2 tests run: 1 passed, 1 failed, 0 skipped" \
  run_wave_target server_e2e 240 ci-safe >/dev/null 2>&1
rc=$?
set -e
if [ "$rc" -ne 100 ]; then
  fail "expected exit code 100, got $rc"
fi

echo "All e2e-wave-target.sh tests passed"
