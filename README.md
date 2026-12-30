# plektaro

**Where every work comes together.** A [falkOSS](https://falkoss.org) project.

**plektaro** keeps the shared memory of a work – code, text, designs or data: its branches, merges and signed approvals – self-hosted, federated or local-first.
plektaro is young: before 1.0, a new minor version may break things, and the changelog says what to do.
`cargo install --locked plektaro` builds the program; the server is a container image, too, `ghcr.io/plektaro/plektaro`
([Running a server](https://plektaro.dev/server/)).
Why plektaro exists and what it wants to become is in the [whitepaper](https://github.com/plektaro/whitepaper); how it is cut in
[docs/design.md](docs/design.md), what is planned in [docs/roadmap.md](docs/roadmap.md).
The documentation is at [plektaro.dev](https://plektaro.dev).

| Path | What |
|---|---|
| [crates/](crates/) | the Rust core: `plektaro-core` (the domain: events, rules, the verifier), `-service` (the one layer every interface uses), `-api` (HTTP/JSON), `-tui` (terminal), `plektaro` (the command line); `-wasm` (`-core` for the web) – `-core` and `-wasm` are what other programs and the apps embed, under MIT |
| [web/](web/) | the web app – Svelte and TypeScript, embedded into the binary |
| [api/](api/) | the API description in OpenAPI, generated from the code |
| [rfcs/](rfcs/) | how plektaro works, decided before it is built – [0001](rfcs/0001-events-and-rules.md): events and rules |
| [brand/](brand/) | the design tokens – colours, lengths and type of every interface, generated into Rust, CSS and the docs' scheme |
| [docs/](docs/) | the documentation site – Jekyll, published by GitHub Actions |

The brand kit lives in its own repository, [plektaro/brand](https://github.com/plektaro/brand).

## Try it

```sh
(cd web && pnpm install && pnpm wasm && pnpm build)   # the web app the binary embeds
cargo run -- serve                       # the API and the web app on http://127.0.0.1:18100
cargo run -- tui                         # the terminal interface: the repositories in ./plektaro-data
```

## The name

```
plekti   (Esperanto: to braid)
   -aro  (Esperanto: a whole of many)
→ plektaro – a braid
```

*plektaro* is Esperanto: *plekti*, to braid – to join several strands by crossing them again and again – and the suffix *-aro*, which makes one whole out of many, as *arbo* (tree) becomes *arbaro* (forest). Together they make a braid: the history of a work, where lines part and come back together. Said plek-TA-ro; on the command line the short alias is `plk`.

## Licences

plektaro is under [AGPL-3.0-or-later](LICENSE). What other programs embed – `crates/plektaro-core`, `crates/plektaro-wasm` – is under
[MIT](LICENSES/MIT.txt), so that other forges, CI systems and apps can embed it; the RFCs are under
[CC BY 4.0](LICENSES/CC-BY-4.0.txt). Every file names its licence (REUSE).

## Principles

- **Everything included** – one edition, every feature free; no paid tiers, licence keys or unlocks.
- **No telemetry** – only connections that are technically needed or that users start themselves.
- **In the open** – issues, plans, reviews and decisions happen in public.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md); what changed is in [CHANGELOG.md](CHANGELOG.md). Every commit is signed off under the
[Developer Certificate of Origin](https://developercertificate.org) (`git commit -s`); there is no CLA.

## Licence

[AGPL-3.0-or-later](LICENSES/AGPL-3.0-or-later.txt), an SPDX header in every source file ([REUSE](https://reuse.software)). The
documentation's text (`docs/`) is under [CC BY 4.0](LICENSES/CC-BY-4.0.txt). The API's description
(`api/openapi.json`) is under [MIT](LICENSES/MIT.txt), so that every client may use it. The
copies of the brand's artwork are under [CC BY-ND 4.0](LICENSES/CC-BY-ND-4.0.txt); the brand (name, logo, marks)
itself is not covered by any licence.

© 2026 falkOSS – Falcon Lake Open Source Software gUG (haftungsbeschränkt) i. G. and the plektaro contributors
