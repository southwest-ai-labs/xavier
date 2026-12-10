#!/usr/bin/env bash
# deploy-semaphore-test.sh — hermetic scenarios for deploy-local-xavier.sh
# build-stamp semantics (#4264 H2a).
#
# The stamp ($XAVIER_TARGET_DIR/.build-sha) must prove the *installed*
# binary was built from HEAD: it is written only after the install rename
# succeeds and removed on rollback. Scenarios:
#   1. failure after build, before install  -> stamp ABSENT, old binary intact
#   2. health gate failure (curl != 200)    -> rollback ran AND stamp ABSENT
#   3. success                              -> stamp == HEAD, new binary installed
#
# Fully stubbed (cargo/systemctl/curl/sleep on PATH); no network, no real
# build, no systemd. Each scenario runs in a fresh temp sandbox with its
# own git repo, HOME and target dir.
set -u

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEPLOY_SCRIPT="$SCRIPT_DIR/../deploy-local-xavier.sh"
PASS=0
FAIL=0

note() { printf '%s\n' "$*"; }
ok_eq() { # <got> <want> <label>
    if [ "$1" = "$2" ]; then
        PASS=$((PASS + 1)); note "ok - $3"
    else
        FAIL=$((FAIL + 1)); note "FAIL - $3 (got=[$1] want=[$2])"
    fi
}
ok_absent() { # <path> <label>
    if [ ! -e "$1" ]; then
        PASS=$((PASS + 1)); note "ok - $2"
    else
        FAIL=$((FAIL + 1)); note "FAIL - $2 (unexpected file: $1)"
    fi
}
ok_contains() { # <file> <needle> <label>
    if grep -q -- "$2" "$1" 2>/dev/null; then
        PASS=$((PASS + 1)); note "ok - $3"
    else
        FAIL=$((FAIL + 1)); note "FAIL - $3 (needle [$2] not in $1)"
    fi
}

SANDBOX=""
cleanup() { [ -n "$SANDBOX" ] && [ -d "$SANDBOX" ] && rm -rf "$SANDBOX"; }
trap cleanup EXIT

setup_scenario() { # <name>
    SANDBOX="$(mktemp -d "/tmp/deploy-semaphore-test-$1.XXXXXX")"
    export SANDBOX_HOME="$SANDBOX/home"
    export SANDBOX_REPO="$SANDBOX/repo"
    export SANDBOX_TARGET="$SANDBOX/target"
    mkdir -p "$SANDBOX_HOME/.local/bin" "$SANDBOX_REPO" "$SANDBOX_TARGET" "$SANDBOX/stubbin"

    printf '#!/bin/sh\necho old-binary\n' > "$SANDBOX_HOME/.local/bin/xavier"
    chmod +x "$SANDBOX_HOME/.local/bin/xavier"

    git -C "$SANDBOX_REPO" init -q
    git -C "$SANDBOX_REPO" config user.email test@example.invalid
    git -C "$SANDBOX_REPO" config user.name "Semaphore Test"
    printf 'fixture\n' > "$SANDBOX_REPO/fixture.txt"
    git -C "$SANDBOX_REPO" add fixture.txt
    git -C "$SANDBOX_REPO" commit -q -m "test: fixture"
    HEAD_SHA="$(git -C "$SANDBOX_REPO" rev-parse HEAD)"

    cat > "$SANDBOX/stubbin/cargo" <<'STUB'
#!/usr/bin/env bash
if [ "${STUB_CARGO_NOBIN:-0}" = "1" ]; then exit 0; fi
mkdir -p "$CARGO_TARGET_DIR/release"
printf '#!/bin/sh\necho new-binary\n' > "$CARGO_TARGET_DIR/release/xavier"
chmod +x "$CARGO_TARGET_DIR/release/xavier"
exit 0
STUB
    cat > "$SANDBOX/stubbin/systemctl" <<'STUB'
#!/usr/bin/env bash
exit "${STUB_SYSTEMCTL_EXIT:-0}"
STUB
    cat > "$SANDBOX/stubbin/curl" <<'STUB'
#!/usr/bin/env bash
case "$*" in
    *time_total*) printf '0.01\n' ;;
    *) printf '%s\n' "${STUB_HEALTH:-200}" ;;
esac
exit 0
STUB
    cat > "$SANDBOX/stubbin/sleep" <<'STUB'
#!/usr/bin/env bash
exit 0
STUB
    chmod +x "$SANDBOX/stubbin/cargo" "$SANDBOX/stubbin/systemctl" \
        "$SANDBOX/stubbin/curl" "$SANDBOX/stubbin/sleep"
    export STUB_CARGO_NOBIN=0 STUB_SYSTEMCTL_EXIT=0 STUB_HEALTH=200
}

run_deploy() {
    HOME="$SANDBOX_HOME" \
    XAVIER_REPO="$SANDBOX_REPO" \
    XAVIER_TARGET_DIR="$SANDBOX_TARGET" \
    XAVIER_TARGET_SHA="$HEAD_SHA" \
    PATH="$SANDBOX/stubbin:$PATH" \
        bash "$DEPLOY_SCRIPT" > "$SANDBOX/deploy.log" 2>&1
    echo $?
}

note "== scenario 1: failure after build, before install -> stamp absent =="
setup_scenario nobin
EXIT1="$(STUB_CARGO_NOBIN=1 run_deploy)"
ok_eq "$EXIT1" "1" "s1 exit code is 1 (built binary missing)"
ok_absent "$SANDBOX_TARGET/.build-sha" "s1 stamp absent after post-build failure"
ok_contains "$SANDBOX_HOME/.local/bin/xavier" "old-binary" "s1 installed binary untouched"
ok_contains "$SANDBOX/deploy.log" "build ok at HEAD" "s1 build ran before the failure"

note "== scenario 2: health gate failure -> rollback ran AND stamp absent =="
setup_scenario healthfail
EXIT2="$(STUB_HEALTH=500 run_deploy)"
ok_eq "$EXIT2" "1" "s2 exit code is 1 (health gate aborted)"
ok_absent "$SANDBOX_TARGET/.build-sha" "s2 stamp absent after rollback"
ok_contains "$SANDBOX_HOME/.local/bin/xavier" "old-binary" "s2 rollback restored previous binary"
ok_contains "$SANDBOX/deploy.log" "ROLLBACK" "s2 rollback executed"

note "== scenario 3: success -> stamp == HEAD and new binary installed =="
setup_scenario success
EXIT3="$(run_deploy)"
ok_eq "$EXIT3" "0" "s3 exit code is 0"
STAMP_CONTENT="$(cat "$SANDBOX_TARGET/.build-sha" 2>/dev/null)"
ok_eq "$STAMP_CONTENT" "$HEAD_SHA" "s3 stamp equals HEAD after successful install"
ok_contains "$SANDBOX_HOME/.local/bin/xavier" "new-binary" "s3 new binary installed"
ok_contains "$SANDBOX/deploy.log" "health gate PASS" "s3 health gate passed"

note "RESULT: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
