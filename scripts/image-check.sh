#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Starts an image for the first time, the way someone running deploy/compose.yaml does, and uses it: an account and its
# token, a repository, a push, which the work's hooks check, the web app, a backup, all of it again after the container
# was made anew, and the server's limits (docs/server.md).
#
#   scripts/image-check.sh [IMAGE]
#
# IMAGE is an image of this checkout (default plektaro:local, from `docker build -t plektaro:local .`). Needs Docker with
# Compose, curl and git; publishes on 127.0.0.1:$HTTP_PORT (18180 unless set), and leaves nothing behind.
set -euo pipefail

image=${1:-plektaro:local}
root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d)
port=${HTTP_PORT:-18180}
base="http://127.0.0.1:$port"
export PLEKTARO_IMAGE=$image PLEKTARO_PUBLIC_URL=$base
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 GIT_TERMINAL_PROMPT=0

compose() { docker compose -p plektaro-image-check -f "$root/deploy/compose.yaml" -f "$work/ports.yaml" "$@"; }
cleanup() {
    status=$?
    if [ "$status" != 0 ]; then compose logs --tail 50 >&2 || true; fi
    compose down -v --remove-orphans >/dev/null 2>&1 || true
    rm -rf "$work"
}
trap cleanup EXIT
step() { printf '== %s\n' "$*"; }
fail() { printf 'FAILED: %s\n' "$*" >&2; exit 1; }
plektaro() { compose exec -T plektaro plektaro "$@"; }
start() {
    compose up -d
    for _ in $(seq 1 60); do
        curl -fsS "$base/api/v1/ready" >/dev/null 2>&1 && return 0
        sleep 1
    done
    fail "the server did not get ready"
}

# Another port than the compose file's own, so that the check does not collide with a server already running.
printf 'services:\n  plektaro:\n    ports: !override ["127.0.0.1:%s:18100"]\n' "$port" >"$work/ports.yaml"

step "$image starts"
start
# To a file first: grep -q ends at the first match, and with pipefail what still writes to it would count as failed.
curl -fsS "$base/" >"$work/index.html"
grep -qi '<!doctype html' "$work/index.html" || fail "no web app"
plektaro licenses >"$work/licenses.txt"
grep -qx svelte "$work/licenses.txt" || fail "the licences of the web app are not in the program"
compose exec -T plektaro sh -c 'test -s /usr/share/doc/plektaro/licenses.txt -a -s /usr/share/doc/plektaro/web-app-licenses.txt' \
    || fail "the image does not have the licences"

step "an account, its token and a repository"
plektaro account add ada
token=$(plektaro account token ada | tr -d '[:space:]')
[ -n "$token" ] || fail "no token"
curl -fsS -o /dev/null -H "Authorization: Bearer $token" -H 'Content-Type: application/json' \
    -d '{"owner": "ada", "name": "notes", "private": true}' "$base/api/v1/repos"
remote="http://ada:$token@127.0.0.1:$port/ada/notes.git"

step "a push, and a clone"
git init -q --object-format=sha256 -b main "$work/notes"
echo one >"$work/notes/notes.txt"
git -C "$work/notes" add notes.txt
git -C "$work/notes" -c user.name=Ada -c user.email=ada@example.org commit -qm One
git -C "$work/notes" push -q "$remote" main
git clone -q "$remote" "$work/clone"
grep -qx one "$work/clone/notes.txt" || fail "the clone is not what was pushed"
[ "$(curl -s -o /dev/null -w '%{http_code}' "$base/api/v1/repos/ada/notes/refs")" = 404 ] \
    || fail "a private repository is shown to everyone"

step "a backup"
plektaro backup --to /backups
compose exec -T plektaro sh -c 'test -s /backups/plektaro-*/backup.json' || fail "no backup"

step "the same after the container was made anew"
compose down
start
[ "$(git ls-remote "$remote" refs/heads/main | cut -f1)" = "$(git -C "$work/notes" rev-parse main)" ] \
    || fail "main is not what was pushed"

step "limits"
compose down
printf '    environment:\n      PLEKTARO_MAX_PUSH: 1\n      PLEKTARO_MAX_RUNS: 1\n' >>"$work/ports.yaml"
start
push() { git -C "$work/notes" push "$remote" "$1" >"$work/push.txt" 2>&1; }
commit() {
    git -C "$work/notes" add .
    git -C "$work/notes" -c user.name=Ada -c user.email=ada@example.org commit -qm "$1"
}
# The hook of a push is a program of its own, and knows the limits from the server's folder.
mkdir "$work/notes/.plektaro"
printf '[job.wait]\nrun = "true"\n' >"$work/notes/.plektaro/ci.toml"
commit Jobs
push HEAD:refs/heads/one || fail "a push: $(cat "$work/push.txt")"
push HEAD:refs/heads/two || fail "a push: $(cat "$work/push.txt")"
grep -q 'NO JOBS for refs/heads/two.*has 1 runs that are not over' "$work/push.txt" \
    || fail "more runs than may be: $(cat "$work/push.txt")"
head -c 2000000 /dev/urandom >"$work/notes/large.bin"
commit Large
if push HEAD:refs/heads/large; then fail "a push larger than may be went through"; fi
grep -q 'maximum allowed size' "$work/push.txt" || fail "refused for another reason: $(cat "$work/push.txt")"
# One address asks too often, another one does not: what the proxy says counts, though Docker's own address asks.
# Counted while they come in: a moment later the first one may ask again.
curl -s -Z --parallel-max 20 -o /dev/null -w '%{http_code}\n' -H 'X-Forwarded-For: 203.0.113.1' \
    "$base/api/v1/server?[1-3000]" >"$work/answers.txt"
grep -qx 429 "$work/answers.txt" || fail "3000 requests of one address at once are all answered"
curl -fsS -o /dev/null -H 'X-Forwarded-For: 203.0.113.2' "$base/api/v1/server" \
    || fail "another address is held to what the first one did"

echo "$image: OK"
