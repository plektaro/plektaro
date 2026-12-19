---
title: Rules and approvals
nav_order: 3
---

# Rules and approvals

plektaro keeps the agreements about a work – who belongs to it, which rules hold, who reviewed which commit, who
approved which deployment – as signed events inside the work, under the ref `refs/plektaro/log`. They come with
every clone, and anyone can check them with `plk verify`.

Built so far: signing and verifying (`plk key`, `init`, `sign`, `sign-ref`, `verify`, `log pull`), and a server that
refuses pushes that break the rules and signs a `ref_update` for every push it accepts ([Running a
server](server.md#the-servers-key)). Deployments and the web app's view of it are not built yet. The specification is
[RFC 0001 – Events and rules](https://github.com/plektaro/plektaro/blob/main/rfcs/0001-events-and-rules.md).

## Who enforces what

| Mode | Enforces | Verifies |
|---|---|---|
| **self-hosted** | the server refuses pushes, merges and deployment secrets that break the rules, and every rewrite of the log | everyone, after a clone |
| **federated** | each server for the works it hosts | everyone |
| **local-first** | nothing – any copy can be changed by whoever holds it | everyone: a broken rule is visible and reported, and a deployment verifier refuses |

Signatures in a repository are not access control. A work that needs a push to be *impossible* needs a server; a work
that needs it to be *detected* does not.
