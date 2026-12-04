#!/usr/bin/env bash
# Run formatting, lint and test checks against the development database.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

for name in $(compgen -v QJOB_ || true); do
    unset "$name"
done

"$ROOT/scripts/dev-db.sh" start
export DATABASE_URL="${DATABASE_URL:-$("$ROOT/scripts/dev-db.sh" url)}"
export SQLX_OFFLINE=true

cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
