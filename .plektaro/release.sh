# SPDX-License-Identifier: AGPL-3.0-or-later
# The job `release`: publishes what `build` made of the tag, with the changelog's section as its text – with that very
# program, for Linux on x86-64. RELEASE_TOKEN is an access token of an account that may write here.
set -eu
tag=${PLEKTARO_REF#refs/tags/}
mkdir files
for of in linux-x86_64 macos-aarch64; do
    cp "$PLEKTARO_RESULTS/build.$of/plektaro.tar.gz" "files/plektaro-${tag#v}-$of.tar.gz"
done
tar -xzf "files/plektaro-${tag#v}-linux-x86_64.tar.gz"

PLEKTARO_SERVER=${PLEKTARO_REPOSITORY_URL%/"$PLEKTARO_REPOSITORY".git}
PLEKTARO_TOKEN=$RELEASE_TOKEN
export PLEKTARO_SERVER PLEKTARO_TOKEN
set --
for file in files/*; do set -- "$@" --file "$file"; done
"plektaro-${tag#v}-linux-x86_64/plektaro" release create "$tag" --body-file "$PLEKTARO_RESULTS/candidate/notes.md" "$@"
