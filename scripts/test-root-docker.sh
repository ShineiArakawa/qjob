#!/usr/bin/env bash
# Run, as root in a container, the root-only tests that need neither network nor the host's
# cgroups: dropping credentials (qjob-spawn), writing token files as their owner (qjob) and a
# supervisor job with a numeric identity (supervise).
#
# The test executables are built here and mounted read-only at their own paths, as is the
# qjob binary whose path the supervise test has compiled in. Fails if a test fails or if a
# group runs no test.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

for name in $(compgen -v QJOB_ || true); do
    unset "$name"
done
export SQLX_OFFLINE=true

IMAGE=ubuntu:26.04

# Prints the executable of every artifact the command builds as "<name> <kind> <test> <path>".
artifacts() {
    "$@" --message-format=json-render-diagnostics |
        jq -r 'select(.reason == "compiler-artifact" and .executable != null)
               | "\(.target.name) \(.target.kind[0]) \(.profile.test) \(.executable)"'
}

# The path of the artifact `name` of `kind` (test or bin) from the list on stdin.
pick() {
    awk -v name="$1" -v kind="$2" -v test="$3" \
        '$1 == name && $2 == kind && $3 == test { print $4 }'
}

qjob_artifacts="$(artifacts cargo test -p qjob --bin qjob --test supervise --no-run)"
spawn_artifacts="$(artifacts cargo test -p qjob-spawn --test spawn --no-run)"
QJOB_BIN="$(pick qjob bin false <<<"$qjob_artifacts")"
QJOB_UNIT="$(pick qjob bin true <<<"$qjob_artifacts")"
SUPERVISE="$(pick supervise test true <<<"$qjob_artifacts")"
SPAWN="$(pick spawn test true <<<"$spawn_artifacts")"
for exe in "$QJOB_BIN" "$QJOB_UNIT" "$SUPERVISE" "$SPAWN"; do
    if [ ! -x "$exe" ]; then
        echo "cannot find a test executable (got '$exe')" >&2
        exit 1
    fi
done

failed_groups=0
summary=()

# run_group <label> <executable> [<other file to mount>...] -- <test arguments...>
run_group() {
    local label=$1 exe=$2
    shift 2
    local mounts=(-v "$exe:$exe:ro")
    while [ "$1" != -- ]; do
        mounts+=(-v "$1:$1:ro")
        shift
    done
    shift
    local log
    log="$(mktemp)"
    echo "== $label"
    local code=0
    docker run --rm --pull never --network none --tmpfs /tmp:exec "${mounts[@]}" \
        "$IMAGE" "$exe" --ignored "$@" 2>&1 | tee "$log" || code=$?
    local result passed=0 failed=0
    result="$(grep '^test result:' "$log" | tail -n 1 || true)"
    rm -f "$log"
    if [[ $result =~ ([0-9]+)\ passed\;\ ([0-9]+)\ failed ]]; then
        passed=${BASH_REMATCH[1]}
        failed=${BASH_REMATCH[2]}
    fi
    local verdict=ok
    if [ "$code" -ne 0 ] || [ "$failed" -ne 0 ] || [ "$passed" -eq 0 ]; then
        verdict=FAILED
        failed_groups=$((failed_groups + 1))
    fi
    summary+=("$(printf '%-42s %s passed, %s failed, exit %s: %s' \
        "$label" "$passed" "$failed" "$code" "$verdict")")
}

run_group "qjob-spawn credentials_are_dropped" "$SPAWN" -- \
    --exact credentials_are_dropped
run_group "qjob root_ (token files)" "$QJOB_UNIT" -- root_
run_group "supervise runs_as_a_numeric_identity" "$SUPERVISE" "$QJOB_BIN" -- \
    --exact runs_as_a_numeric_identity

echo
echo "== Summary ($IMAGE, as root, --network none)"
printf '%s\n' "${summary[@]}"
if [ "$failed_groups" -ne 0 ]; then
    echo "$failed_groups group(s) failed"
    exit 1
fi
echo "all groups passed"
