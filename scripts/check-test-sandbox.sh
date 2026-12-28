#!/usr/bin/env bash
# Fails if any integration-test or bench crate root omits `isolate_test_process!`.
# Shared by `.github/workflows/ci.yml`, `scripts/ci-fast.sh`, and `scripts/check-test-writes.sh`.
set -euo pipefail
shopt -s nullglob

ROOT="$(git -C "$(dirname -- "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
cd "$ROOT"

files=(
  tests/*.rs
  benches/*.rs
  crates/*/tests/*.rs
  code-graph/tests/*.rs
)

if [ "${#files[@]}" -eq 0 ]; then
  echo "OK: no test/bench crate roots found"
  exit 0
fi

missing="$(grep -L 'isolate_test_process!' "${files[@]}" || true)"
if [ -n "$missing" ]; then
  if [ "${GITHUB_ACTIONS:-}" = "true" ]; then
    echo "::error::missing isolate_test_process!(); in: $missing" >&2
  else
    echo "FAIL: missing isolate_test_process!(); in:" >&2
    echo "$missing" >&2
  fi
  exit 1
fi

echo "OK: all ${#files[@]} test/bench crate roots are sandboxed"
