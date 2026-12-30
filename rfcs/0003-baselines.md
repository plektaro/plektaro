<!-- SPDX-License-Identifier: CC-BY-4.0 -->
# RFC 0003 – Baselines: where the rules begin

- **Status:** accepted by the maintainer on 2026-12-25, with all four points of section 9 as proposed. Implemented:
  the verifier (`crates/plektaro-core`), the server's check and `plk adopt`; and the hint on the repository's
  pages (2026-12-26).
- **Scope:** how a work confirms the commits a repository already had when the work was founded in it, and how a
  verifier tells a confirmed starting point from a gap. Extends [RFC 0001](0001-events-and-rules.md), sections 7, 8, 9
  and 12.

## 1. The problem

A work is often founded in a repository that has a history: imported from another server, or used for years without
rules. Its log then begins later than its refs. Two things follow, both reproduced on 2026-12-25 with `plektaro` as of
`6fdf5c3`, in throwaway repositories. This is how it was before this RFC:

1. **What was there counts as broken.** Right after `plk init`, `plk verify ref refs/heads/main` answers `invalid`:
   "its value … is not the result of an allowed move". Nobody did anything wrong. If the rules let a group push to
   `main`, one of them can sign a `ref_update` from `null`. If only merges of proposals move it, no event can say it.
2. **The first allowed move hides it.** After one signed move from X to Y, the answer is `valid`, although nobody ever
   confirmed X. The verifier looks at each move and at the last value, but not at whether a move starts where the one
   before it ended.

The second is more than untidy, as it is not limited to the beginning. In the same test, a commit was put on `main`
past the log, and the next signed move started from it. `plk verify ref` answered `valid`, and `plk verify deploy`
accepted a deployment of the result. plektaro's server refuses such a commit when it is pushed. But whoever can write
to the repository itself – an operator, or anyone with access to a plain Git remote – can put one there, and the next
honest merge covers it up. RFC 0001 promises that a copy can be checked without trusting the server; here it could
not.

The two belong together. Demanding an unbroken chain without a way to confirm a beginning would make every adopted
repository invalid for good.

## 2. The proposal in short

- A new event, **`baseline`**, says: these refs stand at these commits, and the rules begin here. It takes effect once
  as many persons agree as a change of the rules needs.
- The moves of a ref must form an **unbroken chain**: each starts where the one before ended, and the first starts
  from nothing or from a baseline.

A baseline **does not say** that anyone reviewed the earlier commits, or that they were made under any rules. As a
commit's id covers its files and its whole history, a baseline fixes exactly what was there: afterwards nobody can
exchange it unnoticed. Every interface has to say it that way.

## 3. Events

| Kind | Members | Meaning |
|---|---|---|
| `baseline` | `refs` (an object, see below), `note` (optional, shown – e.g. where the repository came from) | the signer says where the rules begin for these refs |
| `baseline_approval` | `baseline` (the id of a `baseline` event) | the signer agrees |

`refs` has an entry for each ref, by its full name:

| Member | Content |
|---|---|
| `at` | `git:…` – what the ref stands at: a commit, or a tag's object |
| `after` | the id of the last allowed `ref_update` of this ref in the log the signer had, or `null` if there is none |

```json
{"kind": "baseline",
 "refs": {"refs/heads/main": {"at": "git:41c7…", "after": null},
          "refs/tags/v1.0.0": {"at": "git:9f3c…", "after": null}},
 "note": "imported on 2026-12-25"}
```

A ref that does not exist cannot be named, nor `refs/plektaro/**`. An event with either, or with an empty `refs`, does
not count.

## 4. Who agrees

A baseline needs the quorum of the rule set's **`rules`** entry: `threshold` distinct persons of its group, by the
rules in force. The signer of the `baseline` counts as one, if in the group. A key of the work counts for nobody, so a
server cannot confirm a state on its own. Approvals by a key revoked as compromised do not count.

This gives nobody new power. The same persons could already change the rules so that one of them may push, move the
ref, and change the rules back. A baseline does it in the open, as one event that says what it is. The groups of
`protect.push` or `protect.reviews` would be the wrong choice: they agree to single changes under the rules, not to
where the rules begin.

## 5. When it takes effect

A baseline takes effect at the place of its last required approval in the order of the log – or at its own, if its
signer is enough. This is decided for each ref: if the ref's last allowed `ref_update` at that place is no longer the
one `after` names, the baseline **lapses** for that ref, and the verifier reports it.

So a baseline and a merge at the same time cannot contradict each other unnoticed. If the merge is recorded first, the
baseline lapses and is signed again. If the baseline comes first, the merge continues from it. No clock decides
whether the signer had seen the merge: `after` says it. A move that turns up late with an earlier time can make a
baseline lapse: the mistake is on the safe side. If `after` names an event the copy does not have, the answer is `not
decidable`.

There can be several baselines for a ref. Usually there is one, at the founding. A later one closes a gap: a server
that ran without its key for a while, or a repository moved by hand.

## 6. The chain of a ref

The verifier walks through the log in its order and keeps, for each ref, where it stands:

1. It starts at nothing (`null`).
2. An allowed `ref_update` whose `from` is where the ref stands moves it to its `to`.
3. An allowed `ref_update` with another `from` is a **gap**. The ref then stands at its `to`, but its chain is broken.
4. A baseline that takes effect sets the ref to its `at` and begins the chain anew.

A signed move that was never made – signed with `plk sign-ref`, then given up because someone else pushed first – is
an allowed move all the same, and what follows it a gap. The verifier cannot tell it from a move that someone undid
past the log. RFC 0001 reports it as diverging already. Where a server signs the moves, it does not happen: it signs
only what it let through. A ref that returned to where it once stood, by moves the log has, may move on from there;
that is no contradiction.

`plk verify ref <ref>` is then `valid` if, **since the last baseline** or since the beginning, there is no gap and no
move that was not allowed, merges bring their proposal and nothing else, and the ref stands where the chain ends. If
events are missing from the copy, a gap is `not decidable`, as now.

What lies before the last baseline does not decide the answer, but is part of it:

```
valid
  since the baseline of 2026-12-25 at git:41c7…, agreed by ada and lin (sha256:51ad…)
  what came before it is not attested
```

If there were gaps or refused moves before that baseline, the answer counts them. `plk verify log` still reports every
event that did not count. A baseline forgives nothing silently.

## 7. Deployments and checks

- **`plk verify deploy`** asks for a commit that an allowed move put on a matching ref. In addition, the chain of that
  ref must be unbroken up to that move. Gaps after it do not matter.
- **A baseline counts as putting its commit there.** Otherwise the last release from before the founding could not be
  deployed, which is what a rollback needs. The approvals of the environment are needed as always. The answer says
  that the commit comes from a baseline.
- **Checks and reviews** are not asked of a baseline's commit. A proposal on top of it needs them as any other.

## 8. In practice

- **`plk adopt`** in a clone fetches the refs and the log, and shows each ref with its commit, date, author and number
  of commits, and whether this copy had the commit before. After a confirmation it signs a `baseline` and pushes it.
  By default it names the refs that the rules protect or an environment takes commits from, as far as the log does not
  account for them; others can be named, or all with `--all`. `plk adopt --approve <id>` shows the same for a baseline
  that waits, refuses if a ref stands elsewhere by now, and only then signs. Without someone to ask, `--yes` signs,
  but never what is new to the copy.
- **`plk init`** in a repository with commits says what is not confirmed yet and names `plk adopt`. It does not sign
  by itself: founding a work and vouching for its contents are two decisions.
- **A server** refuses a log that brings a `baseline` naming a ref at another commit than it stands at, unless the log
  has later moves of that ref. This is a help for the signer; a verifier does not depend on it. It does not refuse
  moves of a ref without a baseline, or an adopted repository could not be worked with until everyone has agreed. The
  work's pages say that a baseline is missing, or that a ref does not stand where the log leads.
- **Works that exist already** need one `baseline` for each protected ref whose log does not reach back to its
  beginning, naming where the ref stands now.

### What changes for whom

| | Before | After |
|---|---|---|
| adopted, no baseline, no move yet | `invalid` | `invalid`, and the reason names `plk adopt` |
| adopted, no baseline, moves since | `valid` | **`invalid`** – a gap at the first move |
| adopted, with a baseline | – | `valid`, since the baseline |
| founded with the first commit, every move signed | `valid` | `valid` |
| a commit put there past the log, covered by a later move | `valid` | **`invalid`**, until a baseline names it |

A verifier from before skips both kinds, as it does with every kind it does not know. It never answers `valid` because
of a baseline, but goes on overlooking gaps. So the change protects only those who have the new version, and works
affected by the second row need a baseline when they update.

## 9. Decided

By the maintainer on 2026-12-25, as proposed:

| | Question | Decision |
|---|---|---|
| 1 | Who agrees? | the quorum of `rules` (section 4) |
| 2 | Is an unbroken chain required, although some works then turn `invalid` until they have a baseline? | yes, together with baselines, never alone (section 6) |
| 3 | May a baseline also close a gap later, or only stand at the beginning? | also later; otherwise a gap could never be healed (section 5) |
| 4 | May a baseline's commit be deployed? | yes, with the environment's approvals (section 7) |

## 10. Not chosen

- **The refs in the genesis event** (`work`). Simple, but works that exist could not add them, and a gap could never
  be closed. One founder alone would vouch for everything, whatever threshold the rules ask for.
- **A `ref_update` with a flag.** A verifier from before would read it as an ordinary move and report it as not
  allowed, so that the whole log is `invalid` for it. It would also mix two statements: "I moved this" and "this was
  here".
- **The server confirms what it finds** when a work is founded. Then the server would have to be trusted, which the
  log is meant to avoid.
- **Only explaining it better** – "not attested before the first move" instead of `invalid`. Honest at the beginning,
  but it leaves the gap of section 1 open.
- **Signing the old commits one by one.** Nobody can vouch for years of history in earnest. One commit id covers all
  of it.

## 11. Open

- **SHA-1.** RFC 0001 takes SHA-256 only, and `plk init` refuses SHA-1 repositories since 2026-12-26; before, it founded
  a work in which nothing could be verified. A baseline does not change that. The import from GitHub converts to SHA-256
  since 2026-12-30, unless told to keep the ids; a baseline then confirms the converted commits.
- Whether a baseline should carry evidence of where the commits came from – the address and ids of the old repository,
  or a time stamp (KPR 0015) – rather than only a `note`.
- `plk verify deploy` looks at the commits of the merge that put the commit in place, not at those of the merges
  before it on the chain; `plk verify ref` looks at all.
- Works in a kernoid space (RFC 0001, 6.2): the events are the same, but no server there compares the refs.
