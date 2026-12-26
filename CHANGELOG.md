# Changelog

What changes from release to release, newest first. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), the versions [Semantic Versioning](https://semver.org) – before
1.0 a minor version (0.2) may break things, and says here what to do. There is no release yet.

## [Unreleased]

### Added

- The server as a container image, `ghcr.io/plektaro/plektaro`, for x86-64 and ARM64, with `deploy/compose.yaml`
  ([In a container](docs/server.md#in-a-container)).

### Changed

- On kernoid 0.11: `kernoid-core` in place of `kernoid-base`. To Rust its types are others than those of `kernoid-base`: a
  program that uses `plektaro-core` and names kernoid's crates itself changes them together with it. Events, their ids and
  signatures, and a server's database stay as they are.
- The API's description (`api/openapi.json`) is under MIT, so that every client may generate code from it; the
  documentation's text is under CC BY 4.0.
- The crate `plektaro-sdk` is called `plektaro-core`, still under MIT, and holds what `plektaro-core` held under the AGPL:
  `Repo` and the rules for names, which are under MIT now. In a program that uses it, write `plektaro_core` for `plektaro_sdk`.
- The crate `plektaro-http` is called `plektaro-api`.
- The design tokens for Rust (`brand`) are part of `plektaro-tui`, the only crate that uses them.
- `plektaro tui` shows the repositories in a server's folder (`--data`, as for `plektaro serve`) instead of the provisional
  list of items; `r` reads them again.

### Removed

- The provisional items: `/api/v1/items` and `/api/v1/items/{id}`, `Item` in `plektaro-core`, and the crate `plektaro-store`,
  which kept nothing else. They stood in for the domain until there was one.
- The crate `plektaro-ffi`, which was empty. A C interface comes back when the Flutter apps need it.
