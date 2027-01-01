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

The web app shows the repositories someone may see: their folders and files at any branch, tag or commit, their
history, and what each commit changed; pull requests – comparing two branches, comments on lines, reviews, merging
through the work's rules, and proposals and reviews signed with a key kept in the browser, which count for those rules
([API](api.md#pull-requests)); deployments, with approvals signed in the browser or the terminal ([Rules and
approvals](rules.md#deployments)). Organisations show their members and teams to their members;
the admins of a repository make it private or public and add collaborators. Everything it does goes through the API
([API](api.md)).

`plektaro licenses` prints the licences of what others made and is in the program and its web app, which shows its own at
`/licenses.txt`; the image has them in `/usr/share/doc`.

## Setting up one machine

For a Linux machine with systemd and OpenSSH. The files are in
[`setup/`](https://github.com/plektaro/plektaro/tree/main/setup); replace `code.example.org` in them.

1. **Programs.** `plektaro` at `/usr/local/bin/plektaro`, owned by root and writable only by root, and git 2.55 or
   newer in `/usr/local/bin` or `/usr/bin` – `serve` refuses an older one. `cargo install --locked plektaro` builds
   the released one, the web app in it (it needs Rust, a C compiler and CMake). **OPEN:** released binaries.
2. **A user and its folders.** The user needs a shell, because sshd runs the one command a key may run with it:

   ```sh
   useradd --system --user-group --home-dir /srv/plektaro --no-create-home --shell /bin/sh git
   install -d -o git -g git -m 0700 /srv/plektaro /var/backups/plektaro
   install -d -m 0755 /etc/plektaro
   install -m 0600 setup/plektaro.env /etc/plektaro/plektaro.env
   ```
3. **The server.** Fill in `/etc/plektaro/plektaro.env` – the public address, the
   [login](#accounts-and-logging-in), S3 –, then:

   ```sh
   install -m 0644 setup/plektaro.service setup/plektaro-backup.service setup/plektaro-backup.timer /etc/systemd/system/
   systemctl daemon-reload
   systemctl enable --now plektaro.service plektaro-backup.timer
   curl -i http://127.0.0.1:18100/api/v1/ready      # 204
   ```
4. **TLS.** `setup/Caddyfile` for [Caddy](https://caddyserver.com). Another proxy must hand on the `Host` header, set
   `X-Forwarded-Proto: https` – Git LFS makes its links from them – and let through large requests without a limit.
5. **SSH.** `setup/sshd.conf` to `/etc/ssh/sshd_config.d/plektaro.conf`, `sshd -t`, then reload sshd
   ([Git over SSH](#git-over-ssh)).
6. **A backup, and restoring it once,** before anything of worth is on the server ([below](#backup-and-restore)).

The operator's commands run as the server's user, so that no file in its folder becomes root's:
`sudo -u git plektaro account --data /srv/plektaro list`.

These steps were gone through on Debian 13 (ARM64, systemd in a container, git and plektaro built from source), with
Caddy's own certificate: pushes over HTTPS and SSH, the backup's unit, a restore after a loss, a restart. **OPEN:**
x86-64, a certificate from Let's Encrypt, the login and S3 in this setup.

## In a container

The image `ghcr.io/plektaro/plektaro` has the server, the web app and the git it needs, for x86-64 and ARM64.
[`deploy/compose.yaml`](https://github.com/plektaro/plektaro/tree/main/deploy/compose.yaml) runs it with Docker Compose:

```sh
PLEKTARO_PUBLIC_URL=https://code.example.org docker compose up -d
docker compose exec plektaro plektaro account add ada
docker compose exec plektaro plektaro account token ada
docker compose exec plektaro plektaro backup --to /backups --keep 14
```

The server listens on `127.0.0.1:18100` and speaks plain HTTP: a proxy with TLS belongs in front of it (step 4 above). It
runs as uid 65532, keeps everything in the volume `/data` and its backups in `/backups`; the rest of the container is
read-only. Have the backups copied to [another machine](#a-copy-on-another-machine). `main` is the newest state
that passed every check, `sha-<commit>` one of them, `X.Y.Z` a release.

**OPEN:** Git over SSH – the container has no sshd, so people push and clone over HTTPS with a token.

## On NixOS

The flake has the program and a module that does all of the above but the proxy:

```nix
{
  inputs.plektaro.url = "https://github.com/plektaro/plektaro/archive/refs/heads/main.tar.gz";
  # in the machine's modules:
  imports = [ inputs.plektaro.nixosModules.default ];
  services.plektaro = {
    enable = true;
    publicUrl = "https://code.example.org";
    oidc.issuer = "https://id.example.org";                  # without it, only accounts the operator makes
    oidc.clientSecretFile = "/run/secrets/plektaro-oidc";
    backup.enable = true;                                    # every night, to /var/backup/plektaro
  };
  services.openssh.enable = true;                            # Git over SSH comes with it
  services.caddy = {
    enable = true;
    virtualHosts."code.example.org".extraConfig = "reverse_proxy 127.0.0.1:18100";
  };
  networking.firewall.allowedTCPPorts = [ 80 443 ];
}
```

The server's folder is `/var/lib/plektaro`; the options are in `nix/module.nix`. The address is an archive because Nix
opens no Git repositories with SHA-256, as this one is. From a clone, build a plain copy:
`mkdir ../plain && git archive HEAD | tar -x -C ../plain && nix build path:../plain`.

Four tests run in virtual machines, on Linux with KVM or on a Mac with a Linux builder: `nix build
path:../plain#checks.<system>.<name>`.

- `nixos` – a server and a client: HTTPS and SSH, Git LFS's links, the backup, a restore, a reboot.
- `login` – with a kernoid and a browser: the first login with the choice of a handle, a push, logging out at both, a restart,
  and the end of a session at kernoid that ends plektaro's.
- `together` – kernoid, [aktujo](https://aktujo.dev), plektaro and a runner on four machines, two people at a fifth: one login
  for both programs, changes that go from a branch over a job and a signed review to `main` and, once approved, into a
  deployment with its secret; a tag that becomes a release once approved; the update from 0.2.1 and the way back; each server lost and restored.
- `uflosc` – plektaro as a machine [on uflosc](#on-uflosc): a login with kernoid, pushes over the web address and over SSH, the update from
  0.2.1, an import, a restart of the hypervisor, and a machine from a new image that takes over with the encrypted backup. On
  Linux only: it needs KVM inside KVM.

All four pass on x86-64. **OPEN:** running them in CI; S3; public addresses – in the last two tests the machines have private ones, so the
servers are allowed to reach those there.

## On uflosc

[uflosc](https://uflosc.org) runs virtual machines on hardware of one's own. The flake makes a whole one with plektaro: NixOS,
the server, its nightly backup, and SSH for the keys the plan of the cloud names. In a flake of your own:

```nix
{
  inputs.plektaro.url = "https://github.com/plektaro/plektaro/archive/refs/heads/main.tar.gz";
  outputs = { plektaro, ... }: {
    nixosConfigurations.code = plektaro.lib.machine "x86_64-linux" [
      {
        services.plektaro = {
          publicUrl = "https://code.example.org";
          oidc.issuer = "https://id.example.org";
          oidc.clientId = "…";
          oidc.clientSecretFile = "/var/lib/secrets/plektaro-oidc";
        };
      }
    ];
  };
}
```

1. **The image** is `nixosConfigurations.code.config.system.build.uflosc-image`. Name it in the hypervisor's configuration,
   `uflosc.hypervisor.images."plektaro.nixos.server" = …`, and update the hypervisor.
2. **The machine**: plan one in a network, with the image as its recipe, your SSH key, a disk with room for the repositories and
   their backups, and the web address `code.example.org` at port 18100. TLS is uflosc's. A new network of uflosc leads to the
   internet only: if kernoid or the other machine for the backups has a private address, set what the network reaches outside to
   everything (`"outside": "all"`). Set `services.plektaro.trustedProxies` to the address its gateway comes from ([Limits](#limits)).
3. **The login**: put the application's secret into the file on the machine, then `systemctl restart plektaro`. Until then the
   server does not start. The image never holds a secret: whoever can read the hypervisor's files could read it.
4. **Git over SSH**: give the machine [a port](https://uflosc.dev/hypervisor.html#ports-from-outside) of the host in the plan, `2222 → 22`.
   People clone with `ssh://git@code.example.org:2222/ada/notes.git`. The port leads to the machine's whole sshd, so the keys the plan
   names for `root` get in there from everywhere, too; no password does. All connections come from the host's address: that is why the
   image turns off sshd's `PerSourcePenalties`, or a few strangers with wrong keys would keep everybody out.
5. **Backups** go to the machine's own disk at first. Have them [copied to another machine](#a-copy-on-another-machine): uflosc
   has no backups of machines yet.

**Updates happen in the machine.** A new image is for new machines only; one that is there keeps its disk. From the computer with
the flake, over the hypervisor if the machine cannot be reached directly:

```sh
ssh -J root@<hypervisor> root@<machine> systemctl start plektaro-backup
NIX_SSHOPTS="-J root@<hypervisor>" nixos-rebuild switch --flake .#code --target-host root@<machine>
```

`nixos-rebuild switch --rollback` with the same options is the way back for the system. The data stays as the newer version
left it, and an older one may refuse it: then restore the backup from before the update.

**A machine from a new image** – after a loss, or to start over – takes the data from the backup:

1. Turn the old machine off, take the web address and the port from it, and plan the new one with them.
2. Bring the files with the secrets there, and the old machine's `/etc/ssh/ssh_host_*`, or `ssh` warns everybody that the server is
   another one; no backup has these. Then `systemctl restart sshd` and `systemctl stop plektaro`.
3. Get the backup: `cd /tmp && sudo -u git restic-plektaro restore latest --target /var/tmp/back`.
4. Without a login by OIDC the new server has already started and made a folder, and nothing is restored over one: move it
   away with `mv /var/lib/plektaro /var/lib/plektaro.empty` and make a new one with
   `install -d -o git -g git -m 700 /var/lib/plektaro`.
5. `sudo -u git plektaro restore /var/tmp/back/var/backup/plektaro/plektaro-<time> --data /var/lib/plektaro`, then
   [what comes after a restore](#backup-and-restore), and `systemctl start plektaro`.

**OPEN:** The test runs on x86-64 in virtual machines; the image for ARM64 (`"aarch64-linux"`) was started by hand in QEMU, not by
uflosc, with a push, an import, a restart and a restore. Not tried: hardware of one's own, public addresses with certificates
of Let's Encrypt, `nixos-rebuild` itself (the test does its steps), kernoid as such a machine.

## Two ways to run it

- **One program on one machine** – in a container or not, without a database server: everything is in the folder, the accounts and
  sessions in SQLite. This is what the commands on this page set up.
- **In production** – the accounts and sessions in PostgreSQL: `--database postgres://…`, or better
  `PLEKTARO_DATABASE_URL`, which keeps the password out of the process list; `plektaro account` and `plektaro ssh`
  take the same. plektaro makes its tables itself (`plektaro_*`, and kernoid-auth's `kernoid_auth_sessions`), so
  its role needs the right to create tables. Large files in S3 (see [Git LFS](#large-files-git-lfs)).

### Several instances

Several instances of `serve` may run side by side behind a load balancer when they share three things: the
**folder** (`--data`, on a volume all of them mount – the repositories and the server's key live there), the
**database** (PostgreSQL; SQLite only for instances on the same machine, never on a network file system) and the
**store of large files** (S3, or the folder). A login may begin on one and end on another, sessions and accounts are in
the database, and the instances agree by themselves on what they share: the first to start makes the server's key and
the others take it, a repository asked for twice at once is made once, and the hooks of every repository are
replaced whole, never left half written.

For an orchestrator (Kubernetes), `GET /api/v1/health` answers 204 while the program runs and `GET /api/v1/ready` 204
while its database answers too (503 if not); on SIGTERM an instance takes no new connections and finishes the
requests it has.

The log of rules (`refs/plektaro/log`) is written under a lock on a file in the repository, so the volume has to pass
file locks on to every machine that mounts it. **OPEN:** NFS and CephFS are not tested; a Kubernetes setup (manifests or
a Helm chart).

A server that kept its accounts in `.plektaro/accounts.json` (before plektaro had a database) has them imported the
first time it opens an empty database; the file is then renamed `accounts.json.imported`.


Every push is checked against the rules of its work (`refs/plektaro/log`, see [Rules and approvals](rules.md))
by a `pre-receive` hook that `serve` writes into every repository; `--no-rules` turns that off.

### When the machine stops in the middle

- **What git confirmed is on the disk.** The server has git write its objects and references through to the disk before a
  push is confirmed (`core.fsync`). **OPEN:** tried by killing processes, not by cutting the power.
- **A push cut off leaves no gap in the log.** The server notes each push in the repository (`plektaro-pushes/`) before the
  branches move, and removes the note when it is recorded and its jobs are started. What a push left undone, the next push
  to the same branch makes up for in the log, and otherwise `serve` within a few minutes, its jobs too.
- **A restart of the service** lets the pushes that are under way finish. The unit in `setup/` and the module for NixOS stop
  only the server itself (`KillMode=mixed`), not the git it runs; a unit of your own should do the same.

## Limits

So that nobody takes the whole server – by mistake, such as a script that never stops, or on purpose:

| Option of `serve` | Without it | What it limits |
|---|---|---|
| `--max-requests` | 50 | requests of one address in a second, after 1000 at once; then the answer is 429 |
| `--max-git` | 32 | requests over HTTP that have git at work at the same time, one address a quarter of them; the others wait up to 30 seconds, then the answer is 503 |
| `--max-push` | 2048 MiB | one push, over HTTP and SSH |
| `--max-owner` | 51200 MiB | what is kept for one person or organisation: repositories as they are on disk, and the files of Git LFS, releases and jobs |
| `--max-runs` | 500 | runs of jobs in the repositories of one person or organisation that are not over: they wait for a runner, for an approval or for each other, or go on |
| `--max-logs` | 2048 MiB | the logs of those jobs, in the database and not counted in `--max-owner` |

0 is no limit. Each is also a variable (`PLEKTARO_MAX_REQUESTS` and so on), and on NixOS `services.plektaro.limits`. A single
large file has `--max-blob-size`, without a limit of its own unless you set one.

**Behind a proxy, say which one.** The server counts addresses, and believes `X-Forwarded-For` only of the proxies in
`--trusted-proxies` (`PLEKTARO_TRUSTED_PROXIES`, `services.plektaro.trustedProxies`): without it those on the same machine. If yours
is elsewhere, as with uflosc or a load balancer, name its network – else all people share the limits of one address. The server says
so once in its log, with the address. Name nothing people could come from themselves: whoever is trusted can claim any address.

- **An owner with nothing left** can still read everything. Pushes, large files, files of releases and new repositories are
  refused, with the reason. Removing a release gives its room back; otherwise raise the limit and restart. **If an owner already has
  more than 50 GiB, raise it before an update from 0.2.**
- **With as many runs as may be,** a push still goes through: its run has no jobs and says why, and "Run again" starts them later. A run
  by hand is refused. Pull requests and schedules wait until there is room, and then start by themselves – a schedule once, however many
  of its times passed.
- **When the logs are full,** the oldest logs of jobs that are over are removed for the new lines; how each job ended stays. If only
  jobs that still run have any, the rest of the log is left out and the job goes on. Both say so in the log. **If an owner's logs may
  already be more than 2 GiB, raise the limit before an update from 0.2,** or the oldest are gone with the next job. The database's file
  does not get smaller, but takes the new lines into the room of the old.
- Several pushes at the same time may go over an owner's limit, each by no more than what was left when it began. Merges on the
  server and what the operator does (`import`, `convert`) are not held to it.
- Many people behind one address, such as an office, share its limits: raise them if they see 429 or 503.
- An IPv6 network of 64 bits counts as one address. Each instance of a server counts for itself.
- A clone ends when whoever asked for it is gone. A clone or push over HTTP ends when nothing of its request came for a minute,
  and in any case after six hours.

**OPEN:** a limit of its own for one owner; somebody who takes the answer of a clone very slowly, and so holds one place for up to six
hours; the number of connections, and of Git's processes over SSH – there sshd's
`MaxStartups` and `PerSourceMaxStartups` limit only who has not logged in yet; how long runs that are over are listed – without their
logs each is small.

## Backup and restore

```sh
sudo -u git plektaro backup --data /srv/plektaro --to /var/backups/plektaro --keep 14
```

writes a new folder `plektaro-<time>`, while the server runs: the database at one moment, the server's keys, every
repository as a Git bundle, the large files – of Git LFS and of releases –, and `backup.json` with the SHA-256 of each. A backup that fails leaves
nothing behind. `--keep` deletes all but the newest ones after a new one is complete; without it, all stay. Every
backup is a whole one and needs as much space again.

- **A backup holds the server's keys.** Whoever has it can sign as the server and read the secrets of its
  environments. Only the user who made it can read it; encrypt it before it leaves the machine.
- **Copy it to another machine** – on the same disk it is lost with the server
  ([below](#a-copy-on-another-machine)).
- **Not in it:** the configuration in `/etc` (with the provider's secret and the keys for S3), large files in S3 (name
  the store with `--blobs` or `PLEKTARO_BLOBS`, as for `serve`), commits no reference names any more, and repositories
  the database does not know yet – it names those.

Restoring needs a folder that is missing or empty, and a plektaro at least as new as the one that made the backup:

```sh
sudo -u git plektaro restore /var/backups/plektaro/plektaro-<time> --data /srv/plektaro
```

Every file is checked against `backup.json`, the database for its integrity, every repository for its references. If
anything is wrong, nothing is restored; a folder half restored, because the machine stopped, is refused by every
command. **Try it now and then:** restore into another folder and look at it with
`plektaro serve --data <folder> --port 18101`. Do not let people push to such a copy, and delete it afterwards: it has
the server's key.

### A copy on another machine

[restic](https://restic.net) encrypts the backups on the server and brings them to another machine, which sees neither
names nor contents; what did not change is not sent again. On NixOS each backup is followed by its copy with:

```nix
services.plektaro.backup = {
  enable = true;
  elsewhere.repository = "rest:https://backup.example.org/plektaro";
  elsewhere.passwordFile = "/etc/plektaro/restic-password";   # for the server's user, not from the Nix store
  elsewhere.environmentFile = "/etc/plektaro/restic.env";     # RESTIC_REST_USERNAME, RESTIC_REST_PASSWORD
};
```

Elsewhere, install restic, write `RESTIC_REPOSITORY`, `RESTIC_PASSWORD_FILE` and the login into `/etc/plektaro/restic.env`,
make the store once with `restic init`, called as on the way back below, and take `setup/plektaro-backup-away.service` and the line `OnSuccess` in
`plektaro-backup.service`.

- **Keep the password in a third place.** Without it nobody can read the copies, and on the server it is lost with it.
- **Let the server only add.** Who breaks into it could else delete the copies as well. restic's own server does that with
  `rest-server --append-only` (NixOS: `services.restic.server.appendOnly`); old copies are then deleted on that machine
  with `restic forget --prune`. Where the server may delete, `elsewhere.forget` says what stays.
- Tried in virtual machines on NixOS, with the module and with the units in `setup/` as they are. **OPEN:** those on another
  Linux.

The way back, on a new machine with the same password. On NixOS it is `restic-plektaro restore latest --target
/var/tmp/back`; elsewhere restic is told where the copies are, and to keep no cache, which would lie in the server's folder:

```sh
cd /tmp && sudo -u git env $(cat /etc/plektaro/restic.env) restic --no-cache restore latest --target /var/tmp/back
sudo -u git plektaro restore /var/tmp/back/var/backups/plektaro/plektaro-<time> --data /srv/plektaro
```

Then delete `/var/tmp/back`: it has the server's keys.

### When a backup is missing

A backup that fails, or never starts, is silent: find out before you need it.

- **The server says so.** With `serve --backup-within 36` (`PLEKTARO_BACKUP_WITHIN`) it answers at `/api/v1/backup` with 204 while
  the last backup is at most 36 hours old, else with 503 and what is wrong. Have whatever watches your servers ask there – from
  another machine, so that it also notices when this one is gone. The web app tells people who are logged in to tell you.
  With `--backup-copies` (`PLEKTARO_BACKUP_COPIES=true`) it expects the copies on another machine as well; whatever makes them
  notes each with `plektaro backup-copied --data …`. The answer names no more than that, and everyone may ask. `/api/v1/ready`
  does not depend on it: a server without a backup still serves.
- **systemd starts what you like when one fails**: `OnFailure` in the units.

The module for NixOS has the server watch both by itself (`services.plektaro.backup.within`, and `backup.onFailure` for the units);
`setup/plektaro.env` has the variables. A restored server says that it has no backup until it makes one.

### After a loss

What happened since the backup is missing. Before people reach the server again – with the proxy and sshd
still closed to them –:

1. **Stop what may run twice.** A job that waited or ran at the time of the backup does so again, a deployment too,
   once a runner asks. Keep the runners off until you have looked at the runs.
2. **Push the newer logs of works back first.** The restored server continues a work's log (`refs/plektaro/log`)
   with the same key from an older point; signing there would split it from the one people hold. Whoever has the newest copy pushes
   it, together with the branches it speaks of, before any other push to that repository, approval or merge there:

   ```sh
   git push origin main refs/plektaro/log:refs/plektaro/log 'refs/plektaro/merged/*:refs/plektaro/merged/*'
   ```

   The server takes what comes after all it has by the rules of its time. Once something else was signed there, it may refuse the newer
   log. **Keep that log then**, whatever the message says of going on with the server's: it is the only one with what happened since.

   `plk log pull` says “withheld or rolled back” on a device that holds more than the server does.
3. **Look at who may do what.** Tokens, keys and permissions taken away since the backup are back, and so are sessions
   that have not run out.

Not in a backup: the [results of jobs](jobs.md#results), which the server keeps for a while only. A deployment that waited for its
approval at the time of the backup fails if it was to be handed any; run it again.

**OPEN:** servers with PostgreSQL (`plektaro backup` refuses them), large files in S3, backups that share what did not
change, encryption of its own.

## Large files: Git LFS

Every repository takes large files through [Git LFS](https://git-lfs.com): `git lfs track "*.bin"`, commit and push
as usual – with the same access token as for git. The server checks every object as it keeps it (its size and its
SHA-256) and keeps nothing that is not what it claims; an object is kept once, however many repositories hold it, and
fetched only from a repository it was pushed to.

The objects are kept in the server's folder (`.plektaro/blobs`), or in S3 and stores that speak its protocol, such as
[Garage](https://garagehq.deuxfleurs.fr):

```sh
export AWS_ACCESS_KEY_ID=… AWS_SECRET_ACCESS_KEY=… AWS_REGION=… AWS_ENDPOINT_URL=https://s3.example.org
plektaro serve … --blobs s3://plektaro        # or PLEKTARO_BLOBS; objects of Git LFS go below lfs/sha256/, files of releases below releases/
```

In the folder, clients push and fetch through the server, in parts; every object fetched whole is checked against its
SHA-256. With S3, they fetch objects from it directly and send them to it directly, with links the server signs for an
hour: S3 keeps only what hashes to the object's SHA-256, and the server records an object as the repository's once
the client asks it to verify it (Git LFS's `verify`), which checks that S3 has it, as large as announced. Objects
larger than 5 GiB – more than S3 takes in one request – go through the server, which sends them to S3 in parts. Where
clients cannot reach S3 (it is only on the server's network), `--no-blob-links` sends everything through the server.
Both stores come from kernoid (`kernoid-blob`). `--max-blob-size` (bytes) limits what the server takes.

**OPEN:** a signing address of S3 other than the one the server uses; locks (`git lfs lock`); sending objects larger
than 5 GiB to S3 directly, in parts (a transfer of its own); Git LFS over SSH (`git-lfs-authenticate` – until then, an
SSH remote's large files go over HTTPS); large files in parts that are kept once across files and versions, for models
and data sets. Objects larger than 5 GiB in S3 are not tested.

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

With every push the server also signs a **head** of the log: what it held, now (KPR 0013, 3). A copy that
lacks what one of its heads names is incomplete, and `plk verify log` says so. `plk log pull` refuses a remote log that
is older than a head you already hold, because then events were withheld or the log was set back.

A work that has not added the server's key gets nothing signed by it, and protected refs move only with a
`ref_update` the pusher signs (`plk sign-ref`). **OPEN:**
- heads written by devices when they sync;
- how a work's persons map to accounts when their handles differ.

## Who may do what

A repository belongs to an owner: a person or an **organisation**. Both share one namespace of handles. An
organisation has members, and each member is an `owner` or a `member`. An organisation has no login, keys or tokens of
its own. Someone's permission on a repository is `read` (clone, fetch), `write` (push) or `admin` (settings and who
may do what). It is the highest of these:

| Who | Permission |
|---|---|
| the person who owns the repository | `admin` |
| the owners of the organisation that owns it | `admin` |
| every member of that organisation | `read` |
| the members of a team of that organisation that has the repository (or all its repositories) | the team's |
| a collaborator of the repository | theirs |
| everyone, without a login too, if the repository is not private | `read` |

A **private** repository is invisible to everyone without a permission on it. It is not listed, and a request for it
gets the same answer as one for a repository that does not exist (404). Without a login, git is asked for credentials
instead (401).

Who may make, see and change what:
- **Repositories:** someone makes them under their own handle, or under an organisation they are a member of. Its
  admins make it private or public (`PATCH /api/v1/repos/<owner>/<name>`) and give people a permission on it
  (`PUT /api/v1/repos/<owner>/<name>/collaborators/<handle>`).
- **Members:** the owners of an organisation add members and change their roles (`PUT /api/v1/orgs/<org>/members/<handle>`).
  An organisation always keeps one owner.
- **Teams:** the owners make teams (`PUT /api/v1/orgs/<org>/teams/<team>`), each with a permission and either every
  repository or the ones added to it. Only members are in teams, and someone who leaves the organisation leaves its
  teams too.
- Only the members of an organisation see its members and teams.

Repositories that a server kept on disk before it had a database become public ones the first time `serve` starts.

**OPEN:**
- a base permission per organisation (now always `read` for its members);
- the operator's command line for organisations (now only the API);
- moving, renaming and deleting repositories;
- permissions per branch – that is what a work's rules are for (RFC 0001).

`--open` is a server without accounts, where everyone may do everything. It only listens on the device itself
(`127.0.0.1` or `::1`).

## Accounts and logging in

People log in with an OpenID provider: a [kernoid](https://kernoid.org), or any provider that speaks OpenID Connect.
Register plektaro there as an application:

- redirect URI `<public-url>/auth/callback`;
- post-logout redirect URI `<public-url>/` – where logging out leads back to; without it, kernoid refuses the logout;
- back-channel logout `<public-url>/auth/backchannel-logout` (kernoid reaches only HTTPS at a public address);
- scopes `openid profile email`.

A provider that announces that it names itself in its answers (`iss`, RFC 9207 – kernoid does) has to do so in every
answer but an error, and an answer that names another provider or has a parameter twice is refused: a proxy in between
must not drop it, and a client in **Keycloak** (since 23) must not have *Exclude Issuer From Authentication Response*
switched on. Providers that neither announce nor send it need nothing. Where people reach plektaro at `http://localhost` or `http://127.0.0.1`,
a kernoid from 0.12 on asks them to confirm each login, as it cannot tell which program on the device asks.

The login is at `/auth/login`. The first time, a person chooses their handle (`POST /api/v1/user`), which becomes the
owner of their repositories. `api`, `assets`, `auth`, `favicon.svg`, `licenses.txt` and `scim` are addresses of the server
itself and no handles.

A session lasts 8 hours and outlives a restart: it is kept in the server's database. Only the SHA-256 of a session's id
is stored – the id itself is only in the browser's cookie.

The server reaches the provider directly, and only at public addresses. Where it reaches the internet only through a proxy
(`HTTPS_PROXY`), add `--oidc-trust-proxy`; the proxy then has to refuse names that lead to private addresses.

Without `--oidc-issuer`, only accounts that the operator makes log in, with tokens and SSH keys. The operator works
on the folder directly:

```sh
plektaro account --data /srv/plektaro add ada --name "Ada"
plektaro account --data /srv/plektaro key ada ~/.ssh/id_ed25519.pub --title laptop
plektaro account --data /srv/plektaro token ada --title git     # prints the token, once
plektaro account --data /srv/plektaro list
```

### Keeping someone out

```sh
plektaro account --data /srv/plektaro block ada
plektaro account --data /srv/plektaro unblock ada
```

From the next request on a blocked account gets in with nothing: no login, session, token or SSH key of it works, and
runners with its tokens get no new jobs. Its repositories stay, and others reach them as before. `list` marks it.

**Blocking someone at the provider is not enough** unless it [tells plektaro](#when-the-provider-keeps-someone-out). By itself it
ends their sessions here, if it reaches plektaro ([back-channel logout](#accounts-and-logging-in)), but not their tokens and SSH
keys: block the account here as well. What blocking does not touch:

- tokens they made for the runners of an organisation, and secrets they know: take those back there;
- their signing keys in the works: a member of the work revokes them ([A lost
  device](rules.md#a-lost-device)) or signs a `person_left`. Until then a record they
  signed counts, whoever pushes it.

**OPEN:** tokens that expire or may do only some things.

### When the provider keeps someone out

A provider that sends its people to other programs with SCIM 2.0 – kernoid from 0.13 on, under "Connected services" – can tell
plektaro who is active. Who is not is then blocked as above, tokens and SSH keys too, within seconds. Give the server a
token for it, in a file only it reads:

```sh
openssl rand -hex 32 > /etc/plektaro/scim-token
plektaro serve … --scim-token-file /etc/plektaro/scim-token      # or PLEKTARO_SCIM_TOKEN_FILE; NixOS: services.plektaro.scim.tokenFile
```

At a kernoid, which asks for the token when you add the service:

```sh
kernoid scim-target add <tenant> plektaro https://code.example.org/scim/v2 --everyone --map displayName=display_name
kernoid scim-target preview <service> --start      # looks at what it would do
kernoid scim-target preview <service>              # what it found
kernoid scim-target activate <service>
```

With another provider, send users only, with a bearer token, and as `externalId` the `sub` of their logins here. Without the
right `externalId` nobody is kept out; the user names play no part in it.

- Send everyone who may log in here. Of someone the provider never sent, plektaro knows nothing: they are not kept out.
- Someone the provider takes away or deletes is kept out like someone it deactivates. Sent again, they are let in again, with the
  tokens and keys they had. If a token may have been stolen, remove it.
- Nobody gets an account this way: that is made at the first login, with a handle the person chooses. The login of someone who
  is not active makes none.
- The operator's block and the provider's are two: each is taken back where it was made. `account list` shows both as
  `blocked`.
- plektaro keeps the `externalId`, the user name, the display name and whether they are active; of someone deleted only the `externalId`, and
  that they are kept out. Whatever else is sent is not kept, so map no more than above.
- Whoever has the token can keep everyone out who logs in with the provider. Treat it like a password.

**OPEN:** groups of the provider as teams; deleting an account when the provider deletes the person.

## Access tokens

A token (`plk_…`) logs in git over HTTP and programs on the API:

- for git, give it as the password – the user name does not matter;
- for programs, send `Authorization: Bearer plk_…`.

People make their own tokens at `POST /api/v1/user/tokens`. A token is shown once and kept only as its SHA-256.

## Importing from GitHub

The operator brings a repository over with its branches, tags, releases, files in Git LFS, issues, labels, pull requests,
reviews and comments, under the same numbers and with the times they were written:

```sh
plektaro import octo/notes --into ada/notes --data /srv/plektaro --person octocat=ada
```

The server may run meanwhile. The owner – a person or an organisation – must exist, and the repository must not. An
import that fails or is stopped leaves nothing behind; what one leaves that was killed is never shown, and goes with the
next one. Reviews take one request per pull request; GitHub answers 60 requests an hour
without a token and more with one. A private repository needs a token that may read its contents, issues and pull
requests: in `GITHUB_TOKEN` or with `--token-file`, never on the command line. A repository is private here if it is
there; `--private` and `--public` decide otherwise. `--api https://<host>/api/v3` reads a GitHub Enterprise server.

- **People** there are not accounts here. What they wrote stays theirs as `octocat@github.com`, unless `--person` says
  whose account a login is: that account can then change it, as its author. Nothing imported is signed, and no imported
  review counts for a work's [rules](rules.md).
- **Commits get new ids.** Repositories on GitHub are SHA-1; here they become SHA-256, which a work with
  [rules](rules.md) needs. Files, messages, authors and times stay as they are, to the byte. The old ids still find
  their commits, in the web app, the API and the addresses of [archives](releases.md#archives), and so do their first seven digits or more; the texts of issues and commits are not changed. The whole table, a line for each
  commit, is at `/api/v1/repos/<owner>/<name>/former-ids`. Whoever has a clone makes a new one: nothing can be pushed from
  the old one. `--keep-ids` leaves the repository SHA-1.
- **Signatures of commits and tags stay in them, but no longer count:** they are of the old ids. The old commit can be made
  from the new one and checked, as Git's plan for SHA-256 has it.
- **Submodules** name a commit of another repository. If that one was imported here before, its new id is known; else the
  import names the commit, and the submodule cannot be checked out there. So import submodules first.
- **Releases** come with their files, each checked against its SHA-256 where GitHub names one. A draft without a tag stays
  there, and so does a file whose name has other characters than a [release](releases.md) here takes.
- **Files in Git LFS**, of all commits, go to the server's store: name it with `--blobs` or `PLEKTARO_BLOBS` if it is S3.
  Those that GitHub does not give are left out, also if another repository here has them. `--max-blob-size` leaves out
  larger ones, and larger files of releases.
- **Open pull requests from forks** get their branch here, `github-pull-<number>` (`-2` after it if there is one). The commits of closed and merged
  ones are kept as `refs/pull/<number>/head`.
- **Not imported:** wikis, milestones, assignees, labels of pull requests, projects, and who merged a pull request. The
  import says what else it left out. Pictures and files in texts still lie on GitHub.
- **Links** in files and texts still name GitHub. With this server's name in place of `github.com` those to files, folders, commits,
  comparisons, issues, pull requests, releases and archives lead to the same thing here; the owner and the name must be the same.

**OPEN:** importing from the web app, bringing later changes over, other forges.

## Converting a repository to SHA-256

A repository that came with `--keep-ids`, or before imports converted, still has SHA-1, and a [work](rules.md) needs SHA-256.
Make a [backup](#backup-and-restore), stop the server – all of them, if several share the folder –, and run as its user:

```sh
plektaro convert ada/notes --data /srv/plektaro
```

It does what an import does with [the ids](#importing-from-github): commits, pull requests, comments on lines, runs and releases
have new ones, the old ones are still found, and everyone makes a new clone. Commits that only a pull request still names
come along, too.

- Nothing starts meanwhile: the server, pushes over SSH, imports and backups wait outside until it is over.
- The repository stays as it was in `.plektaro/converted/<owner>/<name>.git`. Remove it when nothing is missing.
- If it is stopped half-way, run it again: it goes on. The server says so when it starts.
- If it has a work all the same, that cannot come along: its signed records name the old ids. `--leave-log` converts the
  repository without it; then found the work anew (`plk init`, `plk adopt`).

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
    SetEnv PATH=/usr/local/bin:/usr/bin:/bin
    DisableForwarding yes
    PermitTTY no
```

sshd wants the program at an absolute path owned by root and writable only by root. `SetEnv PATH` names where the
server finds `git`: sshd's own default may hold only an older one that plektaro refuses. sshd passes no environment of
the server's on: a server with PostgreSQL names its database in `.plektaro/database-url` in its folder, a file only
the `git` user may read, where every `plektaro` command for that folder finds it. People add their keys at
`POST /api/v1/user/keys`, and then clone with `git@code.example.org:ada/notes.git`.

A test runs this configuration through a real sshd, as an ordinary user logging in as themselves; `Match User`, a
system user of its own and the program's place are left to the operator to check.
