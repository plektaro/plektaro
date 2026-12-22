---
title: Jobs
nav_order: 5
---

# Jobs

A push starts the jobs that `.plektaro/ci.toml` names at the pushed commit. Runners – your own machines – run them. A job
that deploys waits for the approval the work's rules ask for, and gets the secrets of its environment only then. The
specification is [RFC 0002](https://github.com/plektaro/plektaro/blob/main/rfcs/0002-jobs-and-secrets.md).

```toml
[job.test]
run = "make test"

[job.deploy]
refs = ["refs/heads/main"]
needs = ["test"]
environment = "production"
secrets = ["DEPLOY_KEY"]
run = "./deploy.sh"
```

| Member | Meaning |
|---|---|
| `run` | the script, run with `sh -e` in a checkout of the commit |
| `refs` | the refs whose pushes start it, as globs; every branch if missing |
| `needs` | jobs that must be done first |
| `environment` | where it deploys: an [environment of the rules](rules.md#deployments) |
| `secrets` | secrets of that environment, as variables of the same names |
| `env` | variables: `{ NAME = "value" }` |
| `image`, `memory`, `cpus` | a container image with `sh` and `git`, and its limits |
| `requires` | what the runner must offer, such as `["linux-aarch64"]` |
| `timeout_minutes` | 60 if missing, 1440 at most |

The runs, their logs, **Run again** and **Stop** are under **Jobs** in the web app. Everyone who may read a repository
may read its logs. `serve --no-rules` starts no jobs, as they start through the same hooks as the rules' checks.

## A runner

Make a token on the page of the repositories' owner, a person or an organisation. On the machine that runs the jobs:

```sh
PLEKTARO_RUNNER_TOKEN=plr_… plektaro runner --server https://code.example.org
```

It needs `git` and `sh`, asks the server for jobs (nothing connects to it), and offers `<system>-<architecture>` plus
what `--capability` adds. With `--container-tool podman` (or `docker`) it also runs jobs with an `image`; with
`--containers-only` nothing else. The server must be reached over HTTPS, or on the same machine.

**Everyone who may push to one of the owner's repositories runs programs on that machine**, as the user the runner
runs as. Give it a user of its own. For deployments, use a second runner on another machine with a token for *approved
deployments only*: it never runs what no one approved.

## Secrets

Set them in the repository's settings, for an environment that the rules name. The server keeps them sealed with
`.plektaro/secrets.key` in its folder – back that file up with the database, and apart from it. No one can read a secret
back. In logs its lines are replaced by `***`; a job that encodes a secret before it prints it still gives it away.

The work must have [added the server's key](server.md#the-servers-key): with it the server asks for the deployment, for
the person who pushed, and reports the result. Approvers find it under **Deployments**. When a runner takes the job, the
server checks the approval once more; if it was withdrawn or has expired, the job waits again.

## Known limits

- Stopping a job, or its time limit, ends its shell. What the shell started may go on (seen with `kernoid-runner` 0.9.0);
  the server counts the job as stopped after half a minute, but the runner may stay busy until it ends.
- In a container, variables – and so secrets – are given to podman or docker as arguments: other users of the
  runner's machine may see them while it starts.
- Containers are not tested yet.
- **OPEN:** files as results, caches, schedules, jobs that a merge requires, how long logs are kept, untrusted code.
