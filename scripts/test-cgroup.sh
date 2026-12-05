#!/usr/bin/env bash
# Run the cgroup tests inside a transient unit of the user's service manager.
#
# A non-root process can move others into a delegated cgroup only from below the same manager
# (design, appendix A), so the tests cannot run from a login shell; a plain `cargo test` ignores
# them, and this script runs them with --ignored, without the root-only ones. They name their jobs
# units after this run's tag; on exit, even an interrupted one, the runner unit and those jobs
# units are stopped. DATABASE_URL defaults to the development database.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

for name in $(compgen -v QJOB_ || true); do
    unset "$name"
done

if [ -z "${DATABASE_URL:-}" ]; then
    "$ROOT/scripts/dev-db.sh" start
    DATABASE_URL="$("$ROOT/scripts/dev-db.sh" url)"
fi
export DATABASE_URL
export SQLX_OFFLINE=true

# Build outside the unit, so that the unit only runs the tests.
cargo test -p qjob --test cgroup --no-run

LOG="$(mktemp)"
RUN="$(od -An -N4 -tx1 /dev/urandom | tr -d ' \n')"
RUNNER="qjob-test-cgroup-$RUN.service"
clean_up() {
    systemctl --user stop "$RUNNER" "qjob-test-jobs-$RUN-*.service" >/dev/null 2>&1 || true
    rm -f "$LOG"
}
trap clean_up EXIT
trap 'clean_up; exit 130' INT TERM

# The unit gets the manager's environment; what the build depends on comes from here, so
# that the build above is reused.
forward=(-E PATH -E DATABASE_URL -E SQLX_OFFLINE -E "QJOB_TEST_CGROUP=$RUN")
for name in CARGO_HOME RUSTUP_HOME RUSTUP_TOOLCHAIN CARGO_TARGET_DIR PKG_CONFIG_PATH \
    LD_LIBRARY_PATH CC CXX CFLAGS CXXFLAGS; do
    if [ -n "${!name:-}" ]; then
        forward+=(-E "$name")
    fi
done

# In the background, so that a signal to this script runs the trap at once. The output is
# kept to check the result line.
EXPECTED=7
(
    systemd-run --user --wait --collect --pipe --quiet --same-dir --unit "$RUNNER" \
        -p Delegate=yes -p RuntimeMaxSec=600 "${forward[@]}" \
        cargo test -p qjob --test cgroup -- --ignored --skip cpuset_is_applied \
        --skip job_runs_as_its_owner --test-threads 1 2>&1 | tee "$LOG"
) &
code=0
wait "$!" || code=$?
if [ "$code" -ne 0 ]; then
    exit "$code"
fi

# A filter that matches no test exits 0 too, so check that the expected tests passed.
if ! grep -qE "^test result: ok\. $EXPECTED passed; 0 failed; " "$LOG"; then
    echo "scripts/test-cgroup.sh: expected $EXPECTED passed tests and none failed" >&2
    exit 1
fi
