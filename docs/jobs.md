---
title: Jobs
nav_order: 5
---

# Jobs

A push, a pull request, a time or a person starts the jobs that `.plektaro/ci.toml` names at the commit. Runners – your own
machines – run them. A job that deploys waits for the approval the work's rules ask for, and gets the secrets of its
environment only then. The specification is [RFC
0002](https://github.com/plektaro/plektaro/blob/main/rfcs/0002-jobs-and-secrets.md).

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
| `on` | what starts it: `["push"]` if missing; `"pull"` for [pull requests](#pull-requests), `"schedule"` for [a time](#at-a-time), `"manual"` for [a person](#by-hand) – one or several |
| `schedule` | when it runs by itself, with `"schedule"` in `on` |
| `each` | its [variants](#variants) |
| `use` | the [job of another repository](#shared-jobs) that says what it runs, instead of `run` |
| `refs` | the refs whose pushes start it – or the pull requests into them –, as globs; every branch if missing |
| `needs` | jobs that must be done first |
| `environment` | where it deploys: an [environment of the rules](rules.md#deployments) |
| `secrets` | secrets of that environment, as variables of the same names |
| `env` | variables: `{ NAME = "value" }` |
| `image`, `memory`, `cpus` | a container image with `sh` and `git`, and its limits |
| `cache` | the name of a [cache](#caches), kept for the next job |
| `results` | [files it builds](#results), for the jobs that need it and for people |
| `requires` | what the runner must offer, such as `["linux-aarch64"]` |
| `timeout_minutes` | 60 if missing, 1440 at most |

In a job, `PLEKTARO_COMMIT` and `PLEKTARO_REF` say what it runs for, and `PLEKTARO_BEFORE` the commit a push found there –
empty for a new branch. All variables are in the RFC.

## Variants

```toml
[job.build]
run = "make dist TARGET=$TARGET"
results = ["dist.tar.gz"]

[job.build.each.linux-arm64]
requires = ["linux-aarch64"]
env = { TARGET = "aarch64-unknown-linux-gnu" }

[job.build.each.linux-x86-64]
requires = ["linux-x86_64"]
env = { TARGET = "x86_64-unknown-linux-gnu" }

[job.release]
needs = ["build"]
run = "ls $PLEKTARO_RESULTS/build.linux-arm64 $PLEKTARO_RESULTS/build.linux-x86-64"
```

Each variant is a job of its own, `build.linux-arm64`. It may have `env` and `requires`, which add to the job's, and `image`
and `cache`, which replace them. Who needs `build` waits for all of them. A rule that asks for the check `build` is met once
all of them are done. A job with an `environment` cannot have variants.

## Shared jobs

What several repositories run alike, one of them keeps in `.plektaro/shared.toml`:

```toml
[job.cargo-test]
run = "cargo test --locked"
cache = "cargo"
```

The others name it, in their `.plektaro/ci.toml`:

```toml
[job.test]
use = { repository = "falkoss/blocks", commit = "3f0c…", job = "cargo-test" }
```

`commit` is the full id, 64 digits: no branch and no tag, so what runs changes only with a commit of yours, and an approval covers
it. The page of a run and of a deployment show whose job it is, and link to it.

The shared file may say `run`, `image`, `memory`, `cpus`, `requires`, `cache` and `timeout_minutes`. When the job runs, its
variables, environment and secrets are for you to say. The repository must be on the same server, and public or of the same
owner.

## At a time

```toml
[job.audit]
on = ["schedule", "manual"]
schedule = "41 4 * * 1"          # Mondays at 4:41 UTC: minute, hour, day, month, weekday
run = "cargo deny check advisories"
```

It runs on the default branch, as its file stands there. If the server was off, one run makes up for what was missed. A
deployment waits for its approval like any other, and counts as asked for by the person who last pushed the default branch.
A time is left out while the run of the one before goes on, or waits for its approval.

## By hand

A job with `"manual"` in `on` can be started under **Jobs** in the web app, or in a clone:

```sh
plk run start audit --ref main
```

Whoever may push may do so, at every branch or tag that the job's `refs` name. What it needs runs with it. Such a run never
counts as a check before a merge, and neither does one of a schedule.

## Results

```toml
[job.build]
run = "make dist && tar czf dist.tar.gz dist"
results = ["dist.tar.gz"]

[job.deploy]
refs = ["refs/heads/main"]
needs = ["build"]
environment = "production"
run = 'tar xzf "$PLEKTARO_RESULTS/build/dist.tar.gz" && ./deploy.sh dist'
```

`results` names files of the checkout, by relative path, that the server keeps when the job ended well. If one is missing, is a
link or larger than 256 MiB, the job fails. Pack folders yourself. A result is called what its path says with `/` as `_`:
`dist/app.zip` becomes `dist_app.zip`.

A job finds the results of the jobs it names in `needs` in `$PLEKTARO_RESULTS/<job>/<name>`. The runner checks each against the
SHA-256 the server names before the job starts.

**An approval of a deployment is of these files, not only of the commit.** The signed request names each with its SHA-256;
the page **Deployments** shows them. If a file is another one or gone when the job starts, nothing is deployed. The
SHA-256 says *what* was built, not that it was built from the commit: that you trust the runner for.

Everyone who may read the repository may download results from the run's page, so do not write secrets into them: they are
not looked for there. The server removes results 30 days after the job ended (`serve --keep-results <days>`), but not while
the run goes on. They are not in the [backup](server.md#backup-and-restore).

Runners of an older plektaro, and `kernoid-runner`, never get a job that is handed results: update the runners first.

## Pull requests

A job with `on = ["pull"]` runs when a pull request is opened and whenever its branch moves, at the head of the branch. It
finds the pull request's number in `PLEKTARO_PULL` and the ref it is to be brought into in `PLEKTARO_BASE`. The checkout has
one commit only; this one fetches the rest and looks at every commit the pull request brings:

```toml
[job.signed-off]
on = ["pull"]
run = """
git fetch -q --unshallow origin "$PLEKTARO_BASE"
for commit in $(git rev-list --no-merges FETCH_HEAD..HEAD); do
  git log -1 --format=%B "$commit" | grep -q '^Signed-off-by: ' || { echo "$commit is not signed off"; exit 1; }
done
"""
```

Such a job deploys nothing: it cannot have an `environment`. If the rules ask for it before a merge, its result counts only
for the branch the pull request is to be brought into – and a direct push there never has one.

## Runs that a later push stops

When a branch moves, its runs of earlier commits stop, and are marked *superseded*. These go on: runs that deploy, and runs
of pushes to the default branch or a protected one.

## Runs and logs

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
runs as – so it can also read the runner's token, and answer in its name. Give it a user of its own. For deployments, use
a second runner on another machine with a token for *approved deployments only*: it never runs what no one approved, and
once there is such a token, no other runner of the owner gets a deployment or its secrets – but for one that was approved before
and still waited for a runner: a job keeps the runners it was meant for. So make the token before you approve anything, and if
you remove it later, stop what still waits for it and run it again.

On NixOS the flake's module ([Running a server](server.md#on-nixos)) has it as a service, with a user of its own that
exists only while it runs:

```nix
services.plektaro-runner = {
  enable = true;
  server = "https://code.example.org";
  tokenFile = "/run/secrets/plektaro-runner";   # plr_…, readable for root alone
  packages = [ pkgs.nix ];                      # what jobs find in PATH beside git and a shell
};
```

Its options are in `nix/runner.nix`. Its folder, `/var/lib/plektaro-runner`, keeps the caches over a restart.

### Its variables

A job starts with almost no environment: `PATH` as the runner has it, and `HOME`, which is the job's own folder and holds the
checkout: what a tool keeps in `~/.cache` lies among your files, unless you set `XDG_CACHE_HOME`. What else the machine's tools
need, name with `--env`, once for each variable:

```sh
plektaro runner --server https://code.example.org --env RUSTUP_HOME=/opt/rustup --env TEST_DATABASE_URL
```

Without a value it is the one the runner itself has; use that for anything other users of the machine must not see in the
process list. A job's own `env` wins. These are not secrets: every job can read and print them. Jobs with an `image` do
not get them.

### Caches

```toml
[job.test]
cache = "cargo"
run = """
export CARGO_HOME="$PLEKTARO_CACHE/home" CARGO_TARGET_DIR="$PLEKTARO_CACHE/target"
cargo test --locked
"""
```

`$PLEKTARO_CACHE` is a folder on the runner's machine that the next job of this repository with the same `cache` finds as
this one left it – also if it failed, and whatever branch it is of. It may be empty at any time. To start afresh, change
the name. Jobs at the same time get folders of their own, and jobs with an `environment` never share one with others.

The runner keeps caches in `cache` in its working directory (`--cache-dir`), which is by default a temporary one: give it
a `--work-dir` that outlives a restart. All of them take 20 GiB at most (`--cache-size`; `0` keeps none): after a job,
those longest not used are removed until the rest fits. While a job runs, its cache may grow beyond that.

**What one branch's job puts into a cache, the next job of `main` uses.** Do not use one where that matters more than time,
and do not write secrets into it.

## Secrets

Set them in the repository's settings, for an environment that the rules name. The server keeps them sealed with
`.plektaro/secrets.key` in its folder – back that file up with the database, and apart from it. No one can read a secret
back. In logs its lines are replaced by `***`; a job that encodes a secret before it prints it still gives it away.

The work must have [added the server's key](server.md#the-servers-key): with it the server asks for the deployment, for
the person who pushed, and reports the result. Approvers find it under **Deployments**. When a runner takes the job, the
server checks the approval once more; if it was withdrawn or has expired, the job waits again.

## Jobs that a merge needs

Name them in the rules: [Checks before a merge](rules.md#checks-before-a-merge). If `.plektaro/ci.toml` is wrong, no job
starts; `git push` prints `NO JOBS for <ref>` and why.

## Known limits

- Stopping a job, or its time limit, ends what it started – unless that left the job's process group (`setsid`).
- Containers are not tested yet. Their caches are always empty, and they get no `PLEKTARO_RESULTS`; a deployment in one
  names no files.
- `.plektaro/ci.toml` has at most 128 KiB, 100 jobs with all their variants, and 10 schedules.
- While a runner sends a result, the server holds the whole file in memory: 256 MiB at most, for eight at once.
- **OPEN:** caches that machines share, shared jobs of other servers, how long logs are kept, untrusted code.
