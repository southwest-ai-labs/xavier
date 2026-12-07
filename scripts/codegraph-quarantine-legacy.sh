#!/usr/bin/env bash
# codegraph-quarantine-legacy.sh — inspect and quarantine the shared legacy
# CodeGraph DB (<data dir>/code_graph.db) so each repo is rebuilt in its own
# <repo>/.xavier/code_graph.db (XAV-01).
#
# Never deletes anything. Default is a read-only report (dry run).
#
# Usage:
#   scripts/codegraph-quarantine-legacy.sh [--db PATH]            # report only
#   scripts/codegraph-quarantine-legacy.sh [--db PATH] --apply    # move to quarantine
#   scripts/codegraph-quarantine-legacy.sh --apply --allow-open    # even if open
#
# --apply refuses while any process holds the DB open (stop the daemon first:
# `systemctl --user stop xavier.service`). Add --allow-open to move it anyway:
# a holder (e.g. an idle stdio `xavier mcp`) keeps its handle on the moved file
# and new opens get a fresh DB. Files are moved, with their -wal and -shm
# sidecars, to <data dir>/quarantine/code_graph-<UTC timestamp>/.
# Afterwards rebuild each repo with `xavier code scan .` from its root.
set -euo pipefail

db=""
apply=0
allow_open=0
while [[ $# -gt 0 ]]; do
    case "$1" in
        --db) db="${2:?--db needs a path}"; shift 2 ;;
        --apply) apply=1; shift ;;
        --allow-open) allow_open=1; shift ;;
        -h|--help) sed -n '2,18p' "${BASH_SOURCE[0]}"; exit 0 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

if [[ -z "$db" ]]; then
    data_dir="${XAVIER_DATA_DIR:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/data}"
    db="$data_dir/code_graph.db"
fi

if [[ ! -f "$db" ]]; then
    echo "No legacy CodeGraph DB at $db — nothing to do."
    exit 0
fi

echo "Legacy CodeGraph DB: $db"
echo "Size: $(du -h "$db" | cut -f1)"

# Read-only inspection (python3 sqlite3: no sqlite3 CLI required).
python3 -I - "$db" <<'PY'
import sqlite3, sys
db = sys.argv[1]
con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
q = lambda sql: con.execute(sql).fetchall()
pages, free = q("pragma page_count")[0][0], q("pragma freelist_count")[0][0]
print(f"Pages: {pages} (free {free}, {100.0 * free / max(pages, 1):.1f}% unused)")
print(f"Symbols: {q('select count(*) from symbols')[0][0]}")
print(f"Files: {q('select count(distinct file_path) from symbols')[0][0]}")
roots = q("select coalesce(project_root, '<null>'), count(*) from symbols group by 1 order by 2 desc limit 10")
print("Symbols by project_root:")
for root, n in roots:
    print(f"  {n:>8}  {root}")
PY

db_abs=$(realpath -- "$db")
mapfile -t holders < <(
    find /proc/[0-9]*/fd -maxdepth 1 \( -lname "$db_abs" -o -lname "$db_abs-wal" \
        -o -lname "$db_abs-shm" \) 2>/dev/null | cut -d/ -f3 | sort -u
)
if [[ ${#holders[@]} -gt 0 ]]; then
    echo "Open by PID(s): ${holders[*]}"
fi

if [[ $apply -eq 0 ]]; then
    echo
    echo "Dry run: nothing moved. Re-run with --apply to quarantine."
    exit 0
fi

if [[ ${#holders[@]} -gt 0 && $allow_open -eq 0 ]]; then
    echo "Refusing to move a DB that is open. Stop the daemon first (or pass --allow-open)." >&2
    exit 1
fi

dest="$(dirname "$db")/quarantine/code_graph-$(date -u +%Y%m%dT%H%M%SZ)"
mkdir -p "$dest"
for f in "$db" "$db-wal" "$db-shm"; do
    if [[ -e "$f" ]]; then
        mv -n -- "$f" "$dest/"
    fi
done
echo "Quarantined to: $dest"
echo "Next: run 'xavier code scan .' from each repository root to rebuild its own graph."
