---
title: Running a server
nav_order: 4
---

# Running a server

`plektaro serve` is a Git server with an API and a web app. Its folder (`--data`, default `plektaro-data`) keeps the
repositories, `<owner>/<name>.git`, and the accounts, `.plektaro/accounts.json`.

```sh
plektaro serve --data /srv/plektaro --host 0.0.0.0 --port 18100 \
  --public-url https://code.example.org \
  --oidc-issuer https://id.example.org --oidc-client-id plektaro --oidc-client-secret-file /etc/plektaro/secret
```

It speaks plain HTTP: put a proxy with TLS in front of a server that others reach. **OPEN:** TLS of its own.

Every push is checked against the rules of its work (`refs/plektaro/log`, see [Rules and approvals](rules.md))
by a `pre-receive` hook that `serve` writes into every repository; `--no-rules` turns that off.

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
owner of their repositories. **OPEN:** sessions are kept in memory and end when the server restarts.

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

sshd wants the program at an absolute path owned by root and writable only by root. People add their keys at
`POST /api/v1/user/keys`, and then clone with `git@code.example.org:ada/notes.git`.

**OPEN:** this sshd configuration is not tested automatically. A test plays the part of sshd instead, because a real
sshd needs root.
