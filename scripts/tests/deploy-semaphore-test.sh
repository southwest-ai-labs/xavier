#!/usr/bin/env bash
# Hermetic test for the node-wide cargo semaphore in scripts/deploy-local-xavier.sh
# (issue #4275) AND the post-install build-stamp semantics (issue #4264 H2a).
# Stub cargo/systemctl/curl/notify-send/sleep live in a tempdir bin
# dir prepended to PATH only for the deploy subprocess; HOME, the repo, the build
# cache and SWAL_BUILD_LOCK_DIR are all tempdirs. No real service is touched, no
# real ~/.local/bin is read or written, and the shared /tmp/orch-1008 lock dir is
# never used. The fake repo has no scripts/guardian/local-watchdog.sh, so the
# deploy script's own [ -f "$GUARDIAN" ] guard skips the retain step; the build,
# install and health-gate steps still run against the stubs.
# The suite counts FAILs and never aborts on the first one (same style as
# local-watchdog-test.sh), so a mutated deploy script reports every guarantee
# it breaks: waiting on a held slot 0, logging the wait, releasing the slot
# before install, the CARGO_BUILD_JOBS default/preset rules, and the stamp
# contract (written only after stop+cp+mv succeed, binding HEAD to the
# sha256 of the installed bytes, removed on rollback/install failure;
# --skip-build fails closed unless the cache matches the stamp).
set -uo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEPLOY="$DIR/../deploy-local-xavier.sh"
[ -f "$DEPLOY" ] || { printf 'FATAL: deploy script missing: %s\n' "$DEPLOY" >&2; exit 1; }
REAL_PATH="$PATH"
REAL_SLEEP="$(command -v sleep)" || { printf 'FATAL: sleep not found\n' >&2; exit 1; }
NPROC_RAW="$(nproc 2>/dev/null || echo 2)"

T="$(mktemp -d)"; trap 'rm -rf "$T"' EXIT
mkdir -p "$T/bin"

# Stub cargo: record jobs/target and produce the binary the deploy installs.
# FAKE_CARGO_NOBIN=1 simulates a build that "succeeds" without producing a
# binary, failing the deploy after the build step (#4264 stamp scenario).
cat > "$T/bin/cargo" <<'EOF'
#!/usr/bin/env bash
printf 'args=%s CARGO_BUILD_JOBS=%s CARGO_TARGET_DIR=%s\n' "$*" "${CARGO_BUILD_JOBS:-<unset>}" "${CARGO_TARGET_DIR:-<unset>}" >> "${FAKE_CARGO_LOG:?}"
if [ "${FAKE_CARGO_NOBIN:-0}" != "1" ]; then
    mkdir -p "${CARGO_TARGET_DIR:?}/release"
    printf '#!/usr/bin/env bash\necho xavier-stub\n' > "${CARGO_TARGET_DIR}/release/xavier"
    chmod +x "${CARGO_TARGET_DIR}/release/xavier"
fi
exit "${FAKE_CARGO_RC:-0}"
EOF
# Stub systemctl: log the call, and probe whether build slot 0 is free at that
# moment (i.e. whether the deploy already released it before install).
cat > "$T/bin/systemctl" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "${FAKE_SYSTEMCTL_LOG:?}"
if [ -n "${BUILD_SLOT_FILE:-}" ]; then
    (
        exec 6>"$BUILD_SLOT_FILE"
        if flock -n 6 2>/dev/null; then
            printf 'slot-free-at-systemctl: %s\n' "$*" >> "${FAKE_SYSTEMCTL_LOG:?}.slot"
        else
            printf 'slot-held-at-systemctl: %s\n' "$*" >> "${FAKE_SYSTEMCTL_LOG:?}.slot"
        fi
    )
fi
exit 0
EOF
# Stub curl: answer the -w format the deploy asks for (FAKE_HEALTH / elapsed),
# empty otherwise. FAKE_HEALTH drives the health-gate scenarios (#4264).
cat > "$T/bin/curl" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "${FAKE_HTTP_LOG:?}"
w=""; prev=""
for a in "$@"; do
    if [ "$prev" = "-w" ]; then w="$a"; fi
    prev="$a"
done
case "$w" in
    *http_code*) printf '%s' "${FAKE_HEALTH:-200}" ;;
    *time_total*) printf '0.001' ;;
esac
exit 0
EOF
printf '#!/usr/bin/env bash\nprintf "%%s\\n" "$*" >> "${FAKE_SYSTEMCTL_LOG:?}.notify"\nexit 0\n' > "$T/bin/notify-send"
# Stub cp: delegate to the real cp, except STUB_CP_FAIL=1 makes the install
# copy (target ...new) fail deterministically (#4264 H2a-1 scenario).
REAL_CP="$(command -v cp)"
cat > "$T/bin/cp" <<EOF
#!/usr/bin/env bash
if [ "\${STUB_CP_FAIL:-0}" = "1" ]; then
    case "\$*" in *".new"*) exit 1 ;; esac
fi
exec "$REAL_CP" "\$@"
EOF
# Stub sleep: the deploy's install "sleep 2" must not slow the hermetic run.
# The harness itself always calls "$REAL_SLEEP", never this stub.
printf '#!/usr/bin/env bash\nexit 0\n' > "$T/bin/sleep"
# Stub sha256sum: delegate to the real one, except STUB_SHA256_FAIL=1 makes
# the post-install hash pipeline fail (#4264 M-1 scenario 12).
REAL_SHA256SUM="$(command -v sha256sum)"
cat > "$T/bin/sha256sum" <<EOF
#!/usr/bin/env bash
if [ "\${STUB_SHA256_FAIL:-0}" = "1" ]; then exit 1; fi
exec "$REAL_SHA256SUM" "\$@"
EOF
chmod +x "$T/bin/cargo" "$T/bin/systemctl" "$T/bin/curl" "$T/bin/notify-send" "$T/bin/sleep" "$T/bin/cp" "$T/bin/sha256sum"

FAILS=0; PASSED=0
fail() { printf 'FAIL %s\n' "$1" >&2; FAILS=$((FAILS + 1)); }
ok() { PASSED=$((PASSED + 1)); }
assert() { if [ "$1" = "$2" ]; then ok; else fail "$3 (expected $2, got $1)"; fi; }
assert_file() { if [ -f "$2" ]; then ok; else fail "$1: missing $2"; fi; }
assert_nofile() { if [ ! -e "$2" ]; then ok; else fail "$1: unexpected file $2"; fi; }
assert_grep() { if grep -q -- "$2" "$3" 2>/dev/null; then ok; else fail "$1: '$2' not in $3"; fi; }
assert_ngrep() { if grep -q -- "$2" "$3" 2>/dev/null; then fail "$1: '$2' present in $3"; else ok; fi; }
assert_before() { # <name> <file> <patternA> <patternB>: first A line precedes first B line
    local la lb
    la="$(grep -n -- "$3" "$2" 2>/dev/null | head -n 1 | cut -d: -f1)"
    lb="$(grep -n -- "$4" "$2" 2>/dev/null | head -n 1 | cut -d: -f1)"
    if [ -n "$la" ] && [ -n "$lb" ] && [ "$la" -lt "$lb" ]; then ok; else fail "$1 (lineA=$la lineB=$lb in $2)"; fi
}
waited_of() { sed -n 's/.*build slot 0 taken:.*waited \([0-9][0-9]*\)s.*/\1/p' "$1" 2>/dev/null | head -n 1; }
expected_jobs() { # <slots>: cargo-agent.sh formula, nproc / slots, minimum 2
    local j=$(( NPROC_RAW / $1 ))
    if [ "$j" -lt 2 ]; then j=2; fi
    printf '%s' "$j"
}

setup_scenario() { # <name>: fresh fake HOME/repo/target/lockdir and stub logs
    S_HOME="$T/$1/home"; S_REPO="$T/$1/repo"; S_TARGET="$T/$1/target"; S_LOCK="$T/$1/lockdir"
    mkdir -p "$S_HOME/.local/bin" "$S_REPO" "$S_TARGET" "$S_LOCK"
    printf '#!/usr/bin/env bash\necho xavier-old\n' > "$S_HOME/.local/bin/xavier"
    chmod +x "$S_HOME/.local/bin/xavier"
    # Real git repo with one commit so HEAD/stamp assertions are meaningful
    # (#4264 scenarios); semaphore scenarios run unchanged against it.
    git -C "$S_REPO" init -q
    git -C "$S_REPO" config user.email semaphore-test@example.invalid
    git -C "$S_REPO" config user.name "Semaphore Test"
    printf 'fixture\n' > "$S_REPO/fixture.txt"
    git -C "$S_REPO" add fixture.txt
    git -C "$S_REPO" commit -q -m "test: fixture"
    S_HEAD_SHA="$(git -C "$S_REPO" rev-parse HEAD)"
    FAKE_CARGO_LOG="$T/$1.cargo.log"; FAKE_SYSTEMCTL_LOG="$T/$1.systemctl.log"; FAKE_HTTP_LOG="$T/$1.http.log"
    : > "$FAKE_CARGO_LOG"; : > "$FAKE_SYSTEMCTL_LOG"; : > "$FAKE_HTTP_LOG"; : > "$FAKE_SYSTEMCTL_LOG.slot"
    FAKE_CARGO_NOBIN=0; FAKE_HEALTH=200; STUB_CP_FAIL=0; STUB_EXTRA_ARGS=""; STUB_SHA256_FAIL=0
}

run_deploy() { # <scenario> <CARGO_BUILD_JOBS|__UNSET__> <SWAL_BUILD_SLOTS>
    local out="$T/$1.out"
    local env_args=(
        PATH="$T/bin:$REAL_PATH"
        HOME="$S_HOME"
        XAVIER_REPO="$S_REPO"
        XAVIER_TARGET_DIR="$S_TARGET"
        XAVIER_GUARDIAN_STATE="$S_HOME/.local/state/xavier-guardian"
        SWAL_BUILD_LOCK_DIR="$S_LOCK"
        SWAL_BUILD_SLOTS="$3"
        BUILD_SLOT_FILE="$S_LOCK/cargo.lock"
        FAKE_CARGO_LOG="$FAKE_CARGO_LOG"
        FAKE_SYSTEMCTL_LOG="$FAKE_SYSTEMCTL_LOG"
        FAKE_HTTP_LOG="$FAKE_HTTP_LOG"
        FAKE_CARGO_NOBIN="${FAKE_CARGO_NOBIN:-0}"
        FAKE_HEALTH="${FAKE_HEALTH:-200}"
        STUB_CP_FAIL="${STUB_CP_FAIL:-0}"
        STUB_SHA256_FAIL="${STUB_SHA256_FAIL:-0}"
    )
    local extra_args=()
    if [ -n "${STUB_EXTRA_ARGS:-}" ]; then
        read -ra extra_args <<< "$STUB_EXTRA_ARGS"
    fi
    if [ "$2" = "__UNSET__" ]; then
        env -u CARGO_BUILD_JOBS "${env_args[@]}" timeout 30 bash "$DEPLOY" "${extra_args[@]}" >"$out" 2>&1
    else
        env CARGO_BUILD_JOBS="$2" "${env_args[@]}" timeout 30 bash "$DEPLOY" "${extra_args[@]}" >"$out" 2>&1
    fi
}

printf '== 1. slot free: logs slot 0, proceeds immediately, default CARGO_BUILD_JOBS\n'
setup_scenario free
EXP1="$(expected_jobs 1)"
if run_deploy free __UNSET__ 1; then ok; else fail 'free-exit-zero: deploy exited non-zero'; fi
assert_file free-built-binary "$S_TARGET/release/xavier"
assert_grep free-slot-taken 'build slot 0 taken' "$T/free.out"
assert_grep free-slot-released 'build slot 0 released' "$T/free.out"
assert_ngrep free-no-busy-line 'build slot 0 busy' "$T/free.out"
W="$(waited_of "$T/free.out")"
case "$W" in 0|1) ok ;; *) fail "free-wait-was-immediate (waited ${W}s)" ;; esac
assert_grep free-jobs-default "$EXP1" "$FAKE_CARGO_LOG"
assert_grep free-jobs-in-cargo-log "CARGO_BUILD_JOBS=$EXP1" "$FAKE_CARGO_LOG"
assert_grep free-jobs-logged "CARGO_BUILD_JOBS=$EXP1" "$T/free.out"
assert_before free-release-before-install "$T/free.out" 'build slot 0 released' 'service stopped for install'
assert_grep free-slot-free-at-install 'slot-free-at-systemctl: --user stop' "$FAKE_SYSTEMCTL_LOG.slot"
assert_ngrep free-slot-not-held-at-install 'slot-held-at-systemctl' "$FAKE_SYSTEMCTL_LOG.slot"
assert_grep free-health-pass 'health gate PASS' "$T/free.out"

printf '== 2. slot held by another flock: deploy waits, logs the wait, proceeds after release\n'
setup_scenario held
EXP2="$(expected_jobs 1)"
# Hold slot 0 in this harness shell (fd 9, like local-watchdog-test.sh scenario
# 17). The deploy child must not inherit that fd — closing ITS copy here
# (9>&-) leaves this shell as the only holder, so releasing below really frees
# the slot instead of deadlocking against the child's inherited copy.
exec 9>"$S_LOCK/cargo.lock"
if flock -n 9; then ok; else fail 'held-slot-take: cannot take slot 0 in the test'; fi
run_deploy held __UNSET__ 1 9>&- &
DEPLOY_PID=$!
for _try in $(seq 1 50); do
    grep -q -- 'build slot 0 busy' "$T/held.out" 2>/dev/null && break
    "$REAL_SLEEP" 0.1
done
assert_grep held-busy-log 'build slot 0 busy: waiting' "$T/held.out"
if [ -s "$FAKE_CARGO_LOG" ]; then fail 'held-cargo-not-invoked: cargo ran while slot 0 was held'; else ok; fi
"$REAL_SLEEP" 1.5
exec 9>&-
if wait "$DEPLOY_PID"; then ok; else fail 'held-exit-zero: deploy exited non-zero after release'; fi
assert_file held-built-binary "$S_TARGET/release/xavier"
assert_grep held-slot-taken 'build slot 0 taken' "$T/held.out"
W="$(waited_of "$T/held.out")"
if [ -n "$W" ] && [ "$W" -ge 1 ]; then ok; else fail "held-wait-logged (waited '${W}s', expected >=1s)"; fi
assert_grep held-jobs-default "CARGO_BUILD_JOBS=$EXP2" "$FAKE_CARGO_LOG"
assert_before held-release-before-install "$T/held.out" 'build slot 0 released' 'service stopped for install'
assert_grep held-slot-free-at-install 'slot-free-at-systemctl: --user stop' "$FAKE_SYSTEMCTL_LOG.slot"
assert_ngrep held-slot-not-held-at-install 'slot-held-at-systemctl' "$FAKE_SYSTEMCTL_LOG.slot"
assert_grep held-health-pass 'health gate PASS' "$T/held.out"

printf '== 3. preset CARGO_BUILD_JOBS is respected (not overwritten by the default)\n'
setup_scenario preset
PRESET=$(( $(expected_jobs 2) + 3 ))
if run_deploy preset "$PRESET" 2; then ok; else fail 'preset-exit-zero: deploy exited non-zero'; fi
assert_grep preset-jobs-respected "CARGO_BUILD_JOBS=$PRESET" "$FAKE_CARGO_LOG"
assert_grep preset-jobs-logged "CARGO_BUILD_JOBS=$PRESET" "$T/preset.out"
assert_grep preset-health-pass 'health gate PASS' "$T/preset.out"

printf '== 4. default CARGO_BUILD_JOBS honours the SWAL_BUILD_SLOTS divisor\n'
setup_scenario slots
EXP4="$(expected_jobs 4)"
if run_deploy slots __UNSET__ 4; then ok; else fail 'slots-exit-zero: deploy exited non-zero'; fi
assert_grep slots-jobs-default "CARGO_BUILD_JOBS=$EXP4" "$FAKE_CARGO_LOG"
assert_grep slots-health-pass 'health gate PASS' "$T/slots.out"

printf '== 5. default CARGO_BUILD_JOBS is clamped to the minimum of 2\n'
setup_scenario minjobs
if run_deploy minjobs __UNSET__ 9999; then ok; else fail 'minjobs-exit-zero: deploy exited non-zero'; fi
assert_grep minjobs-jobs-clamped 'CARGO_BUILD_JOBS=2' "$FAKE_CARGO_LOG"
assert_grep minjobs-health-pass 'health gate PASS' "$T/minjobs.out"

printf '== 6. stamp: failure after build, before install -> stamp absent, old binary intact (#4264 H2a)\n'
setup_scenario stampfail
FAKE_CARGO_NOBIN=1
if run_deploy stampfail __UNSET__ 1; then fail 'stampfail-exit-nonzero: deploy exited zero'; else ok; fi
assert_nofile stampfail-stamp-absent "$S_TARGET/.build-sha"
assert_grep stampfail-old-intact 'xavier-old' "$S_HOME/.local/bin/xavier"
assert_grep stampfail-build-ran 'build ok at HEAD' "$T/stampfail.out"

printf '== 7. stamp: health-gate failure -> rollback ran AND stamp absent (#4264 H2a)\n'
setup_scenario stamphealth
FAKE_HEALTH=500
if run_deploy stamphealth __UNSET__ 1; then fail 'stamphealth-exit-nonzero: deploy exited zero'; else ok; fi
assert_nofile stamphealth-stamp-absent "$S_TARGET/.build-sha"
assert_grep stamphealth-rollback-restored 'xavier-old' "$S_HOME/.local/bin/xavier"
assert_grep stamphealth-rollback-logged 'ROLLBACK' "$T/stamphealth.out"

printf '== 8. stamp: successful deploy -> stamp binds HEAD to installed bytes (#4264 H2a-2)\n'
setup_scenario stampsuccess
if run_deploy stampsuccess __UNSET__ 1; then ok; else fail 'stampsuccess-exit-zero: deploy exited non-zero'; fi
read -r STAMP_SHA_TOKEN STAMP_HASH_TOKEN < "$S_TARGET/.build-sha" 2>/dev/null || true
assert "${STAMP_SHA_TOKEN:-}" "$S_HEAD_SHA" stampsuccess-stamp-equals-head
INSTALLED_HASH="$(sha256sum "$S_HOME/.local/bin/xavier" | awk '{print $1}')"
assert "${STAMP_HASH_TOKEN:-}" "$INSTALLED_HASH" stampsuccess-stamp-hash-matches-installed
assert_grep stampsuccess-new-installed 'xavier-stub' "$S_HOME/.local/bin/xavier"
assert_grep stampsuccess-health-pass 'health gate PASS' "$T/stampsuccess.out"

printf '== 9. stamp: install copy failure -> exits non-zero, pre-seeded stamp invalidated, old binary intact (#4264 H2a-1)\n'
setup_scenario stampcpfail
printf 'oldpresededsha oldpresededhash\n' > "$S_TARGET/.build-sha"
STUB_CP_FAIL=1
if run_deploy stampcpfail __UNSET__ 1; then fail 'stampcpfail-exit-nonzero: deploy exited zero'; else ok; fi
assert_nofile stampcpfail-stamp-absent "$S_TARGET/.build-sha"
assert_grep stampcpfail-old-intact 'xavier-old' "$S_HOME/.local/bin/xavier"
assert_grep stampcpfail-logged 'install copy failed' "$T/stampcpfail.out"
assert_grep stampcpfail-restart-attempted 'service restart attempted after failed install' "$T/stampcpfail.out"
assert_grep stampcpfail-stub-start-logged 'start xavier.service' "$FAKE_SYSTEMCTL_LOG"

printf '== 10. stamp: --skip-build with cache bytes != stamp hash -> fails closed (#4264 H2a-2)\n'
setup_scenario skipmismatch
mkdir -p "$S_TARGET/release"
printf '#!/usr/bin/env bash\necho cache-bytes-other\n' > "$S_TARGET/release/xavier"
chmod +x "$S_TARGET/release/xavier"
OTHER_HASH="$(printf 'different-bytes' | sha256sum | awk '{print $1}')"
printf '%s %s\n' "$S_HEAD_SHA" "$OTHER_HASH" > "$S_TARGET/.build-sha"
STUB_EXTRA_ARGS="--skip-build"
if run_deploy skipmismatch __UNSET__ 1; then fail 'skipmismatch-exit-nonzero: deploy exited zero'; else ok; fi
assert_grep skipmismatch-old-intact 'xavier-old' "$S_HOME/.local/bin/xavier"
assert_grep skipmismatch-logged 'does not match stamp hash' "$T/skipmismatch.out"

printf '== 11. stamp: --skip-build happy path (cache == stamped bytes) -> installs and restamps (#4264 H2a-2)\n'
setup_scenario skiphappy
mkdir -p "$S_TARGET/release"
printf '#!/usr/bin/env bash\necho cache-bytes-other\n' > "$S_TARGET/release/xavier"
chmod +x "$S_TARGET/release/xavier"
CACHE_HASH="$(sha256sum "$S_TARGET/release/xavier" | awk '{print $1}')"
printf '%s %s\n' "$S_HEAD_SHA" "$CACHE_HASH" > "$S_TARGET/.build-sha"
STUB_EXTRA_ARGS="--skip-build"
if run_deploy skiphappy __UNSET__ 1; then ok; else fail 'skiphappy-exit-zero: deploy exited non-zero'; fi
assert_grep skiphappy-cache-installed 'cache-bytes-other' "$S_HOME/.local/bin/xavier"
read -r SKIP_SHA_TOKEN SKIP_HASH_TOKEN < "$S_TARGET/.build-sha" 2>/dev/null || true
assert "${SKIP_SHA_TOKEN:-}" "$S_HEAD_SHA" skiphappy-restamp-head
assert "${SKIP_HASH_TOKEN:-}" "$CACHE_HASH" skiphappy-restamp-hash

printf '== 12. post-install hash failure -> rollback (old bytes, no stamp, restart attempted) (#4264 M-1)\n'
setup_scenario sha256fail
printf 'oldpresededsha oldpresededhash\n' > "$S_TARGET/.build-sha"
STUB_SHA256_FAIL=1
if run_deploy sha256fail __UNSET__ 1; then fail 'sha256fail-exit-nonzero: deploy exited zero'; else ok; fi
assert_nofile sha256fail-stamp-absent "$S_TARGET/.build-sha"
assert_grep sha256fail-old-restored 'xavier-old' "$S_HOME/.local/bin/xavier"
assert_grep sha256fail-rollback-logged 'ROLLBACK' "$T/sha256fail.out"
assert_grep sha256fail-restart-attempted 'restart xavier.service' "$FAKE_SYSTEMCTL_LOG"

printf '\n'
if [ "$FAILS" -eq 0 ]; then
    printf 'All deploy semaphore tests passed (%s assertions).\n' "$PASSED"
    exit 0
fi
printf '%s FAIL(S), %s assertions passed\n' "$FAILS" "$PASSED" >&2
exit 1
