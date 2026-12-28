#!/usr/bin/env bash
# Sourced by every segmented E2E wave; callers aggregate failures for the gate.

E2E_WAVE_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=xavier-test-target.sh
source "$E2E_WAVE_DIR/xavier-test-target.sh"

# Explicit zero-test allowlist. Empty by default: add an exact target name only
# with a comment explaining why executing no tests is intentional.
E2E_ZERO_TEST_ALLOWLIST=(
  # gated on the `local-gllm` feature, which the E2E waves do not build (needs a local model).
  quick_embed_test
  # whole file is behind cfg(feature = "ratatui") (cli-interactive), not part of ci-safe.
  tui_screenshot_e2e
  # its only test is #[ignore] (needs a local chat model); reports 0 passed, 1 ignored.
  e2e_chat_local
)

run_wave_target() {
  local target="$1" target_timeout="$2" features="$3"
  local log="${target}.log" allowed status suite filter
  local -a filter_args=() cargo_cmd=()

  read -r -a cargo_cmd <<< "${CARGO:-cargo}"

  local extra_feature archive_file="" archive_env=""
  case "$target" in
    telecom_agent_fallback_test|telecom_concurrency_stress_test|telecom_file_transfer_e2e_test|telecom_packet_fuzz_test|telecom_simulation_test)
      extra_feature=experimental-telecom
      archive_env=E2E_ARCHIVE_EXPERIMENTAL_TELECOM
      archive_file="${E2E_ARCHIVE_EXPERIMENTAL_TELECOM:-}"
      ;;
    test_hc_e2e|test_humanchallenge)
      extra_feature=experimental-humanchallenge
      archive_env=E2E_ARCHIVE_EXPERIMENTAL_HUMANCHALLENGE
      archive_file="${E2E_ARCHIVE_EXPERIMENTAL_HUMANCHALLENGE:-}"
      ;;
    profile_vault_e2e)
      extra_feature=postgres
      archive_env=E2E_ARCHIVE_POSTGRES
      archive_file="${E2E_ARCHIVE_POSTGRES:-}"
      ;;
    *)
      extra_feature=
      archive_file="${E2E_ARCHIVE_FILE:-}"
      ;;
  esac

  if [ -n "$extra_feature" ] && [ -z "$archive_file" ] && [ -n "${E2E_ARCHIVE_FILE:-}" ]; then
    echo "::error::$target requires companion archive for feature $extra_feature (set $archive_env)"
    return 1
  fi

  if [ -n "$extra_feature" ] && [ -z "$archive_file" ]; then
    features+=",$extra_feature"
    # The ci-safe warmup does not compile this feature combination.
    target_timeout=$((target_timeout + 600))
  fi

  # $target keeps its old name for logs and messages; the resolver maps it to
  # the grouped suite binary and to the name filter inside that suite.
  if ! suite="$(xavier_test_suite "$target")"; then
    echo "::error::$target does not resolve to a test suite"
    return 1
  fi
  filter="$(xavier_test_filter "$target")"
  if [ -n "$filter" ]; then
    filter_args=("$filter")
  fi

  if [ -n "$archive_file" ]; then
    if [ ! -f "$archive_file" ]; then
      echo "::error::nextest archive not found for $target: $archive_file"
      return 1
    fi

    local nextest_filter="binary(=$suite)"
    if [ -n "$filter" ]; then
      nextest_filter+=" & test(/^${filter}/)"
    fi

    # Extract into the workspace root so tests using env!("CARGO_BIN_EXE_xavier")
    # resolve $GITHUB_WORKSPACE/target/debug/xavier, matching ci.yml.
    timeout -k 15 "$target_timeout" "${cargo_cmd[@]}" nextest run \
      --archive-file "$archive_file" \
      --workspace-remap . \
      --extract-to . \
      --extract-overwrite \
      --no-fail-fast \
      --no-tests=pass \
      --color never \
      -E "$nextest_filter" \
      --test-threads=1 > "$log" 2>&1
    status=$?
    tail -20 "$log"
    if [ "$status" -ne 0 ]; then
      return "$status"
    fi

    local clean_log
    clean_log="$(sed -E $'s/\x1b\\[[0-9;]*[A-Za-z]//g' "$log")"
    if grep -Eq 'Summary \[[^]]+\] 0 tests? run:|Summary \[[^]]+\] [0-9]+ tests? run: 0 passed' <<< "$clean_log"; then
      for allowed in "${E2E_ZERO_TEST_ALLOWLIST[@]}"; do
        if [ "$target" = "$allowed" ]; then
          echo "Zero tests explicitly allowed: $target"
          return 0
        fi
      done
      echo "::error::$target executed zero passing tests (see $log)"
      return 1
    fi
    if ! grep -Eq 'Summary \[[^]]+\] [1-9][0-9]* tests? run: [1-9][0-9]* passed' <<< "$clean_log"; then
      echo "::error::$target did not report a passing test count (see $log)"
      return 1
    fi
    return 0
  fi

  # Keep the complete output: a trailing diagnostic must not hide a zero count.
  timeout -k 15 "$target_timeout" "${cargo_cmd[@]}" test --package xavier --features "$features" \
    --test "$suite" -- --test-threads=1 ${filter_args[@]+"${filter_args[@]}"} > "$log" 2>&1
  status=$?
  tail -20 "$log"
  if [ "$status" -ne 0 ]; then
    return "$status"
  fi

  if grep -Eq 'running 0 tests|test result:.* 0 passed;' "$log"; then
    for allowed in "${E2E_ZERO_TEST_ALLOWLIST[@]}"; do
      if [ "$target" = "$allowed" ]; then
        echo "Zero tests explicitly allowed: $target"
        return 0
      fi
    done
    echo "::error::$target executed zero passing tests (see $log)"
    return 1
  fi
  if ! grep -Eq 'test result:.* [1-9][0-9]* passed;' "$log"; then
    echo "::error::$target did not report a passing test count (see $log)"
    return 1
  fi
}
