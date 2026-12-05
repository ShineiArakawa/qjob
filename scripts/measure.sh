#!/usr/bin/env bash
# Measure the release daemon's and supervisor's memory use and the latency of `qjob status`.
#
# The daemon runs from an empty environment on 127.0.0.1 and a free port (never 8000), with a
# temporary state directory, a missing env file and its own throwaway database on the
# development cluster. On every exit path the script stops what it started (by PID, after
# checking the command line), drops the database and removes its temporary files. The caller's
# QJOB_* variables are never read.
#
# Usage: cargo build --release && scripts/dev-env.sh scripts/measure.sh
# Exits non-zero if a measurement could not be taken; a missed target only shows in the table.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

for name in $(compgen -v QJOB_ || true); do
    unset "$name"
done
unset DATABASE_URL

QJOB="$ROOT/target/release/qjob"
PG_BIN=/usr/lib/postgresql/18/bin
IDLE_SECONDS=10
STATUS_CALLS=100
TARGET_DAEMON_KB=51200
TARGET_SUPERVISOR_KB=5120
TARGET_STATUS_MS=20

if [ ! -x "$QJOB" ]; then
    echo "$QJOB not found: run 'cargo build --release' first" >&2
    exit 2
fi

TMP=""
DB=""
DAEMON_PID=""
SUPERVISOR_PID=""
JOB_PID=""
PG_STARTED=0
PG_ARGS=()

# Whether process $1 exists and its command line contains $2.
is_ours() {
    [ -n "$1" ] && [ -r "/proc/$1/cmdline" ] && tr '\0' ' ' <"/proc/$1/cmdline" | grep -qF -- "$2"
}

# Sends signal $2 to process $1 if it is ours (command line contains $3).
signal_ours() {
    if is_ours "$1" "$3"; then
        kill "-$2" "$1" 2>/dev/null || true
    fi
}

# Waits up to $2 seconds for process $1 to exit.
wait_gone() {
    local i
    for ((i = 0; i < $2 * 10; i++)); do
        [ -d "/proc/$1" ] || return 0
        sleep 0.1
    done
    return 1
}

clean_up() {
    trap - EXIT INT TERM
    set +e
    if [ -n "$TMP" ]; then
        # Stop the job through the daemon first, so that the supervisor records it.
        api_cli cancel --all >/dev/null 2>&1
        sleep 1
    fi
    if [ -n "$JOB_PID" ] && is_ours "$JOB_PID" "$TMP"; then
        kill -TERM -- "-$JOB_PID" 2>/dev/null
    fi
    signal_ours "$DAEMON_PID" TERM "admin daemon"
    [ -n "$DAEMON_PID" ] && { wait_gone "$DAEMON_PID" 15 || signal_ours "$DAEMON_PID" KILL "admin daemon"; }
    if [ -n "$SUPERVISOR_PID" ] && is_ours "$SUPERVISOR_PID" "$TMP"; then
        signal_ours "$SUPERVISOR_PID" TERM "$TMP"
        wait_gone "$SUPERVISOR_PID" 15 || signal_ours "$SUPERVISOR_PID" KILL "$TMP"
    fi
    if [ -n "$JOB_PID" ] && is_ours "$JOB_PID" "$TMP"; then
        kill -KILL -- "-$JOB_PID" 2>/dev/null
    fi
    if [ -n "$DB" ]; then
        "$PG_BIN/dropdb" "${PG_ARGS[@]}" --force --if-exists "$DB" >/dev/null 2>&1
    fi
    if [ "$PG_STARTED" -eq 1 ]; then
        "$ROOT/scripts/dev-db.sh" stop >/dev/null 2>&1
    fi
    [ -n "$TMP" ] && rm -rf "$TMP"
}
trap clean_up EXIT
trap 'exit 130' INT TERM

# The CLI from an empty environment, aimed at this run's daemon.
api_cli() {
    env -i PATH="$PATH" HOME="$TMP/home" USER="$(id -un)" \
        QJOB_API_URL="http://127.0.0.1:$PORT" QJOB_TOKEN_PATH="$TMP/token" ${QJOB_DB_URL:+QJOB_DB_URL="$QJOB_DB_URL"} \
        "$QJOB" --env-file "$TMP/no-such-env-file" "$@"
}

rss_kb() {
    awk '/^VmRSS:/ { print $2 }' "/proc/$1/status" 2>/dev/null
}

fail() {
    echo "measure.sh: $*" >&2
    exit 1
}

TMP="$(mktemp -d "${TMPDIR:-/tmp}/qjob-measure.XXXXXXXX")"
mkdir -p "$TMP/home" "$TMP/state"

# The development cluster and a database of this run's own.
if ! "$ROOT/scripts/dev-db.sh" status >/dev/null 2>&1; then
    PG_STARTED=1
fi
"$ROOT/scripts/dev-db.sh" start
BASE_URL="$("$ROOT/scripts/dev-db.sh" url)"
PG_PORT="${BASE_URL##*:}"
PG_PORT="${PG_PORT%%/*}"
PG_USER="${BASE_URL#postgres://}"
PG_USER="${PG_USER%%@*}"
PG_ARGS=(-h 127.0.0.1 -p "$PG_PORT" -U "$PG_USER")
DB="qjob_measure_$(od -An -N4 -tx1 /dev/urandom | tr -d ' \n')"
"$PG_BIN/createdb" "${PG_ARGS[@]}" "$DB"
DB_URL="postgres://$PG_USER@127.0.0.1:$PG_PORT/$DB"

env -i PATH="$PATH" HOME="$TMP/home" QJOB_DB_URL="$DB_URL" \
    "$QJOB" --env-file "$TMP/no-such-env-file" admin migrate --yes >"$TMP/migrate.log" 2>&1 ||
    { cat "$TMP/migrate.log" >&2; fail "migration failed"; }

# A free port, never the production one.
PORT=""
for _ in $(seq 1 50); do
    candidate=$((20000 + RANDOM % 40000))
    if [ -z "$(ss -Hltn "sport = :$candidate")" ]; then
        PORT=$candidate
        break
    fi
done
[ -n "$PORT" ] || fail "no free port found"

ME="$(id -un)"
(
    cd "$TMP"
    exec env -i PATH="$PATH" HOME="$TMP/home" USER="$ME" QJOB_DB_URL="$DB_URL" \
        QJOB_ADMIN_USERS="$ME" QJOB_JOB_PATH="$PATH" \
        "$QJOB" --env-file "$TMP/no-such-env-file" admin daemon \
        --host 127.0.0.1 --port "$PORT" --state-dir "$TMP/state" --poll-interval 1 \
        </dev/null >"$TMP/daemon.log" 2>&1
) &
DAEMON_PID=$!
START=$SECONDS

for _ in $(seq 1 100); do
    curl -fsS "http://127.0.0.1:$PORT/health" >/dev/null 2>&1 && break
    kill -0 "$DAEMON_PID" 2>/dev/null || { cat "$TMP/daemon.log" >&2; fail "the daemon exited"; }
    sleep 0.2
done
curl -fsS "http://127.0.0.1:$PORT/health" >/dev/null 2>&1 || fail "the daemon did not answer"

QJOB_DB_URL="$DB_URL" api_cli admin create-token "$ME" >/dev/null
api_cli admin set-resources --cpus 4 --gpus 0 --mem 8G >/dev/null

# Idle daemon, $IDLE_SECONDS after the start.
while [ $((SECONDS - START)) -lt "$IDLE_SECONDS" ]; do sleep 0.2; done
DAEMON_KB="$(rss_kb "$DAEMON_PID" || true)"

# One running job.
printf '#!/usr/bin/env bash\nsleep 60\n' >"$TMP/sleep.sh"
(cd "$TMP" && api_cli submit sleep.sh --mem 64M >/dev/null 2>&1)
RECORD=""
for _ in $(seq 1 150); do
    RECORD="$(jq -r 'select(.job_pid != null) | "\(.pid) \(.job_pid)"' "$TMP"/state/jobs/*/supervisor.json 2>/dev/null || true)"
    [ -n "$RECORD" ] && break
    sleep 0.2
done
[ -n "$RECORD" ] || fail "the job did not start"
read -r SUPERVISOR_PID JOB_PID <<<"$RECORD"
is_ours "$SUPERVISOR_PID" "$TMP" || fail "process $SUPERVISOR_PID is not this run's supervisor"
sleep 3
SUPERVISOR_KB="$(rss_kb "$SUPERVISOR_PID" || true)"

# `qjob status`, with the job running.
BEGIN_NS="$(date +%s%N)"
for _ in $(seq 1 "$STATUS_CALLS"); do
    api_cli status >/dev/null || fail "qjob status failed"
done
END_NS="$(date +%s%N)"
STATUS_US=$(((END_NS - BEGIN_NS) / 1000 / STATUS_CALLS))

mb() { awk -v kb="$1" 'BEGIN { printf "%.1f MB", kb / 1024 }'; }
verdict() { [ "$1" -le "$2" ] && echo "met" || echo "MISSED"; }

printf '\n%-44s %10s   %s\n' "Measurement ($(basename "$QJOB") $("$QJOB" --version | awk '{print $2}'), release)" "value" "target"
status=0
if [ -n "$DAEMON_KB" ]; then
    printf '%-44s %10s   <= 50 MB (%s)\n' "daemon RSS, idle, ${IDLE_SECONDS} s after start" \
        "$(mb "$DAEMON_KB")" "$(verdict "$DAEMON_KB" "$TARGET_DAEMON_KB")"
else
    echo "daemon RSS could not be read" >&2
    status=1
fi
if [ -n "$SUPERVISOR_KB" ]; then
    printf '%-44s %10s   <= 5 MB (%s)\n' "supervisor RSS, one running job" \
        "$(mb "$SUPERVISOR_KB")" "$(verdict "$SUPERVISOR_KB" "$TARGET_SUPERVISOR_KB")"
else
    echo "supervisor RSS could not be read" >&2
    status=1
fi
printf '%-44s %7s ms   <= %s ms (%s)\n' "qjob status, mean of $STATUS_CALLS calls" \
    "$(awk -v us="$STATUS_US" 'BEGIN { printf "%.1f", us / 1000 }')" "$TARGET_STATUS_MS" \
    "$(verdict "$STATUS_US" "$((TARGET_STATUS_MS * 1000))")"
exit "$status"
