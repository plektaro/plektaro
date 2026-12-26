#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-or-later
# Builds plektaro-core as WebAssembly (crates/plektaro-wasm) into src/lib/plektaro.wasm, which `pnpm build` bundles. Its
# randomness comes from the page, through getrandom's custom backend – no wasm-bindgen.
set -eu
cd "$(dirname "$0")/../.."
RUSTFLAGS="${RUSTFLAGS:-} --cfg getrandom_backend=\"custom\"" \
    cargo build --locked --quiet -p plektaro-wasm --target wasm32-unknown-unknown --profile wasm
cp "${CARGO_TARGET_DIR:-target}"/wasm32-unknown-unknown/wasm/plektaro_wasm.wasm web/src/lib/plektaro.wasm
