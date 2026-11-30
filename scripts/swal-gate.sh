#!/usr/bin/env bash
# swal-gate.sh — Unified local deployment and review gate for xavier
#
# Usage:
#   swal-gate.sh [--observe] [--sha SHA] [--task ID] [--out BUNDLE]
#
# What it does (in order):
#   1. Reads .swal/policy.yml to classify the change (ship/show/ask).
#   2. Runs the deterministic gate for the detected stack (Rust / panel-ui).
#   3. If the policy requires AI review, invokes co-agent-review.sh via
#      atlas-review-adapter.sh using the model routed by llm-preflight.sh.
#   4. Records the full decision in ~/.cache/swal/atlas-observe/decisions.jsonl.
#   5. In enforce mode (mode: enforce in policy.yml), exits non-zero on failure.
#      In observe mode (mode: observe), always exits 0 but logs the outcome.
#
# Env overrides: REVIEWER_MODEL, ATLAS_OBSERVE_MODE, REVIEW_TIMEOUT
#
# Requires: bash, cargo, pnpm (panel-ui), jq, python3, git, gitleaks (optional)
set -uo pipefail

REPO_ROOT="$(git rev-parse --show-toplevel 2>/dev/null || pwd)"
POLICY="$REPO_ROOT/.swal/policy.yml"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LOG_DIR="${HOME}/.cache/swal/atlas-observe"
mkdir -p "$LOG_DIR"

# ── helpers ───────────────────────────────────────────────────────────────
note()  { printf '📋  %s\n' "$*"; }
ok()    { printf '✅  %s\n' "$*"; }
fail()  { printf '❌  %s\n' "$*" >&2; }
warn()  { printf '⚠️   %s\n' "$*" >&2; }

# ── args ──────────────────────────────────────────────────────────────────
OBSERVE_FLAG=false
SHA=""
TASK_ID=""
OUT_BUNDLE=""

while [[ $# -gt 0 ]]; do
    case "$1" in
        --observe)       OBSERVE_FLAG=true; shift ;;
        --sha)           SHA="$2"; shift 2 ;;
        --task)          TASK_ID="$2"; shift 2 ;;
        --out)           OUT_BUNDLE="$2"; shift 2 ;;
        -h|--help)
            sed -n '2,20p' "$0"; exit 0 ;;
        *) fail "Unknown argument: $1"; exit 2 ;;
    esac
done

# ── read policy mode ──────────────────────────────────────────────────────
POLICY_MODE="observe"   # default if policy.yml absent
if [[ -f "$POLICY" ]]; then
    POLICY_MODE=$(python3 -c "
import sys, re
txt = open('$POLICY').read()
m = re.search(r'^\s*mode:\s*(\S+)', txt, re.M)
print(m.group(1).strip('\"') if m else 'observe')
" 2>/dev/null || echo "observe")
fi
[[ "$OBSERVE_FLAG" == "true" ]] && POLICY_MODE="observe"

ATLAS_OBSERVE_MODE=$( [[ "$POLICY_MODE" == "observe" ]] && echo "true" || echo "false" )
export ATLAS_OBSERVE_MODE

note "swal-gate | mode=$POLICY_MODE | repo=$(basename "$REPO_ROOT") | sha=${SHA:-HEAD}"
note "policy: $POLICY"

# ── step 1: classify the change ───────────────────────────────────────────
# Use delivery-pipeline.sh classify() logic via the existing classify-change.py
CLASSIFICATION="show"
if [[ -n "$SHA" ]] && command -v python3 >/dev/null 2>&1 && [[ -f "$SCRIPT_DIR/classify-change.py" ]]; then
    CLS_OUT=$(python3 "$SCRIPT_DIR/classify-change.py" --head "$SHA" 2>/dev/null || echo "")
    if [[ "$CLS_OUT" =~ ship|show|ask ]]; then
        CLASSIFICATION=$(echo "$CLS_OUT" | grep -Eo 'ship|show|ask' | head -1)
    fi
fi
note "classification: $CLASSIFICATION"

GATE_FAILED=false

# ── step 2: deterministic gate ────────────────────────────────────────────
note "── Deterministic gate ──────────────────────────────────────────────"

cd "$REPO_ROOT"

PKG_CONFIG_PATH="${HOME}/.nix-profile/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
export PKG_CONFIG_PATH

# Detect stacks present
HAS_RUST=false
HAS_UI=false
[[ -f "Cargo.toml" ]] && HAS_RUST=true
[[ -d "panel-ui" && -f "panel-ui/package.json" ]] && HAS_UI=true

GATE_LOG="$LOG_DIR/gate-$(date +%Y%m%d-%H%M%S)-$$.log"

run_gate() {
    local label="$1"; shift
    note "  → $label"
    # Gate commands run unattended and must not read from the controlling terminal.
    if "$@" </dev/null >> "$GATE_LOG" 2>&1; then
        ok "    $label"
    else
        fail "  $label"
        GATE_FAILED=true
    fi
}

if [[ "$HAS_RUST" == "true" ]]; then
    run_gate "cargo fmt --check"  cargo fmt --all -- --check
    run_gate "cargo check"        cargo check --package xavier --all-targets --features ci-safe
    run_gate "cargo clippy"       cargo clippy --package xavier --all-targets --features ci-safe -- -D warnings
    run_gate "cargo test --lib"   cargo test --package xavier --lib --features ci-safe -- --test-threads=1
    if [[ -f "scripts/check-test-suites.sh" ]]; then
        run_gate "check-test-suites" bash scripts/check-test-suites.sh
    fi
fi

if [[ -f "scripts/check-secrets.sh" ]]; then
    run_gate "secret-scan" bash scripts/check-secrets.sh
fi

if [[ "$HAS_UI" == "true" ]] && [[ "$CLASSIFICATION" != "ship" ]]; then
    run_gate "panel-ui build"  bash -c "cd panel-ui && pnpm run build"
    run_gate "panel-ui vitest" bash -c "cd panel-ui && pnpm exec vitest run"
fi

if [[ "$GATE_FAILED" == "true" ]]; then
    fail "Deterministic gate FAILED — see $GATE_LOG"
    if [[ "$POLICY_MODE" == "enforce" ]]; then exit 1; fi
    warn "observe mode: gate failure recorded, not blocking"
fi

# ── step 3: AI review ─────────────────────────────────────────────────────
# Skip for 'ship' class and governance-only changes.
# Skip if deterministic gate failed in enforce mode (already exited).
AI_REVIEW_NEEDED=false
if [[ "$CLASSIFICATION" == "show" || "$CLASSIFICATION" == "ask" ]]; then
    AI_REVIEW_NEEDED=true
fi

if [[ "$AI_REVIEW_NEEDED" == "true" && -n "$SHA" ]]; then
    note "── AI review ────────────────────────────────────────────────────────"
    # Pick model: ask → agy/gemini-3.8-flash-medium; show → free pick
    if [[ "$CLASSIFICATION" == "ask" ]]; then
        export REVIEWER_MODEL="${REVIEWER_MODEL:-agy/gemini-3.8-flash-medium}"
    else
        # Use whatever llm-preflight picked (already set in REVIEWER_MODEL or beam-free)
        FREE_MODEL=$(bash "${HOME}/.hermes/scripts/llm-preflight.sh" 2>/dev/null \
            | grep -Eo 'pick:\s+\S+' | awk '{print $2}' || echo "opencode/beam-free")
        export REVIEWER_MODEL="${REVIEWER_MODEL:-$FREE_MODEL}"
    fi
    note "  → model: $REVIEWER_MODEL  (class=$CLASSIFICATION)"

    # Build a minimal claim file for the reviewer
    CLAIM_DIR=$(mktemp -d)
    CLAIM_FILE="$CLAIM_DIR/claim.md"
    {
        echo "## Review claim"
        echo "- Repo: $(basename "$REPO_ROOT")"
        echo "- SHA: ${SHA:-HEAD}"
        echo "- Classification: $CLASSIFICATION"
        echo "- Deterministic gate: $( [[ "$GATE_FAILED" == "false" ]] && echo "PASS" || echo "FAIL" )"
        echo ""
        echo "Diff summary:"
        git diff --stat "${SHA}^..${SHA}" 2>/dev/null || git diff --stat HEAD 2>/dev/null | head -30
    } > "$CLAIM_FILE"

    TASK="${TASK_ID:-gate-$(date +%s)}"
    ADAPTER_INPUT=$(jq -n -c \
        --arg task_id "$TASK" \
        --arg worktree "$REPO_ROOT" \
        --arg claim_file "$CLAIM_FILE" \
        '{task_id:$task_id, worktree:$worktree, claim_file:$claim_file}')

    ADAPTER_OUT=$(echo "$ADAPTER_INPUT" | \
        ATLAS_OBSERVE_MODE="$ATLAS_OBSERVE_MODE" \
        REVIEW_TIMEOUT="${REVIEW_TIMEOUT:-900}" \
        bash "$SCRIPT_DIR/atlas-review-adapter.sh" 2>>"$GATE_LOG" || true)

    ADAPTER_VERDICT=$(echo "$ADAPTER_OUT" | jq -r '.verdict // "unknown"' 2>/dev/null || echo "unknown")
    note "  → AI verdict: $ADAPTER_VERDICT"

    if [[ "$ADAPTER_VERDICT" == "reject" ]]; then
        fail "AI reviewer REJECTED — see $GATE_LOG"
        if [[ "$POLICY_MODE" == "enforce" ]]; then
            rm -rf "$CLAIM_DIR"; exit 1
        fi
        warn "observe mode: AI rejection recorded, not blocking"
    fi
    rm -rf "$CLAIM_DIR"
fi

# ── step 4: summary ───────────────────────────────────────────────────────
STAMP=$(date +%Y%m%d-%H%M%S)
SUMMARY=$(jq -n -c \
    --arg stamp "$STAMP" \
    --arg repo "$(basename "$REPO_ROOT")" \
    --arg sha "${SHA:-HEAD}" \
    --arg mode "$POLICY_MODE" \
    --arg class "$CLASSIFICATION" \
    --arg gate_ok "$( [[ "$GATE_FAILED" == "false" ]] && echo "true" || echo "false" )" \
    --arg gate_log "$GATE_LOG" \
    '{stamp:$stamp, repo:$repo, sha:$sha, mode:$mode, classification:$class, gate_ok:$gate_ok, gate_log:$gate_log}')
echo "$SUMMARY" >> "$LOG_DIR/decisions.jsonl"

echo ""
note "gate log:    $GATE_LOG"
note "observe log: $LOG_DIR/decisions.jsonl"

if [[ "$GATE_FAILED" == "true" ]]; then
    if [[ "$POLICY_MODE" == "enforce" ]]; then
        fail "Gate FAILED in enforce mode."
        exit 1
    else
        warn "Gate FAILED but recorded in observe mode (not blocking)."
    fi
else
    ok "Gate PASSED | mode=$POLICY_MODE | class=$CLASSIFICATION"
fi
