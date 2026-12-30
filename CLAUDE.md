# CLAUDE.md – plektaro

Rules for working in this repository. This file is public: nothing personal goes here.

## What this is

plektaro – where every work comes together: branches, merges and signed approvals for any kind of work – self-hosted, federated or local-first. A falkOSS project.
The design is in `docs/design.md`, the formats in `rfcs/`, what is planned in `docs/roadmap.md`; why it exists: the whitepaper, `plektaro/whitepaper`.

## Layout

| Path | What |
|---|---|
| `crates/plektaro-core` | **MIT** – the domain, without I/O: repositories and the rules for names, the events and rule sets of RFC 0001, a device's key, the log as a set of signed records (KPR 0013), the verifier; synchronising is OPEN. Builds on `kernoid-core` (feature `log`) and `kernoid-crypt` |
| `crates/plektaro-git` | the Git repositories on disk (`<owner>/<name>.git`, bare, SHA-256; imported ones keep SHA-1, `import.rs`) and Git's protocol, spoken by the `git` program (`--stateless-rpc`, as Gitea does); reading them to show them (`browse.rs`: refs, trees, files, history, diffs – only plain revisions and paths, every answer limited); merging for pull requests (`merge.rs`: `merge-tree`, `commit-tree`, then a push of the server into the repository, so the hooks check it as any push); OPEN: a native implementation later (Tangled's knot-pack, MIT, is a candidate) |
| `crates/plektaro-service` | the workspace: every command and query; the **only** layer the interfaces use. Accounts of a server (OpenID logins, SSH keys, access tokens as SHA-256), its organisations, teams, repositories (private or public) and who may do what (`access.rs`), pull requests with comments and reviews (`pulls.rs`), issues with labels (`issues.rs`, the same numbers), the import from GitHub (`import.rs`: everything fetched first, then one transaction; people there are `<login>@github.com`), in its database – SQLite in its folder or PostgreSQL, the same SQL for both (sqlx, `migrations/sqlite`, `migrations/postgres`); large files (Git LFS) in a folder or S3 (`kernoid-blob`, by their SHA-256), checked as they are kept; deployments from a CI job (`deploy.rs`: ask, wait, report through the log of a remote); jobs of the server (`ci.rs`: `.plektaro/ci.toml`; `jobs.rs`: what may run goes to kernoid's queue (`kernoid-platform`, KPR 0018), completed as a runner takes it; secrets of environments handed out only for an approved deployment – RFC 0002); Git over SSH behind OpenSSH's sshd; backup of a running server and restore (`backup.rs`: the database first, it says what else belongs to it; SQLite only) |
| `crates/plektaro-api` | HTTP/JSON with axum, described in OpenAPI by utoipa; Git's smart HTTP protocol at `/<owner>/<name>.git`; the login with an OpenID provider through `kernoid-auth` (`/auth/…`) and access tokens, its sessions in the server's database; Git LFS's API (`/<owner>/<name>.git/info/lfs/…`); serves the embedded web app, which `pnpm build` writes to its folder `web/` (not tracked, packed with the crate) |
| `crates/plektaro-wasm` | **MIT** – `plektaro-core` as WebAssembly: a browser's key and what it signs, for the web app (`web/src/lib/sdk.ts`, built by `pnpm wasm` into `web/src/lib/plektaro.wasm`, not tracked) and later the TypeScript package (`packages/ts`); JSON through its memory, no wasm-bindgen; randomness from the page through getrandom's custom backend; its own lints, as it needs `unsafe` |
| `crates/plektaro-tui` | the terminal interface (ratatui) – keyboard and mouse; so far a list of the repositories in a server's folder |
| `crates/plektaro` | the command line: `serve` (checks every push against the work's rules through a pre-receive hook, `hook pre-receive`, and with the server's key signs a `ref_update` for every push it accepts, `hook post-receive` – pushes under way are noted in the repository, `pushes.rs` in `plektaro-service`, so that one cut off is made up for; whoever writes `refs/plektaro/log` on the server holds `lock_log`; with accounts unless `--open`), `server-key`, `log pull` (merges a remote's log), `adopt` (`adopt.rs`, over `adopt.rs` in `plektaro-service`: confirms where refs stand that the log does not account for – RFC 0003), `issue` and `pr` (`forge.rs`: in a clone, through the API of the server its remote names; signs over the merged log; the client is `remote.rs` in `plektaro-service`), `deploy` (request, wait, report – for CI jobs, with any Git server), `account`, `import`, `backup` and `restore` (for the operator), `ssh keys`/`ssh serve` (sshd's AuthorizedKeysCommand and forced command), `tui`, `runner` (`runner.rs`: runs jobs through `kernoid-runner`, with the machine's variables and caches), `openapi`, `verify` (log, ref, deploy – RFC 0001, 12), `key`, `init`, `sign`, `sign-ref` |
| `web/` | the web app: Vite, Svelte 5, TypeScript; types from `api/openapi.json` (openapi-typescript), its client from `@kernoid/sdk/openapi`; routes by the address (`src/lib/router.svelte.ts`: `/<owner>`, `/<owner>/<name>/src/<path>?ref=…`, `…/commits`, `…/commit/<id>`, `…/pulls`, `…/pull/<n>`, `…/compare?base=…&head=…`, `…/issues`, `…/issues/<n>`, `…/issues/new`, `…/issues/labels`, `…/runs`, `…/runs/<n>`, `…/deployments`, `…/settings`), pages in `src/pages/`; signing with the browser's key in `src/lib/signer.svelte.ts` |
| `api/openapi.json` | generated by `plektaro openapi`; CI checks it matches the code |
| `rfcs/` | how plektaro works, decided before it is built – CC BY 4.0; 0001: events and rules; 0002: jobs and secrets; 0003: baselines, which confirm what an adopted repository had, and moves without gaps |
| `brand/` | the design tokens: `tokens.toml` (the one source of colours, lengths, type of every interface; `[palette]` a copy of plektaro/brand's `palette.toml`), `tokens.py` writes `crates/plektaro-tui/src/brand.rs`, `web/src/tokens.css`, `docs/_sass/color_schemes/plektaro.scss`, `brand/tokens.typ` and a copy in `../whitepaper/template/tokens.typ` – never edit those; CI runs `--check` |
| `setup/` | what a Linux machine needs to run a server: systemd units with a nightly backup, sshd, Caddy – described in `docs/server.md` |
| `Dockerfile`, `deploy/` | the server as a container image with a git of its own (built from source: keep `GIT_VERSION` at or above `GIT_MIN`) and Docker Compose's file; `scripts/image-check.sh` starts and uses it once, in CI before it is pushed |
| `flake.nix`, `nix/` | for Nix: the program (`package.nix`; `pnpmDeps`' hash changes with `web/pnpm-lock.yaml`), the NixOS modules of the server and a runner (`machine.nix`: the server as a virtual machine of uflosc), their tests in virtual machines (`test.nix`; `test-login.nix` with a kernoid – the flake's input, kept at the version of its crates in `Cargo.toml` – and a browser; `test-together.nix` with aktujo and a runner too, and the update from the release `released` names in `flake.nix`: the newest one, after each release; `test-uflosc.nix` with the machine for uflosc that `lib.machine` makes, on Linux with KVM inside KVM only; `test-lib.*` is what they share) – Nix cannot open this repository, as it is SHA-256: build from a plain copy, `path:…` |
| `.plektaro/` | plektaro's own jobs on a plektaro ([docs/jobs.md](docs/jobs.md)), with the tools of `flake.nix`: what `.github/workflows` checks, but for the image, and a release with the program for machines without Nix (`nix/portable.nix`). Change both when a check changes |
| `licenses.toml`, `scripts/licenses.py`, `scripts/licenses/` | the licences of what others made, for the program and its web app: `licenses.toml` says what each is built of, the script (kernoid's, copied as it is) writes `crates/plektaro/licenses.txt`, `web/webassembly-licenses.txt` and `web/public/licenses.txt`; CI runs `--check` |
| `docs/` | plektaro.dev – Jekyll, Just the Docs, published by GitHub Actions |

## Principles

- **Everything included:** one edition, every feature free; no paid tiers, licence keys or unlocks.
- **No telemetry.** Only connections that are technically needed or that users start themselves.
- **One core, many interfaces:** TUI, API and CLI go through `plektaro-service`; the web app and apps only through the
  API, which is also the licence boundary for apps under other licences.

## Licences

- Everything here: **AGPL-3.0-or-later**, an SPDX header in every own source file; REUSE checked in CI.
- Except what other programs embed: `crates/plektaro-core`, `crates/plektaro-wasm` (and later `packages/`) are **MIT** – they may depend
  only on MIT-compatible permissive crates, never on an AGPL crate of this workspace.
- `docs/assets/`
  and `web/public/favicon.svg`
  are copies from `plektaro/brand` under CC BY-ND 4.0 – update them by copying, never edit them here.
- `api/openapi.json`: **MIT**, in `REUSE.toml` and its own `info.license`, so that every client may generate code from it.
- `rfcs/` and the text of `docs/` (`docs/**/*.md`): **CC BY 4.0**, like the whitepaper.
- Code taken over from elsewhere keeps its licence and names its origin.

## Rules

- English in code, docs and commits; commits signed off (`git commit -s`).
- No personal data in tracked files (names, paths like `/Users/…`, hostnames, keys).
- Claims need a source; unverified statements are marked **OPEN**.
- No externally loaded fonts or scripts in anything web-based.
- Dependencies: open ranges in `Cargo.toml`, pinned by `Cargo.lock`, at least 14 days old (CONTRIBUTING.md); each with its
  reason in `dependencies.toml` – what kernoid has is taken from there; Rust edition 2024, the toolchain in
  `rust-toolchain.toml`; TypeScript 6 until Svelte supports 7, Node 26, pnpm.
- What users notice goes into `CHANGELOG.md` under `[Unreleased]`, in the commit that changes it.
- After changing a dependency: `python3 scripts/licenses.py webassembly`, then `pnpm build` in `web/`, then
  `python3 scripts/licenses.py` and `pnpm build` once more; a crate without a text of its licence needs one in `scripts/licenses/`.
- After changing the API: `cargo run -q -- openapi > api/openapi.json` and `pnpm --dir web api`.

## Checks

```sh
cargo fmt --check && cargo clippy --all-targets && cargo test && cargo deny check
(cd web && pnpm wasm && pnpm check && pnpm build)
```

## Releases

1. In one commit: the version in `Cargo.toml` (`workspace.package`), `Cargo.lock`, `api/openapi.json`, and the
   changelog's `[Unreleased]` renamed to `[X.Y.Z] – YYYY-MM-DD`. `scripts/release-check.sh X.Y.Z` says what is missing.
2. Push it to main and let CI pass; then tag it `vX.Y.Z` and push the tag.
3. `.github/workflows/release.yml` checks, waits once for a maintainer's approval, publishes the crates on
   crates.io (all but `plektaro-wasm`, which only the web app uses), gives the image main's run pushed its version and
   makes the release on GitHub from the changelog. A new crate needs its placeholder 0.0.0 on crates.io first.

Before the first tag the environment `release` needs a reviewer, and crates.io the trusted publisher `release.yml` with
the environment `crates-io` for each crate (falkoss/starterpack, `docs/setup.md`, step 10).
