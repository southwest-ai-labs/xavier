#!/usr/bin/env bash
# check-antipatterns.sh — bloquea los patrones que ya causaron incidentes reales.
#
# Cada comprobación cita el incidente que la originó. No es un linter de estilo:
# son las formas concretas en que este código falló abierto o dio un verde falso.
#
# Uso:
#   scripts/check-antipatterns.sh            # todo el repo
#   scripts/check-antipatterns.sh --staged   # solo ficheros en el índice
#
# Exit: 0 limpio · 1 hallazgos · 2 error de uso

set -uo pipefail

cd "$(git rev-parse --show-toplevel 2>/dev/null || echo .)" || exit 2

MODE="${1:-all}"
STRICT=0
[ "$MODE" = "--strict" ] && STRICT=1
FINDINGS=0

# Rutas donde un fallo abierto decide acceso, cuota, egress o criptografía.
# Un `unwrap_or(true)` aquí es un permiso por defecto.
SECURITY_PATHS=(
  src/security
  src/auth2
  src/mesh
  src/app/proxy_use_case.rs
  src/adapters/inbound/http
  src/market_v2
  src/media_share
  crates/xavier-market/src
  crates/xavier-crypto/src
)

# Variables cuyo valor decide si un control está activo. Leerlas con `.ok()`
# confunde "no definida" con "definida pero vacía" y apaga el control.
SECURITY_ENV=(XAVIER_SWAL_CHAIN_RPC XAVIER_JWT_SECRET XAVIER_ADMIN_TOKEN XAVIER_MESH_ALLOW_LOOPBACK)

# Emite "archivo<TAB>linea<TAB>codigo", saltando comentarios. El codigo puede
# contener ':' y '/' (doc comments, URLs), asi que no se parte por ':' a mano.
scan() {
  local pattern="$1" path="$2"
  # -H siempre: sin nombre de fichero (ruta-fichero) el sed no puede separar
  # archivo:linea:codigo y el salto de comentarios de abajo nunca aplica;
  # el comentario envuelto de proxy_use_case.rs:1276 entraba como hit por
  # ese parseo roto, no porque el patrón deba ignorar comentarios.
  grep -Hrn --include='*.rs' -E "$pattern" "$path" 2>/dev/null \
    | sed -E 's/^([^:]+):([0-9]+):(.*)$/\1\t\2\t\3/' \
    | awk -F'\t' '{
        code=$3; sub(/^[ \t]+/,"",code);
        if (code ~ /\/\//) next;                      # comentario (incluye doc): no es codigo
        print
      }'
}

report() {
  local rule="$1" file="$2" line="$3" text="$4" why="$5"
  FINDINGS=$((FINDINGS + 1))
  printf '\n[%s] %s:%s\n  %s\n  → %s\n' "$rule" "$file" "$line" "$(echo "$text" | sed 's/^[[:space:]]*//' | cut -c1-120)" "$why"
}

# ── Regla 1: nada falla abierto ────────────────────────────────────────────
# Incidente: check_lease_rate_limit().unwrap_or(true) dejaba pasar con el
# limitador roto; env::var("XAVIER_SWAL_CHAIN_RPC").ok() apagaba la puerta de
# DEK cuando el valor llegaba vacío.
# Nota: `unwrap_or_default()` NO se marca. Serializar o decodificar con un
# default vacío no concede permiso, y marcarlo llenaría el gate de ruido hasta
# que alguien lo desactivara.
for path in "${SECURITY_PATHS[@]}"; do
  [ -d "$path" ] || continue
  # scan() emite TAB-separado: leer con ':' partía también el código
  # (`encrypt_records: …`, `reqwest::…`) y rompía archivo:linea y la allowlist.
  while IFS=$'\t' read -r file line text; do
    case "$text" in
      # Opt-out explícito y con motivo: `// antipattern-ok: encrypt-by-default`.
      # Sin motivo escrito, el gate no lo acepta.
      *antipattern-ok:*) continue ;;
    esac
    # Allowlist estrecha, un caso por archivo+símbolo (calibración Task C):
    # routes.rs:1610 `payload.encrypt_records.unwrap_or(true)` no es un
    # permiso por defecto. El campo es Option<bool> del request
    # (CreateSpaceRequest, espacio/manager.rs) y true significa "sin
    # especificar ⇒ cifrar los registros": el default es el estado seguro.
    # Acotado a este fichero y este símbolo: cualquier otro unwrap_or(true),
    # incluido otro campo de routes.rs, sigue siendo hallazgo.
    if [ "$file" = "src/adapters/inbound/http/routes.rs" ]; then
      case "$text" in
        *encrypt_records.unwrap_or\(true\)*) continue ;;
      esac
    fi
    report "falla-abierto" "$file" "$line" "$text" \
      "un control de seguridad no puede permitir cuando no puede leer su estado; deniega (403/503) o propaga el error"
  done < <(scan 'unwrap_or\(true\)' "$path")
done

# ── Regla 2: el egress no construye clientes sin política ──────────────────
# Incidente: reqwest::Client::new() en el proxy y en las cápsulas seguía hasta
# 10 redirects, así que un 307 llevaba el secreto al loopback.
for path in src/security src/mesh src/app/proxy_use_case.rs; do
  [ -e "$path" ] || continue
  while IFS=$'\t' read -r file line text; do
    case "$text" in
      *allow*|*tests*) continue ;;
    esac
    report "egress-sin-politica" "$file" "$line" "$text" \
      "usa pinned_client() o redirect_policy(): Client::new() sigue redirects y esquiva la política de egress"
  done < <(scan 'Client::new\(\)' "$path")
done

# ── Regla 3: leer una variable de seguridad no puede usar .ok() ────────────
# Incidente: un drop-in de systemd con ${VAR} sin expandir apagó la puerta.
for var in "${SECURITY_ENV[@]}"; do
  while IFS=$'\t' read -r file line text; do
    report "env-ok" "$file" "$line" "$text" \
      "usa var_os y trata 'presente pero inutilizable' como error, no como desactivado ($var)"
  done < <(scan "env::var\(\"$var\"\)\.ok\(\)" src; scan "env::var\(\"$var\"\)\.ok\(\)" crates)
done

# ── Regla 4: un gate no puede tragarse el fallo ────────────────────────────
# Incidente: affected-tests.sh hacía `clippy || true` y filtraba por fichero
# cambiado, así que imprimía "sin diagnósticos" con el crate roto.
while IFS=: read -r file line text; do
  case "$text" in
    *\#*) continue ;;
  esac
  report "gate-silenciado" "$file" "$line" "$text" \
    "un gate que ignora el fallo no es un gate; quita el || true o hazlo explícito en el nombre"
done < <(grep -rn -E 'cargo[^|]*(clippy|check|test)[^|]*\|[[:space:]]*\|[[:space:]]*true' scripts/*.sh 2>/dev/null)

# ── Regla 5: sin rutas compartidas entre agentes ───────────────────────────
# Incidente: /tmp/cargo-agent-test.log hizo que una sesión leyera los tests de
# otra creyendo que eran suyos.
while IFS=: read -r file line text; do
  report "ruta-compartida" "$file" "$line" "$text" \
    "usa mktemp: una ruta fija permite que dos agentes lean el resultado del otro"
done < <(grep -rn -E 'local log="/tmp/[a-z-]+\.log"' scripts/*.sh 2>/dev/null)

# ── Resumen ────────────────────────────────────────────────────────────────
if [ "$FINDINGS" -eq 0 ]; then
  echo "✅ anti-patrones: ninguno"
  exit 0
fi
printf '\n⚠️  anti-patrones: %s hallazgo(s)\n' "$FINDINGS"
printf 'Cada uno corresponde a un incidente documentado en AGENTS.md §Reglas anti-anomalía.\n'
if [ "$STRICT" -eq 1 ]; then
  printf 'Modo --strict: fallando.\n'
  exit 1
fi
printf 'Modo informe: no falla. Calibra los falsos positivos conocidos antes de usar --strict en CI.\n'
exit 0
