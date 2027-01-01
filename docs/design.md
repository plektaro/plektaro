---
title: Design
nav_order: 6.5
---

# Design

How plektaro is cut, and why this way. The exact format is in the
[RFCs](https://github.com/plektaro/plektaro/tree/main/rfcs), what is built on the pages of this documentation, what comes next in the
[roadmap](roadmap.md), and why plektaro exists at all in the [whitepaper](https://github.com/plektaro/whitepaper). Points marked
**OPEN** are not decided.

## Three layers

| Layer | What it holds | Who keeps it elsewhere |
|---|---|---|
| **memory** | the states of a work and its history | Git |
| **possibilities** | branches that part, merges that bring them together | Git |
| **agreement** | proposals, reviews, approvals – and the rules that say which a change needs | the forge's database |

plektaro makes the third a part of the work: every agreement is a signed event, kept with the history and checked the same way
everywhere ([RFC 0001](https://github.com/plektaro/plektaro/blob/main/rfcs/0001-events-and-rules.md)). Where a work lives changes
only who can *prevent* a broken rule: [Who enforces what](rules.md#who-enforces-what).

## One program

plektaro is one program with one data model, for a server, a runner and a person's device. Every interface goes through one
layer of the core, `plektaro-service`; none has functions of its own. Colours, spacing and type come from one set of design tokens.

| Interface | How |
|---|---|
| web app | Svelte and TypeScript, embedded into the program; its types are generated from the API's description, which is generated from the code |
| terminal | ratatui, keyboard and mouse |
| apps | planned: Flutter, for desktops and phones, in a repository of their own under MIT |
| other programs | `plektaro-core`, the events, rules and the verifier, and its WebAssembly build `plektaro-wasm`, under MIT, so that other forges and CI systems can check the same rules |

Git's protocol is spoken by the `git` program. A native implementation may follow; the server part of
[Tangled](https://tangled.org/@tangled.org/core) (MIT) is a candidate (**OPEN**).

## Signatures for decades

Every event is signed twice: with **Ed25519**, small and reviewed for years, and with **ML-DSA-65** (FIPS 204), which is designed
to withstand quantum computers. A signature counts only when both hold. A record of who approved what is meant to hold for as
long as the work exists. The price is size: a signed event is about 5 KB, most of it the post-quantum signature.

The construction is kernoid's. It has not been reviewed by an independent cryptographer yet – **OPEN**, and a condition before a
work depends on it.

## Large and long-lived works

A work with 100,000 events holds about 500 MB of them before Git compresses them. Two mechanisms of kernoid (KPR 0013) are meant to keep
that manageable and honest:

- **Checkpoints** – a signed Merkle root over all events up to a point. A new copy trusts what a checkpoint covers without
  checking every old signature. Who signs them is **OPEN** (RFC 0001, 6.3).
- **Signed heads** – a signed statement of what a device or a server has seen. A copy that withholds newer events is found out by
  anyone who holds a newer head. Without one it cannot be detected.

## kernoid as the foundation

plektaro does not build what [kernoid](https://kernoid.org), another falkOSS project, has already: hybrid keys, signed events,
checkpoints and heads; logging in through an OpenID provider; storage of large files; the queue and the runner for jobs. Planned
on the same ground is the way without a server of one's own: spaces and a relay that passes events on, end-to-end encrypted.

## What it protects against

- **A forged or altered agreement** – every event is signed; a changed event has another identity.
- **A rewritten history of agreements** – events are only ever added; a server refuses a rewrite, a verifier reports one.
- **A server that lies** – anyone can check the rules after a clone, without trusting the server.
- **One person deploying alone** – thresholds count distinct persons, and the requester does not count unless the rules say so.
- **Withheld events** – detectable with a newer signed head.

What it does not protect against:

- **A copy changed by its holder** – detected, not prevented.
- **A stolen key**, until it is revoked – [as `compromised`](rules.md#a-lost-device), so that none of its approvals and reviews count.
- **A withheld copy when nobody holds a newer head.**
- **Whoever runs the server or a runner**, as far as secrets are concerned: both can read what they hand out or receive
  ([RFC 0002](https://github.com/plektaro/plektaro/blob/main/rfcs/0002-jobs-and-secrets.md), 5).
- **Flaws in plektaro itself** – a forge parses untrusted input and needs continuous security work, fuzzing of its parsers among it,
  and an independent review of the cryptography (**OPEN**: who pays for it).

## Related work

| Project | What it is | What plektaro takes |
|---|---|---|
| GitHub, GitLab | hosted and self-hosted forges | environments and approvals as a model of what users expect |
| Forgejo, Gitea | free self-hosted forges in Go | the behaviour and API of a familiar forge; code only from Gitea or Forgejo up to v8 (MIT) – Forgejo from v9 is under the GPL |
| [Tangled](https://tangled.org) | a federated forge on the AT Protocol, under MIT except for its brand | code where it fits, with its origin noted |
| [Radicle](https://radicle.dev) | a peer-to-peer forge built on Git, under MIT and Apache-2.0 | the idea that collaboration data travels with the repository |
| [gittuf](https://gittuf.dev) | rules and a signed log of ref changes in the repository, verified on the client; an OpenSSF project | the log of ref moves, rule changes approved by the rules in force, thresholds of persons – in plektaro's own format, for the reasons in RFC 0001, 13 |
