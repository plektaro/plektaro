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
server](server.md#the-servers-key)); reviews and deployments signed in the web app. The specification is
[RFC 0001 – Events and rules](https://github.com/plektaro/plektaro/blob/main/rfcs/0001-events-and-rules.md).

## Who enforces what

| Mode | Enforces | Verifies |
|---|---|---|
| **self-hosted** | the server refuses pushes, merges and deployment secrets that break the rules, and every rewrite of the log | everyone, after a clone |
| **federated** | each server for the works it hosts | everyone |
| **local-first** | nothing – any copy can be changed by whoever holds it | everyone: a broken rule is visible and reported, and a deployment verifier refuses |

Signatures in a repository are not access control. A work that needs a push to be *impossible* needs a server; a work
that needs it to be *detected* does not.

## Deployments

An environment in the rules says which commits may go there and who must agree:

```json
"environment": [{"name": "production", "commits": "refs/tags/v*",
                 "approvals": {"group": "ops", "threshold": 1}, "valid_for": "PT1H"}]
```

On a plektaro server, a job in `.plektaro/ci.toml` that names the environment does all of this by itself, and the server
gives it the environment's secrets only once the deployment is approved: [Jobs](jobs.md).

### With another CI

The CI job needs a key of the work – made with `plk key new`, added with `key_added` and the handle `work` – and git
access to push `refs/plektaro/log`. It works in any CI and with any Git server:

```sh
request=$(plk deploy request --environment production --by "$PERSON" --run-id "$RUN" --run-url "$RUN_URL")
plk deploy wait --request "$request" --timeout 3600 || exit 1
if ./deploy.sh; then result=done; else result=failed; fi
plk deploy report --request "$request" --result "$result"
```

- `request` signs a `deployment_request` for the commit checked out (or `--commit`) and pushes it. It refuses what could
  never be approved: an unknown environment, or a commit that no allowed move put on a matching ref. `--by` names the
  person behind the run, whose own approval does not count unless the rules say so.
- `wait` fetches the log until the approvals are there: exit code 0 if the deployment may go ahead, 1 or 2 if not when
  the time is over. `plk verify deploy --request <id>` answers the same once, without fetching.
- `report` signs what came of it.

Approvers see the request under **Deployments** in the web app and approve it with the key in their browser, or
anywhere with `plk sign '{"kind":"approval","request":"<id>"}'` and a push of the log. An approval can be withdrawn until
the job goes ahead, and counts for `valid_for`; one signed by a clock more than five minutes ahead does not count.
Several jobs may share a key: when another event gets to the log first, the job signs its own again on top of it.

What this protects depends on where the secrets are. A job that holds them already can skip `wait`: the approval is
then a record, not a lock. It is a lock where plektaro's server keeps the secrets ([Jobs](jobs.md)). **OPEN:** notifying
approvers. Before it signs, the browser reads the signed request itself and approves only if it says
what the page shows – as far as the page itself, which the server delivers, can be trusted.
