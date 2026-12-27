# Contributing to plektaro

Thank you for helping. The rules for every plektaro repository – sign-off, licences, everything included, no
telemetry – are in the [organisation's CONTRIBUTING.md](https://github.com/plektaro/.github/blob/main/CONTRIBUTING.md).
This file adds how to work on this one.

## Build and test

Rust from `rust-toolchain.toml`, Node 26 and pnpm (the version in `web/package.json`).

```sh
(cd web && pnpm install && pnpm wasm && pnpm build)   # pnpm wasm: plektaro-core as WebAssembly, the web app signs with it
cargo fmt --check && cargo clippy --all-targets && cargo test
cargo run -q -- openapi > api/openapi.json && (cd web && pnpm api)   # after changing the API
(cd web && pnpm check)
cargo deny check
scripts/check-age.py                                                  # after changing Cargo.lock
```

## Rules

- **One core, many interfaces:** the terminal interface, the API and the command line work through `plektaro-service`
  only; the web app and the apps use the API.
- **Dependencies:** open ranges in `Cargo.toml` (`"1.0.228"`, not `"=1.0.228"`), pinned by `Cargo.lock`; exact versions
  in `package.json`. Each the newest that is at least 14 days old – `scripts/check-age.py` for Cargo,
  `minimumReleaseAge` in `web/pnpm-workspace.yaml` for pnpm; a fix for a security advisory and falkOSS's own packages
  may be younger. Each has its reason in `dependencies.toml`: what kernoid or a few lines of our own can do needs none.
- **The TUI** can be used with the keyboard alone and with the mouse: a click does what the key does.
- **Changelog:** what users notice goes into `CHANGELOG.md` under `[Unreleased]`, in the same commit.
