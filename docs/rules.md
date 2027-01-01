---
title: Rules and approvals
nav_order: 3
---

# Rules and approvals

plektaro keeps the agreements about a work – who belongs to it, which rules hold, who reviewed which commit, who
approved which deployment – as signed events inside the work, under the ref `refs/plektaro/log`. They come with
every clone, and anyone can check them with `plk verify`.

Built so far: signing and verifying (`plk key`, `init`, `adopt`, `sign`, `sign-ref`, `verify`, `log pull`), and a server that
refuses pushes that break the rules and signs a `ref_update` for every push it accepts ([Running a
server](server.md#the-servers-key)); reviews and approvals of deployments signed in the web app or [in the
terminal](terminal.md). The specification is
[RFC 0001 – Events and rules](https://github.com/plektaro/plektaro/blob/main/rfcs/0001-events-and-rules.md).

## Who enforces what

| Mode | Enforces | Verifies |
|---|---|---|
| **self-hosted** | the server refuses pushes, merges and deployment secrets that break the rules, and every rewrite of the log | everyone, after a clone |
| **federated** | each server for the works it hosts | everyone |
| **local-first** | nothing – any copy can be changed by whoever holds it | everyone: a broken rule is visible and reported, and a deployment verifier refuses |

Signatures in a repository are not access control. A work that needs a push to be *impossible* needs a server; a work
that needs it to be *detected* does not.

## A repository that was there before

When `plk init` founds a work in a repository with a history, nobody has signed what is there, so `plk verify ref`
answers `invalid`. Say where the rules begin:

```sh
plk adopt
```

It shows each ref the rules care for – what it stands at, its last commit, how many there are, and whether your copy
knew them – asks, and signs a **baseline** into the log. That does **not** say that anyone reviewed the old commits.
It says: this is what was there, and from here on the rules hold. As the commit's id covers the whole history, nobody
can exchange it unnoticed afterwards.

- As many persons must agree as for a change of the rules (`rules` in the rule set). The others run `plk adopt
  --approve <id>`; the first one prints the id.
- If a ref moves before enough have agreed, the baseline lapses for it. Sign a new one.
- `plk adopt refs/heads/old` names refs itself, `--all` takes every branch and tag, `--local` works without a server,
  and `--note` keeps a word on where the repository came from.
- An environment takes a baseline's commit – for a rollback to a release from before – with the approvals it always
  needs.

### Gaps

From there on, every move of a ref must start where the one before it ended. If it does not, somebody moved the ref
past the log – on the server's disk, or in a Git remote that checks nothing – and `plk verify ref` answers `invalid`
and names the gap. `plk verify deploy` then refuses what came after it, too. Find out what happened first. If the ref
stands where it should, `plk adopt` confirms that. A plektaro server shows both – what is not confirmed, and gaps – on the repository's pages. The gap stays in the log and is counted in the answer.

A move signed with `plk sign-ref` and never pushed leaves a gap as well. Where the server signs the moves ([the
server's key](server.md#the-servers-key)), that does not happen.

**After an update** from a version before 2026-12-26: works founded in a repository with a history turn from `valid`
to `invalid`, and their deployments are refused, until a baseline confirms them. The version before overlooked gaps.
Everyone who verifies needs the new one.

## What a review says

A signed review approves exactly one commit, asks for changes to it, or only comments on it. For the rules, a person's last
approval or objection on the commit counts:

- Whoever approves and then asks for changes no longer agrees – for a merge, and for a push that several persons must agree to.
- A **comment** changes nothing: an objection stands until the same person approves or withdraws it, and so does an approval.
- An objection of the group in `reviews` stops a merge that rests on reviews. It does not stop a push: there, it only does not
  count as consent.
- Whoever is in the group of `push` may merge without the reviews that `reviews` asks for, and against an objection; checks still
  hold. With a `threshold` above 1, enough others of that group must have approved the very commit that is pushed. If everyone needs reviews,
  leave `push` out.
- When someone leaves the work, change the groups too: while a group names them, their verdicts count, and their objection can no
  longer be withdrawn. Taking them out of the group ends it, and so does a new commit on the branch.

**After an update** from 0.2.0 or before: those versions let a comment undo the verdict before it, and counted an approval for a push
even after an objection. The log is read anew each time, so a move of a branch from before may now be judged differently. Everyone who
verifies needs the new version. `plk verify ref <ref>` shows a move that no longer holds as `invalid`; look at what it brought, and
if it should stay, `plk adopt` confirms it with a baseline.

## A lost device

Revoke the key of a device that is gone, or that someone else may have had. Its person does it with another key of theirs, or someone of
the group in `members`:

```sh
plk sign '{"kind":"key_revoked","key":"<sha256:…>","reason":"compromised"}'
git push origin refs/plektaro/log:refs/plektaro/log
```

`plk key show` prints the id of a key on its device; `keys` in `GET /api/v1/repos/<owner>/<name>/work` lists those of the work.

| `reason` | when | what the key signed before |
|---|---|---|
| `compromised` | **the device was stolen, or is lost and you do not know who has it** – and whenever in doubt | none of its approvals and none of its reviews count any more: what waits for them needs new ones. What was merged or deployed stays |
| `lost` | nobody can have the key: the disk is broken, the device wiped | counts as before |
| `retired` | you no longer use the device and erased the key | counts as before |

The first revocation of a key decides: `lost` cannot be made `compromised` later.

**Look at all keys of the person, and revoke those nobody knows, too:** with one key, whoever had it could add another for the same
person, and that one stays valid.

A plektaro server takes nothing more of a revoked key, nor of a person after `person_left`, whatever time it claims. Where logs are merged
without a server, or come as a whole to a new one, an event that claims to be from before the end is taken for that, if the reason was
`lost` or `retired`, or the person left.

A copy may have events of such a key that it never pushed. Its log is then refused. Go on with the server's log – what
the copy had not pushed is gone from it, and who still has a key signs it again:

```sh
git fetch origin refs/plektaro/log
git update-ref refs/plektaro/log FETCH_HEAD
```

## Checks before a merge

A protected ref can ask for jobs that must have ended well:

```json
"protect": [{"refs": "refs/heads/main", "reviews": {"group": "maintainers"}, "checks": ["test", "lint"]}]
```

The names are those of the jobs in `.plektaro/ci.toml`. A plektaro server signs how they end into the log, so every copy can
check it. A merge is refused while a job is red, still runs, or never started – also when `.plektaro/ci.toml` is broken or
missing. The pull request's page says what is missing.

- For the merge of a pull request with a signed proposal, the results on its head count. Without one, the merge's own commit
  counts, which has no result yet: so sign the proposal.
- A direct push needs the results on the pushed commit, whoever pushes: push it to another branch first.
- The last result counts: **Run again** turns a flaky job green – or a green one red.
- The result of a job [of a pull request](jobs.md#pull-requests) counts only for the branch that one is to be brought into.
- When a rule is new, jobs that ended before it are not in the log: run them again.
- The jobs run on the head, not on the merge: if the base moved on, bring it into the branch first. **OPEN:** requiring that.
- The commit itself says what the job `test` does, so whoever reviews looks at changes of `.plektaro/ci.toml`.
- The work must have [added the server's key](server.md#the-servers-key). Another CI signs with a key of the work:
  `plk sign '{"kind":"check","commit":"git:<id>","name":"test","result":"done"}'`, and a push of the log.
- Everyone needs a version that knows checks: an older `plk verify` does not look at them.

## Merges in a copy

`plk verify ref refs/heads/main` looks at the commits, too: a commit that says it merges a proposal must be the merge of that
proposal – or all of it squashed – and nothing else. If someone slipped something in, it answers `invalid`. If the copy
lacks commits, it answers `not decidable` (exit code 2) and says which:

- A shallow copy needs `git fetch --unshallow`.
- After a **squash**, the proposal's own commits are on its branch only. A plektaro server therefore keeps them under
  `refs/plektaro/merged/`, also when the branch is deleted, and `plk log pull` fetches them. No one can change or delete them
  there. Elsewhere – and for what was squashed before the server did this – keep the branch, or merge with a merge commit.

A server checks the same as a push comes in. What was merged with conflicts resolved in the merge itself, before the
server checked this, is `invalid`.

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
  the time is over. `plk verify deploy --request <id>` answers the same once, without fetching. The copy
  needs its whole history: a shallow checkout cannot tell what was merged, so set your CI to fetch all of it.
- `report` signs what came of it.

Approvers see the request under **Deployments** in the web app and approve it with the key in their browser, or [in the
terminal](terminal.md#approving-a-deployment) with `plk deploy approve <id>`; with a server that is not plektaro, with `plk sign '{"kind":"approval","request":"<id>"}'` and a push of the log. An approval can be withdrawn until
the job goes ahead, and counts for `valid_for`; one signed by a clock more than five minutes ahead does not count.

**Clocks.** Events are ordered by the time their devices give them. A server takes none dated more than five minutes ahead of its own clock:
have the clocks of the server and of all devices set automatically. What it refuses names both times, so that you see which clock is
wrong. Logs that have such events already keep them, as they keep everything; the server names these logs when it starts, and `plk verify`
says it below its verdict. What is signed since has the true time and so counts as earlier than they do.

**No update mends such a log.** What it means depends on what is dated ahead, and the server and `plk verify` name it: new rules cannot replace
*rules* dated ahead, *new persons or keys* are unknown until then, and after a *move* dated ahead the ref has a gap that no baseline closes before
that time. The server itself goes by the rules that are dated ahead and by who left. If only
such rules protect a ref, it does not merge pull requests into it before that time. Such a log comes to another server only with a
[backup](server.md#backup-and-restore), not by an import or a push. **OPEN:** a way to take such events out of a log.

**What an earlier time cannot bring back.** An event is judged by the rules in force at its time, and its signer chooses the time. So a server
compares what comes with what it had: it takes no move that the rules now would not allow, nothing that needs a group the signer is no longer in, and
nothing that undoes what it had. Who signed offline while the rules changed signs again. A copy without a server cannot tell. What comes after all it had is
judged by the rules of its time alone, so that a server restored from a backup takes the newer log.

If the server's own clock is behind the last move of a ref, by more than ten minutes and at most a day, the server refuses to move the ref until its clock is set:
the move would leave a gap.
Several jobs may share a key: when another event gets to the log first, the job signs its own again on top of it.

What this protects depends on where the secrets are. A job that holds them already can skip `wait`: the approval is
then a record, not a lock. It is a lock where plektaro's server keeps the secrets ([Jobs](jobs.md)). **OPEN:** notifying
approvers. Before it signs, the browser reads the signed request itself and approves only if it says
what the page shows – as far as the page itself, which the server delivers, can be trusted.
