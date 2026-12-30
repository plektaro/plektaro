---
title: Releases and archives
nav_order: 5.5
---

# Releases and archives

## Archives

The files at a branch, a tag or a commit, without a clone:

```
https://code.example.org/<owner>/<name>/archive/<branch, tag or commit>.tar.gz
```

`refs/heads/…` and `refs/tags/…` tell a branch and a tag of the same name apart. The files are in one folder,
`<name>-<branch, tag or commit>`; files that `.gitattributes` marks `export-ignore` are left out, and files in Git LFS are
their pointers. Who may read the repository may fetch it; a private one takes an access token as the password, as a clone
does. The web app links the archive of what it shows under **Code**.

The server makes an archive anew each time. The same commit gives the same files, but another version of git may pack them
into other bytes: for a checksum that must hold, publish a file, or let the program check the files, as Nix does.

**Nix** opens no Git repositories with SHA-256, but it takes these archives, as a flake too. It locks a branch to the
commit it is at, because the answer names the address of that commit's archive (`Link: …; rel="immutable"`):

```nix
inputs.notes.url = "https://code.example.org/ada/notes/archive/main.tar.gz";
```

For a private repository, put the token into the file that Nix's setting `netrc-file` names.
