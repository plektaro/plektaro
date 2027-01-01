---
title: API
nav_order: 2
---

# The API

`plektaro serve` listens on `http://127.0.0.1:18100` unless told otherwise. It serves the web app at `/`, the API
under `/api/v1` and Git at `/<owner>/<name>.git`. Requests and answers are JSON; an error is `{"error": "…"}` with a
fitting status.

A program logs in with an access token, `Authorization: Bearer plk_…`. The web app logs in with the session of
`/auth/login`, and every request of it that changes something carries the header `kernoid-csrf`. See
[Running a server](server.md).

The full description in OpenAPI is [`api/openapi.json`](https://github.com/plektaro/plektaro/blob/main/api/openapi.json)
– generated from the code by `plektaro openapi`, and checked by CI to match it. A running server gives the same at
`/api/v1/openapi.json`.

| Method | Path | What |
|---|---|---|
| GET | `/api/v1/server` | what the server offers: accounts, where to log in |
| GET, POST | `/api/v1/repos` | every repository; makes one: `{"owner": "…", "name": "…"}` |
| GET | `/api/v1/repos/{owner}/{name}/refs` | its branches and tags, and the default branch |
| GET | `/api/v1/repos/{owner}/{name}/contents?ref=…&path=…` | a folder or a file at a commit |
| GET | `/api/v1/repos/{owner}/{name}/raw?ref=…&path=…` | a file as it is, to download |
| GET | `/{owner}/{name}/archive/{ref}.tar.gz` | the files at a branch, tag or commit – beside the API, with git's credentials ([Archives](releases.md#archives)) |
| GET | `/api/v1/repos/{owner}/{name}/commits?ref=…&path=…&skip=…&limit=…` | the history, newest first |
| GET | `/api/v1/repos/{owner}/{name}/commits/{id}` | a commit and what it changed; at least 7 digits of its id, or of the one it had before it was converted, will do |
| GET | `/api/v1/repos/{owner}/{name}/compare?base=…&head=…` | what `head` has that `base` lacks, whether it merges, its diff |
| GET, POST | `/api/v1/repos/{owner}/{name}/pulls` | pull requests, newest first, at most 50 at once (`?state=open\|closed\|merged\|all`, `?before=<number>`); opens one: `{"title", "body", "base", "head"}` |
| GET, PATCH | `/api/v1/repos/{owner}/{name}/pulls/{number}` | one with its commits, reviews, comments and what the work's rules say to a merge (`rules`: the checks, `refused`); changes title, text or `state` (`closed`, `open`) |
| GET | `/api/v1/repos/{owner}/{name}/pulls/{number}/diff` | what it changes |
| POST | `/api/v1/repos/{owner}/{name}/pulls/{number}/comments` | a comment; on a line with `path`, `line`, `side` (`old`, `new`) and `commit` |
| POST | `/api/v1/repos/{owner}/{name}/pulls/{number}/reviews` | a verdict on its head: `{"head": "<commit>", "verdict": "approve\|changes\|comment", "body"}`, signed with `"record"` – 409 if the branch is not at `head`, as for a merge |
| POST | `/api/v1/repos/{owner}/{name}/pulls/{number}/proposal` | links it to its proposal: `{"record"}`, a `proposal` signed by its author |
| GET | `/api/v1/repos/{owner}/{name}/work` | the work: its id, name, the records of `refs/plektaro/log` and the keys it knows |
| GET | `/api/v1/repos/{owner}/{name}/work/standing` | the refs its rules care for and its log does not account for (`unconfirmed`) – what [a baseline](rules.md#a-repository-that-was-there-before) confirms –, and whether the repository uses SHA-1 |
| POST | `/api/v1/repos/{owner}/{name}/pulls/{number}/merge` | merges it: `{"head": "<commit>", "method": "merge\|squash"}` – 409 if the branch is not at `head`, the full id of the commit you looked at |
| GET, POST | `/api/v1/repos/{owner}/{name}/deployments` | the environments and the deployments asked for; asks for one: `{"record"}` |
| POST | `/api/v1/repos/{owner}/{name}/deployments/{request}/approvals` | approves it: `{"record"}`, an `approval` |
| POST | `/api/v1/repos/{owner}/{name}/deployments/{request}/withdrawals` | takes an approval back: `{"record"}`, an `approval_withdrawn` |
| GET | `/api/v1/repos/{owner}/{name}/runs` | what pushes and pull requests started, newest first; `?commit=` for one commit |
| GET | `/api/v1/repos/{owner}/{name}/runs/{number}` | a run and its jobs |
| GET | `/api/v1/repos/{owner}/{name}/runs/{number}/jobs/{job}/log` | a job's log, 2000 lines at once; `?after=` the last one seen |
| POST | `/api/v1/repos/{owner}/{name}/runs/{number}/again`, `…/cancel` | starts it again as a new run; stops it (write) |
| GET | `/api/v1/repos/{owner}/{name}/former-ids` | of a repository [converted to SHA-256](server.md#converting-a-repository-to-sha-256): each commit's old id and new one, as text |
| GET, POST | `/api/v1/repos/{owner}/{name}/releases` | [releases](releases.md), newest first, 30 at once (`?skip=`); makes a draft: `{"tag", "title", "notes", "prerelease"}` (write) |
| GET, PATCH, DELETE | `/api/v1/repos/{owner}/{name}/releases/{tag}` | one with its files, `/` in the tag as `%2F`; changes `title`, `notes`, `prerelease` or publishes it: `{"publish": true}` (write); removes it (write for a draft, else admin) |
| GET, PUT | `/api/v1/repos/{owner}/{name}/releases/{tag}/files/{file}` | a file; sends one to a draft: its bytes, with `?sha256=` and `Content-Length` (write) |
| GET | `/{owner}/{name}/releases/download/{tag}/{file}` | a file of a published release – beside the API, with git's credentials |
| GET | `/api/v1/repos/{owner}/{name}/secrets` | the names of the environments' secrets (admin) |
| PUT, DELETE | `/api/v1/repos/{owner}/{name}/secrets/{environment}/{secret}` | sets a secret: `{"value"}`; forgets it (admin) |
| GET, POST | `/api/v1/owners/{owner}/runners` | tokens for runners and who uses them; makes one: `{"title", "deployments"}` |
| DELETE | `/api/v1/owners/{owner}/runners/{id}` | removes a token |
| GET, POST | `/api/v1/user` | the caller's account; makes it after the first login: `{"handle": "…"}` |
| GET, POST | `/api/v1/user/keys` | SSH keys; adds one: `{"title": "…", "key": "ssh-ed25519 …"}` |
| DELETE | `/api/v1/user/keys/{id}` | removes a key |
| GET, POST | `/api/v1/user/tokens` | access tokens; makes one: `{"title": "…"}` – the answer shows it once |
| DELETE | `/api/v1/user/tokens/{id}` | removes a token |

## Reading a repository

Whoever may read a repository may read it through the API too; a private one answers others with 404. `ref` is a
branch, a tag or a full commit id – nothing of Git's revision syntax (`HEAD~1`, `main@{1}`) – and the default branch if
it is not given; `ref` and `path` are query parameters because both may hold `/`. Every answer has a limit: a file is
shown up to 1 MB (larger ones only to download), a diff up to 4 MB of its patch (`truncated` says the rest is left
out), a page of history up to 100 commits. A commit's diff is against the first commit it follows, renames found.
`raw` answers every file as `application/octet-stream` in a sandbox, so a file of a repository never runs as a page of
the server.

## Pull requests

A pull request asks to bring one branch of a repository into another. Everyone who may read the repository sees its
pull requests; people with an account comment and review – a verdict holds for the head it was given on, and no one
approves or rejects their own; those who may write open, merge and close them, and an author may change and close
their own. On an open server everyone may do everything, without a name. They are numbered per repository and kept
in the server's database.

**A merge goes through the work's rules.** The server makes the merge commit (or, squashed, one commit on the base)
and pushes it into the repository itself, so the pre-receive hook checks it as any push of the person who merges: a
protected branch they may not move refuses it (409, with the rules' reason), and an accepted merge gets a
`ref_update` signed by the server for them. Its commit is made in the person's name with an address that reaches no
one, `<handle>@users.plektaro.invalid`.

**Signed, reviews count for the work's rules.** A work's rules (`protect.reviews`, RFC 0001, 8.2) count only `review`
events of a `proposal` signed by keys of the work – a review only in the server's database says what a person thinks,
nothing more. So a pull request can be signed into the work's log:

1. Its author signs its `proposal` (the branches as `refs/heads/…`, the head as `git:…`) and sends it to
   `…/proposal`; the pull request is linked to it.
2. Reviewers sign `review`s of that proposal and the head as it stands, with the verdict and text they send to
   `…/reviews` as `record`.
3. A merge of a linked pull request is the merge of its proposal: the server first signs where the proposal stands
   now (`proposal_head`, as the work's key), merges with the proposal in the `ref_update` it signs for the person who
   merges, and afterwards signs `proposal_closed`. A review of an earlier head does not count.

The server takes a record only if the work does – it is new, signed by a key the work knows, and the verifier finds no
problem with it – and if it says what the request says; on a server with accounts it must be signed by the caller's
own key (422 otherwise). It adds the record to `refs/plektaro/log`. A server whose key is not a key of the work
(`key_added` with handle `work`) cannot sign the proposal's head and its end: then merges of protected branches go only
through keys of persons.

The web app signs with a key kept in the browser (plektaro-core as WebAssembly, `crates/plektaro-wasm`): it makes one on
request and keeps its seed in the browser's storage for the server – it never leaves the browser. The key becomes a
key of the work like any device's: the page shows the `plektaro sign` command with its `key_added`, which a member
signs for a person's first key, or the person from a device the work knows. **OPEN:** a key that cannot be read out
of the browser (WebCrypto has no ML-DSA; WebAuthn's PRF extension to derive the seed is a candidate), revoking it from
the web app, and closing a proposal without a merge.

**OPEN:** pull requests from forks; rebasing, and updating the head from the base; requiring that the head has
the base; a pull request that was merged by a push marked as merged; notifications; editing and deleting comments.

## Issues

| Method | Path | |
|---|---|---|
| GET, POST | `/api/v1/repos/{owner}/{name}/issues` | issues, newest first, at most 50 at once (`?state=open\|closed\|all`, `label`, `q`, `?before=<number>`); opens one: `{"title", "body", "labels"}` |
| GET, PATCH | `/api/v1/repos/{owner}/{name}/issues/{number}` | one with its comments; changes `title`, `body`, `labels` or `state` (`done`, `dropped`, `open`) |
| POST | `/api/v1/repos/{owner}/{name}/issues/{number}/comments` | a comment: `{"body"}` |
| GET | `/api/v1/repos/{owner}/{name}/labels` | the labels |
| PUT, DELETE | `/api/v1/repos/{owner}/{name}/labels/{label}` | makes one or changes how it looks: `{"color": "d73a4a", "description"}`; removes it |

Issues and pull requests of a repository share their numbers. An issue is `open`, or closed as `done` or `dropped`.
Everyone who may read the repository sees its issues; people with an account open them and comment; the author and
those who may write change and close them; labels need write.

A pull request that is merged through the server into the default branch closes the issues its title or text names with
`closes #12`, `fixes #12` or `resolves #12`. An author with an `@`, such as `octocat@github.com`, is someone elsewhere
whose words were [imported](server.md#importing-from-github).

**OPEN:** assignees, milestones, labels on pull requests, Markdown, editing and deleting comments, notifications.

## Deployments

The environments of the work's rules, the deployments asked for and their approvals are all read from the work's log;
the server keeps nothing beside it. `state` is the verifier's answer at that moment – `waiting`, `approved`, or
`unknown` if the log is not complete – or what a runner reported: `done`, `failed`. `reasons` says why.

As with reviews, requests, approvals and withdrawals are records signed by the caller's own key. The server takes only
what can count: a request, by someone who may write, for an environment of the rules in force and a commit it takes; an
approval by someone of the group, and not of their own request unless the rules say so (422 otherwise, with the
reason). Nothing is approved once its result is reported (409). A record signed on top of a log in which the same key
has signed something else since is refused: it would fork the key's chain. Read `…/work` again and sign anew.

How a CI job asks, waits and reports: [Rules and approvals](rules.md#deployments).

**OPEN:** blame, the latest commit of every entry of a folder, archives
as zip, Markdown shown as Markdown, highlighted code.
