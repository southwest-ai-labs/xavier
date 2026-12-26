#!/usr/bin/env bash
# swal-queue.sh — cola de trabajo de agentes sobre Gestalt: isla + dueño + claim.
#
# PROBLEMA: Gestalt 1.0.0 (binario instalado) guarda "tareas" en un fichero JSON
# (--db, por defecto ./tasks.json del CWD) con SOLO estos campos reales:
#   id, name, status, created_at, result
# No hay dueño, ni isla, ni updated_at, ni assignee; `task-create` es un upsert
# silencioso (mismo --id sobrescribe, rc=0) y no existe comando para reclamar,
# cerrar ni cambiar estado. Por eso la cola NO puede vivir dentro de Gestalt:
# este script mantiene el ledger autoritativo y usa Gestalt solo como espejo de
# anuncio (one-way, no autoritativo) y, opcionalmente, como bus de eventos.
#
# CONVENCIÓN: toda tarea declara una isla (prefijos de ruta que va a tocar) y,
# al reclamarse, un dueño. Reclamar falla si la isla solapa con otra tarea
# activa (status=claimed). Estado y mutaciones bajo flock: dos agentes no
# pueden ganar la misma isla ni la misma tarea.
#
# USO:
#   scripts/swal-queue.sh add       --name <texto> [--id <id>] --island <a,b> [--owner <agente>] [--desc <texto>]
#   scripts/swal-queue.sh list      [--status pending|claimed|done|failed|all] [--owner <agente>] [--tsv] [--check-dirty]
#   scripts/swal-queue.sh claim     <id> [--owner <agente>]
#   scripts/swal-queue.sh heartbeat <id> [--owner <agente>]
#   scripts/swal-queue.sh reclaim   <id> --after <min> [--owner <agente>] [--reason <texto>] [--claim]
#   scripts/swal-queue.sh reclaim   --all --after <min> [--owner <agente>] [--reason <texto>] [--claim]
#   scripts/swal-queue.sh done      <id> [--owner <agente>] [--note <texto>]
#   scripts/swal-queue.sh fail      <id> [--owner <agente>] --reason <texto>
#   scripts/swal-queue.sh who       [--tsv]
#
# HEARTBEAT / RECLAIM (TTL): `heartbeat` renueva updated_at de una tarea claimed
# del dueño (falla EX_CONFLICT si no está claimed o no es el dueño). `reclaim`
# libera a pending (o toma propiedad con --claim) una tarea claimed sin
# actividad desde updated_at (o claimed_at si updated_at está vacío) durante
# >= --after minutos; si tiene actividad reciente falla EX_CONFLICT reportando
# minutos transcurridos y dueño actual. El reclaim deja en `note` el motivo y
# el dueño anterior. Mitiga claims bloqueados por sesiones muertas.
#
# LIST --check-dirty: compara los archivos modificados del repo/worktree actual
# (git status --porcelain) contra las tareas; advierte por cada archivo tocado
# sin un claim activo que lo cubra (p. ej. cubierto solo por una tarea pending).
#
# WHO: marca [STALE >${SWAL_STALE_MIN:-60}m] las tareas claimed cuya última
# actividad (updated_at, o claimed_at) supera SWAL_STALE_MIN minutos.
#
# ISLAS: lista separada por comas de prefijos de ruta relativos al repo, sin
# globs. "src/a" cubre "src/a/x.rs" y solapa con "src" y "src/a/b". Dos islas
# solapan si son iguales o una es prefijo de la otra en un límite "/".
#   "-" = la tarea no escribe ficheros (nunca solapa)
#   "*" = todo el repo (solapa con cualquier isla que no sea "-")
#
# DUEÑO: se toma de --owner o de $SWAL_AGENT. Si `add --owner` lo reserva, solo
# ese agente puede reclamarla. Reclamar una tarea que ya es tuya es idempotente.
#
# ESTADO (por defecto, compartido entre worktrees del mismo repo):
#   ${XDG_STATE_HOME:-~/.local/state}/swal-queue/<repo>-<sha256[0:8]>/
#     .lock          flock(1) de todas las mutaciones
#     tasks/<id>.rec registro key<TAB>value (sin JSON, sin jq, sin python)
#   Override: SWAL_QUEUE_DIR=/ruta
#
# VARIABLES:
#   SWAL_AGENT              dueño por defecto para claim/done/fail/heartbeat
#   SWAL_STALE_MIN          umbral (min) para marcar [STALE >Nm] en `who` (default 60)
#   SWAL_QUEUE_DIR          directorio de estado alternativo
#   SWAL_QUEUE_LOCK_TIMEOUT segundos de espera del lock (default 10)
#   SWAL_QUEUE_MIRROR=0     desactiva el espejo `gestalt task-create`
#   SWAL_QUEUE_BUS=1        emite eventos al bus de Gestalt (claim/done/fail).
#                           OJO: el `bus push` del binario 1.0.0 escribe en el
#                           state.db REAL del nodo aunque se le pase --url
#                           (verificado); por eso está apagado por defecto.
#   GESTALT_BIN             binario gestalt (default ~/.local/bin/gestalt)
#
# CÓDIGOS DE SALIDA:
#   0 ok · 1 uso/validación · 2 conflicto (isla solapada, tarea tomada, no eres
#   el dueño) · 3 lock ocupado o error de E/S.
#
# NO modifica el código de Gestalt ni su state.db. Sin MCP. Solo bash+coreutils
# (flock, sha256sum, sort, paste, date) y, opcionalmente, el binario gestalt.

set -u -o pipefail

readonly EX_OK=0 EX_USAGE=1 EX_CONFLICT=2 EX_IO=3
readonly QUEUE_VERSION="1.0.0"
readonly REC_KEYS=(id name desc island owner status created_at claimed_at finished_at note updated_at)

if (( BASH_VERSINFO[0] < 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] < 3) )); then
    printf 'swal-queue: requiere bash >= 4.3 (actual %s)\n' "$BASH_VERSION" >&2
    exit $EX_USAGE
fi

die() { printf 'swal-queue: %s\n' "$2" >&2; exit "$1"; }
warn() { printf 'swal-queue: aviso: %s\n' "$*" >&2; }

# ---------------------------------------------------------------- estado

resolve_queue_dir() {
    if [[ -n ${SWAL_QUEUE_DIR:-} ]]; then
        printf '%s' "$SWAL_QUEUE_DIR"
        return
    fi
    local gc root key digest base
    if gc=$(git rev-parse --git-common-dir 2>/dev/null) && [[ -n $gc ]]; then
        [[ $gc == /* ]] || gc="$PWD/$gc"
        root=$(cd "$(dirname "$gc")" && pwd) || root=$PWD
        key=$(basename "$root")
    else
        root=$PWD
        key=default
    fi
    digest=$(printf '%s' "$root" | sha256sum | cut -c1-8)
    base=${XDG_STATE_HOME:-$HOME/.local/state}
    printf '%s/swal-queue/%s-%s' "$base" "$key" "$digest"
}

QUEUE_DIR=$(resolve_queue_dir)
TASKS_DIR="$QUEUE_DIR/tasks"
REPO_LABEL=$(basename "$QUEUE_DIR")
REPO_LABEL=${REPO_LABEL%-*}
LOCK_FD=""

usage() {
    cat <<EOF
swal-queue $QUEUE_VERSION — cola de agentes con isla y dueño (ledger propio; Gestalt solo espejo)

USO
  swal-queue.sh add       --name <texto> [--id <id>] --island <a,b> [--owner <agente>] [--desc <texto>]
  swal-queue.sh list      [--status pending|claimed|done|failed|all] [--owner <agente>] [--tsv] [--check-dirty]
  swal-queue.sh claim     <id> [--owner <agente>]
  swal-queue.sh heartbeat <id> [--owner <agente>]
  swal-queue.sh reclaim   <id> --after <min> [--owner <agente>] [--reason <texto>] [--claim]
  swal-queue.sh reclaim   --all --after <min> [--owner <agente>] [--reason <texto>] [--claim]
  swal-queue.sh done      <id> [--owner <agente>] [--note <texto>]
  swal-queue.sh fail      <id> [--owner <agente>] --reason <texto>
  swal-queue.sh who       [--tsv]

TTL / STALE
  heartbeat <id>   renueva updated_at (solo el dueño de una tarea claimed)
  reclaim <id>|--all --after <min> [--claim] [--reason <texto>]
                   libera a pending (o reclama si --claim) tareas claimed sin
                   actividad (updated_at, o claimed_at) hace >= <min> minutos;
                   actividad reciente => EX_CONFLICT (minutos y dueño actual)
  SWAL_STALE_MIN   umbral en minutos para [STALE >Nm] en `who` (default 60)
  list --check-dirty
                   advierte archivos modificados sin claim activo que los cubra
                   (incluye los cubiertos solo por tareas pending sin reclamar)

ISLAS (prefijos de ruta, sin globs)
  "src/a,docs"  toca src/a/** y docs/**; solapa con "src" y con "src/a/b"
  "-"           no escribe ficheros (nunca solapa)
  "*"           todo el repo (solapa con todo salvo "-")

ESTADO  $QUEUE_DIR
  Compartido por todos los worktrees de este repo. Override: SWAL_QUEUE_DIR.
  Dueño por defecto: --owner o \$SWAL_AGENT.

SALIDA
  0 ok · 1 uso/validación · 2 conflicto · 3 lock/E/S
EOF
}

# ---------------------------------------------------------------- utilidades

validate_text() { # valor campo
    [[ -n $1 ]] || die $EX_USAGE "$2 no puede estar vacío"
    [[ $1 != *[$'\t\n\r']* ]] || die $EX_USAGE "$2 no puede contener tabuladores ni saltos de línea"
}

validate_id() {
    [[ $1 =~ ^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$ ]] \
        || die $EX_USAGE "id inválido '$1' (usa [A-Za-z0-9._-], máx 64, sin empezar por '.')"
}

normalize_island() { # imprime isla normalizada (comas, ordenada, sin duplicados)
    local raw=$1 part
    local -a parts=() out=()
    [[ -n $raw ]] || die $EX_USAGE "falta --island (usa '-' si la tarea no escribe ficheros)"
    IFS=',' read -ra parts <<< "$raw"
    for part in "${parts[@]}"; do
        part=${part#"${part%%[![:space:]]*}"}
        part=${part%"${part##*[![:space:]]}"}
        [[ -n $part ]] || die $EX_USAGE "isla con elemento vacío: '$raw'"
        if [[ $part == "-" || $part == "*" ]]; then
            out+=("$part")
            continue
        fi
        [[ $part == *'*'* ]] && die $EX_USAGE "globs no soportados en isla ('$part'); usa prefijos de ruta"
        [[ $part == *[[:space:]]* ]] && die $EX_USAGE "la isla no admite espacios ('$part')"
        [[ $part == *[\"\\]* ]] && die $EX_USAGE "la isla no admite comillas ni barras invertidas ('$part')"
        part=${part#./}
        part=${part#/}
        part=${part%/}
        [[ -n $part ]] || die $EX_USAGE "isla inválida: '$raw'"
        [[ "/$part/" == *"/../"* ]] && die $EX_USAGE "la isla no puede salir del repo ('$part')"
        out+=("$part")
    done
    printf '%s\n' "${out[@]}" | sort -u | paste -sd, -
}

islands_overlap() { # isla_a isla_b -> 0 si solapan
    local a=$1 b=$2 x y
    [[ $a == "-" || $b == "-" ]] && return 1
    [[ $a == "*" || $b == "*" ]] && return 0
    local -a A=() B=()
    IFS=',' read -ra A <<< "$a"
    IFS=',' read -ra B <<< "$b"
    for x in "${A[@]}"; do
        for y in "${B[@]}"; do
            [[ $x == "$y" || $x == "$y"/* || $y == "$x"/* ]] && return 0
        done
    done
    return 1
}

shared_paths() { # isla_a isla_b -> intersección concreta (la ruta más específica)
    local a=$1 b=$2 x y
    local -a A=() B=() out=()
    [[ $a == "-" || $b == "-" ]] && return 0
    if [[ $a == "*" ]]; then printf '%s' "$b"; return 0; fi
    if [[ $b == "*" ]]; then printf '%s' "$a"; return 0; fi
    IFS=',' read -ra A <<< "$a"
    IFS=',' read -ra B <<< "$b"
    for x in "${A[@]}"; do
        for y in "${B[@]}"; do
            if [[ $x == "$y" || $x == "$y"/* ]]; then out+=("$x")
            elif [[ $y == "$x"/* ]]; then out+=("$y")
            fi
        done
    done
    (( ${#out[@]} == 0 )) && return 0
    printf '%s\n' "${out[@]}" | sort -u | paste -sd, -
}

record_path() { printf '%s/%s.rec' "$TASKS_DIR" "$1"; }

load_record() { # id nombre_array -> 0 si existe
    local id=$1
    local -n _rec=$2
    _rec=()
    local file key value
    file=$(record_path "$id")
    [[ -f $file ]] || return 1
    while IFS=$'\t' read -r key value || [[ -n ${key:-} ]]; do
        [[ -z $key ]] && continue
        _rec[$key]=$value
    done < "$file"
    [[ -n ${_rec[id]:-} ]]
}

save_record() { # nombre_array
    local -n _rec=$1
    local file tmp key
    file=$(record_path "${_rec[id]}")
    tmp="$file.tmp.$$"
    for key in "${REC_KEYS[@]}"; do
        printf '%s\t%s\n' "$key" "${_rec[$key]:-}"
    done > "$tmp" || { rm -f "$tmp"; die $EX_IO "no pude escribir $tmp"; }
    mv -f "$tmp" "$file" || { rm -f "$tmp"; die $EX_IO "no pude mover $tmp"; }
}

acquire_lock() { # x|s
    mkdir -p "$TASKS_DIR" || die $EX_IO "no pude crear $TASKS_DIR"
    exec {LOCK_FD}>>"$QUEUE_DIR/.lock" || die $EX_IO "no pude abrir $QUEUE_DIR/.lock"
    local mode=-$1 timeout=${SWAL_QUEUE_LOCK_TIMEOUT:-10}
    if ! flock -w "$timeout" "$mode" "$LOCK_FD"; then
        exec {LOCK_FD}>&-
        LOCK_FD=""
        die $EX_IO "lock ocupado >${timeout}s ($QUEUE_DIR/.lock); reintenta"
    fi
}

release_lock() {
    [[ -n $LOCK_FD ]] || return 0
    flock -u "$LOCK_FD" 2>/dev/null || true
    exec {LOCK_FD}>&-
    LOCK_FD=""
}

now_iso() { date -u +%Y-%m-%dT%H:%M:%SZ; }

age_minutes() { # iso8601 -> minutos (vacío si no parseable)
    local ts
    ts=$(date -d "$1" +%s 2>/dev/null) || return 0
    printf '%s' "$(( ( $(date +%s) - ts ) / 60 ))"
}

validate_minutes() { # valor campo
    [[ $1 =~ ^[0-9]+$ ]] || die $EX_USAGE "$2 inválido '$1' (entero >= 0 minutos)"
}

stale_threshold_min() { # imprime SWAL_STALE_MIN validado (default 60)
    local m=${SWAL_STALE_MIN:-60}
    validate_minutes "$m" "SWAL_STALE_MIN"
    printf '%s' "$m"
}

activity_ref() { # nombre_array -> updated_at, o claimed_at si está vacío
    local -n _ref_rec=$1
    if [[ -n ${_ref_rec[updated_at]:-} ]]; then
        printf '%s' "${_ref_rec[updated_at]}"
    else
        printf '%s' "${_ref_rec[claimed_at]:-}"
    fi
}

file_matches_island() { # ruta_repo isla -> 0 si la isla cubre la ruta
    local file=$1 island=$2 part
    [[ $island == "-" ]] && return 1
    [[ $island == "*" ]] && return 0
    local -a parts=()
    IFS=',' read -ra parts <<< "$island"
    for part in "${parts[@]}"; do
        [[ $file == "$part" || $file == "$part"/* ]] && return 0
    done
    return 1
}

trunc() { # texto ancho
    local s=$1 n=$2
    if (( ${#s} > n )); then printf '%s~' "${s:0:n-1}"; else printf '%s' "$s"; fi
}

# conflictos con tareas activas: imprime id<TAB>owner<TAB>isla<TAB>solape
conflicts_with() { # isla excluir_id
    local island=$1 exclude=$2 file id shared
    local -A R=()
    for file in "$TASKS_DIR"/*.rec; do
        [[ -e $file ]] || continue
        id=$(basename "$file" .rec)
        [[ $id == "$exclude" ]] && continue
        load_record "$id" R || continue
        [[ ${R[status]:-} == claimed ]] || continue
        islands_overlap "$island" "${R[island]:-}" || continue
        shared=$(shared_paths "$island" "${R[island]:-}")
        printf '%s\t%s\t%s\t%s\n' "$id" "${R[owner]:-?}" "${R[island]:-}" "${shared:--}"
    done
}

# ---------------------------------------------------------------- gestalt (espejo opcional)

gestalt_bin() { printf '%s' "${GESTALT_BIN:-$HOME/.local/bin/gestalt}"; }

mirror_add() { # id nombre isla owner
    [[ ${SWAL_QUEUE_MIRROR:-1} == 0 ]] && return 0
    local bin; bin=$(gestalt_bin)
    [[ -x $bin ]] || { warn "gestalt no ejecutable en $bin; espejo omitido"; return 0; }
    local label="$2 [isla:$3] [owner:${4:--}]"
    "$bin" task-create --db "$QUEUE_DIR/gestalt-tasks.json" --id "$1" \
        --name "$label" --description "swal-queue id=$1 island=$3 owner=${4:--}" \
        >/dev/null 2>&1 \
        || warn "el espejo en gestalt falló (no afecta la cola)"
}

emit_bus() { # event_type state id isla owner resumen
    # El binario 1.0.0 escribe el evento en ~/.gestalt/state.db aunque el --url
    # apunte a otro servidor (verificado 2026-12-08), así que esto es opt-in.
    [[ ${SWAL_QUEUE_BUS:-0} == 1 ]] || return 0
    local bin; bin=$(gestalt_bin)
    [[ -x $bin ]] || { warn "gestalt no ejecutable en $bin; bus omitido"; return 0; }
    local metadata
    metadata=$(printf '{"task":"%s","island":"%s","owner":"%s","queue":"swal-queue"}' "$3" "$4" "$5")
    "$bin" bus push --agent "$5" --event-type "$1" --project "$REPO_LABEL" \
        --state "$2" --metadata "$metadata" "$6" >/dev/null 2>&1 \
        || warn "bus push falló (no fatal)"
}

# ---------------------------------------------------------------- comandos

cmd_add() {
    local id="" name="" island_raw="" owner="" desc=""
    while [[ $# -gt 0 ]]; do
        case $1 in
            --id)      [[ $# -ge 2 ]] || die $EX_USAGE "falta valor para --id"; id=$2; shift 2 ;;
            --name)    [[ $# -ge 2 ]] || die $EX_USAGE "falta valor para --name"; name=$2; shift 2 ;;
            --island)  [[ $# -ge 2 ]] || die $EX_USAGE "falta valor para --island"; island_raw=$2; shift 2 ;;
            --owner)   [[ $# -ge 2 ]] || die $EX_USAGE "falta valor para --owner"; owner=$2; shift 2 ;;
            --desc)    [[ $# -ge 2 ]] || die $EX_USAGE "falta valor para --desc"; desc=$2; shift 2 ;;
            -h|--help) usage; exit $EX_OK ;;
            *) die $EX_USAGE "opción desconocida en add: $1" ;;
        esac
    done
    validate_text "$name" "--name"
    validate_text "$island_raw" "--island"
    local island
    island=$(normalize_island "$island_raw") || exit $?
    [[ -n $island ]] || die $EX_USAGE "isla inválida"
    if [[ -z $id ]]; then
        id="q-$(date -u +%Y%m%d%H%M%S)-$RANDOM"
    fi
    validate_id "$id"
    if [[ -n $owner ]]; then validate_text "$owner" "--owner"; fi
    if [[ -n $desc ]]; then validate_text "$desc" "--desc"; fi

    acquire_lock x
    if [[ -f $(record_path "$id") ]]; then
        release_lock
        die $EX_CONFLICT "ya existe una tarea '$id' (usa otro --id)"
    fi
    local -A R=()
    R=([id]="$id" [name]="$name" [desc]="$desc" [island]="$island" [owner]="$owner"
        [status]=pending [created_at]="$(now_iso)" [claimed_at]="" [finished_at]="" [note]="" [updated_at]="$(now_iso)")
    local conflicts
    conflicts=$(conflicts_with "$island" "")
    save_record R
    release_lock

    printf 'creada %s  isla=%s  owner=%s\n' "$id" "$island" "${owner:--}"
    printf '  %s\n' "$name"
    if [[ -n $conflicts ]]; then
        warn "la isla solapa con tareas activas; claim será rechazado hasta que terminen:"
        printf '%s\n' "$conflicts" | while IFS=$'\t' read -r cid cowner cisla cshared; do
            printf '  - %s (%s) isla=%s solape=%s\n' "$cid" "$cowner" "$cisla" "$cshared" >&2
        done
    fi
    mirror_add "$id" "$name" "$island" "$owner"
    return $EX_OK
}

check_dirty() { # pending_tsv claimed_tsv tsv_flag -> advierte archivos sin claim activo que los cubra
    local pending_lines=$1 claimed_lines=$2 tsv_flag=$3
    local root=""
    root=$(git rev-parse --show-toplevel 2>/dev/null) || {
        warn "check-dirty: no es un repositorio git; no se puede comparar el worktree"
        return $EX_OK
    }
    local -a dirty_files=()
    local line path_raw fpath
    while IFS= read -r line || [[ -n $line ]]; do
        [[ -n $line ]] || continue
        path_raw=${line:3}
        [[ $path_raw == *" -> "* ]] && path_raw=${path_raw##* -> }
        path_raw=${path_raw#\"}
        path_raw=${path_raw%\"}
        [[ -n $path_raw ]] || continue
        dirty_files+=("$path_raw")
    done < <(git -C "$root" status --porcelain 2>/dev/null)
    if (( ${#dirty_files[@]} == 0 )); then
        if (( tsv_flag )); then
            printf 'check-dirty: sin cambios en el worktree\n' >&2
        else
            printf 'check-dirty: sin cambios en el worktree\n'
        fi
        return $EX_OK
    fi
    local uncovered=0 covered=0
    for fpath in "${dirty_files[@]}"; do
        local hit_claimed="" hit_pending_id="" hit_pending_island="" pid pisla cline
        if [[ -n $claimed_lines ]]; then
            while IFS=$'\t' read -r pid pisla; do
                [[ -n $pid ]] || continue
                if file_matches_island "$fpath" "$pisla"; then hit_claimed=$pid; break; fi
            done <<< "$claimed_lines"
        fi
        if [[ -n $hit_claimed ]]; then
            covered=$((covered + 1))
            continue
        fi
        if [[ -n $pending_lines ]]; then
            while IFS=$'\t' read -r pid pisla; do
                [[ -n $pid ]] || continue
                if file_matches_island "$fpath" "$pisla"; then
                    hit_pending_id=$pid; hit_pending_island=$pisla; break
                fi
            done <<< "$pending_lines"
        fi
        uncovered=$((uncovered + 1))
        if [[ -n $hit_pending_id ]]; then
            warn "check-dirty: archivo modificado sin claim activo: $fpath (tarea pending $hit_pending_id isla=$hit_pending_island sin reclamar)"
        else
            warn "check-dirty: archivo modificado sin claim activo: $fpath (sin tarea pending que lo cubra)"
        fi
        printf 'dirty-sin-claim: %s\n' "$fpath" >&2
    done
    local summary
    summary=$(printf 'check-dirty: %d archivo(s) modificado(s) sin claim activo · %d cubierto(s) por claim' "$uncovered" "$covered")
    if (( tsv_flag )); then printf '%s\n' "$summary" >&2; else printf '%s\n' "$summary"; fi
    return $EX_OK
}

cmd_list() {
    local status_filter="all" owner_filter="" tsv=0 check_dirty_flag=0
    while [[ $# -gt 0 ]]; do
        case $1 in
            --status) [[ $# -ge 2 ]] || die $EX_USAGE "falta valor para --status"; status_filter=$2; shift 2 ;;
            --owner)  [[ $# -ge 2 ]] || die $EX_USAGE "falta valor para --owner"; owner_filter=$2; shift 2 ;;
            --tsv)    tsv=1; shift ;;
            --check-dirty) check_dirty_flag=1; shift ;;
            -h|--help) usage; exit $EX_OK ;;
            *) die $EX_USAGE "opción desconocida en list: $1" ;;
        esac
    done
    case $status_filter in
        pending|claimed|done|failed|all) ;;
        *) die $EX_USAGE "estado inválido '$status_filter' (pending|claimed|done|failed|all)" ;;
    esac

    acquire_lock s
    local -a rows=()
    local pending_lines="" claimed_lines=""
    local file id
    local -A R=()
    for file in "$TASKS_DIR"/*.rec; do
        [[ -e $file ]] || continue
        id=$(basename "$file" .rec)
        load_record "$id" R || continue
        if [[ ${R[status]:-} == pending ]]; then
            pending_lines+=$(printf '%s\t%s\n' "$id" "${R[island]:-}")$'\n'
        elif [[ ${R[status]:-} == claimed ]]; then
            claimed_lines+=$(printf '%s\t%s\n' "$id" "${R[island]:-}")$'\n'
        fi
        [[ ${R[status]:-} == "$status_filter" || $status_filter == all ]] || continue
        [[ -z $owner_filter || ${R[owner]:-} == "$owner_filter" ]] || continue
        rows+=("$(printf '%s\t%s\t%s\t%s\t%s\t%s' \
            "${R[created_at]:-}" "$id" "${R[status]:-?}" "${R[owner]:--}" \
            "${R[island]:--}" "${R[name]:-}")")
    done
    release_lock

    if (( ${#rows[@]} == 0 )) && (( ! tsv )); then
        if [[ $status_filter == all ]]; then printf 'cola vacía\n'
        else printf 'cola vacía (sin tareas en estado %s)\n' "$status_filter"; fi
        if (( check_dirty_flag )); then check_dirty "$pending_lines" "$claimed_lines" "$tsv"; fi
        return $EX_OK
    fi
    local line
    if (( tsv )); then
        printf '#id\tstatus\towner\tisland\tname\n'
        if (( ${#rows[@]} > 0 )); then
            while IFS= read -r line; do
                printf '%s\n' "${line#*$'\t'}"
            done < <(printf '%s\n' "${rows[@]}" | sort)
        fi
        if (( check_dirty_flag )); then check_dirty "$pending_lines" "$claimed_lines" "$tsv"; fi
        return $EX_OK
    fi
    if (( ${#rows[@]} == 0 )); then
        if (( check_dirty_flag )); then check_dirty "$pending_lines" "$claimed_lines" "$tsv"; fi
        return $EX_OK
    fi
    printf '%-22s %-8s %-12s %-38s %s\n' "ID" "STATUS" "OWNER" "ISLAND" "NAME"
    printf '%s\n' "------------------------------------------------------------------------------------------------"
    while IFS= read -r line; do
        local cid cstatus cowner cisla cname
        IFS=$'\t' read -r _ cid cstatus cowner cisla cname <<< "$line"
        printf '%-22s %-8s %-12s %-38s %s\n' "$cid" "$cstatus" "$cowner" \
            "$(trunc "$cisla" 38)" "$(trunc "$cname" 60)"
    done < <(printf '%s\n' "${rows[@]}" | sort)
    if (( check_dirty_flag )); then check_dirty "$pending_lines" "$claimed_lines" "$tsv"; fi
    return $EX_OK
}

resolve_owner() { # owner_de_flag
    local owner=${1:-${SWAL_AGENT:-}}
    [[ -n $owner ]] || die $EX_USAGE "falta --owner (o exporta SWAL_AGENT)"
    validate_text "$owner" "--owner"
    printf '%s' "$owner"
}

cmd_claim() {
    local id="" owner_flag=""
    while [[ $# -gt 0 ]]; do
        case $1 in
            --owner) [[ $# -ge 2 ]] || die $EX_USAGE "falta valor para --owner"; owner_flag=$2; shift 2 ;;
            -h|--help) usage; exit $EX_OK ;;
            -*) die $EX_USAGE "opción desconocida en claim: $1" ;;
            *) [[ -z $id ]] || die $EX_USAGE "claim acepta un solo id"; id=$1; shift ;;
        esac
    done
    [[ -n $id ]] || die $EX_USAGE "uso: swal-queue.sh claim <id> [--owner <agente>]"
    validate_id "$id"
    local owner
    owner=$(resolve_owner "$owner_flag") || exit $?

    acquire_lock x
    local -A R=()
    load_record "$id" R || { release_lock; die $EX_USAGE "no existe la tarea '$id'"; }
    local status=${R[status]:-pending} current=${R[owner]:-}
    if [[ $status == claimed && $current == "$owner" ]]; then
        release_lock
        printf 'ya reclamada por %s: %s\n' "$owner" "$id"
        return $EX_OK
    fi
    if [[ $status == claimed ]]; then
        local since=${R[claimed_at]:-?}
        release_lock
        die $EX_CONFLICT "$id ya está reclamada por '$current' desde $since"
    fi
    if [[ $status != pending ]]; then
        release_lock
        die $EX_CONFLICT "$id no está pendiente (status=$status)"
    fi
    if [[ -n $current && $current != "$owner" ]]; then
        release_lock
        die $EX_CONFLICT "$id está reservada para '$current'"
    fi
    local conflicts first
    conflicts=$(conflicts_with "${R[island]:-}" "$id")
    if [[ -n $conflicts ]]; then
        first=$(printf '%s\n' "$conflicts" | head -1 | cut -f1)
        release_lock
        printf 'swal-queue: conflicto de isla al reclamar %s (exit 2)\n' "$id" >&2
        printf '  isla de %s: %s\n' "$id" "${R[island]:-}" >&2
        printf '  tareas activas que solapan:\n' >&2
        printf '%s\n' "$conflicts" | while IFS=$'\t' read -r cid cowner cisla cshared; do
            printf '    - %s (owner=%s) isla=%s  solape=%s\n' "$cid" "$cowner" "$cisla" "$cshared" >&2
        done
        printf '  libera esa isla con: swal-queue.sh done %s   (o fail %s --reason ...)\n' \
            "$first" "$first" >&2
        exit $EX_CONFLICT
    fi
    R[status]=claimed
    R[owner]="$owner"
    R[claimed_at]="$(now_iso)"
    R[updated_at]="$(now_iso)"
    save_record R
    release_lock

    printf 'reclamada %s por %s  isla=%s\n' "$id" "$owner" "${R[island]:-}"
    printf '  %s\n' "${R[name]:-}"
    emit_bus swal_queue_claim Running "$id" "${R[island]:-}" "$owner" \
        "claim $id por $owner (isla ${R[island]:-})"
    return $EX_OK
}

cmd_heartbeat() {
    local id="" owner_flag=""
    while [[ $# -gt 0 ]]; do
        case $1 in
            --owner) [[ $# -ge 2 ]] || die $EX_USAGE "falta valor para --owner"; owner_flag=$2; shift 2 ;;
            -h|--help) usage; exit $EX_OK ;;
            -*) die $EX_USAGE "opción desconocida en heartbeat: $1" ;;
            *) [[ -z $id ]] || die $EX_USAGE "heartbeat acepta un solo id"; id=$1; shift ;;
        esac
    done
    [[ -n $id ]] || die $EX_USAGE "uso: swal-queue.sh heartbeat <id> [--owner <agente>]"
    validate_id "$id"
    local owner
    owner=$(resolve_owner "$owner_flag") || exit $?

    acquire_lock x
    local -A R=()
    load_record "$id" R || { release_lock; die $EX_USAGE "no existe la tarea '$id'"; }
    local status=${R[status]:-pending}
    if [[ $status != claimed ]]; then
        release_lock
        die $EX_CONFLICT "$id no está reclamada (status=$status); heartbeat exige claimed"
    fi
    if [[ ${R[owner]:-} != "$owner" ]]; then
        local current=${R[owner]:-?}
        release_lock
        die $EX_CONFLICT "$id la tiene '$current', no '$owner'"
    fi
    R[updated_at]="$(now_iso)"
    save_record R
    release_lock
    printf 'heartbeat %s por %s updated_at=%s\n' "$id" "$owner" "${R[updated_at]}"
    return $EX_OK
}

cmd_reclaim() {
    local id="" owner_flag="" reason="" after_min="" claim_flag=0 all_flag=0
    while [[ $# -gt 0 ]]; do
        case $1 in
            --after)  [[ $# -ge 2 ]] || die $EX_USAGE "falta valor para --after"; after_min=$2; shift 2 ;;
            --owner)  [[ $# -ge 2 ]] || die $EX_USAGE "falta valor para --owner"; owner_flag=$2; shift 2 ;;
            --reason) [[ $# -ge 2 ]] || die $EX_USAGE "falta valor para --reason"; reason=$2; shift 2 ;;
            --claim)  claim_flag=1; shift ;;
            --all)    all_flag=1; shift ;;
            -h|--help) usage; exit $EX_OK ;;
            -*)       die $EX_USAGE "opción desconocida en reclaim: $1" ;;
            *)        [[ -z $id ]] || die $EX_USAGE "reclaim acepta un solo id (o --all)"; id=$1; shift ;;
        esac
    done
    [[ -n $after_min ]] || die $EX_USAGE "reclaim exige --after <min>"
    validate_minutes "$after_min" "--after"
    if [[ -n $reason ]]; then validate_text "$reason" "--reason"; else reason="stale reclaim (TTL)"; fi
    if [[ -n $owner_flag ]]; then validate_text "$owner_flag" "--owner"; fi
    if (( all_flag )) && [[ -n $id ]]; then
        die $EX_USAGE "reclaim --all no acepta un <id> concreto"
    fi
    if (( ! all_flag )) && [[ -z $id ]]; then
        die $EX_USAGE "uso: swal-queue.sh reclaim <id> --after <min> [--owner <agente>] [--reason <texto>] [--claim]"
    fi
    if [[ -n $id ]]; then validate_id "$id"; fi
    local actor=""
    if (( claim_flag )); then
        actor=$(resolve_owner "$owner_flag") || exit $?
    else
        actor=${owner_flag:-${SWAL_AGENT:-desconocido}}
    fi

    acquire_lock x
    if (( all_flag )); then
        local -A R=()
        local -a out_lines=()
        local file tid reclaimed=0 skipped_fresh=0 skipped_conflict=0
        for file in "$TASKS_DIR"/*.rec; do
            [[ -e $file ]] || continue
            tid=$(basename "$file" .rec)
            load_record "$tid" R || continue
            [[ ${R[status]:-} == claimed ]] || continue
            local ref age prev_owner note_text conflicts first
            ref=$(activity_ref R)
            age=$(age_minutes "$ref")
            if [[ -z $age ]]; then skipped_fresh=$((skipped_fresh + 1)); continue; fi
            if (( age < after_min )); then skipped_fresh=$((skipped_fresh + 1)); continue; fi
            prev_owner=${R[owner]:-?}
            note_text=$(printf 'reclaim: owner_anterior=%s actor=%s motivo=%s edad_min=%s' "$prev_owner" "$actor" "$reason" "$age")
            if (( claim_flag )); then
                conflicts=$(conflicts_with "${R[island]:-}" "$tid")
                if [[ -n $conflicts ]]; then
                    first=$(printf '%s\n' "$conflicts" | head -1 | cut -f1)
                    skipped_conflict=$((skipped_conflict + 1))
                    printf 'swal-queue: aviso: reclaim --all omite %s por conflicto de isla con %s\n' "$tid" "$first" >&2
                    continue
                fi
                R[status]=claimed
                R[owner]="$actor"
                R[claimed_at]="$(now_iso)"
                R[updated_at]="$(now_iso)"
                R[note]="$note_text"
                save_record R
                reclaimed=$((reclaimed + 1))
                out_lines+=("$(printf 'reclaim %s: owner_anterior=%s -> claimed por %s (edad %sm >= %sm) motivo=%s' "$tid" "$prev_owner" "$actor" "$age" "$after_min" "$reason")")
            else
                R[status]=pending
                R[owner]=""
                R[claimed_at]=""
                R[updated_at]="$(now_iso)"
                R[note]="$note_text"
                save_record R
                reclaimed=$((reclaimed + 1))
                out_lines+=("$(printf 'reclaim %s: owner_anterior=%s -> pending (edad %sm >= %sm) motivo=%s' "$tid" "$prev_owner" "$age" "$after_min" "$reason")")
            fi
        done
        release_lock
        if (( ${#out_lines[@]} > 0 )); then printf '%s\n' "${out_lines[@]}"; fi
        printf 'reclaim --all: %d reclamada(s) · %d omitida(s) por actividad reciente · %d omitida(s) por conflicto\n' \
            "$reclaimed" "$skipped_fresh" "$skipped_conflict"
        return $EX_OK
    fi

    local -A R=()
    load_record "$id" R || { release_lock; die $EX_USAGE "no existe la tarea '$id'"; }
    local status=${R[status]:-pending}
    if [[ $status != claimed ]]; then
        release_lock
        die $EX_CONFLICT "$id no está reclamada (status=$status); reclaim exige claimed"
    fi
    local current=${R[owner]:-?}
    local ref age
    ref=$(activity_ref R)
    age=$(age_minutes "$ref")
    if [[ -z $age ]]; then
        release_lock
        die $EX_CONFLICT "$id sin fecha de actividad verificable (updated_at/claimed_at vacíos); owner actual='$current'"
    fi
    if (( age < after_min )); then
        release_lock
        die $EX_CONFLICT "$id tiene actividad reciente: hace ${age}m (< ${after_min}m); owner actual='$current' (última actividad $ref)"
    fi
    local prev_owner=$current
    local note_text
    note_text=$(printf 'reclaim: owner_anterior=%s actor=%s motivo=%s edad_min=%s' "$prev_owner" "$actor" "$reason" "$age")
    if (( claim_flag )); then
        local conflicts first
        conflicts=$(conflicts_with "${R[island]:-}" "$id")
        if [[ -n $conflicts ]]; then
            first=$(printf '%s\n' "$conflicts" | head -1 | cut -f1)
            release_lock
            die $EX_CONFLICT "$id no se puede reclamar al reclaim: isla en conflicto con '$first' (owner_anterior='$prev_owner')"
        fi
        R[status]=claimed
        R[owner]="$actor"
        R[claimed_at]="$(now_iso)"
        R[updated_at]="$(now_iso)"
        R[note]="$note_text"
        save_record R
        release_lock
        printf 'reclaim %s: owner_anterior=%s -> claimed por %s (edad %sm >= %sm) motivo=%s\n' \
            "$id" "$prev_owner" "$actor" "$age" "$after_min" "$reason"
        return $EX_OK
    fi
    R[status]=pending
    R[owner]=""
    R[claimed_at]=""
    R[updated_at]="$(now_iso)"
    R[note]="$note_text"
    save_record R
    release_lock
    printf 'reclaim %s: owner_anterior=%s -> pending (edad %sm >= %sm) motivo=%s\n' \
        "$id" "$prev_owner" "$age" "$after_min" "$reason"
    return $EX_OK
}

cmd_done() {
    local id="" owner_flag="" note="ok"
    while [[ $# -gt 0 ]]; do
        case $1 in
            --owner) [[ $# -ge 2 ]] || die $EX_USAGE "falta valor para --owner"; owner_flag=$2; shift 2 ;;
            --note)  [[ $# -ge 2 ]] || die $EX_USAGE "falta valor para --note"; note=$2; shift 2 ;;
            -h|--help) usage; exit $EX_OK ;;
            -*) die $EX_USAGE "opción desconocida en done: $1" ;;
            *) [[ -z $id ]] || die $EX_USAGE "done acepta un solo id"; id=$1; shift ;;
        esac
    done
    [[ -n $id ]] || die $EX_USAGE "uso: swal-queue.sh done <id> [--owner <agente>] [--note <texto>]"
    validate_id "$id"
    validate_text "$note" "--note"
    local owner
    owner=$(resolve_owner "$owner_flag") || exit $?

    acquire_lock x
    local -A R=()
    load_record "$id" R || { release_lock; die $EX_USAGE "no existe la tarea '$id'"; }
    local status=${R[status]:-pending}
    if [[ $status != claimed ]]; then
        release_lock
        die $EX_CONFLICT "$id no está reclamada (status=$status); primero claim"
    fi
    if [[ ${R[owner]:-} != "$owner" ]]; then
        local current=${R[owner]:-?}
        release_lock
        die $EX_CONFLICT "$id la tiene '$current', no '$owner'"
    fi
    R[status]=done
    R[finished_at]="$(now_iso)"
    R[note]="$note"
    R[updated_at]="$(now_iso)"
    local island=${R[island]:-}
    save_record R
    release_lock

    printf 'terminada %s  isla liberada=%s  nota=%s\n' "$id" "$island" "$note"
    emit_bus swal_queue_done Success "$id" "$island" "$owner" "done $id por $owner: $note"
    return $EX_OK
}

cmd_fail() {
    local id="" owner_flag="" reason=""
    while [[ $# -gt 0 ]]; do
        case $1 in
            --owner)  [[ $# -ge 2 ]] || die $EX_USAGE "falta valor para --owner"; owner_flag=$2; shift 2 ;;
            --reason) [[ $# -ge 2 ]] || die $EX_USAGE "falta valor para --reason"; reason=$2; shift 2 ;;
            -h|--help) usage; exit $EX_OK ;;
            -*) die $EX_USAGE "opción desconocida en fail: $1" ;;
            *) [[ -z $id ]] || die $EX_USAGE "fail acepta un solo id"; id=$1; shift ;;
        esac
    done
    [[ -n $id ]] || die $EX_USAGE "uso: swal-queue.sh fail <id> --reason <texto> [--owner <agente>]"
    validate_id "$id"
    validate_text "$reason" "--reason"
    local owner
    owner=$(resolve_owner "$owner_flag") || exit $?

    acquire_lock x
    local -A R=()
    load_record "$id" R || { release_lock; die $EX_USAGE "no existe la tarea '$id'"; }
    local status=${R[status]:-pending}
    if [[ $status != claimed ]]; then
        release_lock
        die $EX_CONFLICT "$id no está reclamada (status=$status); primero claim"
    fi
    if [[ ${R[owner]:-} != "$owner" ]]; then
        local current=${R[owner]:-?}
        release_lock
        die $EX_CONFLICT "$id la tiene '$current', no '$owner'"
    fi
    R[status]=failed
    R[finished_at]="$(now_iso)"
    R[note]="$reason"
    R[updated_at]="$(now_iso)"
    local island=${R[island]:-}
    save_record R
    release_lock

    printf 'fallida %s  isla liberada=%s  motivo=%s\n' "$id" "$island" "$reason"
    emit_bus swal_queue_fail Crashed "$id" "$island" "$owner" "fail $id por $owner: $reason"
    return $EX_OK
}

cmd_who() {
    local tsv=0
    while [[ $# -gt 0 ]]; do
        case $1 in
            --tsv) tsv=1; shift ;;
            -h|--help) usage; exit $EX_OK ;;
            *) die $EX_USAGE "opción desconocida en who: $1" ;;
        esac
    done

    local stale_min
    stale_min=$(stale_threshold_min) || exit $?

    acquire_lock s
    local file id pending=0
    local -A owners=() R=()
    for file in "$TASKS_DIR"/*.rec; do
        [[ -e $file ]] || continue
        id=$(basename "$file" .rec)
        load_record "$id" R || continue
        case ${R[status]:-} in
            pending) pending=$((pending + 1)) ;;
            claimed)
                local ref_ts act_age stale_marker=""
                ref_ts=$(activity_ref R)
                act_age=$(age_minutes "$ref_ts")
                if [[ $act_age =~ ^[0-9]+$ ]] && (( act_age > stale_min )); then
                    stale_marker=$(printf '[STALE >%sm]' "$stale_min")
                fi
                owners[${R[owner]:-?}]+=$(printf '%s\t%s\t%s\t%s\t%s' \
                    "$id" "${R[island]:--}" "${act_age:-?}" "$stale_marker" "${R[name]:-}")$'\n'
                ;;
        esac
    done
    release_lock

    if (( tsv )); then
        printf '#owner\tid\tisland\tclaimed_min\tstale\tname\n'
        local o
        for o in "${!owners[@]}"; do
            while IFS= read -r line; do
                [[ -n $line ]] || continue
                printf '%s\t%s\n' "$o" "$line"
            done <<< "${owners[$o]}"
        done | sort
        return $EX_OK
    fi

    printf 'cola: %s\n' "$QUEUE_DIR"
    if (( ${#owners[@]} == 0 )); then
        printf 'sin tareas activas · %d pendientes\n' "$pending"
        return $EX_OK
    fi
    local -a lines=()
    local total=0
    local o line cid cisla cmins cstale cname entry
    for o in "${!owners[@]}"; do
        while IFS=$'\t' read -r cid cisla cmins cstale cname; do
            [[ -n $cid ]] || continue
            total=$((total + 1))
            entry=$(printf '%s\t%s\t%s\t%s\t%s' "$o" "$cid" "$cisla" "${cmins:-?}" "${cstale:-}")
            lines+=("$entry"$'\t'"$cname")
        done <<< "${owners[$o]}"
    done
    local current_owner=""
    while IFS=$'\t' read -r o cid cisla cmins cstale cname; do
        if [[ $o != "$current_owner" ]]; then
            printf '%s\n' "$o"
            current_owner=$o
        fi
        if [[ -n ${cstale:-} ]]; then
            printf '  %-22s isla=%-34s %5sm %s  %s\n' "$cid" "$(trunc "$cisla" 34)" "$cmins" "$cstale" "$(trunc "$cname" 48)"
        else
            printf '  %-22s isla=%-34s %5sm  %s\n' "$cid" "$(trunc "$cisla" 34)" "$cmins" "$(trunc "$cname" 48)"
        fi
    done < <(printf '%s\n' "${lines[@]}" | sort)
    printf 'activas=%d · pendientes=%d\n' "$total" "$pending"
    return $EX_OK
}

# ---------------------------------------------------------------- main

main() {
    local cmd=${1:-}
    [[ $# -gt 0 ]] && shift
    case $cmd in
        ""|-h|--help|help) usage; exit $EX_OK ;;
        -V|--version) printf 'swal-queue %s\n' "$QUEUE_VERSION"; exit $EX_OK ;;
        add)       cmd_add "$@" ;;
        list)      cmd_list "$@" ;;
        claim)     cmd_claim "$@" ;;
        heartbeat) cmd_heartbeat "$@" ;;
        reclaim)   cmd_reclaim "$@" ;;
        done)      cmd_done "$@" ;;
        fail)      cmd_fail "$@" ;;
        who)       cmd_who "$@" ;;
        *) usage >&2; die $EX_USAGE "comando desconocido: $cmd" ;;
    esac
}

main "$@"
