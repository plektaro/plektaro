# Changelog

What changes from release to release, newest first. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), the versions [Semantic Versioning](https://semver.org) – before
1.0 a minor version (0.2) may break things, and says here what to do.

## [Unreleased]

### Added

- **The old ids of an imported repository find its archives, too,** not only its commits: what has locked to
  `…/archive/<commit>.tar.gz` needs another server's name, no new id. And of every id, old or new, its first seven digits are enough.
- **Links as GitHub has them lead to the same thing here:** `…/blob/<branch>/<file>`, `…/tree/…`, `…/commits/<branch>`,
  `…/compare/<tag>...<tag>` and `…/releases/latest`. So the links in a README or a changelog need only this server's name in place of
  `github.com`. Two tags can be compared.

### Fixed

- **`plektaro runner --work-dir` takes a relative path:** before, jobs found neither their home nor the results of other jobs there.
- **A run that is over takes no place under `--max-runs` any more.** For a moment after its last job was shown as done, a push or *Start
  again* could still be refused as too many.
- **The log of a job that just ended makes room under `--max-logs`, too.** For a moment it did not, and a job that still ran could lose
  the rest of its own log instead.
- **On uflosc, strangers keep nobody from Git over SSH.** Through a port of uflosc everybody has the address of its host, and after a few
  wrong keys sshd turned all of them away for a while. The machine of the flake no longer counts per address; only keys get in, as before.

## [0.3.1] – 2027-01-01

Events of a work with a wrong time. Update the server, and `plk` on every device that signs; nothing else is to do, and the database stays
as it is.

### Changed

- **The server takes no event dated more than five minutes ahead of its clock** – signed in the browser or the terminal, pushed with
  the log, or brought by `plektaro import`. It names both times: one of the two clocks is wrong, that of
  the device that signed the event or the server's.
- **No clock goes along with an event dated more than ten minutes ahead.** What a server, a browser or `plk` signs has the true time,
  also in a log that has such an event already.
- **Of a key that was revoked, or a person who left the work, the server takes nothing new**, whatever time it claims: not from the
  browser or `plk`, and not with a push of the log. A copy that has events of them which it never pushed can push its log only without these: the
  message says how ([A lost device](docs/rules.md#a-lost-device)).
- **An earlier time gives no right back.** The server takes no event that rests on rights its signer no longer has, and none that undoes
  what its log had: no move of a ref the rules now would not allow, no rules, persons or keys from someone who may no longer add them. Who signed
  offline while the rules changed signs again; the message says how ([Clocks](docs/rules.md#deployments)).
- **A server whose clock fell behind the last move of a ref** by more than ten minutes, and at most a day, does not move the ref until its clock is set. The move would
  leave a gap in the log.
- **Logs that have events dated ahead already are named:** the server says at its start which they are, and `plk verify` says it below its verdict,
  which does not depend on the clock. They say, too, whether rules, keys, persons or moves are among them. If the server signed such events itself, its own clock is, or was, wrong.
  The update does not mend these logs; what that means is in the [documentation](docs/rules.md#deployments).
- **The documentation says how to revoke the key of a lost device** ([A lost device](docs/rules.md#a-lost-device)): as `compromised`, unless nobody can
  have the key. Then none of its approvals and reviews count any more.

## [0.3.0] – 2027-01-01

Limits, so that nobody takes the whole server; deployments that go only to the runners meant for them; and a provider that says who is
active.

**Before the update:**

1. **Make a [backup](docs/server.md#backup-and-restore).** The database gets a table, two views, five columns and three indexes, by itself
   at the first start, and 0.2.1 does not open it afterwards: the way back is this backup, with the program it is of.
2. **Look at what your owners have.** There are limits now where there were none, for each person and each organisation. Raise what is too
   little, or write 0 for no limit ([Limits](docs/server.md#limits)):
   - `--max-owner`, 50 GiB for repositories, large files, releases and results: who has more can push nothing until you raise it.
   - `--max-logs`, 2 GiB for the logs of jobs: of what is more, **the oldest are removed for good** with the next job.
   - `--max-runs`, 500 runs that wait or go on: with more, a push starts no jobs, and says so.
3. **Name your proxy in `--trusted-proxies`** if it is not on the same machine, or if plektaro runs in a container. Else all people share the
   limits of one address, and get 429 or 503. With Docker, take the line `PLEKTARO_TRUSTED_PROXIES` from the new `deploy/compose.yaml`.

Each option is a variable, too (`PLEKTARO_MAX_OWNER`), and on NixOS below `services.plektaro` (`limits.owner`, `trustedProxies`).

### Added

- **Deployments are approved in the terminal, too:** `plk deploy list`, `view`, `approve` and `withdraw`. As in the web app, whoever approves
  needs no write on the repository. Before, the terminal had only `plk sign` and a push of the log.

- **The provider says who is active (SCIM 2.0):** with `serve --scim-token-file`, a kernoid from 0.13 on tells plektaro whom it deactivates, and
  their tokens and SSH keys here stop working within seconds, as their logins do ([Running a
  server](docs/server.md#when-the-provider-keeps-someone-out)). Until now the operator had to block them here as well. `scim` is no handle any
  more; an account that has it keeps it.

- **Limits against abuse:** requests of one address (`--max-requests`, 50 a second), requests that have git at work at once (`--max-git`, 32),
  the size of a push (`--max-push`, 2 GiB) and what one person or organisation may have (`--max-owner`, 50 GiB). 0 is no limit
  ([Limits](docs/server.md#limits)).

- **Limits for jobs:** how many runs of one person or organisation may wait or go on (`--max-runs`, 500), and how much their logs take
  together (`--max-logs`, 2 GiB). With as many runs as may be, a push says why its jobs did not start, and pull requests and schedules
  start once there is room. When the logs are full, the oldest go.

### Changed

- On kernoid 0.13.3: nothing to do.
- **Deployments follow the tokens for runners.** Which runners may take a deployment was decided when it was approved. One that still
  waited when the owner made the first token for *approved deployments only* could go to another runner, with its secrets; and one that
  waited for such a runner waited for ever once the last of these tokens was removed. Now it is decided when a runner takes it, and what
  waits goes to the runners that may take it now.
- **No pull request is left without a run.** When a branch moved that more than 20 open pull requests bring, only the first 20 got a run, and
  nothing said so. Now the others get theirs as those are over; until then the pull request says that its jobs have not started yet.
- A clone whose reader is gone no longer keeps git at work on the server, and no clone or push over HTTP goes on after a minute in which
  nothing of its request came, or longer than six hours.
- **RFC 0002** says what the server already does: which runners a deployment is bound to and when that is decided, the limits of a job
  file, which times of a schedule are left out, and who counts as having asked for a deployment.

## [0.2.1] – 2026-12-31

A security fix: what a signed review says counted wrongly in two cases. The data stays as it is.

**Whom it concerns:** works with rules (`plk init`), in every version up to 0.2.0, where a protected branch or tag

- asks for `reviews`, and somebody asked for changes – or approved – and afterwards sent a signed review of the same commit that only
  comments, or
- asks for several persons to push (`push` with a `threshold` above 1), and somebody approved a commit and afterwards asked for changes
  to it.

Repositories without rules are not concerned: there, reviews stop nothing.

**To update:** replace the program on the server **and everywhere somebody runs `plk verify`** – on the machines of those who check, and
in CI jobs that deploy. An older one still judges the old way: it may call valid what the server refuses, and the other way round.

**Then look at what was merged before:** the log is read anew each time, so a move from before may now be `invalid`. Run
`plk verify ref <ref>` for each protected branch and tag. If it names a move somebody had objected to, look at what it brought; if that
should stay, `plk adopt` confirms it ([What a review says](docs/rules.md#what-a-review-says)). Until then `plk verify deploy` may refuse
deployments that rest on it.

### Security

- **A comment no longer undoes an objection.** Whoever asked for changes and then sent a signed review that only comments no longer
  stood in the way of the merge, while the pull request's page still showed the objection. The same way, a comment undid an approval.
  Now only an approval, an objection or a withdrawal changes a verdict (RFC 0001, 8.2).
- **A push that several persons must agree to counts the last verdict of each.** An approval counted even after the same person had
  asked for changes to the same commit.

### Changed

- The documentation and RFC 0001 say what already held: whoever is in the group of `push` may merge against an objection, and the
  verdicts of somebody who left count while a group names them ([What a review says](docs/rules.md#what-a-review-says)).

## [0.2.0] – 2026-12-30

What it takes to run plektaro oneself: jobs that build and release, imports that can have rules, and nothing that gets lost
unnoticed. plektaro can check and release itself with it (`.plektaro/ci.toml`).

**To update:** make a [backup](docs/server.md#backup-and-restore) first – the database gets new tables and columns at the first
start, and 0.1.0 does not open it afterwards –, then update the server, then the runners. It closes a hole of 0.1.0: see
Security.

### Added

- **Jobs hand files on**: `results` in `.plektaro/ci.toml` names what a job builds; the jobs that need it find it in
  `$PLEKTARO_RESULTS`, and people on the run's page ([Results](docs/jobs.md#results)). A deployment's signed request names each file
  with its SHA-256, so **an approval is of these files, not only of the commit** (RFC 0001, 7.6; RFC 0002, 7). Update the
  server, then the runners: an older one never gets a job that is handed files. An older `plektaro verify` ignores the new
  member. For `plektaro-core`: `Payload::DeploymentRequest` and `Deployment` have a new field `results`.
- **Variants of a job**: `[job.build.each.linux-arm64]` runs the same job on another machine or with other variables. Together
  they are one check before a merge ([Variants](docs/jobs.md#variants)).
- **Shared jobs**: `use = { repository, commit, job }` runs what another repository on the server says in
  `.plektaro/shared.toml` – at a fixed commit, which whoever approves a deployment sees
  ([Shared jobs](docs/jobs.md#shared-jobs)).
- **Jobs at a time and by hand**: `on = ["schedule"]` and `on = ["manual"]`, the button under **Jobs** and
  `plk run start <job>` ([At a time](docs/jobs.md#at-a-time)). Jobs of a push find the commit before it in `PLEKTARO_BEFORE`.
- **A virtual machine for uflosc**: `lib.machine` of the flake makes the image and its updates ([On uflosc](docs/server.md#on-uflosc)).
- **A missing backup is noticed**: `serve --backup-within 36` answers at `/api/v1/backup` whether the last one, and with
  `--backup-copies` its copy elsewhere, is recent, and says so in the web app
  ([When a backup is missing](docs/server.md#when-a-backup-is-missing)). On NixOS by itself. After an update the server says that
  there is none until the next one is made.
- **Backups on another machine**: the module for NixOS has restic encrypt each backup and bring it there
  (`services.plektaro.backup.elsewhere`), and `setup/` has a unit for it
  ([A copy on another machine](docs/server.md#a-copy-on-another-machine)).
- **Import converts to SHA-256**: a repository from GitHub gets new ids and can have rules; the old ids still find their
  commits. `--keep-ids` leaves it as it is. Releases with their files and files in Git LFS come along now
  ([Importing from GitHub](docs/server.md#importing-from-github)).
- `plektaro convert <owner>/<name>` does the same to a repository that is on the server already, with its pull requests, runs and
  releases, while the server is stopped ([Converting](docs/server.md#converting-a-repository-to-sha-256)).
- **Releases**: a tag with notes and files, from the web app, with `plk release` or from an approved job. The files are at
  `/<owner>/<name>/releases/download/<tag>/<file>`, and never change once published ([Releases](docs/releases.md#releases)). They
  are in the backup.
- **Archives**: `/<owner>/<name>/archive/<branch, tag or commit>.tar.gz` gives the files without a clone, to Nix too, which
  locks a branch to its commit ([Archives](docs/releases.md#archives)).
- `plektaro serve --keep-results <days>` (`PLEKTARO_KEEP_RESULTS`): how long the server keeps them, 30 days by default.
- `plektaro account block` and `unblock`: a blocked account gets in with nothing, no login, token or SSH key
  ([Keeping someone out](docs/server.md#keeping-someone-out)).
- A runner as a service on NixOS: `services.plektaro-runner` ([A runner](docs/jobs.md#a-runner)).
- `nix build path:.#portable` makes the program for machines without Nix: one file, for Linux and macOS.

### Changed

- On kernoid 0.13.2: nothing to do, in either database.

### Security

- **Someone who could push to a repository, but not to its protected branch, could decide what a commit of that branch is** – with
  a ref below `refs/replace/`, or a branch named like a commit's id. A deployment then ran their job, with the secrets of the
  environment, though another was approved. This was so in 0.1.0: update. Such refs are refused now, and Git is told to take no
  notice of any that are there.
- **Deployments keep to their own runners**: once an owner has a token for approved deployments only, no other runner gets a
  deployment ([A runner](docs/jobs.md#a-runner)). Any job can read the token of the runner it runs on.
- Git LFS with S3: whoever knew the SHA-256 and the size of a file in a private repository could have it recorded as one of their
  own. It must be sent now.
- One person can no longer hold up a server for the others with a very large file of jobs, directories that name each other many
  times, downloads that no one reads, or thousands of waiting jobs. There are [limits](docs/jobs.md#known-limits) now.
- The error of a shared job no longer quotes the file of another repository, which may be private.

### Fixed

- `plk sign` refuses a `key_added` whose key is none; it would have stayed in the log for good.
- NixOS: `restic-plektaro` works on a new machine before its first backup, so that a restore can come first.
- **A repository stood still for good after about a thousand pushes**: with some two thousand records in its log, reading the
  log never ended, and every push with it.
- **Pushes at the same moment were missing in the log**: the server accepted them, but of twelve at once it recorded only
  some, and the branches counted as invalid from then on. The log is now written under a lock.
- **A push cut off before it was recorded** – the server stopped, or the client went away – left the same gap, and its jobs
  never started. The server now makes up for both ([When the machine stops](docs/server.md#when-the-machine-stops-in-the-middle)).
- **Pushes got slower with every push before them**, as the server checked every signature of the log anew, once per branch: 500
  new branches at once took 87 seconds, now 33. The server remembers which signatures it checked (`plektaro-checked` in the
  repository); `plektaro verify` still checks all of them itself.
- Git's objects and references are written through to the disk before a push is confirmed.
- **The package for Nix, and with it the NixOS module, builds on x86-64**: the hash of the web app's packages was right on ARM64
  only.
- The package for Nix has the SQLite that `Cargo.lock` names, like every other build, and no longer the one of nixpkgs.
- Restarting the service no longer cuts off pushes under way: `KillMode=mixed` in `setup/plektaro.service` and in the module
  for NixOS. Copy the unit again if you set up a machine by hand.

## [0.1.0] – 2026-12-28

The first release: a Git server with accounts, a web app, pull requests, issues, jobs and approvals that are signed. What each
part does and what is still open – marked **OPEN** – is on [plektaro.dev](https://plektaro.dev). Not tried yet: x86-64 in
production, a certificate from Let's Encrypt, the login and S3 on a server set up as [Running a server](docs/server.md) says.

### Added

- **Repositories** in Git's SHA-256 object format, over HTTP with access tokens and over SSH with OpenSSH's sshd; Git LFS in
  a folder or S3; the import of repositories, issues and pull requests from GitHub.
- **Accounts** that log in with an OpenID provider – a [kernoid](https://kernoid.org) or any other –, organisations with
  teams, private and public repositories; in SQLite, or in PostgreSQL for several instances.
- **Pull requests, issues, deployments** and jobs from `.plektaro/ci.toml`, which `plektaro runner` runs on other machines;
  secrets go only to approved deployments.
- **Signed approvals** (RFC 0001): each work's rules say who has to approve what; the server checks every push against them,
  and anybody can check the log with `plektaro verify`, without the server. People sign with a key on their device or in their browser.
- **The program** `plektaro`: the server, a terminal interface, `issue` and `pr` from a clone, `account`, `backup` and `restore`;
  `cargo install --locked plektaro` builds it, the web app in it. The API is described in OpenAPI (`/api/v1/openapi.json`).
- The server as a container image, `ghcr.io/plektaro/plektaro`, for x86-64 and ARM64, with `deploy/compose.yaml`
  ([In a container](docs/server.md#in-a-container)), and as a module for NixOS.
- `plektaro-core`, the events, rules and the verifier, as a library under MIT.
- **The licences of what others made** and is in the program: `plektaro licenses`, `/licenses.txt` for the web app, and
  `/usr/share/doc` in the image.

### Changed

For those who ran plektaro from its source before; a server's database, events and their signatures stay as they are.

- On kernoid 0.12. **A login's answer has to come from the provider asked** (RFC 9207): one that names another provider, has a
  parameter twice, or names none although the provider announces it, is refused. A client in Keycloak must not have *Exclude
  Issuer From Authentication Response* switched on ([Accounts](docs/server.md#accounts-and-logging-in)).
- `api`, `assets`, `auth`, `favicon.svg` and `licenses.txt` can no longer be the handle of a new account or organisation: they
  are addresses of the server itself. Below `/assets/`, what is not there is answered with 404 instead of the web app's page.
- Files of the web app are sent with an `ETag`; what a browser has already is answered with 304.
- The command line is read by kernoid's own parser: commands, options, defaults, variables and exit codes stay. Different are
  the wording of errors and help – `plektaro hook`, which git runs on a server, is listed now –, and an environment variable
  that is set but empty counts as not set.
- `plektaro tui` shows the repositories in a server's folder (`--data`, as for `plektaro serve`); `r` reads them again.
- The crate `plektaro-sdk` is called `plektaro-core`, `plektaro-http` is `plektaro-api`: in a program that uses them, write
  `plektaro_core` for `plektaro_sdk`. `kernoid-core` takes the place of `kernoid-base` in their types.
- The API's description (`api/openapi.json`) is under MIT, so that every client may generate code from it; the
  documentation's text is under CC BY 4.0.

### Removed

- The provisional items: `/api/v1/items` and `/api/v1/items/{id}`, `Item` in `plektaro-core`, and the crate `plektaro-store`.
- The crate `plektaro-ffi`, which was empty. A C interface comes back when the Flutter apps need it.
