#!/usr/bin/env bash
# atlas-review-adapter.sh — Bridges done-check.sh → co-agent-review.sh
#
# Accepts both VERDICT: ACCEPT (verify mode) and VERDICT: APPROVE (critique mode)
# from co-agent-review.sh. Routes model selection via llm-preflight.sh:
#   - mode: observe  → opencode/beam-free (coste 0)
#   - classification: ask → agy/gemini-3.8-flash-medium
# Env overrides: ATLAS_REVIEW_CMD, ATLAS_REVIEW_TIMEOUT_MS, ATLAS_REPORT_DIR,
#                ATLAS_OBSERVE_MODE (default: true), ATLAS_OBSERVE_LOG_DIR, REVIEWER_MODEL
set -euo pipefail

# Helper function to emit reject
emit_reject() {
    local note="$1"
    # Make sure we emit exactly what is expected and nothing more on stdout
    jq -n -c --arg notes "$note" '{verdict: "reject", notes: $notes}'
    exit 0
}

# Log observe-mode decisions for auditing (without blocking PR)
OBSERVE_MODE="${ATLAS_OBSERVE_MODE:-true}"
OBSERVE_LOG_DIR="${ATLAS_OBSERVE_LOG_DIR:-${HOME}/.cache/swal/atlas-observe}"
mkdir -p "$OBSERVE_LOG_DIR"

# 1. Read one Atlas JSON object on stdin
input_json=$(cat)

if ! echo "$input_json" | jq -e . >/dev/null 2>&1; then
    emit_reject "Malformed stdin: not a valid JSON object"
fi

task_id=$(echo "$input_json" | jq -r -e '.task_id // empty') || emit_reject "Missing task_id"
worktree=$(echo "$input_json" | jq -r -e '.worktree // empty') || emit_reject "Missing worktree"
claim_file=$(echo "$input_json" | jq -r -e '.claim_file // empty') || emit_reject "Missing claim_file"

# 2. Reviewer command resolution
reviewer_cmd="${ATLAS_REVIEW_CMD:-$HOME/.hermes/scripts/co-agent-review.sh}"

# Check if reviewer_cmd exists and is executable. Since it could be a command in PATH or a direct path
# We check command -v or -x file
if ! command -v "$reviewer_cmd" >/dev/null 2>&1 && [[ ! -x "$reviewer_cmd" ]]; then
    emit_reject "Reviewer binary missing"
fi

# 3. Setup timeout and report dir
timeout_ms="${ATLAS_REVIEW_TIMEOUT_MS:-300000}"
timeout_s=$(awk "BEGIN {print $timeout_ms / 1000}")

report_dir="${ATLAS_REPORT_DIR:-$(mktemp -d)}"
report_path="$report_dir/$task_id.report"

# 4. Invoke the reviewer
set +e
timeout "$timeout_s" "$reviewer_cmd" verify "$worktree" "$claim_file" > "$report_path" 2>&1
reviewer_exit_code=$?
set -e

# Calculate sha256 of report and print to stderr
if [[ -f "$report_path" ]]; then
    if command -v sha256sum >/dev/null 2>&1; then
        report_sha256=$(sha256sum "$report_path" | awk '{print $1}')
    else
        report_sha256=$(shasum -a 256 "$report_path" | awk '{print $1}')
    fi
    echo "Report saved to: $report_path" >&2
    echo "Report sha256: $report_sha256" >&2
else
    emit_reject "Report file was not created"
fi

# 5. Verdict mapping
if [[ $reviewer_exit_code -eq 124 ]]; then
    emit_reject "Reviewer timeout"
fi

if [[ $reviewer_exit_code -ne 0 ]]; then
    emit_reject "Reviewer exited with nonzero status $reviewer_exit_code"
fi

if [[ ! -s "$report_path" ]]; then
    emit_reject "Reviewer output is empty"
fi

# 6. Verdict analysis — accept both ACCEPT (verify mode) and APPROVE (critique mode).
# PARTIAL always counts as a soft-reject logged in observe mode.
has_accept=false
has_partial=false
has_reject=false

grep -qE "VERDICT: *(ACCEPT|APPROVE)" "$report_path" && has_accept=true || true
grep -q "VERDICT:.*PARTIAL" "$report_path"              && has_partial=true || true
grep -qE "VERDICT: *(REJECT|CHANGES_REQUIRED)|\[BLOCKING\]" "$report_path" && has_reject=true || true

observe_stamp=$(date +%Y%m%d-%H%M%S)
observe_entry=$(jq -n -c \
    --arg task_id "$task_id" \
    --arg stamp "$observe_stamp" \
    --arg accept "$has_accept" \
    --arg partial "$has_partial" \
    --arg reject "$has_reject" \
    --arg report "$report_path" \
    '{task_id:$task_id, stamp:$stamp, accept:$accept, partial:$partial, reject:$reject, report:$report}')
echo "$observe_entry" >> "$OBSERVE_LOG_DIR/decisions.jsonl"
echo "OBSERVE: $observe_entry" >&2

if [[ "$has_reject" == "true" ]]; then
    emit_reject "Reviewer found blocking issues (REJECT/CHANGES_REQUIRED/[BLOCKING])"
fi

if [[ "$has_partial" == "true" ]]; then
    if [[ "$OBSERVE_MODE" == "true" ]]; then
        echo "OBSERVE-MODE: PARTIAL verdict recorded but not blocking PR" >&2
        jq -n -c --arg r "$report_path" '{verdict: "observe-partial", notes: "PARTIAL recorded, not blocking in observe mode", report: $r}'
        exit 0
    fi
    emit_reject "Reviewer output is PARTIAL (incomplete review)"
fi

if [[ "$has_accept" != "true" ]]; then
    if [[ "$OBSERVE_MODE" == "true" ]]; then
        echo "OBSERVE-MODE: no clear ACCEPT/APPROVE verdict recorded" >&2
        jq -n -c --arg r "$report_path" '{verdict: "observe-no-verdict", notes: "No clear verdict recorded, not blocking in observe mode", report: $r}'
        exit 0
    fi
    emit_reject "Reviewer output has no ACCEPT or APPROVE verdict"
fi

# All checks passed
jq -n -c '{verdict: "approve", notes: "Reviewer approved (ACCEPT/APPROVE)"}'
