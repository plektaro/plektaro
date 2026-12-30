<!-- SPDX-License-Identifier: CC-BY-4.0 -->
# RFC 0001 – Events and rules

- **Status:** draft, 2026-12-19. The direction was decided by the maintainer on 2026-12-19: plektaro's own format, not
  gittuf's; events in a Git ref and in a kernoid space; hybrid post-quantum signatures from the first day; this
  specification in `rfcs/`. Everything else is a proposal. Implemented in part (`crates/plektaro-core`). Signed
  events, checkpoints and heads are kernoid's – KPR 0013, in kernoid since 0.9.0.
- **Scope:** how a work keeps its agreements – who may change what, who reviewed and who approved – as signed events
  inside the work: their encoding, signatures, storage, the rules, approvals for deployments, and how anyone checks
  them after a `git clone`.

## 1. Why

Git keeps the memory of a work (its states and history) and its possibilities (branches and merges). It does not keep
the agreements made about it: who may push to `main`, which reviews a merge needs, who approved a release for
production. Forges keep these in their own databases, outside the work. Free forges mostly lack the important ones –
required reviewers, protected environments, signed approvals – or sell them as an enterprise feature.

plektaro writes these agreements into the work itself as signed events. Then:

- a server can **enforce** them – it refuses a push or a deployment that breaks them;
- everyone else can **verify** them – after a `git clone`, offline, without trusting the server;
- they travel with the work – to another server, through a relay, to a laptop.

Prior art: gittuf (OpenSSF, Apache-2.0) keeps a signed log of ref changes and rules in the repository and is the
closest relative; it has no approvals for deployments and enforces nothing on a server (checked 2026-12-19). haxy
keeps issues and patches as events in a branch. plektaro takes ideas from both and uses neither format (section 13).

## 2. Terms

| Term | Meaning |
|---|---|
| **work** | what is remembered – a Git repository with SHA-256 objects, of code or anything else |
| **log** | the events of a work – a set, merged by union |
| **event** | an immutable, signed fact: who did what, when |
| **device** | something that holds a key and writes events – a laptop, a phone, a server, a CI runner |
| **person** | someone who acts in the work, with one or more devices |
| **group** | a named set of persons, used by rules |
| **rules** | what the work requires: protected refs, reviews, environments |
| **proposal** | a request to bring one ref into another (a pull request) |
| **review** | a person's verdict on exactly one commit of a proposal |
| **environment** | where a work is deployed to, e.g. `production`, with its approvers |
| **approval** | a person's signed "commit X may go to environment Y" |
| **verifier** | the program that checks the log against the rules (`plk verify`) |

## 3. Principles

1. **Signed, always.** Every event carries a hybrid signature (section 5). An unsigned or wrongly signed event does not
   exist for the verifier.
2. **Append only.** Events are never changed or removed. Withdrawing something is a new event.
3. **Merged by union.** Two copies of a log merge in any order, any number of times, with the same result – as
   kernoid's log does. Nothing is resolved silently: what contradicts is reported (section 10).
4. **One format, three modes.** Self-hosted, federated and local-first use the same events. Only a server can
   prevent; elsewhere the rules are checked, not enforced (section 11). The documentation says so plainly.
5. **No SHA-1.** Works use the SHA-256 object format; every hash in this format is SHA-256.
6. **Not only code.** Nothing here knows about programming languages; a work may be text, data, designs or law.

## 4. Encoding

An event is an **event of kernoid's log** (KPR 0013, `kernoid_core::log`): a JSON object with the frame

| Member | Content |
|---|---|
| `type` | `"event"` |
| `kind` | what happened – 1–64 characters of `a-z`, `0-9`, `_`, starting with a letter (section 7) |
| `time` | a hybrid logical clock: `{"wall_ms": …, "counter": …, "device": …}` – the device is the writer |
| `seq` | the position in the device's chain, from 1 |
| `prev` | the hash of the device's previous event, `null` for `seq` 1 |

and the members of its kind beside them – never with a name of the frame, which kernoid's log refuses. The **canonical encoding** is JSON Canonicalization (RFC 8785) as
`kernoid-core` implements it. An event's **id** is `sha256:` and the lowercase hex of SHA-256 over its canonical
encoding. Hashes of Git objects are written `git:` and the 64 hex digits of the object id. Times that people read
(`expires`) are RFC 3339 in UTC; durations are ISO 8601 (`PT1H`).

A device's events form a chain through `seq` and `prev`. Two different events with the same device and `seq` are a
**fork** of that device (section 10).

## 5. Signatures and keys

### 5.1 The signed record

What is stored and exchanged is a **signed record** – a *signed event* of kernoid (KPR 0013, 1), a canonical
JSON object:

```json
{"type": "signed", "event": { … the event … }, "key": "sha256:…", "sig": "…"}
```

- `key` – the id of the signing key: `sha256:` over its public bytes.
- `sig` – base64url without padding of the hybrid signature over `"kernoid signed event v1\0"` and the event's
  canonical encoding, under plektaro's domain `plektaro/crypt` (scheme `plektaro`).

The record's id is the event's id: the signature is not part of what is identified, so a record is the same wherever
it is stored.

### 5.2 Hybrid signatures

The construction is `kernoid_crypt::pq` (KPR 0012, 13): **Ed25519 and ML-DSA-65** (FIPS 204, deterministic)
over the same message, which is prefixed with `"plektaro/crypt hybrid signature v1\0"`; ML-DSA gets the domain label
`plektaro/crypt` as context. The same key of a device signs its events and, in a space, its stream records and
requests to the relay – one key per device. A signature holds only when **both** halves hold. Public key 1984 bytes (Ed25519 first,
then ML-DSA-65), signature 3373 bytes (64 + 3309). Both pairs come from one seed of 32 bytes by HKDF-SHA256, so a
recovery code gives back the key.

Why both: Ed25519 is small, fast and reviewed for years; ML-DSA protects signatures that must hold for decades
against quantum computers. A work's log is such a record. **OPEN:** a review of `kernoid_crypt::pq` by someone besides
its author (KPR 0012, 13) – before a work depends on it.

### 5.3 Devices and persons

Each **device** has its own key; a key belongs to exactly one device, and a device to exactly one person or to the
work itself (a server, a runner). Persons are named by a **handle** (1–64 characters of `a-z`, `0-9`, `-`), unique in
the work. Keys come and go by events (section 7.1); the verifier knows at each point of the log which keys were valid.
An event's `time.device` is the 64 hex digits of its signer's key id (KPR 0013, 1): a device's chain is the
chain of its key, and a new key starts a new chain. The `device` of `key_added` is only a name to show.

SSH or OpenPGP keys are not accepted as signers of events. A person may **link** an existing key (`key_link`, section
7.1), so that commit signatures made with it can be attributed – for display, not for rules.

## 6. Storage

The log is kept in two ways; both hold the same signed records, byte for byte.

### 6.1 In the work: `refs/plektaro/log`

- A chain of commits on the ref `refs/plektaro/log`. Each commit adds files and never changes or removes one.
- A signed record is the file `events/<first two hex digits of the id>/<id without "sha256:">.json`, its content the
  canonical encoding of the record.
- Merging two copies is a merge commit whose tree is the union of both trees. As identical files have identical
  names, the union never conflicts.
- The first commit holds only the genesis event (section 7.2). Its message names the work's id.
- Commit signatures and commit messages carry no meaning; the verifier reads only the files.
- A verifier refuses a log in which a commit removes or changes a file; a server refuses such a push, and any push to
  `refs/plektaro/log` that is not a fast-forward.

It comes with every `git clone` and `git fetch` that asks for it (`git fetch origin refs/plektaro/log`), and every Git
remote can carry it – which is what local-first needs.

A squashed proposal's head is not among the commits of the ref it was merged into, but a verifier needs it (section 8.2). A
server therefore keeps it as `refs/plektaro/merged/<commit>`, the commit's id being the last part of the name. It refuses
to change or delete such a ref, and to make one for a commit that no `ref_update` in the log brought as a proposal's head. They
are fetched together with the log.

### 6.2 In a kernoid space

For the relay and for end-to-end encryption, the same records are events of a kernoid space of the domain `plektaro`
(KPR 0012: streams, the roster, the relay sees nothing). A signed record is the payload of a
stream's `event` record as it is (KPR 0013, 1); a device takes it only if its signer is the record's author.
A device that has both writes what is missing in one into the other. **OPEN:** the streams of a work (one, or one
per kind); how persons of the work map to persons of the space; which events a server that is a node of the space
reads.

### 6.3 Sizes

A record is about 5 KB (most of it the signature). A work with 100,000 events keeps about 500 MB of them – packed by
Git, less. **Checkpoints** (KPR 0013, 2) keep that manageable: a signed Merkle root over every event up to a
point, so that a new copy need not check every old signature. A checkpoint counts if signed by a key of the work (a
server) or by `members`' threshold – **OPEN:** which, and in which mode.

## 7. Kinds of events

The members of each kind are listed; all are required unless marked optional.

### 7.1 Persons and keys

| Kind | Members | Meaning |
|---|---|---|
| `person` | `handle`, `name` (optional, shown), `groups` (optional) | a person joins |
| `key_added` | `handle`, `device` (its name in the log), `public` (base64url, 1984 bytes) | a device of a person, or of the work (`handle` `"work"`) |
| `key_revoked` | `key`, `reason` (`lost`, `compromised`, `retired`), `from` (optional, a time) | the key signs nothing more; with `compromised`, events signed by it after `from` (default: after its last event the revoking device had seen) do not count |
| `key_link` | `key`, `ssh` or `openpgp` (the public key) | an outside key of the person, for display |
| `person_left` | `handle` | the person acts no more; their past events stay valid |

A person's first key is added by someone the rules allow (`members`, section 8); further keys by the person
themselves, signed with a key of theirs that is valid.

### 7.2 The work

| Kind | Members | Meaning |
|---|---|---|
| `work` | `name`, `founders` (handles with their first keys), `rules` (the first rule set, section 8) | the genesis: the first event of the log; its id is the **work's id** |

There is exactly one `work` event. A copy of a log with another genesis is another work. How a newcomer learns the
right work id – from the server, a link, a pinned file – is **OPEN**; until then the first fetch is trusted (trust on
first use) and the id is shown.

### 7.3 Refs

| Kind | Members | Meaning |
|---|---|---|
| `ref_update` | `ref`, `from` (`git:…` or `null`), `to` (`git:…` or `null` for a deletion), `by` (optional, a handle), `proposal` (optional) | the ref was moved – by the signer, or by `by` when a server signs |

A server writes a `ref_update` for every accepted push, signed by a key of the work, and names the pushing person in
`by`. A device in local-first mode writes its own. The `ref_update`s of a ref, in the order of their
`from` and `to`, are its history: each starts where the one before it ended, the first from nothing or from a baseline (RFC
0003). A ref whose current value is not where this leads is **unattested**.

### 7.4 Proposals and reviews

| Kind | Members | Meaning |
|---|---|---|
| `proposal` | `title`, `from` (a ref), `into` (a ref), `head` (`git:…`) | someone asks to bring `from` into `into` |
| `proposal_head` | `proposal`, `head` | the proposal now stands at another commit |
| `review` | `proposal` (`null` for a commit reviewed outside a proposal), `head`, `verdict` (`approve`, `changes`, `comment`), `text` (optional) | a verdict on exactly that commit |
| `review_withdrawn` | `review` | a verdict no longer stands |
| `proposal_closed` | `proposal`, `merged` (`git:…` or `null`) | done |

A review holds for its `head` only. When the head moves, earlier approvals no longer count unless the rule says the
change may be carried over (`carry`, section 8.2). Comments on lines and issues are kinds of a later RFC.

### 7.5 Rules

| Kind | Members | Meaning |
|---|---|---|
| `rules` | `version` (from 1), `replaces` (the id of the `rules` or `work` event whose rule set it replaces), `set` (section 8) | a new rule set is proposed |
| `rules_approval` | `rules` (the id of a `rules` event) | the signer agrees to it |

A rule set **takes effect** when the approvals the rule set *in force* asks for (its `rules` entry) are in the log,
not those of the new one – a change of the rules needs the consent of the old rules. Of two rule sets with the same
`replaces`, the one that took effect first (by its last required approval's time) wins; the other is reported.

### 7.6 Deployments

| Kind | Members | Meaning |
|---|---|---|
| `deployment_request` | `environment`, `commit` (`git:…`), `run` (optional – the CI run's id and URL), `by` (optional, a handle – the person behind the run when a key of the work signs; proposed 2026-12-19, **OPEN**), `results` (optional – a list of `job`, `name` and `sha256`: the files the deployment is handed) | a deployment is asked for |
| `approval` | `request` (the id of a `deployment_request`), `expires` (optional) | the signer approves it |
| `approval_withdrawn` | `approval` | an approval no longer stands |
| `deployed` | `request`, `result` (`done`, `failed`) | what happened, signed by the runner |

An approval names a request, not only a commit: it holds for that environment, that commit and that run – and for the
`results` the request names, files that earlier jobs of the run built. `sha256` is in lower-case hexadecimal. The server
hands the deployment no others; if one is gone, it fails. (`results` added 2026-12-30; a verifier from before ignores it, so
whoever approves with an older program is not shown the files.)

### 7.7 Checks

| Kind | Members | Meaning |
|---|---|---|
| `check` | `commit` (`git:…`), `name`, `result` (`done`, `failed`), `run` (optional – the CI run's id and URL), `into` (optional – the full name of the ref a pull request brings the commit into) | how a check of a commit – a job of a CI – ended, signed by a key of the work |

A `check` signed by a person's key does not count. A job that never ran or was stopped `failed`. Of several results of the
same name on the same commit the last one counts. One with `into` is a result of bringing the commit there, and counts for
moves of that ref only: what passes against one branch may fail against another. If there are results with and without
`into`, the last of each must be `done`. (`into` added 2026-12-26; a verifier from before counts such a result for every
ref.) (Added 2026-12-25; a verifier from before skips the kind and does not
know `protect.checks`.)

### 7.8 Baselines

`baseline` and `baseline_approval` say where refs stood when the rules began, or after a gap: RFC 0003. (Added
2026-12-25; a verifier from before skips both.)

## 8. Rule sets

### 8.1 Shape

A rule set is a JSON object. People write it as `.plektaro/rules.toml` in the work; `plk rules propose` turns the
file into a `rules` event. The event is what counts; the file is only how it is written down.

```toml
# Who may change the rules, add persons and keys
rules   = { group = "maintainers", threshold = 2 }
members = { group = "maintainers", threshold = 1 }

[groups]
maintainers = ["ada", "lin"]
release     = ["ada", "lin", "sam"]
ops         = ["kim", "lin"]

[[protect]]
refs     = "refs/heads/main"          # a glob over ref names
push     = { group = "maintainers" }  # who may move it directly; omit to allow merges of proposals only
reviews  = { group = "maintainers", threshold = 1, author_counts = false, carry = false }
checks   = ["test"]                   # jobs that must have ended well on the commit that is brought
history  = "linear"                   # or "any"
force    = false                      # moves that are not fast-forwards
delete   = false

[[protect]]
refs     = "refs/tags/v*"
push     = { group = "release", threshold = 2 }  # two persons sign: the pusher's ref_update and one review of the commit
force    = false
delete   = false

[[paths]]
match    = "deploy/**"                # changes to these files need these reviews in addition
reviews  = { group = "ops", threshold = 1 }

[[environment]]
name       = "production"
commits    = "refs/tags/v*"           # only commits a valid ref_update put on a matching ref
approvals  = { group = "ops", threshold = 1, requester_counts = false }
valid_for  = "PT1H"                   # an approval older than this when the job starts does not count
```

A **threshold** counts distinct persons, not keys. Unprotected refs may be moved by any person of the work. Globs
use `*` (within one segment) and `**` (any number of segments).

### 8.2 What each rule requires

- **A person's verdict** on a commit is their last `approve` or `changes` on it that is not withdrawn and not signed with a
  compromised key. A `comment` changes no verdict. (Settled 2026-12-30; a verifier from before lets a comment undo the verdict
  before it, and counts an `approve` for `protect.push` even after a later `changes`.) Verdicts of a person who left still
  count while the group names them: change the group when someone leaves. Their `changes` can no longer be withdrawn; a new head
  or a change of the group ends it.
- **`protect.push`** – a `ref_update` of a matching ref is valid if its signer belongs to the group, or if it merges a
  proposal whose reviews meet `reviews`. With a `threshold` above 1, further persons count if their verdict on exactly
  the new commit – in reviews of any proposal, or none – is `approve`. `changes` does not count, but does not stop the
  push either.
- **`protect.reviews`** – a merge of a proposal into the ref needs `threshold` persons of the group whose verdict on the
  proposal's final head, in reviews of this proposal, is `approve`, and nobody of the group whose verdict is `changes`.
  `author_counts` says whether the proposal's author is counted; `carry` whether approvals of an earlier head count when
  the later head differs only by a merge of the target.
- **A `ref_update` with a `proposal`** brings the proposal's head and nothing else: the head itself, or one commit more –
  the merge, or all of it squashed – whose tree is that of a merge without conflicts. Otherwise an approved proposal
  would let anything through. It takes the Git objects to tell: a server checks it as the push comes in, `plk verify ref`
  and `plk verify deploy` in a copy. Conflicts are resolved on the proposal's branch. The merge is Git's `merge-tree`
  (the `ort` strategy) as Git does it by default, renames found, without attributes of the files. This holds for protected
  refs.
- **`protect.checks`** – each check named must have a `check` whose last result, when the ref is moved, is `done`: on the
  final head of the proposal that is merged, otherwise on the commit the ref is moved to. This holds for everyone, also
  for the group of `push`. One without a result – still running, never started, or a name no job has – refuses the move.
  What a job of that name does is what the commit says; the reviews look at that. That the merge of a passed head into
  a base that moved on passes as well is not required (**OPEN**).
- **`protect.history`, `force`, `delete`** – a `ref_update` whose `to` does not descend from `from` is valid only with
  `force = true`; one with `to = null` only with `delete = true`; with `history = "linear"` the new commits may have one
  parent only.
- **`paths`** – a proposal that changes a matching file needs those reviews as well.
- **`environment`** – section 9.
- **`rules`, `members`** – who agrees to new rule sets (section 7.5) and adds persons and first keys.

## 9. Approving a deployment

1. A CI job that wants to deploy writes a `deployment_request` (signed by the runner's key, a device of the work).
2. Approvers see it – in the web app, the TUI, the apps, by notification – and sign an `approval`.
3. Before the job gets its secrets, the verifier checks (`plk verify deploy --request <id>`):
   - the request is valid and names an environment of the rule set in force;
   - the commit is on a ref matching `commits`, put there by a valid `ref_update` – which, if it names a proposal,
     brings that and nothing else, and before which the ref's moves have no gap – or by a baseline (RFC 0003);
   - `threshold` distinct persons of the group approved this request; with `requester_counts = false` not the person
     behind the run;
   - no approval used is withdrawn, expired or older than `valid_for` – nor, where `valid_for` is set, signed more than
     five minutes ahead of the verifier's clock;
   - none of their keys is revoked as compromised.
4. Only then are the secrets handed out. From plektaro's server: RFC 0002. Otherwise – OpenBao, SOPS, files on the runner – is
   **OPEN** (a later RFC). The verifier is a small program that runs in any CI, not only plektaro's.
5. The runner writes `deployed`.

## 10. Order and contradictions

- Events are ordered by their clock (`wall_ms`, `counter`, `device`), then by id. The order decides only where the
  rules ask for "first" or "older than".
- **Forks:** if a device has two events with the same `seq`, its chain is broken from there: events of that device
  after the fork do not count until a person of `members` signs a `key_revoked` or a resolution (**OPEN:** the
  resolution's kind). The verifier reports the fork.
- **Rule sets competing** – section 7.5. **Ref histories that diverge** (two `ref_update`s from the same `from`) – the
  verifier reports both; a server only ever writes one.
- Clocks can lie. A device's clock is trusted only within its own chain; `valid_for` and `expires` are checked against
  the verifier's clock and, on a server, against the server's. **Freshness** – that a copy of the log is not
  withheld or old – rests on **signed heads** (KPR 0013, 3): a server writes one with every push, devices
  with every sync; a verifier that holds a newer head than the copy it is shown reports what is missing. Without
  any newer head, a withheld copy is not detectable (gittuf has no answer to this either).
  A head is an event of the log of kind `kernoid_head` with kernoid's members (`count`, `root`, `heads`), signed by a
  key valid at that point; it describes the log without itself. A copy that lacks what one of its heads names is
  not complete; a device does not merge a copy older than a head it holds.

## 11. Who enforces what

| Mode | Enforces | Verifies |
|---|---|---|
| **self-hosted** | the server refuses pushes, merges and deployment secrets that break the rules, and every rewrite of the log | everyone, after a clone |
| **federated** | each server for the works it hosts; servers exchange logs as they exchange Git objects (**OPEN:** the federation RFC) | everyone |
| **local-first** | nothing – any copy can be changed by whoever holds it | everyone: a broken rule is visible and reported, and a deployment verifier refuses |

Signatures in a repository are not access control. A work that needs a push to be *impossible* needs a server; a work
that needs it to be *detected* does not. This table goes into the user documentation as it is.

## 12. Verification

`plk verify` reads `refs/plektaro/log` (or a space) and answers, with reasons:

- `plk verify log` – every record is well formed and signed by a key valid at that point; chains without forks; no
  commit of the log ref changes or removes a file.
- `plk verify ref <ref>` – since the ref's last baseline, or the beginning, every move of the ref is a valid `ref_update`
  under the rules in force at the time and starts where the one before it ended; the current value is attested; what merges a proposal brings it and nothing else (section 8.2).
- `plk verify deploy --request <id>` – section 9.
- `plk verify rules` – which rule set is in force and why.

The verifier is part of `plektaro-core` (MIT), so that other forges and CI systems can use it.
Exit codes: 0 valid, 1 invalid, 2 not decidable (missing events, or commits – as in a shallow copy).

## 13. Not gittuf's format

gittuf (checked 2026-12-19: v0.18.0, beta, OpenSSF incubating, Apache-2.0, written in Go) keeps a reference state log
under `refs/gittuf/reference-state-log`, rules as TUF metadata under `refs/gittuf/policy` and review approvals as
in-toto attestations, signed with GPG, SSH or Sigstore; it verifies on the client only and has no approvals for
deployments. plektaro uses its own format (decided 2026-12-19) because it needs:

- approvals for environments and enforcement on a server, which gittuf does not cover;
- one event model with kernoid (spaces, relay, end-to-end encryption) and the other falkOSS projects;
- hybrid post-quantum signatures from the first day, which Git's signature formats cannot carry;
- works that are not code.

Ideas taken from gittuf, described here in plektaro's own words: the log of ref changes (`ref_update`), rule changes
approved by the rules in force, thresholds of distinct persons, approvals bound to exact commits. Import of a gittuf
policy: not planned.

## 14. Open

- A review of the hybrid signatures (5.2) before a work depends on them.
- How a newcomer learns the work id (7.2); who signs checkpoints (6.3); how old a head may be (10).
- The details of the kernoid space mapping (6.2); the federation RFC (11); delivery of secrets (9).
- Resolution of a device fork (10); recovery of a person who lost every key.
- Works in SHA-1 format: refused for now.
- Lines, comments, issues and other kinds of events – later RFCs.

## 15. Example

A tag `v1.2.0` goes to production. The person `sam` pushed it, `ada` reviewed the commit, the runner asks, `kim`
approves (members of the events only; frames and signatures left out):

```json
{"kind": "ref_update", "ref": "refs/tags/v1.2.0", "from": null, "to": "git:9f3c…", "by": "sam"}
{"kind": "review", "proposal": null, "head": "git:9f3c…", "verdict": "approve"}
{"kind": "deployment_request", "environment": "production", "commit": "git:9f3c…", "run": {"id": "4711", "url": "https://…"}}
{"kind": "approval", "request": "sha256:51ad…"}
{"kind": "deployed", "request": "sha256:51ad…", "result": "done"}
```

With the rule set of section 8.1, the tag is valid (two persons of `release`: `sam` and `ada`), and the deployment is
approved (one person of `ops` who is not the requester).
