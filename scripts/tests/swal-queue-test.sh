#!/usr/bin/env bash
# Tests herméticos (bash) para scripts/swal-queue.sh: heartbeat, reclaim TTL,
# who [STALE] y list --check-dirty. Sin red ni Gestalt: SWAL_QUEUE_MIRROR=0 y
# SWAL_QUEUE_DIR dentro de un TMPDIR temporal que se limpia al salir.
# Uso: bash scripts/tests/swal-queue-test.sh ; salida 0 ok · 1 fallo.
set -u -o pipefail

TEST_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
QUEUE_SH="$TEST_DIR/../swal-queue.sh"
[[ -f $QUEUE_SH ]] || { printf 'no existe %s\n' "$QUEUE_SH" >&2; exit 1; }

TMP_ROOT=$(mktemp -d "${TMPDIR:-/tmp}/swal-queue-test.XXXXXX") || exit 1
trap 'rm -rf "$TMP_ROOT"' EXIT

export SWAL_QUEUE_DIR="$TMP_ROOT/queue"
export SWAL_QUEUE_MIRROR=0
export SWAL_QUEUE_BUS=0
unset SWAL_AGENT SWAL_STALE_MIN || true

PASS=0
FAIL=0
OUT=""
RC=0

run_q() { # corre swal-queue.sh capturando salida+rc sin abortar
    OUT=$("$QUEUE_SH" "$@" 2>&1)
    RC=$?
}

expect_rc() { # esperado descripcion
    local want=$1 desc=$2
    if [[ $RC -eq $want ]]; then
        PASS=$((PASS + 1)); printf 'ok   %s (exit %d)\n' "$desc" "$RC"
    else
        FAIL=$((FAIL + 1)); printf 'FAIL %s (exit %d, esperado %d)\n%s\n' "$desc" "$RC" "$want" "$OUT"
    fi
}

expect_contains() { # texto descripcion
    local needle=$1 desc=$2
    if [[ $OUT == *"$needle"* ]]; then
        PASS=$((PASS + 1)); printf 'ok   %s\n' "$desc"
    else
        FAIL=$((FAIL + 1)); printf 'FAIL %s (falta: %s)\n%s\n' "$desc" "$needle" "$OUT"
    fi
}

expect_field() { # id campo esperado descripcion
    local id=$1 field=$2 want=$3 desc=$4 got
    got=$(field_of "$id" "$field")
    if [[ $got == "$want" ]]; then
        PASS=$((PASS + 1)); printf 'ok   %s (%s=%s)\n' "$desc" "$field" "$got"
    else
        FAIL=$((FAIL + 1)); printf 'FAIL %s (%s=%s, esperado %s)\n' "$desc" "$field" "$got" "$want"
    fi
}

expect_field_contains() { # id campo aguja descripcion
    local id=$1 field=$2 needle=$3 desc=$4 got
    got=$(field_of "$id" "$field")
    if [[ $got == *"$needle"* ]]; then
        PASS=$((PASS + 1)); printf 'ok   %s\n' "$desc"
    else
        FAIL=$((FAIL + 1)); printf 'FAIL %s (%s=%s, falta: %s)\n' "$desc" "$field" "$got" "$needle"
    fi
}

field_of() { # id campo
    local rec="$SWAL_QUEUE_DIR/tasks/$1.rec" k v
    [[ -f $rec ]] || { printf ''; return 0; }
    while IFS=$'\t' read -r k v || [[ -n ${k:-} ]]; do
        if [[ $k == "$2" ]]; then printf '%s' "$v"; return 0; fi
    done < "$rec"
    printf ''
}

set_field() { # id campo valor
    local rec="$SWAL_QUEUE_DIR/tasks/$1.rec" field=$2 value=$3 k v tmp
    tmp="$rec.tmp.$$"
    while IFS=$'\t' read -r k v || [[ -n ${k:-} ]]; do
        [[ -n ${k:-} ]] || continue
        if [[ $k == "$field" ]]; then v=$value; fi
        printf '%s\t%s\n' "$k" "$v" >> "$tmp"
    done < "$rec"
    mv -f "$tmp" "$rec"
}

make_stale() { # id minutos_ago : simula updated_at/claimed_at viejos en el .rec
    local id=$1 mins=$2 old
    old=$(date -u -d "$mins minutes ago" +%Y-%m-%dT%H:%M:%SZ)
    set_field "$id" updated_at "$old"
    set_field "$id" claimed_at "$old"
    printf '%s' "$old"
}

# ------------------------------------------------------------- heartbeat
run_q add --id hb1 --name "heartbeat task" --island src/hb
expect_rc 0 "add hb1"
run_q claim hb1 --owner alice
expect_rc 0 "claim hb1 por alice"
OLD_HB=$(make_stale hb1 120)
run_q heartbeat hb1 --owner alice
expect_rc 0 "heartbeat del dueño actualiza"
UPDATED_HB=$(field_of hb1 updated_at)
if [[ $UPDATED_HB != "$OLD_HB" && -n $UPDATED_HB ]]; then
    PASS=$((PASS + 1)); printf 'ok   heartbeat renueva updated_at (%s -> %s)\n' "$OLD_HB" "$UPDATED_HB"
else
    FAIL=$((FAIL + 1)); printf 'FAIL heartbeat no renovó updated_at (%s -> %s)\n' "$OLD_HB" "$UPDATED_HB"
fi
run_q heartbeat hb1 --owner bob
expect_rc 2 "heartbeat de otro dueño falla EX_CONFLICT"
expect_contains "bob" "heartbeat ajeno nombra al solicitante"
run_q add --id hb2 --name "pending task" --island src/hb2
expect_rc 0 "add hb2 (pending)"
run_q heartbeat hb2 --owner alice
expect_rc 2 "heartbeat sobre pending falla EX_CONFLICT"

# ------------------------------------------------------------- reclaim (simple)
run_q add --id rc1 --name "fresh claim" --island src/rc1
expect_rc 0 "add rc1"
run_q claim rc1 --owner alice
expect_rc 0 "claim rc1 fresco"
run_q reclaim rc1 --after 60 --owner ops --reason "probe"
expect_rc 2 "reclaim de claim fresco falla EX_CONFLICT"
expect_field rc1 status claimed "claim fresco conserva status"
expect_field rc1 owner alice "claim fresco conserva owner"

run_q add --id rc2 --name "stale claim" --island src/rc2
expect_rc 0 "add rc2"
run_q claim rc2 --owner alice
expect_rc 0 "claim rc2"
make_stale rc2 120 >/dev/null
run_q reclaim rc2 --after 60 --owner ops --reason "session dead"
expect_rc 0 "reclaim stale vuelve a pending"
expect_field rc2 status pending "rc2 queda pending"
expect_field rc2 owner "" "rc2 queda sin owner"
expect_field_contains rc2 note "owner_anterior=alice" "nota guarda dueño previo"
expect_field_contains rc2 note "session dead" "nota guarda motivo"
expect_field_contains rc2 note "actor=ops" "nota guarda actor"

# ------------------------------------------------------------- reclaim --claim
run_q add --id rc3 --name "takeover" --island src/rc3
expect_rc 0 "add rc3"
run_q claim rc3 --owner alice
expect_rc 0 "claim rc3"
make_stale rc3 120 >/dev/null
run_q reclaim rc3 --after 60 --claim --owner bob --reason "takeover"
expect_rc 0 "reclaim --claim toma propiedad"
expect_field rc3 status claimed "rc3 sigue claimed"
expect_field rc3 owner bob "rc3 nuevo owner=bob"
expect_field_contains rc3 note "owner_anterior=alice" "rc3 nota dueño previo"
expect_field_contains rc3 note "takeover" "rc3 nota motivo"

# ------------------------------------------------------------- reclaim --all
run_q add --id rc4 --name "stale all 1" --island src/rc4
expect_rc 0 "add rc4"
run_q claim rc4 --owner alice
expect_rc 0 "claim rc4"
run_q add --id rc5 --name "stale all 2" --island src/rc5
expect_rc 0 "add rc5"
run_q claim rc5 --owner carol
expect_rc 0 "claim rc5"
run_q add --id rc6 --name "fresh all" --island src/rc6
expect_rc 0 "add rc6"
run_q claim rc6 --owner dave
expect_rc 0 "claim rc6 fresco"
make_stale rc4 200 >/dev/null
make_stale rc5 200 >/dev/null
run_q reclaim --all --after 60 --owner ops
expect_rc 0 "reclaim --all stale"
expect_contains "2 reclamada" "reclaim --all reporta 2 recuperadas"
expect_field rc4 status pending "rc4 recuperada a pending"
expect_field rc5 status pending "rc5 recuperada a pending"
expect_field_contains rc4 note "owner_anterior=alice" "rc4 nota dueño previo"
expect_field_contains rc5 note "owner_anterior=carol" "rc5 nota dueño previo"
expect_field rc6 status claimed "rc6 fresco no se toca"
expect_field rc6 owner dave "rc6 conserva owner"

# reclaim --all --claim: rc4/rc5 reclamadas de nuevo y stale -> pasan a eve
run_q claim rc4 --owner alice
expect_rc 0 "re-claim rc4"
run_q claim rc5 --owner carol
expect_rc 0 "re-claim rc5"
make_stale rc4 200 >/dev/null
make_stale rc5 200 >/dev/null
# rc6 y rc3 siguen claimed/frescos; hb1 tambien (updated_at reciente tras heartbeat)
run_q reclaim --all --after 60 --claim --owner eve --reason "bulk takeover"
expect_rc 0 "reclaim --all --claim"
expect_field rc4 owner eve "rc4 pasa a eve"
expect_field rc5 owner eve "rc5 pasa a eve"
expect_field rc4 status claimed "rc4 claimed por eve"
expect_field rc5 status claimed "rc5 claimed por eve"

# ------------------------------------------------------------- who [STALE]
run_q add --id who1 --name "who stale" --island src/who1
expect_rc 0 "add who1"
run_q claim who1 --owner alice
expect_rc 0 "claim who1"
make_stale who1 120 >/dev/null
run_q add --id who2 --name "who fresh" --island src/who2
expect_rc 0 "add who2"
run_q claim who2 --owner bob
expect_rc 0 "claim who2 fresco"
OUT=$(SWAL_STALE_MIN=60 "$QUEUE_SH" who 2>&1); RC=$?
expect_rc 0 "who con SWAL_STALE_MIN=60"
expect_contains "[STALE >60m]" "who marca [STALE >60m]"
WHO2_LINE=$(printf '%s\n' "$OUT" | grep 'who2' || true)
if [[ $WHO2_LINE == *"[STALE"* ]]; then
    FAIL=$((FAIL + 1)); printf 'FAIL who marca stale la tarea fresca who2: %s\n' "$WHO2_LINE"
else
    PASS=$((PASS + 1)); printf 'ok   who no marca stale la tarea fresca who2\n'
fi
WHO1_LINE=$(printf '%s\n' "$OUT" | grep 'who1' || true)
if [[ $WHO1_LINE == *"[STALE >60m]"* ]]; then
    PASS=$((PASS + 1)); printf 'ok   linea who1 lleva [STALE >60m]\n'
else
    FAIL=$((FAIL + 1)); printf 'FAIL linea who1 sin [STALE >60m]: %s\n' "$WHO1_LINE"
fi

# ------------------------------------------------------------- list --check-dirty
MINI="$TMP_ROOT/minirepo"
mkdir -p "$MINI/src/dirty"
git -C "$MINI" init -q
git -C "$MINI" config user.email "test@example.invalid"
git -C "$MINI" config user.name "swal-queue-test"
printf 'hello\n' > "$MINI/src/dirty/file.txt"
git -C "$MINI" add src/dirty/file.txt
git -C "$MINI" commit -qm init >/dev/null
printf 'changed\n' >> "$MINI/src/dirty/file.txt"
run_q add --id dirty1 --name "dirty pending" --island src/dirty
expect_rc 0 "add dirty1 (pending, isla src/dirty)"
OUT=$(cd "$MINI" && "$QUEUE_SH" list --check-dirty 2>&1); RC=$?
expect_rc 0 "list --check-dirty en mini repo"
expect_contains "dirty-sin-claim: src/dirty/file.txt" "check-dirty detecta archivo sin claim"
expect_contains "tarea pending dirty1" "check-dirty nombra la tarea pending que lo cubre"
expect_contains "sin claim activo" "check-dirty avisa sin claim activo"
# Con claim activo sobre la isla, el mismo archivo queda cubierto.
run_q claim dirty1 --owner alice
expect_rc 0 "claim dirty1"
OUT=$(cd "$MINI" && "$QUEUE_SH" list --check-dirty 2>&1); RC=$?
expect_rc 0 "list --check-dirty con claim"
expect_contains "0 archivo(s) modificado(s) sin claim activo" "check-dirty cubierto por claim activo"

# ------------------------------------------------------------- resumen
printf 'swal-queue-test: %d passed, %d failed\n' "$PASS" "$FAIL"
if [[ $FAIL -ne 0 ]]; then
    exit 1
fi
exit 0
