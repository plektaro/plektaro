// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bringing one branch into another on the server, for pull requests: what lies between them, whether they merge
//! without conflicts, and the merge itself.
//!
//! The merge is made in the repository (`git merge-tree`, `git commit-tree`) and then pushed into it by the server
//! itself – so that the hooks run as for every push: the work's rules are checked before the branch moves
//! (pre-receive), and the server signs the move afterwards (post-receive). A merge never goes around them.

use std::{path::Path, process::Stdio};

use crate::{
    GitError, Repo, Repositories,
    browse::{Commit, PAGE_MAX},
    std_git,
};

/// Whether two commits merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mergeable {
    /// Without conflicts, into this tree.
    Clean(String),
    /// With conflicts in these files.
    Conflicts(Vec<String>),
}

/// How a pull request is brought into its base.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// A merge commit with both as parents.
    Merge,
    /// One new commit on the base with every change.
    Squash,
}

/// Who makes a commit: name and address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// The name.
    pub name: String,
    /// The address.
    pub email: String,
}

fn git(path: &Path) -> tokio::process::Command {
    let mut command = std_git();
    command.arg("--git-dir").arg(path).args(["-c", "core.quotePath=false"]);
    tokio::process::Command::from(command)
}

fn object(id: &str) -> Result<&str, GitError> {
    let valid = matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    match valid {
        true => Ok(id),
        false => Err(GitError::Invalid("not an object id")),
    }
}

async fn output(mut command: tokio::process::Command) -> Result<std::process::Output, GitError> {
    Ok(command.stdin(Stdio::null()).output().await?)
}

fn failed(output: &std::process::Output) -> GitError {
    GitError::Git(String::from_utf8_lossy(&output.stderr).trim().to_owned())
}

fn text(bytes: &[u8]) -> Result<String, GitError> {
    String::from_utf8(bytes.to_vec()).map_err(|_| GitError::Invalid("git answered with text that is not UTF-8"))
}

/// How plektaro merges, whatever a repository or a person has set – so that every copy that merges the same commits gets
/// the same files, and can tell whether a merge brings its proposal and nothing else (RFC 0001, 8.2).
pub const SETTINGS: [&str; 10] = [
    "-c",
    "merge.renames=true",
    "-c",
    "merge.directoryRenames=conflict",
    "-c",
    "merge.renormalize=false",
    "-c",
    "merge.renameLimit=7000",
    "-c",
    "diff.algorithm=histogram",
];

impl Repositories {
    /// The best common ancestor of two commits, if they have one.
    pub async fn merge_base(&self, repo: &Repo, a: &str, b: &str) -> Result<Option<String>, GitError> {
        let path = self.find(repo)?;
        let mut base = git(&path);
        base.args(["merge-base", "--end-of-options", object(a)?, object(b)?]);
        let result = output(base).await?;
        match result.status.code() {
            Some(0) => Ok(Some(text(&result.stdout)?.trim().to_owned())),
            Some(1) => Ok(None),
            _ => Err(failed(&result)),
        }
    }

    /// The commits of `head` that `base` does not have, newest first – at most [`PAGE_MAX`] – and how many there
    /// are in all.
    pub async fn between(&self, repo: &Repo, base: &str, head: &str) -> Result<(Vec<Commit>, usize), GitError> {
        let path = self.find(repo)?;
        let (base, head) = (object(base)?, object(head)?);
        let mut count = git(&path);
        count.args(["rev-list", "--count", "--end-of-options", head, &format!("^{base}"), "--"]);
        let counted = output(count).await?;
        if !counted.status.success() {
            return Err(failed(&counted));
        }
        let total = text(&counted.stdout)?.trim().parse().map_err(|_| GitError::Invalid("not a count"))?;
        let commits = self.commits_excluding(repo, head, base, PAGE_MAX).await?;
        Ok((commits, total))
    }

    /// Whether `head` merges into `base` without conflicts (`git merge-tree`; nothing is written but objects).
    pub async fn mergeable(&self, repo: &Repo, base: &str, head: &str) -> Result<Mergeable, GitError> {
        let path = self.find(repo)?;
        let mut merge = git(&path);
        merge.args(SETTINGS);
        merge.args(["merge-tree", "--write-tree", "--name-only", "--no-messages", "--end-of-options"]);
        merge.args([object(base)?, object(head)?]);
        let result = output(merge).await?;
        let answer = text(&result.stdout)?;
        let mut lines = answer.lines();
        let tree = lines.next().unwrap_or_default().to_owned();
        match result.status.code() {
            Some(0) => Ok(Mergeable::Clean(tree)),
            Some(1) => {
                let mut files: Vec<String> = lines.filter(|l| !l.is_empty()).map(str::to_owned).collect();
                files.dedup();
                Ok(Mergeable::Conflicts(files))
            }
            _ => Err(failed(&result)),
        }
    }

    /// Brings `head` into the branch `branch`, which stands at `base`, as `method` says, with `message`, made by
    /// `who` – and moves the branch by a push of the server into the repository, which the work's rules check as
    /// any push of `pusher`; with `proposal` (an event id of the log), as the merge of that proposal. The new commit
    /// of the branch.
    #[allow(clippy::too_many_arguments, reason = "each is one part of the merge")]
    pub async fn merge(
        &self,
        repo: &Repo,
        branch: &str,
        base: &str,
        head: &str,
        method: Method,
        message: &str,
        who: &Identity,
        pusher: Option<&str>,
        proposal: Option<&str>,
    ) -> Result<String, GitError> {
        let path = self.find(repo)?;
        if proposal.is_some_and(|p| !is_event_id(p)) {
            return Err(GitError::Invalid("not an event id"));
        }
        let (base, head) = (object(base)?, object(head)?);
        let tree = match self.mergeable(repo, base, head).await? {
            Mergeable::Clean(tree) => tree,
            Mergeable::Conflicts(files) => return Err(GitError::Refused(format!("conflicts in {}", files.join(", ")))),
        };
        let identity = |command: &mut tokio::process::Command| {
            command
                .env("GIT_AUTHOR_NAME", &who.name)
                .env("GIT_AUTHOR_EMAIL", &who.email)
                .env("GIT_COMMITTER_NAME", &who.name)
                .env("GIT_COMMITTER_EMAIL", &who.email);
        };
        let mut commit = git(&path);
        identity(&mut commit);
        commit.args(["commit-tree", object(&tree)?, "-p", base]);
        if method == Method::Merge {
            commit.args(["-p", head]);
        }
        let mut child =
            commit.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn()?;
        {
            use tokio::io::AsyncWriteExt;
            let mut stdin = child.stdin.take().expect("a pipe");
            stdin.write_all(message.as_bytes()).await?;
        }
        let made = child.wait_with_output().await?;
        if !made.status.success() {
            return Err(failed(&made));
        }
        let new = text(&made.stdout)?.trim().to_owned();
        object(&new)?;

        self.install_hook(&path)?;
        // The branch moves only by a push, so that the hooks see it. Not forced: if the branch moved meanwhile, it
        // is not a fast-forward and is refused.
        let target = format!("refs/heads/{branch}");
        let env = self.hook_env(pusher)?;
        let mut push = git(&path);
        push.env_remove("PLEKTARO_SERVER_KEY").env_remove("PLEKTARO_PUSHER").env_remove("PLEKTARO_PROPOSAL");
        if let Some(proposal) = proposal {
            push.env("PLEKTARO_PROPOSAL", proposal);
        }
        if let Some(key) = &env.server_key {
            push.env("PLEKTARO_SERVER_KEY", key);
        }
        if let Some(pusher) = &env.pusher {
            push.env("PLEKTARO_PUSHER", pusher);
        }
        push.envs(env.more.iter().map(|(name, value)| (*name, value)));
        push.args(["push", "--porcelain", "--quiet", "--atomic"])
            .arg(format!("--force-with-lease={target}:{base}"))
            .arg(&path)
            .arg(format!("{new}:{target}"));
        let pushed = output(push).await?;
        if !pushed.status.success() {
            // What the hooks said comes as `remote: …` lines.
            let said = String::from_utf8_lossy(&pushed.stderr);
            let reasons: Vec<&str> = said
                .lines()
                .filter_map(|line| line.strip_prefix("remote: "))
                .map(|line| line.strip_prefix("plektaro: ").unwrap_or(line).trim())
                .filter(|line| !line.is_empty())
                .collect();
            let porcelain = String::from_utf8_lossy(&pushed.stdout);
            let moved = porcelain.contains("stale info") || porcelain.contains("non-fast-forward");
            return Err(GitError::Refused(match (reasons.is_empty(), moved) {
                (_, true) => format!("{branch} moved meanwhile – try again"),
                (false, _) => reasons.join("; "),
                (true, false) => format!("the push into {branch} was refused"),
            }));
        }
        Ok(new)
    }
}

/// An event id of a work's log: `sha256:` and 64 lowercase hexadecimal digits.
fn is_event_id(text: &str) -> bool {
    text.strip_prefix("sha256:")
        .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::scratch;

    fn sh(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.org", "-c", "commit.gpgSign=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[tokio::test]
    async fn branches_are_compared_and_merged_through_the_hooks() {
        let folder = scratch();
        std::fs::create_dir_all(&folder).unwrap();
        // A hook program that refuses every push of lin, and lets everyone else through.
        let program = folder.join("hook.sh");
        std::fs::write(&program, "#!/bin/sh\n[ \"$2\" = pre-receive ] && [ \"$PLEKTARO_PUSHER\" = lin ] && { echo 'plektaro: lin may not' >&2; exit 1; }\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let repositories = Repositories::open(folder.join("repos")).unwrap().with_hook(&program).unwrap();
        let repo = Repo::new("ada", "notes").unwrap();
        repositories.create(&repo).await.unwrap();
        let remote = repositories.path(&repo);
        let remote = remote.to_str().unwrap();

        let work = folder.join("work");
        std::fs::create_dir_all(&work).unwrap();
        sh(&work, &["init", "--quiet", "--object-format=sha256", "--initial-branch=main"]);
        std::fs::write(work.join("a.txt"), "one\ntwo\n").unwrap();
        sh(&work, &["add", "."]);
        sh(&work, &["commit", "--quiet", "-m", "Start"]);
        sh(&work, &["checkout", "--quiet", "-b", "feature"]);
        std::fs::write(work.join("b.txt"), "new\n").unwrap();
        sh(&work, &["add", "."]);
        sh(&work, &["commit", "--quiet", "-m", "Add b"]);
        std::fs::write(work.join("a.txt"), "one\nTWO\n").unwrap();
        sh(&work, &["commit", "--quiet", "-am", "Change a"]);
        sh(&work, &["checkout", "--quiet", "main"]);
        std::fs::write(work.join("c.txt"), "main\n").unwrap();
        sh(&work, &["add", "."]);
        sh(&work, &["commit", "--quiet", "-m", "Add c"]);
        sh(&work, &["checkout", "--quiet", "-b", "clash", "HEAD~1"]);
        std::fs::write(work.join("a.txt"), "one\nzwei\n").unwrap();
        sh(&work, &["commit", "--quiet", "-am", "Clash"]);
        sh(&work, &["push", "--quiet", remote, "main", "feature", "clash"]);
        let main = repositories.resolve(&repo, "main").await.unwrap().unwrap();
        let feature = repositories.resolve(&repo, "feature").await.unwrap().unwrap();
        let clash = repositories.resolve(&repo, "clash").await.unwrap().unwrap();

        let start = sh(&work, &["rev-parse", "main~1"]);
        assert_eq!(repositories.merge_base(&repo, &main, &feature).await.unwrap(), Some(start.clone()));
        let (commits, total) = repositories.between(&repo, &main, &feature).await.unwrap();
        assert_eq!(total, 2);
        assert_eq!(commits.iter().map(|c| c.summary.as_str()).collect::<Vec<_>>(), ["Change a", "Add b"]);
        assert!(matches!(repositories.mergeable(&repo, &main, &feature).await.unwrap(), Mergeable::Clean(_)));
        // Clash and feature both change a.txt's second line.
        let conflicts = repositories.mergeable(&repo, &feature, &clash).await.unwrap();
        assert_eq!(conflicts, Mergeable::Conflicts(vec!["a.txt".into()]));

        let ada = Identity { name: "ada".into(), email: "ada@users.plektaro.invalid".into() };
        let merge = |branch: &'static str, base: String, head: String, method, pusher: &'static str| {
            let (repositories, repo, ada) = (repositories.clone(), repo.clone(), ada.clone());
            async move {
                repositories.merge(&repo, branch, &base, &head, method, "Merge it", &ada, Some(pusher), None).await
            }
        };
        // Lin's merge is refused by the hook, and main stays.
        let refused = merge("main", main.clone(), feature.clone(), Method::Merge, "lin").await;
        assert!(matches!(&refused, Err(GitError::Refused(why)) if why == "lin may not"), "{refused:?}");
        assert_eq!(repositories.resolve(&repo, "main").await.unwrap().as_ref(), Some(&main));
        // Ada's goes through: a merge commit with both parents.
        let merged = merge("main", main.clone(), feature.clone(), Method::Merge, "ada").await.unwrap();
        assert_eq!(repositories.resolve(&repo, "main").await.unwrap(), Some(merged.clone()));
        let commit = repositories.commit(&repo, &merged).await.unwrap().unwrap();
        assert_eq!(commit.parents, [main.as_str(), feature.as_str()]);
        assert_eq!((commit.author.name.as_str(), commit.summary.as_str()), ("ada", "Merge it"));
        // From a base that is no longer where the branch stands: refused, as it moved meanwhile.
        let stale = merge("main", main.clone(), clash.clone(), Method::Squash, "ada").await;
        assert!(matches!(&stale, Err(GitError::Refused(why)) if why.contains("moved meanwhile")), "{stale:?}");
        // With conflicts: refused before anything is made.
        let conflict = merge("feature", feature.clone(), clash.clone(), Method::Squash, "ada").await;
        assert!(matches!(&conflict, Err(GitError::Refused(why)) if why.contains("a.txt")), "{conflict:?}");
        // A squash: one commit on the base.
        let (_, ahead) = repositories.between(&repo, &start, &feature).await.unwrap();
        assert_eq!(ahead, 2);
        let clean_base = repositories.resolve(&repo, "clash").await.unwrap().unwrap();
        let squashed = merge("clash", clean_base.clone(), main.clone(), Method::Squash, "ada").await.unwrap();
        let commit = repositories.commit(&repo, &squashed).await.unwrap().unwrap();
        assert_eq!(commit.parents, [clean_base.as_str()]);
    }
}
