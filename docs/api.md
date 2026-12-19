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
| GET | `/api/v1/items` | every item |
| POST | `/api/v1/items` | adds an item: `{"title": "…"}` |
| DELETE | `/api/v1/items/{id}` | removes an item |
| GET | `/api/v1/server` | what the server offers: accounts, where to log in |
| GET, POST | `/api/v1/repos` | every repository; makes one: `{"owner": "…", "name": "…"}` |
| GET | `/api/v1/repos/{owner}/{name}/refs` | its branches and tags, and the default branch |
| GET | `/api/v1/repos/{owner}/{name}/contents?ref=…&path=…` | a folder or a file at a commit |
| GET | `/api/v1/repos/{owner}/{name}/raw?ref=…&path=…` | a file as it is, to download |
| GET | `/api/v1/repos/{owner}/{name}/commits?ref=…&path=…&skip=…&limit=…` | the history, newest first |
| GET | `/api/v1/repos/{owner}/{name}/commits/{id}` | a commit and what it changed |
| GET | `/api/v1/repos/{owner}/{name}/compare?base=…&head=…` | what `head` has that `base` lacks, whether it merges, its diff |
| GET, POST | `/api/v1/repos/{owner}/{name}/pulls` | pull requests (`?state=open\|closed\|merged\|all`); opens one: `{"title", "body", "base", "head"}` |
| GET, PATCH | `/api/v1/repos/{owner}/{name}/pulls/{number}` | one with its commits, reviews and comments; changes title, text or `state` (`closed`, `open`) |
| GET | `/api/v1/repos/{owner}/{name}/pulls/{number}/diff` | what it changes |
| POST | `/api/v1/repos/{owner}/{name}/pulls/{number}/comments` | a comment; on a line with `path`, `line`, `side` (`old`, `new`) and `commit` |
| POST | `/api/v1/repos/{owner}/{name}/pulls/{number}/reviews` | a verdict on its head: `{"verdict": "approve\|changes\|comment", "body"}` |
| POST | `/api/v1/repos/{owner}/{name}/pulls/{number}/merge` | merges it: `{"method": "merge\|squash"}` |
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

**The reviews here are not signed.** A work's rules (`protect.reviews`, RFC 0001, 8.2) count only signed `review`
events of a `proposal`, which the web app cannot write yet: a person's key is on their device. Until then, someone
who may move a protected branch merges, and the reviews say what the people think.

**OPEN:** signing reviews in the web app (the SDK as WebAssembly) and linking a pull request to its `proposal`;
pull requests from forks; rebasing, and updating the head from the base; requiring approvals or passing checks per
branch; a pull request that was merged by a push marked as merged; notifications; editing and deleting comments.

**OPEN:** blame, the latest commit of every entry of a folder, archives
(zip, tar), Markdown shown as Markdown, highlighted code.
