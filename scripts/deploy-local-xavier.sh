#!/usr/bin/env bash
# deploy-local-xavier.sh — WAVE-20.01: incremental rebuild + backup + install + restart + health gate.
# Canonical build (AGENTS.md): cargo build --release --features local-gllm,v1-deferred-routes
# Usage: [XAVIER_REPO=/path/to/repo] bash scripts/deploy-local-xavier.sh [--skip-build]
# Defaults REPO to the git checkout this script lives in (override with XAVIER_REPO).
set -euo pipefail

SCRIPT_PATH="${BASH_SOURCE[0]:-$0}"
if command -v realpath >/dev/null 2>&1; then
    SCRIPT_PATH="$(realpath "$SCRIPT_PATH")"
elif command -v readlink >/dev/null 2>&1; then
    SCRIPT_PATH="$(readlink -f "$SCRIPT_PATH")"
fi
SCRIPT_DIR="$(cd "$(dirname "$SCRIPT_PATH")" && pwd)"
if ! DEFAULT_REPO="$(git -C "$SCRIPT_DIR" rev-parse --show-toplevel 2>/dev/null)" || [ -z "$DEFAULT_REPO" ]; then
    DEFAULT_REPO="$(dirname "$SCRIPT_DIR")"
fi
REPO="${XAVIER_REPO:-$DEFAULT_REPO}"
# Persistent build cache shared by every checkout/worktree (build-speed Phase 0).
TARGET_DIR="${XAVIER_TARGET_DIR:-$HOME/.cache/xavier-target}"
BUILD_DIR="${XAVIER_BUILD_DIR:-$TARGET_DIR/build}"
BIN_SRC="$TARGET_DIR/release/xavier"
# Build-speed Phase 0: the persistent target is shared by every
# checkout/worktree, so concurrent deploys and stale binaries from another
# tree are real risks. LOCK_FILE serialises whole build+copy runs below;
# STAMP_FILE binds the installed binary to its source HEAD: two tokens,
# "<HEAD_SHA> <sha256hex of installed BIN_DST>" (this repo has no build.rs
# embedding a sha, so the stamp file is the check). It is written ONLY
# after stop+cp+mv all succeed (step 4, via tmp+rename) and removed on
# rollback or any install-chain failure, so a matching stamp proves the
# installed bytes were built from that HEAD — never merely that a build
# once succeeded, and never for bytes swapped in by anything else.
LOCK_FILE="$TARGET_DIR/.deploy.lock"
STAMP_FILE="$TARGET_DIR/.build-sha"
# The systemd unit ExecStart points at ~/.local/bin/xavier (NOT xavier-real; that
# name is legacy from the dual-binary era and is no longer what the service runs).
BIN_DST="$HOME/.local/bin/xavier"
# Active embedding drop-in for this node (the zzz-embeddings-cloud.conf referenced
# by the old version of this script does not exist and made set -e abort step 1).
DROPIN="$HOME/.config/systemd/user/xavier.service.d/zzz-embeddings-ollama.conf"
HEALTH_URL="http://127.0.0.1:8006/health"
STAMP="$(date +%Y%m%d-%H%M%S)"
LOG="/tmp/xavier-deploy-$STAMP.log"

log() { echo "[$(date +%H:%M:%S)] $*" | tee -a "$LOG"; }
fail() { log "FATAL: $*"; exit 1; }

SKIP_BUILD=0
# Accept both transports for the target SHA: the environment variable (direct
# spawn, and the intended systemd-run form) and the "--setenv=..." argument that
# older binaries pass after the `--` separator by mistake.
for _arg in "$@"; do
    case "$_arg" in
        --skip-build) SKIP_BUILD=1 ;;
        --setenv=XAVIER_TARGET_SHA=*) export XAVIER_TARGET_SHA="${_arg#--setenv=XAVIER_TARGET_SHA=}" ;;
    esac
done

REPO_SHA="$(git -C "$REPO" rev-parse --short HEAD 2>/dev/null || echo unknown)"
log "repo=$REPO head=$REPO_SHA target_dir=$TARGET_DIR stamp=$STAMP skip_build=$SKIP_BUILD"

# 0. Preconditions: the build cache is persistent, so it is created here and never wiped.
mkdir -p "$TARGET_DIR" "$BUILD_DIR"
[ -e "$TARGET_DIR/release/xavier" ] || log "WARN: $TARGET_DIR/release/xavier not built yet — first build into the persistent cache will be cold"
command -v cargo >/dev/null || fail "cargo not in PATH"
command -v systemctl >/dev/null || fail "systemctl not in PATH"
command -v flock >/dev/null || fail "flock not in PATH"
command -v sha256sum >/dev/null || fail "sha256sum not in PATH (required for the install stamp)"

# 1. Backups (binary + drop-in) before touching anything live
[ -e "$BIN_DST" ] && cp "$BIN_DST" "$BIN_DST.bak-$STAMP" && log "binary backup: $BIN_DST.bak-$STAMP"
if [ -e "$DROPIN" ]; then
    cp "$DROPIN" "$DROPIN.bak-$STAMP" && log "drop-in backup: $DROPIN.bak-$STAMP"
else
    log "WARN: drop-in $DROPIN not found; skipping its backup"
fi

rollback() {
    # The restored previous binary must never match a candidate stamp:
    # invalidate it so stamp == candidate can only hold for a binary that
    # is actually installed from that HEAD (#4264 H2a).
    rm -f "$STAMP_FILE"
    log "ROLLBACK: restoring backups and restarting previous binary"
    # mv (rename) instead of cp: overwriting a binary that another process still
    # holds open fails with ETXTBSY (the Antigravity IDE's `xavier mcp` does hold it).
    [ -e "$BIN_DST.bak-$STAMP" ] && cp "$BIN_DST.bak-$STAMP" "$BIN_DST.new-rollback" && mv -f "$BIN_DST.new-rollback" "$BIN_DST"
    [ -e "$DROPIN.bak-$STAMP" ] && cp "$DROPIN.bak-$STAMP" "$DROPIN"
    systemctl --user restart xavier.service || true
    log "rollback done — previous binary restored"
}

# 2. Retain the previous binary for the independent watchdog (G9/R07), before any install.
# Idempotent: a no-op when the retained binary is already the current one. The
# watchdog (scripts/guardian/local-watchdog.sh) can restore it without this script.
# The state dir is resolved exactly like the watchdog does (fixed default, never
# XDG_STATE_HOME) so the deploy and the guardian timer share one state dir.
GUARDIAN_STATE="${XAVIER_GUARDIAN_STATE:-$HOME/.local/state/xavier-guardian}"
GUARDIAN_LOCK="$GUARDIAN_STATE/guardian.lock"
GUARDIAN="$REPO/scripts/guardian/local-watchdog.sh"
if [ -f "$GUARDIAN" ]; then
    if XAVIER_GUARDIAN_STATE="$GUARDIAN_STATE" bash "$GUARDIAN" retain --bin "$BIN_DST" \
        --state-dir "$GUARDIAN_STATE" --now "$(date -u +%Y-%m-%dT%H:%M:%SZ)" --apply >>"$LOG" 2>&1; then
        log "watchdog retained previous binary (checksum-verified)"
    else
        log "WARN: watchdog retain failed — see $LOG (restore path unavailable)"
    fi
fi

# 3. Incremental release build with the local embedding backend compiled in
# The flock is held from here through the install in step 4: the whole
# build+copy is one critical section, so two trees never interleave builds
# into the shared TARGET_DIR and the binary copied below is the one built here.
exec 9>"$LOCK_FILE"
flock 9 || fail "cannot hold lock $LOCK_FILE"
log "lock held: $LOCK_FILE"

# H2: build the SHA the updater saw, not whatever happens to be checked out.
# The updater passes XAVIER_TARGET_SHA; only a fast-forward is allowed, so a
# dirty or divergent checkout fails closed instead of installing the wrong tree.
if [ -n "${XAVIER_TARGET_SHA:-}" ]; then
    CURRENT_SHA="$(git -C "$REPO" rev-parse HEAD 2>/dev/null || echo unknown)"
    if [ "$CURRENT_SHA" != "$XAVIER_TARGET_SHA" ]; then
        log "checkout at $CURRENT_SHA; fast-forwarding to target $XAVIER_TARGET_SHA"
        git -C "$REPO" fetch origin --quiet || fail "git fetch failed; cannot reach $XAVIER_TARGET_SHA"
        git -C "$REPO" merge --ff-only "$XAVIER_TARGET_SHA" || fail "checkout cannot fast-forward to $XAVIER_TARGET_SHA (dirty tree or divergent branch); deploy refused"
        log "checkout now at $(git -C "$REPO" rev-parse HEAD)"
    fi
fi
HEAD_SHA="$(git -C "$REPO" rev-parse HEAD 2>/dev/null || echo unknown)"
log "HEAD before build: $HEAD_SHA"
if [ "$SKIP_BUILD" -eq 0 ]; then
    # Node-wide build semaphore (issue #4275): take slot 0 ($BUILD_LOCK_DIR/cargo.lock,
    # the same flock set scripts/cargo-agent.sh and scripts/affected-tests.sh share)
    # around the cargo build ONLY, and release it before the install/health-gate
    # below — the slot is never held while the service is stopped. Slot 0 is used
    # regardless of SWAL_BUILD_SLOTS: with the default 1 slot it is the only slot,
    # and with more slots waiting on slot 0 is safe, just not optimal.
    BUILD_SLOTS="${SWAL_BUILD_SLOTS:-1}"
    case "$BUILD_SLOTS" in ''|*[!0-9]*|0) BUILD_SLOTS=1 ;; esac
    BUILD_LOCK_DIR="${SWAL_BUILD_LOCK_DIR:-/tmp/orch-1008}"
    if [ -z "${CARGO_BUILD_JOBS:-}" ]; then
        _build_nproc="$(nproc 2>/dev/null || echo 2)"
        _build_jobs=$(( _build_nproc / BUILD_SLOTS ))
        if [ "$_build_jobs" -lt 2 ]; then _build_jobs=2; fi
        CARGO_BUILD_JOBS="$_build_jobs"
    fi
    export CARGO_BUILD_JOBS
    mkdir -p "$BUILD_LOCK_DIR" || fail "cannot create build lock dir: $BUILD_LOCK_DIR"
    exec 7>"$BUILD_LOCK_DIR/cargo.lock" || fail "cannot open build slot 0: $BUILD_LOCK_DIR/cargo.lock"
    _slot_wait_start="$(date +%s)"
    if ! flock -n 7; then
        log "build slot 0 busy: waiting for $BUILD_LOCK_DIR/cargo.lock (another build holds it, CARGO_BUILD_JOBS=$CARGO_BUILD_JOBS)..."
        flock 7 || fail "cannot take build slot 0: $BUILD_LOCK_DIR/cargo.lock"
    fi
    _slot_waited=$(( $(date +%s) - _slot_wait_start ))
    log "build slot 0 taken: $BUILD_LOCK_DIR/cargo.lock (waited ${_slot_waited}s, CARGO_BUILD_JOBS=$CARGO_BUILD_JOBS)"
    log "building into persistent cache $TARGET_DIR (sccache on)..."
    # sccache IS installed and configured in ~/.cargo/config.toml; never blank RUSTC_WRAPPER
    # (that disabled the cache and made every deploy cold).
    # CARGO_BUILD_BUILD_DIR is pinned because the global config's build-dir is keyed by
    # workspace path, so each new worktree would otherwise start cold.
    # The subshell closes its copy of fd 7: this shell keeps holding slot 0 while
    # cargo runs (same pattern as cargo-agent.sh), but cargo's children must not
    # inherit it and keep the slot alive past the release below.
    if ! (exec 7>&-; cd "$REPO" && CARGO_TARGET_DIR="$TARGET_DIR" CARGO_BUILD_BUILD_DIR="$BUILD_DIR" CARGO_BUILD_JOBS="$CARGO_BUILD_JOBS" cargo build --release --features local-gllm,v1-deferred-routes --bin xavier >>"$LOG" 2>&1); then
        log "build failed — service untouched, see $LOG"
        exec 7>&-
        exit 2
    fi
    exec 7>&-
    log "build slot 0 released: $BUILD_LOCK_DIR/cargo.lock"
    log "build ok"
    # Wrong-tree guard: refuse to deploy if HEAD moved mid-build. The
    # build stamp is NOT written here: it is written after the install
    # rename in step 4, so a build that then fails (lock timeout, install
    # error) can never leave a stamp claiming this HEAD is installed.
    CUR_SHA="$(git -C "$REPO" rev-parse HEAD 2>/dev/null || echo unknown)"
    [ "$CUR_SHA" = "$HEAD_SHA" ] || fail "HEAD moved during build ($HEAD_SHA -> $CUR_SHA); refusing to deploy a mixed binary"
    log "build ok at HEAD $HEAD_SHA (stamp written post-install, step 4)"
else
    log "build skipped by flag"
fi
[ -x "$BIN_SRC" ] || fail "built binary missing: $BIN_SRC"
# Verify the cached binary before installing it. A full build in this
# run is already proven by the build + wrong-tree guard above, so a stale
# pre-existing stamp must not veto it (the stamp is rewritten post-install
# in step 4). With --skip-build the cached binary may be anything, so
# fail closed: the stamp must exist, name this HEAD, and its sha256 must
# equal the cached binary's bytes (cache == last-installed bytes).
if [ "$SKIP_BUILD" -eq 1 ]; then
    NOW_SHA="$(git -C "$REPO" rev-parse HEAD 2>/dev/null || echo unknown)"
    [ -e "$STAMP_FILE" ] || fail "no build stamp $STAMP_FILE — cannot prove the cached binary matches HEAD $NOW_SHA; rebuild without --skip-build"
    STAMP_SHA=""; STAMP_HASH=""
    read -r STAMP_SHA STAMP_HASH _stamp_rest < "$STAMP_FILE" || true
    [ "$STAMP_SHA" = "$NOW_SHA" ] || fail "stale cache: binary stamped $STAMP_SHA but $REPO is at $NOW_SHA — rebuild without --skip-build"
    [ -n "$STAMP_HASH" ] || fail "build stamp has no binary sha256 — rebuild without --skip-build"
    CACHE_HASH="$(sha256sum "$BIN_SRC" | awk '{print $1}')"
    [ "$CACHE_HASH" = "$STAMP_HASH" ] || fail "cached binary sha256 $CACHE_HASH does not match stamp hash $STAMP_HASH — rebuild without --skip-build"
    log "stamp verified: cached binary matches stamp for HEAD $NOW_SHA"
fi

# 4. Install + restart. Stop FIRST, then install via atomic rename:
# `cp` over the path fails with ETXTBSY whenever another process holds the inode
# (xavier mcp from the Antigravity IDE), which is a hard failure under set -e.
# The guardian watchdog takes the same lock (G9/R07) around its restore, so a
# deploy and a health check never swap $BIN_DST at the same time.
mkdir -p "$GUARDIAN_STATE"
exec 8>"$GUARDIAN_LOCK" || fail "cannot open guardian lock: $GUARDIAN_LOCK"
flock -w 120 8 || fail "guardian lock busy for 120s (another deploy or a watchdog restore) — nothing installed"
# Every install step is fail-closed with an explicit || fail (#4264
# H2a-1): bare `a && log` chains exempt non-final commands from errexit,
# which let a failed stop/cp/mv fall through to stamp + service start.
systemctl --user stop xavier.service || { rm -f "$STAMP_FILE"; systemctl --user start xavier.service && log "service start attempted after failed stop" || log "WARN: service start after failed stop did not succeed"; fail "could not stop service for install — nothing installed, stamp invalidated"; }
log "service stopped for install"
sleep 2
cp "$BIN_SRC" "$BIN_DST.new" || { rm -f "$STAMP_FILE"; systemctl --user start xavier.service && log "service restart attempted after failed install (old binary still installed)" || log "WARN: service restart after failed install did not succeed"; fail "install copy failed — nothing installed, stamp invalidated"; }
mv -f "$BIN_DST.new" "$BIN_DST" || { rm -f "$STAMP_FILE"; systemctl --user start xavier.service && log "service restart attempted after failed install (old binary still installed)" || log "WARN: service restart after failed install did not succeed"; fail "install rename failed — nothing installed, stamp invalidated"; }
log "installed $BIN_DST (atomic)"
# Stamp only now that stop+cp+mv have all succeeded (#4264 H2a-2): the
# stamp binds HEAD_SHA to the sha256 of the bytes just installed at
# BIN_DST, written via tmp+rename. Hash or stamp-write failure rolls
# back (previous binary restored, stamp removed, service restarted by
# rollback) instead of dying mid-script with the service stopped or
# leaving split authority between the deploy health gate and daemon
# identity (#4264 M-1).
BIN_HASH=""
BIN_HASH="$(sha256sum "$BIN_DST" | awk '{print $1}')" || BIN_HASH=""
if [ -z "$BIN_HASH" ]; then
    rollback
    fail "could not hash installed binary — rolled back"
fi
if printf '%s %s\n' "$HEAD_SHA" "$BIN_HASH" > "$STAMP_FILE.tmp.$$" && mv -f "$STAMP_FILE.tmp.$$" "$STAMP_FILE"; then
    log "install stamp ok: $HEAD_SHA sha256=$BIN_HASH -> $STAMP_FILE"
else
    rm -f "$STAMP_FILE.tmp.$$"
    rollback
    fail "could not write install stamp — rolled back"
fi
systemctl --user start xavier.service || { rollback; fail "service start failed after install — rolled back, stamp invalidated"; }
log "service started"

# 5. Health gate: 200, up to 300s of retries (fresh start warms a 1GB+ codegraph).
# Rollback on failure.
log "waiting for health gate..."
for i in $(seq 1 100); do
    CODE="$(curl -s -o /dev/null -w '%{http_code}' --max-time 5 "$HEALTH_URL" || echo 000)"
    if [ "$CODE" = "200" ]; then
        TIME="$(curl -s -o /dev/null -w '%{time_total}' --max-time 5 "$HEALTH_URL" || echo timeout)"
        log "health gate PASS: 200 in ${TIME}s (attempt $i)"
        echo "DEPLOY_OK binary=$BIN_DST stamp=$STAMP log=$LOG"

        # 6. User update notification & broadcast
        COMMIT_TITLE="$(git -C "$REPO" log -1 --format=%s HEAD 2>/dev/null || echo "Update")"
        SHORT_SHA="$(git -C "$REPO" rev-parse --short HEAD 2>/dev/null || echo unknown)"
        FULL_SHA="$(git -C "$REPO" rev-parse HEAD 2>/dev/null || echo unknown)"

        # Extract bullet improvements from commit body (e.g. lines starting with - or *)
        IMPROVEMENTS=""
        TOAST_IMPROVEMENTS=""
        BULLET_COUNT=0
        while IFS= read -r line; do
            line="$(echo "$line" | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//')"
            if [[ "$line" =~ ^[-*][[:space:]]*(.+) ]]; then
                bullet="${BASH_REMATCH[1]}"
                BULLET_COUNT=$((BULLET_COUNT + 1))
                IMPROVEMENTS="${IMPROVEMENTS}• ${bullet}\n"
                if [ "$BULLET_COUNT" -le 5 ]; then
                    TOAST_IMPROVEMENTS="${TOAST_IMPROVEMENTS}• ${bullet}\n"
                fi
            fi
        done < <(git -C "$REPO" log -1 --format=%b HEAD 2>/dev/null || true)

        if [ "$BULLET_COUNT" -gt 5 ]; then
            REMAINING=$((BULLET_COUNT - 5))
            TOAST_IMPROVEMENTS="${TOAST_IMPROVEMENTS}• ... y ${REMAINING} mejoras más\n"
        elif [ -z "$TOAST_IMPROVEMENTS" ]; then
            TOAST_IMPROVEMENTS="• ${COMMIT_TITLE}\n"
        fi

        if [ -z "$IMPROVEMENTS" ]; then
            IMPROVEMENTS="• ${COMMIT_TITLE}\n"
        fi

        DOC_URL="https://github.com/southwest-ai-labs/xavier/commit/${FULL_SHA}"
        NOTIF_TITLE="Xavier Actualizado (${SHORT_SHA})"
        NOTIF_BODY="Mejoras aplicadas:\n${IMPROVEMENTS}\nDocs / Detalles:\n${DOC_URL}"
        TOAST_BODY="Mejoras aplicadas:\n${TOAST_IMPROVEMENTS}\nDetalles:\n${DOC_URL}"

        # Send native desktop notification (Hyprland / Niri / GNOME toast)
        log "sending desktop notification..."
        if command -v notify-send >/dev/null 2>&1; then
            notify-send -i system-software-update -a "Xavier Memory" "$NOTIF_TITLE" "$(printf "%b" "$TOAST_BODY")" 2>/dev/null || true
        fi

        # Dispatch in-app notification to Xavier HTTP API if reachable
        log "dispatching in-app notification to Xavier HTTP API..."
        TOKEN="${XAVIER_TOKEN:-}"
        if [ -z "$TOKEN" ] && [ -f "$REPO/.env" ]; then
            TOKEN="$(grep -E "^XAVIER_TOKEN=" "$REPO/.env" 2>/dev/null | cut -d= -f2- | tr -d '\r\n"' || true)"
        fi

        HTTP_HEADERS=(-H "Content-Type: application/json")
        if [ -n "$TOKEN" ]; then
            HTTP_HEADERS+=(-H "X-Xavier-Token: $TOKEN" -H "Authorization: Bearer $TOKEN")
        fi

        if command -v jq >/dev/null 2>&1; then
            JSON_PAYLOAD="$(jq -n \
                --arg title "$NOTIF_TITLE" \
                --arg body "$(printf "%b" "$NOTIF_BODY")" \
                --arg island_id "system" \
                --arg severity "info" \
                --arg sha "$SHORT_SHA" \
                --arg url "$DOC_URL" \
                '{title: $title, body: $body, island_id: $island_id, severity: $severity, short_sha: $sha, commit_url: $url}')"
        else
            ESCAPED_BODY="$(printf "%b" "$NOTIF_BODY" | sed 's/\\/\\\\/g; s/"/\\"/g' | awk '{printf "%s\\n", $0}' | sed 's/\\n$//')"
            JSON_PAYLOAD="{\"title\":\"$NOTIF_TITLE\",\"body\":\"$ESCAPED_BODY\",\"island_id\":\"system\",\"severity\":\"info\",\"short_sha\":\"$SHORT_SHA\",\"commit_url\":\"$DOC_URL\"}"
        fi

        curl -s -X POST "http://127.0.0.1:8006/api/v1/notifications" \
            "${HTTP_HEADERS[@]}" \
            -d "$JSON_PAYLOAD" >/dev/null 2>&1 || true

        exit 0
    fi
    sleep 3
done
log "health gate FAILED after ~400s (last code=$CODE)"
rollback
fail "deploy aborted, rollback applied"
