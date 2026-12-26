# Changelog

What changes from release to release, newest first. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), the versions [Semantic Versioning](https://semver.org) – before
1.0 a minor version (0.2) may break things, and says here what to do. There is no release yet.

## [Unreleased]

### Changed

- `plektaro tui` shows the repositories in a server's folder (`--data`, as for `plektaro serve`) instead of the provisional
  list of items; `r` reads them again.

### Removed

- The provisional items: `/api/v1/items` and `/api/v1/items/{id}`, `Item` in `plektaro-core`, and the crate `plektaro-store`,
  which kept nothing else. They stood in for the domain until there was one.
- The crate `plektaro-ffi`, which was empty. A C interface comes back when the Flutter apps need it.
