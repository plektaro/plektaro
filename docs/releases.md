---
title: Releases and archives
nav_order: 5.5
---

# Releases and archives

## Releases

A release is a tag with notes and files for others to use. In a clone of the repository:

```sh
git tag v0.2.0 && git push origin v0.2.0
plk release create v0.2.0 --body-file notes.md --file dist/tool-x86_64 --file dist/tool-aarch64
```

It is published once every file is there; if one does not get there, nothing is. In the web app the same is under
**Releases**, for files up to 1 GiB. Those who may write to the repository publish, those who may read it have the files –
at an address that programs can use, too:

```
https://code.example.org/<owner>/<name>/releases/download/<tag>/<file>
```

- **The files of a published release never change.** Its title and notes may. Whoever fetches a file gets what everyone else
  got. What was wrong gets a new tag; only an admin of the repository removes a release (`plk release delete --published`).
- **Each file comes with its SHA-256**, which the server checked when it took the file. `plk release view` shows them, and
  `plk release download` checks what it fetches.
- **The release says which commit it is of.** If someone moves the tag afterwards, its page says so. Let a
  [rule](rules.md) protect the tags of your releases.
- **A draft** (`--draft`) is shown only to those who may write. `plk release add <tag> <file>…` sends it more files,
  `plk release publish <tag>` publishes it.

A file is called by letters, digits, `.`, `-`, `_`, `+` and `~`. The server takes files of any size, unless it has a
`--max-blob-size`. They are in its store of large files, and in its [backup](server.md#backup-and-restore) unless that store
is S3.

### From a job, once approved

A [job](jobs.md) for tags can publish what another one built. With an `environment` it waits for the approval the rules ask
for, which names each file with its SHA-256:

```toml
[job.build]
refs = ["refs/heads/*", "refs/tags/*"]
run = "make dist/tool"
results = ["dist/tool"]

[job.publish]
refs = ["refs/tags/*"]
needs = ["build"]
environment = "release"
secrets = ["RELEASE_TOKEN"]
run = """
export PLEKTARO_SERVER=https://code.example.org PLEKTARO_TOKEN="$RELEASE_TOKEN"
plektaro release create "${PLEKTARO_REF#refs/tags/}" --file "$PLEKTARO_RESULTS/build/dist_tool"
"""
```

`RELEASE_TOKEN` is an [access token](server.md#access-tokens) of someone who may write, set as a secret of the environment. It
can do whatever that person can, so make an account of its own for it. The runner needs `plektaro` in its `PATH`.

**OPEN:** a signature of the release itself in the work's log – the approval of the job is signed, a release made by hand is
not; publishing from a job without a token; going on with a download that broke off; downloads from S3 directly.

## Archives

The files at a branch, a tag or a commit, without a clone:

```
https://code.example.org/<owner>/<name>/archive/<branch, tag or commit>.tar.gz
```

`refs/heads/…` and `refs/tags/…` tell a branch and a tag of the same name apart. The files are in one folder,
`<name>-<branch, tag or commit>`; files that `.gitattributes` marks `export-ignore` are left out, and files in Git LFS are
their pointers. Of a commit's id, seven digits are enough, and the id it had on GitHub will do, too. Who may read the repository may fetch it; a private one takes an access token as the password, as a clone
does. The web app links the archive of what it shows under **Code**.

The server makes an archive anew each time. The same commit gives the same files, but another version of git may pack them
into other bytes: for a checksum that must hold, publish a file, or let the program check the files, as Nix does.

**Nix** opens no Git repositories with SHA-256, but it takes these archives, as a flake too. It locks a branch to the
commit it is at, because the answer names the address of that commit's archive (`Link: …; rel="immutable"`):

```nix
inputs.notes.url = "https://code.example.org/ada/notes/archive/main.tar.gz";
```

For a private repository, put the token into the file that Nix's setting `netrc-file` names.
