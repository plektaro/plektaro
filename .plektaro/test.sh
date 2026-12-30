# SPDX-License-Identifier: AGPL-3.0-or-later
# The job `test`: the web app and its types, licences and tokens, format, lints, all tests with SQLite and PostgreSQL, and
# that api/openapi.json is what the code says. Needs the tools of flake.nix and $PLEKTARO_CACHE.
set -eu
export CARGO_HOME="$PLEKTARO_CACHE/cargo" CARGO_TARGET_DIR="$PLEKTARO_CACHE/target"
# No git here asks this machine's credential helper, or gives it a test's token: on a Mac that opens a dialog.
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null

# The web app first: the program embeds its build, which bundles plektaro-core as WebAssembly.
(
    cd web
    pnpm install --frozen-lockfile --store-dir "$PLEKTARO_CACHE/pnpm"
    pnpm wasm
    pnpm api
    git diff --exit-code src/lib/api-types.ts
    pnpm check
    pnpm build
)
python3 scripts/licenses.py --check
python3 brand/tokens.py --check

cargo fmt --check
cargo clippy --locked --all-targets

# A cluster of the job's own, on a free port: other jobs run beside this one.
LC_ALL=C.UTF-8
if [ "$(uname)" = Darwin ]; then LC_ALL=en_US.UTF-8; fi # without a locale it does not start there
export LC_ALL
port=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
data=$(mktemp -d)
initdb -D "$data" -U plektaro -A trust -E UTF8 >/dev/null
trap 'pg_ctl -D "$data" -m immediate stop >/dev/null; rm -rf "$data"' EXIT
pg_ctl -w -D "$data" -l "$data/log" -o "-p $port -c listen_addresses=localhost -c unix_socket_directories=''" start
createdb -h localhost -p "$port" -U plektaro plektaro
export PLEKTARO_TEST_DATABASE_URL="postgres://plektaro:plektaro@localhost:$port/plektaro"
cargo test --locked

cargo run --locked -q -p plektaro -- openapi >api/openapi.json
git diff --exit-code api/openapi.json
