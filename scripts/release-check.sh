#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Whether the checkout can be released as a version: `scripts/release-check.sh 0.7.0`. Says everything that is wrong,
# changes nothing. The job `candidate` of .github/workflows/release.yml runs it before anybody is asked to approve.
set -euo pipefail
cd "$(dirname "$0")/.."
version=${1:-}
if ! [[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
    echo "usage: scripts/release-check.sh <version>, e.g. 0.7.0" >&2
    exit 2
fi

wrong=0
problem() { # file, what is wrong
    wrong=$((wrong + 1))
    echo "$1: $2" >&2
    if [ -n "${GITHUB_ACTIONS:-}" ]; then echo "::error file=$1::$2"; fi
}
says() { # file, what in it, the version it says
    [ "$3" = "$version" ] || problem "$1" "$2 says version ${3:-(none)}, not $version"
}

says Cargo.toml workspace.package "$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)"
# The crates name each other by version, and Cargo.lock names them all.
while read -r crate said; do
    says Cargo.toml "$crate" "$said"
done < <(sed -nE 's/^(plektaro-[a-z0-9-]+) = \{.* version = "=?([^"]*)".*/\1 \2/p' Cargo.toml)
while read -r crate said; do
    says Cargo.lock "$crate" "$said"
done < <(awk -F'"' '/^name = /{ name = $2; own = 1 } /^source = /{ own = 0 } /^version = /{ said = $2 }
    /^$/ && own && name { print name, said; name = "" } END { if (own && name) print name, said }' Cargo.lock)
says api/openapi.json info.version "$(jq -r .info.version api/openapi.json)"

# The version has its section in the changelog, the newest, with the day of the release and something in it.
heading=$(grep '^## ' CHANGELOG.md | grep -v -m 1 '^## \[Unreleased\]' || true)
if [[ "$heading " != "## [$version] "* ]]; then
    problem CHANGELOG.md "the newest section is \"$heading\", not [$version]"
elif ! [[ $heading =~ \ –\ [0-9]{4}-[0-9]{2}-[0-9]{2}$ ]]; then
    problem CHANGELOG.md "\"$heading\" does not end with \" – YYYY-MM-DD\""
elif [ -z "$(scripts/release-notes.sh "$version" 2>/dev/null || true)" ]; then
    problem CHANGELOG.md "nothing is written about $version"
fi

if [ "$wrong" -gt 0 ]; then
    echo "$wrong problem(s): $version cannot be released from here" >&2
    exit 1
fi
echo "$version can be released"
