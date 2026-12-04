#!/usr/bin/env bash
# Run a command against the development database, never production.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

if [ "$#" -eq 0 ]; then
    echo "usage: $0 <command...>" >&2
    exit 2
fi

for name in $(compgen -v QJOB_ || true); do
    unset "$name"
done

URL="$("$ROOT/scripts/dev-db.sh" url)"
export DATABASE_URL="$URL"
export QJOB_DB_URL="$URL"
export QJOB_STATE_DIR="$ROOT/.dev/state"
export QJOB_API_URL="http://127.0.0.1:18000"

exec "$@"
