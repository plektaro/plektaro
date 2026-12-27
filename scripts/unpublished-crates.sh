#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# The workspace's crates that crates.io does not have in their version yet, but for those with `publish = false` – as
# `names=<crate> <crate> …`, for the job `crates` of .github/workflows/release.yml. Fails if crates.io does not know a
# crate at all: trusted publishing cannot create one, and the release would stop halfway.
set -euo pipefail
cd "$(dirname "$0")/.."
crates=$(cargo metadata --no-deps --locked --format-version 1 \
    | jq -r '.packages[] | select(.publish != []) | "\(.name) \(.version)"')
status() { # path below crates/
    curl -sS --retry 3 -o /dev/null -w '%{http_code}' -A "plektaro release (https://github.com/plektaro/plektaro)" \
        "https://crates.io/api/v1/crates/$1"
}
names=
new=
while read -r name version; do
    [ -n "$name" ] || continue
    sleep 1 # crates.io's crawler policy
    case "$(status "$name")/$(status "$name/$version")" in
        200/200) echo "$name $version is on crates.io already" >&2 ;;
        200/404) names="$names $name" ;;
        404/*) new="$new $name" ;;
        *) echo "crates.io gave no clear answer for $name $version" >&2; exit 1 ;;
    esac
done <<< "$crates"
if [ -n "$new" ]; then
    echo "not on crates.io yet:$new – publish the placeholder 0.0.0 first (falkoss/starterpack, docs/setup.md, \"A new crate\")" >&2
    exit 1
fi
echo "to publish:${names:- nothing}" >&2
echo "names=${names# }"
