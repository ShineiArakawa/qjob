#!/usr/bin/env bash
# Manage the private development PostgreSQL cluster (127.0.0.1:54329, or the port in DEV_PG_PORT).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PG_BIN=/usr/lib/postgresql/18/bin
DEV_DIR="$ROOT/.dev"
PGDATA="$DEV_DIR/pg"
PORT="${DEV_PG_PORT:-54329}"
DB_NAME=qjob_dev
DB_USER=qjob
URL="postgres://$DB_USER@127.0.0.1:$PORT/$DB_NAME"

is_running() {
    "$PG_BIN/pg_ctl" -D "$PGDATA" status >/dev/null 2>&1
}

start() {
    mkdir -p "$DEV_DIR"
    if [ ! -f "$PGDATA/PG_VERSION" ]; then
        "$PG_BIN/initdb" -D "$PGDATA" -U "$DB_USER" --auth=trust --encoding=UTF8 --locale=C.UTF-8 >/dev/null
    fi
    if ! is_running; then
        "$PG_BIN/pg_ctl" -D "$PGDATA" -l "$DEV_DIR/pg.log" -w \
            -o "-c listen_addresses=127.0.0.1 -c port=$PORT -c unix_socket_directories=$DEV_DIR" \
            start >/dev/null
    fi
    if ! "$PG_BIN/psql" -h 127.0.0.1 -p "$PORT" -U "$DB_USER" -d postgres -Atc \
        "select 1 from pg_database where datname = '$DB_NAME'" 2>/dev/null | grep -q 1; then
        "$PG_BIN/createdb" -h 127.0.0.1 -p "$PORT" -U "$DB_USER" "$DB_NAME"
    fi
}

stop() {
    if is_running; then
        "$PG_BIN/pg_ctl" -D "$PGDATA" -m fast -w stop >/dev/null
    fi
}

status() {
    if is_running; then
        echo "running on 127.0.0.1:$PORT"
    else
        echo "stopped"
        return 3
    fi
}

case "${1:-}" in
    start) start ;;
    stop) stop ;;
    status) status ;;
    url) echo "$URL" ;;
    *)
        echo "usage: $0 start|stop|status|url" >&2
        exit 2
        ;;
esac
