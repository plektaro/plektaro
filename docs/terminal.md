---
title: In the terminal
nav_order: 6
---

# Issues, pull requests and approvals in the terminal

`plk issue` and `plk pr` work in a clone of a repository on a plektaro server. They take the server and the repository from the
remote `origin` (`--remote` names another).

```sh
plk issue list
plk issue create --title "The login fails" --body "With an empty name"
plk issue close 7                       # done; --dropped: it will not be done

git push origin fix                     # a pull request brings a branch that is pushed
plk pr create --title "Fix the login" --body "fixes #7"
plk pr view 8                           # commits, reviews, checks, and what the rules still ask for

plk pr checkout 8                       # someone else looks at it …
plk pr diff 8
plk pr review 8 --approve               # … and answers for the commit they have checked out
plk pr merge 8 --squash                 # merges the commit you have checked out
```

`plk release create v0.2.0 --file …` publishes a tag with files ([Releases](releases.md#releases)).

`plk issue --help` and `plk pr --help` list the rest. Longer texts come from a file: `--body-file text.md`, or `-` for standard
input.

`plk pr merge` merges what you looked at: the commit you have checked out, or the one `--commit <id>` names – `plk pr view`
shows the head's id. If the branch is elsewhere, because someone pushed meanwhile, nothing is merged. The server checks that
again at the merge itself, and for a review, signed or not. In the browser, the page says so when the branch moved on, and takes a review or a merge only after you had it shown.

## The token

The commands use the password git keeps for the server, as for `git push`: an
[access token](server.md) of your account. If git asks for it at every push, set a
[credential helper](https://git-scm.com/docs/gitcredentials) up. Without one, or in a script:

```sh
export PLEKTARO_SERVER=https://code.example.org
export PLEKTARO_TOKEN=plk_…
```

`PLEKTARO_TOKEN` alone is not used: a remote is easily made to point elsewhere, and the token would go there. With a remote
over SSH, the server is taken to be at `https://` and the remote's host; if it is not, set `PLEKTARO_SERVER`. Plain HTTP works only
with a server on the same machine.

## Signing

If the repository has a [work](rules.md), `plk pr create` signs the proposal and `plk pr review` the review, with this device's
key (`plk key new`). The key must be one of yours in the work: someone who may add keys signs the `key_added`, with what
`plk key show` prints as `public`. `--no-sign` leaves the signature out; such a review does not count for the rules.

- You sign what you have. `plk pr review` refuses if the commit you have checked out is not the head of the pull request – because
  someone pushed meanwhile, say. `--commit <id>` names a commit you looked at in another way.
- The signature goes on top of the server's log, which is first merged into yours, as by `plk log pull`. That finds a log that was
  set back.
- If your log has events the server lacks, push them first: signing next to them would split your key's chain.

## Approving a deployment

```sh
plk deploy list                         # what waits, and what was deployed
plk deploy view sha256:…                # the commit, who asked, the files it is handed, and what is missing
plk deploy approve sha256:…             # signs your approval
plk deploy withdraw sha256:…            # takes it back
```

Whoever may read the repository can do this; an approval counts if the [rules](rules.md#deployments) name you for the environment.
Nobody pushes for it: the server adds the signed approval to the log.

`view` and `approve` take commit, environment and files from the signed log, not from what the server shows. The id is a hash of
the request, so approving it means exactly that; it has to be given whole. Look at the commit itself, `.plektaro/ci.toml` too, before you approve: that is
what runs. Which jobs of other repositories it uses, `view` can only pass on from the server; the commit's file names them.

**OPEN:** comments on lines of the diff, starting a merge once the checks are done, rules in the same way.
