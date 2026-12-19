---
title: Running a server
nav_order: 4
---

# Running a server

`plektaro serve` is a Git server with an API and a web app. Its folder (`--data`, default `plektaro-data`) keeps the
repositories, `<owner>/<name>.git`, and – unless it has a PostgreSQL database – its database,
`.plektaro/plektaro.sqlite`, with the accounts and the sessions after a login.

```sh
plektaro serve --data /srv/plektaro --host 0.0.0.0 --port 18100 \
  --public-url https://code.example.org \
  --oidc-issuer https://id.example.org --oidc-client-id plektaro --oidc-client-secret-file /etc/plektaro/secret
```

It speaks plain HTTP: put a proxy with TLS in front of a server that others reach. **OPEN:** TLS of its own.

## Two ways to run it

- **One program on one machine** – no container, no database server: everything is in the folder, the accounts and
  sessions in SQLite. This is what the commands on this page set up.
- **In production** – the accounts and sessions in PostgreSQL: `--database postgres://…`, or better
  `PLEKTARO_DATABASE_URL`, which keeps the password out of the process list; `plektaro account` and `plektaro ssh`
  take the same. plektaro makes its tables itself (`plektaro_*`, and kernoid-auth's `kernoid_auth_sessions`), so
  its role needs the right to create tables. **OPEN:** repositories and large files in object storage (S3), several
  instances behind a load balancer, a Kubernetes setup.

A server that kept its accounts in `.plektaro/accounts.json` (before plektaro had a database) has them imported the
first time it opens an empty database; the file is then renamed `accounts.json.imported`.

**OPEN:** hosting large files, such as AI models and data sets, next to Git (Git LFS or something of plektaro's own).

Every push is checked against the rules of its work (`refs/plektaro/log`, see [Rules and approvals](rules.md))
by a `pre-receive` hook that `serve` writes into every repository; `--no-rules` turns that off.

## The server's key

`serve` makes a key of its own the first time it starts (`.plektaro/server.key` in its folder);
`plektaro server-key --data …` and `GET /api/v1/server` show it. A work that adds it as a key of its own lets the server
sign a `ref_update` for every push it accepts, naming the person who pushed (`by`) – so people push without signing
anything themselves:

```sh
plk sign '{"kind":"key_added","handle":"work","device":"code.example.org","public":"<the server key>"}'
git push origin main refs/plektaro/log:refs/plektaro/log
```

The server lets a push to a protected ref through only if the rules allow the person who pushes to move it, and adds its
`ref_update` to the log after the push (`post-receive`). An account's handle is taken to be the same person's handle in
the work. As the server's log moves ahead of yours, merge it before you push your own events:

```sh
plk log pull        # fetches the server's log and merges it: forward, or as a union of both
```

With every push the server also signs a **head** of the log: what it held, now (kernoid RFC 0013, 4). A copy that
lacks what one of its heads names is incomplete, and `plk verify log` says so. `plk log pull` refuses a remote log that
is older than a head you already hold, because then events were withheld or the log was set back.

A work that has not added the server's key gets nothing signed by it, and protected refs move only with a
`ref_update` the pusher signs (`plk sign-ref`). **OPEN:**
- heads written by devices when they sync;
- how a work's persons map to accounts when their handles differ.

## Who may do what

- Every repository can be read by everyone.
- Only its owner pushes to a repository, and someone makes repositories only under their own handle.
- **OPEN:** private repositories, organisations, teams and collaborators.

`--open` is a server without accounts, where everyone may do everything. It only listens on the device itself
(`127.0.0.1` or `::1`).

## Accounts and logging in

People log in with an OpenID provider: a [kernoid](https://kernoid.org), or any provider that speaks OpenID Connect.
Register plektaro there as an application:

- redirect URI `<public-url>/auth/callback`;
- back-channel logout `<public-url>/auth/backchannel-logout`;
- scopes `openid profile email`.

The login is at `/auth/login`. The first time, a person chooses their handle (`POST /api/v1/user`), which becomes the
owner of their repositories.

A session lasts 8 hours and outlives a restart: it is kept in the server's database. Only the SHA-256 of a session's id
is stored – the id itself is only in the browser's cookie.

Without `--oidc-issuer`, only accounts that the operator makes log in, with tokens and SSH keys. The operator works
on the folder directly:

```sh
plektaro account --data /srv/plektaro add ada --name "Ada"
plektaro account --data /srv/plektaro key ada ~/.ssh/id_ed25519.pub --title laptop
plektaro account --data /srv/plektaro token ada --title git     # prints the token, once
plektaro account --data /srv/plektaro list
```

## Access tokens

A token (`plk_…`) logs in git over HTTP and programs on the API:

- for git, give it as the password – the user name does not matter;
- for programs, send `Authorization: Bearer plk_…`.

People make their own tokens at `POST /api/v1/user/tokens`. A token is shown once and kept only as its SHA-256.

## Git over SSH

OpenSSH's `sshd` takes the connection, as with Gitea and Forgejo. plektaro tells sshd which keys belong to which
account, and each key may only run git's two services on repositories its account may use. plektaro has no SSH code
of its own. **OPEN:** a built-in SSH server.

Give the server a system user, say `git`, whose home holds the server's folder, and add this to `sshd_config`:

```
Match User git
    AuthorizedKeysFile none
    AuthorizedKeysCommand /usr/local/bin/plektaro ssh --data /srv/plektaro keys %t %k
    AuthorizedKeysCommandUser git
    AcceptEnv GIT_PROTOCOL
    DisableForwarding yes
    PermitTTY no
```

sshd wants the program at an absolute path owned by root and writable only by root. sshd passes no environment of
the server's on: a server with PostgreSQL names its database in `.plektaro/database-url` in its folder, a file only
the `git` user may read, where every `plektaro` command for that folder finds it. People add their keys at
`POST /api/v1/user/keys`, and then clone with `git@code.example.org:ada/notes.git`.

**OPEN:** this sshd configuration is not tested automatically. A test plays the part of sshd instead, because a real
sshd needs root.
