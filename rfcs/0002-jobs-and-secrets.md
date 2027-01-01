<!-- SPDX-License-Identifier: CC-BY-4.0 -->
# RFC 0002 – Jobs and secrets

- **Status:** draft, 2026-12-22; jobs of pull requests and superseded runs added 2026-12-26,
  results, variants, shared jobs, schedules and starting by hand 2026-12-30; runners for deployments, limits, times
  left out and who asks written down 2026-12-31, as built;
  runners for deployments decided at the hand-over 2027-01-01
- **Builds on:** RFC 0001 (sections 7.6 and 9); kernoid's KPR 0018, sections 3 (the queue) and 4 (the runners'
  protocol)

## 1. What it is for

RFC 0001 says when a deployment is approved. An approval is a lock only if whoever holds the secrets asks for it.
This RFC makes the server that holder: it runs the jobs a push starts, keeps the secrets of environments, and hands them
to a job only when the verifier says that its deployment may go ahead.

The runners' protocol is kernoid's (decided 2026-12-22, instead of Forgejo's): `kernoid-runner` and
`plektaro runner`, which is the same code, both work. Since 2026-12-24 the queue is kernoid's, too, in the server's
database, SQLite or PostgreSQL: it hands jobs out, keeps their leases and logs, and tries again. What a job needs, its
approval and its secrets are plektaro's: a job enters the queue only when nothing keeps it from running any more.

## 2. The jobs of a commit

`.plektaro/ci.toml` names them. The server reads it from the commit that was pushed, never from another one: an
approval of a commit covers what its jobs do.

```toml
[job.test]
run = "make test"

[job.signed]
on = ["pull"]                     # push, pull, schedule, manual; default: push
run = "./look-at-its-commits.sh"

[job.deploy]
refs = ["refs/tags/v*"]           # globs as in RFC 0001; default: every branch
environment = "production"        # one of the rules; waits for its approvals
secrets = ["DEPLOY_KEY"]          # of that environment, as variables
run = "./deploy.sh"
```

Further members: `needs` (jobs that must be done first), `env` (variables), `image` with `memory` and `cpus` (a container),
`cache` (section 6), `results` (section 7), `each` (variants), `use` (a shared job), `schedule`, `requires` (what the runner
must offer), `timeout_minutes` (60 by default, a day at most). Unknown members are errors. A file that is wrong starts a run
that says why. `secrets` without `environment` is an error.

**Pull requests.** A job with `pull` in `on` runs when a pull request is opened, when its branch moves, and when it is opened
again at a commit it had no run of. `refs` are then the refs it is to be brought into. The file is the one at the head of
its branch, and so is the checkout: not a merge with the base, which moves on by itself. Such a job cannot have an
`environment`: nothing deploys that is not merged. A job on both runs twice, once for each.

When a branch moves, every open pull request that brings it gets a run, but at most 20 of them have one that is not over. The
others are noted in the database and start as those end, at the commit the branch stands at by then. Until its turn, a pull
request says that its jobs have not started yet; a push says how many wait.

**Variants.** `[job.build.each.<variant>]` makes a job of its own for each variant, called `build.<variant>`. A variant has
only `env`, `requires`, `image` and `cache`: the first two add to the job's, the others replace them. Combinations are
written out; there is no product of lists. `needs = ["build"]` needs all of them, `needs = ["build.arm64"]` one. A job with
an `environment` has no variants, as an approval is of one deployment.

**Shared jobs.** A job may take what it runs from another repository on the same server:

```toml
[job.test]
use = { repository = "falkoss/blocks", commit = "<64 digits>", job = "cargo-test" }
```

- The other repository has the job in `.plektaro/shared.toml`, with `run` and, if it wants, `image`, `memory`, `cpus`, `requires`,
  `cache` and `timeout_minutes`. When it runs, what it needs, its variables, environment and secrets are the user's to say:
  the shared file cannot ask for a secret. A shared job uses no other.
- `commit` is the full id, never a branch or tag. So the commit of the user's repository says exactly what runs, and an
  approval of it covers that, too. Whoever approves sees repository, commit and name of each shared job of the run.
- The other repository is public or has the same owner. A private one of someone else's is answered as one that is not there. If
  repository, commit or job are missing, no job of the file starts, and the run says why.
- `run` and `image` beside `use` are errors; `requires` of both count, and of the rest the user's come first.

**Schedules.** `on = ["schedule"]` with `schedule = "41 4 * * 1"`: minute, hour, day, month, weekday, in UTC. File and commit
are those of the default branch when the time comes; `refs` do not matter. Jobs with the same schedule run in one run. A time
that passed while no server ran is made up for, once, however many there were. Of several instances of a server one starts the
run. A deployment waits for its approval as ever; who asks for it is in section 3.

A time is left out while a run of the same schedule is not over – also one that waits for its approval, 30 days at most. It is not
made up for: the next time is the next the schedule names. The same goes for a time at which the file cannot be read or
is wrong; the server's own log says so. A run started by hand keeps none from its time.

**By hand.** `on = ["manual"]`: whoever may push starts such a job at a branch or tag its `refs` name, with the file of that
commit. There are no inputs: what a job does is in the commit, where an approval covers it.

With a job that a schedule or a person starts runs what it needs, whatever starts that otherwise; one that deploys waits for
its approval there, too. For a push and a pull request, a job that needs one the event does not start is an error, as before.

A job runs `run` with `sh -e` in a fresh checkout of the commit. It finds `PLEKTARO_REPOSITORY`, `PLEKTARO_REPOSITORY_URL`,
`PLEKTARO_COMMIT`, `PLEKTARO_REF`, `PLEKTARO_RUN`, `PLEKTARO_JOB` and `PLEKTARO_ENVIRONMENT`, for a pull request also
`PLEKTARO_PULL` (its number) and `PLEKTARO_BASE` (the ref it is to be brought into), for a push `PLEKTARO_BEFORE` (the commit
the ref named before; empty if it is new), with results of other jobs `PLEKTARO_RESULTS` (section 7), and reads its own
repository, and only that, with a token that ends with the job.

## 3. From the push to the end

| State | Meaning |
|---|---|
| `blocked` | jobs it needs are not done |
| `waiting` | it deploys, and its deployment is not approved |
| `ready` | it waits for a runner |
| `running` | a runner has it, and says so every few seconds |
| `done`, `failed`, `cancelled` | it ended |
| `skipped` | a job it needs did not end well |

1. The push is checked and recorded as before (RFC 0001, 7.3 and 11). Then its runs start.
2. For a job with an environment the server signs a `deployment_request` with its own key – `by` is the person who
   asks (below), `run` the run, `results` the files it is handed (section 7). If the rules do not know the environment or do
   not take the commit, or the work has not added the server's key, the job fails.
3. Once the request is approved, the job is `ready`.
4. When a runner takes it, **the verifier is asked again, at that moment**, for that request, environment, commit and results.
   If an approval was withdrawn or has expired, the job goes back to `waiting`; no secret has left the server. This is
   the queue's hand-over (KPR 0018, 4.4), and what the runner gets there is stored nowhere.
5. The server signs `deployed` with the result. A job that never ran `failed`.

**Who asks.** Whoever is behind a deployment must be named, as their own approval does not count unless the rules say so
(RFC 0001, 9). That is who pushed; who started the job by hand; who started a run again, whoever began it the first time. No one
is there when a schedule starts a run. Then it is the person of the last `ref_update` of the default branch in the work's log, if
that brought it to the commit that runs. A push may be a moment ahead of its record, so the server looks again for up to
five minutes. If the log names no one even then – a baseline (RFC 0003) confirmed where the branch stands, say –, a job that
deploys fails and says so; the others run. A person can start it by hand, if its `on` allows that, and asks for it then.

A request that is not approved within 30 days fails its job.

A job without an environment whose runner stops is given to another, three times at most. One that deploys is not: how far
it got is unknown, so a person starts it again, as a new run that needs a new approval. A job that ended well while someone
stopped it is `done`: what it did, it did.

**Superseded runs.** When a branch moves, its runs of commits it no longer stands at are stopped: those of its pushes and of
its pull requests. Kept are runs that deploy, and those of pushes to the default branch and to refs the rules protect, as
each commit there stays. No `check` is signed for the jobs that were stopped so: the same commit may be the head of another
branch, where its result counts. A run someone started again by hand is stopped only when the branch moves next.

In the queue a job is bound to its repository's owner (KPR 0018, `accounts`), so that only runners with one of the owner's
tokens get it; a token limited to deployments is another account, which only jobs with an environment are bound to. As long as an owner has no
such token, any runner of the owner may take a deployment. Once there is one, jobs with an environment are bound to that account
alone: every job on another runner can read that runner's token, and would get deployments and their secrets with it.

The token that counts is the one there is at the hand-over, as for the approval. In the transaction that notes that a runner has
the job, the server looks for such a token last: one made until then keeps the deployment, and its secrets, from any other
runner, also if the deployment was approved and waited before. It then enters the queue again, bound to the runners for
deployments. The same happens by itself, within seconds, to every deployment that waits when the first such token is made or the
last one removed, so that none waits for runners that are gone. A deployment a runner has already stays with it.

**Checks.** When a job is over whose name a rule of the work asks for (`protect.checks`, RFC 0001, 8.2), the server signs a
`check` for the commit: `done`, or `failed` if it failed, was cancelled or skipped – of a pull request with the ref it is to
be brought into (`into`), for which alone it counts. Results of other jobs are not in the
log, so a rule that is new counts results from then on; a run of before is run again. A file that is wrong starts no job
and gives no result: the push says so, and the merge is refused. A job with variants gives one result under its own name, once
the last of them is over: `done` if all are. Runs that a schedule or a person started sign no `check`.

## 4. Secrets

- They belong to an environment of the rules in force. There are none for other jobs.
- The server keeps them sealed (XChaCha20-Poly1305, bound to repository, environment and name) with a key in its
  folder, not in its database. No interface gives them back.
- They go to the runner in the answer that hands it the job, and are never in the stored job.
- Their values are taken out of the log and of error messages before the queue gets them, line by line; lines shorter than 4 bytes are not. A job
  that encodes a secret before it prints it gives it away.

## 5. Whom this trusts

- **The runner's machine.** Whoever may push to a repository runs programs on the runners of its owner. A job without a
  container can read and change what the runner's user can, and leave something behind for the next job. Therefore
  a token can be limited to approved deployments: such a runner never runs what no one approved.
- **The approvers.** The approval covers the commit with its jobs; they are the ones who look at `run`.
- **The server** and its operator, who can read the secrets.

Jobs of people who may not push do not exist, as there are no pull requests from other copies yet: to open one
needs the right to push, too.

## 6. What the runner adds

**Variables.** Its operator may name variables for the jobs that run on the machine itself: where its tools are, a database
for tests. The job's own win over them, and the server's over both. They are no secrets: every job reads them, and logs
are not searched for them.

**Caches.** A job with `cache = "<name>"` finds a folder, `PLEKTARO_CACHE`, that the runner may keep for the next one.

- It may be empty at any time, so a job must do without. If the runner keeps none, it is an empty folder inside the
  checkout's `.git`. The server only says the name (`PLEKTARO_CACHE_NAME`), so any runner of the protocol will do.
- A cache is one runner's, and of one server, repository, environment (or none) and name. It never leaves the machine.
- Two jobs never have the same folder at the same time: the second gets another one.
- It is kept however the job ended. A new name starts from nothing.
- The runner limits what all of them take, and removes those longest not used.

A cache carries what one job wrote into the next, across branches: whoever may push can put into it what a later job, of
`main` say, builds with. Without a container that is so anyway (section 5). A job with an environment does not share its
cache with those that have none; what keeps the two apart for good is a runner for approved deployments only. Such a job
should not write secrets into its cache.

## 7. Results

`results = ["dist/app.tar.gz"]` names files of the checkout, by relative path, that the runner sends when the job ended well
(KPR 0018, 4.2). One that is missing, is a link, or is larger than 256 MiB fails the job. A folder is packed by the job
itself. A result's name is its path with `/` written as `_`, here `dist_app.tar.gz`; no two of a job may have the same. The
server keeps the bytes in its store of large files under their SHA-256, and in its database job, name, SHA-256 and size.

A job finds the results of the jobs it names in `needs` in `$PLEKTARO_RESULTS/<job>/<name>`, a folder outside the checkout.

1. As it hands the job over, the server names each file with its SHA-256 and size. The runner fetches them with the token of the
   job, which opens these results and no others.
2. The job starts only if every file has its SHA-256.
3. A runner that cannot do this never gets such a job: it requires the capability `results`, which the server adds.

If the job deploys, its `deployment_request` names the same files (RFC 0001, 7.6). It is signed once the jobs in `needs` are
done, so what was built is known by then, and **an approval is of these files, not only of the commit**. If what the server
has is not what the request says, the job fails.

Whoever may read the repository may fetch the results of its runs. They are removed 30 days after their job ended – the
operator may say otherwise –, but not while a job of the run is not over. What is to stay is not a result.

**What a result does not prove.** The SHA-256 says what was built, not how: whoever can change a runner's machine can change
what it sends (section 5). And secrets are not looked for in results, so a job must not write them there.

A job in a container has no `PLEKTARO_RESULTS` yet, and a deployment in one names no results; its own it can send.

## 8. Limits

They keep one repository from taking a server for itself. What is over a limit in this table is refused with the reason, but for the last one: there it waits.

| What | At most |
|---|---|
| `.plektaro/ci.toml` and `.plektaro/shared.toml` | 128 KiB each |
| jobs of a file, each variant one; jobs that one `needs` | 100 |
| different schedules of a file | 10 |
| commits of other repositories whose shared jobs a file uses | 20 |
| names of jobs, variants and caches | 64 letters, digits, `-` and `_` |
| `timeout_minutes` | 1440, a day; 60 if it says nothing |
| results of a job | 50, each of 256 MiB |
| a secret | 48 KiB |
| handing out a job without an environment, if its runners stop | 3 times |
| waiting for an approval | 30 days |
| pull requests of a branch that have a run at the same time | 20, those with the lowest numbers first; the others wait for their turn (section 2) |

The operator says how many runs of one owner may be not over (500), and how much the logs of an owner's jobs take together (2 GiB);
results count in what an owner may have (docs/server.md, "Limits"). With as many runs as may be, the run of a push has no jobs
and says why, one by hand is refused, and pull requests and schedules start once there is room. When the logs are full, the
oldest of jobs that are over go; if there are none, the rest of a log is left out, and the log says so.

## 9. Open

- Jobs of untrusted code: isolation (KPR 0018 has it open as well).
- Caches in containers, and shared between machines.
- Stopping the runs of a pull request that is closed; running jobs on the merge with the base.
- Results for jobs in containers, larger than 256 MiB, and signed by the runner that built them.
- Shared jobs of repositories on other servers.
- An annotated tag as the commit of a deployment: the log records the tag's own id, so only lightweight tags match.
- How long runs are kept. Their logs go when they are full (section 8), their results after 30 days (section 7).
- Service accounts for runners (KPR 0018, 4.1) instead of tokens.
- `by` in `deployment_request` is proposed in RFC 0001 and used here.
