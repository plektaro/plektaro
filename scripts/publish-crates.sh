#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Publishes crates of the workspace in the current directory on crates.io, for the job `crates` of
# .github/workflows/release.yml: `[--allow-dirty] <crate> …`. Versions that are there already are left out, so it can
# run again.
# A crate can only follow once crates.io's index shows the crates it depends on. The index may be cached for ten minutes
# (max-age=600), and Cargo waits for one (`publish.timeout` is unstable): when Cargo stops for that reason, and only
# then, this waits and tries again, for up to 15 minutes.
set -euo pipefail
dirty=()
if [ "${1-}" = --allow-dirty ]; then dirty=(--allow-dirty); shift; fi
[ $# -gt 0 ] || { echo "usage: $0 [--allow-dirty] <crate> …" >&2; exit 2; }
versions=$(cargo metadata --no-deps --locked --format-version 1 | jq -r '.packages[] | "\(.name) \(.version)"')
log=$(mktemp)
trap 'rm -f "$log"' EXIT
tries=15 # a minute apart
while true; do
    packages=()
    for name in "$@"; do
        version=$(awk -v name="$name" '$1 == name { print $2 }' <<< "$versions")
        [ -n "$version" ] || { echo "no crate $name in $PWD" >&2; exit 1; }
        status=$(curl -sS --retry 3 -o /dev/null -w '%{http_code}' -A "plektaro release (https://github.com/plektaro/plektaro)" \
            "https://crates.io/api/v1/crates/$name/$version")
        case "$status" in
            200) echo "$name $version is on crates.io already" ;;
            404) packages+=(-p "$name") ;;
            *) echo "crates.io gave no clear answer for $name $version ($status)" >&2; exit 1 ;;
        esac
    done
    [ ${#packages[@]} -gt 0 ] || exit 0
    if cargo publish --locked ${dirty[@]+"${dirty[@]}"} "${packages[@]}" 2>&1 | tee "$log"; then exit 0; fi
    # The first: the index still shows an old copy of a dependency. The second: Cargo waited a minute for it.
    grep -qE 'failed to select a version for the requirement|due to a timeout while waiting for published dependencies' \
        "$log" || exit 1
    tries=$((tries - 1))
    [ "$tries" -gt 0 ] || { echo "::error::crates.io's index does not show a published crate: run the job again later" >&2; exit 1; }
    echo "waiting for crates.io's index"
    sleep 60
done
