# AGENT_QUEUE — cola de agentes con isla y dueño

Convención para que dos agentes no tomen el mismo trabajo ni editen el mismo fichero.
Implementada en `scripts/swal-queue.sh` (bash + coreutils, sin dependencias nuevas).

## Qué ofrece Gestalt 1.0.0 de verdad (verificado 2026-12-08)

- `gestalt task-create --db <fichero>` guarda **JSON plano**, no SQLite (por defecto `./tasks.json` del CWD).
  Campos reales por tarea: `id`, `name`, `status` (`pending|done|failed`), `created_at` (epoch),
  `result`. `--description` se escribe en **`result`**.
- `task-create` con un `--id` existente **sobrescribe en silencio** (rc=0). No hay `claim`, ni
  `done`, ni `task-update`; `task-status`/`task-list` son de solo lectura.
- `~/.gestalt/state.db` **no tiene tabla `tasks`**: `agents`, `locks`, `metadata`, `runs`, `timeline`.
  `locks(path, agent_id, run_id, acquired_at, ttl_secs)` es del VFS de `swarm` y no se opera por CLI.
- Conclusión: Gestalt no puede imponer dueño ni isla. La cola mantiene su propio ledger autoritativo y
  usa Gestalt solo como **espejo de anuncio** (nombre con `[isla:...] [owner:...]`) y bus opcional.

## Convención

Toda tarea declara **isla** (qué rutas toca) y, al reclamarse, **dueño** (qué agente la ejecuta).

- Isla = lista separada por comas de **prefijos de ruta** relativos al repo, sin globs.
  `src/a` cubre `src/a/x.rs`; solapa con `src` y con `src/a/b`.
- `-` = no escribe ficheros (nunca solapa). `*` = todo el repo (solapa con todo salvo `-`).
- El `claim` rechaza (exit 2) si la isla solapa con **otra tarea `claimed`**, y muestra el id, el
  dueño y la ruta concreta del solape.
- `add --owner X` **reserva** la tarea: solo X puede reclamarla. Sin `--owner`, el primero que
  reclame se convierte en dueño. Reclamar lo que ya es tuyo es idempotente (exit 0).

## Ciclo de vida

```
pending --claim--> claimed --done--> done     (libera isla)
                       \---fail------> failed  (libera isla)
```

## Comandos

| Comando | Efecto |
|---|---|
| `add --name N --island a,b [--id ID] [--owner A] [--desc D]` | crea en `pending`; avisa si la isla ya solapa |
| `list [--status S] [--owner A] [--tsv]` | inventario; `--tsv` para máquinas |
| `claim ID [--owner A]` | pending→claimed; rechaza solapes y reservas |
| `done ID [--owner A] [--note T]` | claimed→done; solo el dueño |
| `fail ID --reason T [--owner A]` | claimed→failed; solo el dueño |
| `who [--tsv]` | qué agente tiene qué isla, con minutos desde el claim |

Dueño por defecto: `--owner` o `$SWAL_AGENT`. Códigos: `0` ok, `1` uso/validación,
`2` conflicto (solape, tarea tomada, no eres el dueño), `3` lock ocupado o error de E/S.

## Protocolo del agente

**Al empezar** (dentro del worktree):

1. `scripts/swal-queue.sh who` — si tu isla ya está activa, no empieces: espera o pide otra.
2. `scripts/swal-queue.sh list --status pending` — elige una tarea.
3. `scripts/swal-queue.sh claim <id> --owner <tu-nombre>` — si sale 2, **no edites**: elige otra.

**Al terminar**:

1. `done <id> --owner <tu-nombre> --note "tests: pnpm test (ok)"` si acabó.
2. `fail <id> --owner <tu-nombre> --reason "..."` si se bloqueó. **Siempre** cierra la tarea: una
   tarea `claimed` olvidada bloquea su isla para todos.
3. Nunca edites fuera de tu isla. Si necesitas otra ruta, crea otra tarea con esa isla.

## Estado y concurrencia

- Ledger en `${XDG_STATE_HOME:-~/.local/state}/swal-queue/<repo>-<sha256[0:8]>/` (override
  `SWAL_QUEUE_DIR`). Se deduce del **git common dir**, así que todos los worktrees del repo
  comparten cola; ahí está el punto: dos worktrees no pueden reclamar la misma isla.
- `tasks/<id>.rec` = `clave<TAB>valor` (sin JSON, sin jq, sin python; escritura atómica con `mv`).
- Todas las mutaciones y lecturas van bajo `flock` sobre `.lock`; el escaneo de solapes y la
  escritura ocurren dentro del mismo lock (probado con 40 carreras paralelas: 40/40 un solo ganador).

## Límites conocidos

- No hay expiración de claims: si un agente muere, el dueño (u orquestador) debe `fail` la tarea.
- El espejo en `gestalt-tasks.json` es one-way y su `status` se queda en `pending`: **no es
  autoritativo**; la verdad está en el ledger.
- `gestalt bus push` escribe en el `state.db` real aunque se le pase `--url`; la emisión es opt-in.
