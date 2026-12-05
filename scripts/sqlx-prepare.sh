#!/usr/bin/env bash
# Regenerate (or with --check, verify) the .sqlx offline query metadata.
#
# The queries are checked against a throwaway database, qjob_prepare, on the
# development cluster. It is built from the migration files with psql so that
# sqlx-cli never creates its own migration table.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

for name in $(compgen -v QJOB_ || true); do
    unset "$name"
done
unset SQLX_OFFLINE

PG_BIN=/usr/lib/postgresql/18/bin
PORT="${DEV_PG_PORT:-54329}"
DB_USER=qjob
PREPARE_DB=qjob_prepare

case "${1:-}" in
    "") mode=() ;;
    --check) mode=(--check) ;;
    *)
        echo "usage: $0 [--check]" >&2
        exit 2
        ;;
esac

"$ROOT/scripts/dev-db.sh" start

psql_admin() {
    "$PG_BIN/psql" -h 127.0.0.1 -p "$PORT" -U "$DB_USER" -v ON_ERROR_STOP=1 -X -q "$@"
}

psql_admin -d postgres -c "DROP DATABASE IF EXISTS $PREPARE_DB WITH (FORCE)"
psql_admin -d postgres -c "CREATE DATABASE $PREPARE_DB"
for file in "$ROOT"/crates/qjob-db/migrations/*.sql; do
    psql_admin -d "$PREPARE_DB" -f "$file" >/dev/null
done

DATABASE_URL="postgres://$DB_USER@127.0.0.1:$PORT/$PREPARE_DB"
export DATABASE_URL

cargo sqlx prepare --workspace "${mode[@]}" -- --all-targets
