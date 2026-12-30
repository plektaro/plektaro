// SPDX-License-Identifier: AGPL-3.0-or-later
//! Taking in a repository from elsewhere: fetched beside the others, looked at, and put into its place when all of it is
//! there. It has the object format it had; [`Repositories::convert`] makes a SHA-256 repository of a SHA-1 one.

use std::{
    collections::HashSet,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
};

use plektaro_core::Repo;

use crate::{
    GitError, Repositories,
    convert::{Kind, Source, id},
    git, std_git,
};

/// What is fetched: branches, tags, the heads of pull requests as GitHub keeps them – so that the commits of merged and
/// closed ones stay –, and the work's log, if there is one.
const REFS: [&str; 4] = [
    "+refs/heads/*:refs/heads/*",
    "+refs/tags/*:refs/tags/*",
    "+refs/pull/*/head:refs/pull/*/head",
    "+refs/plektaro/*:refs/plektaro/*",
];

/// Flaws of old commits that git once wrote and that harm nothing; anything else git finds wrong stops the import.
const OLD_FLAWS: [&str; 4] = ["zeroPaddedFilemode", "missingSpaceBeforeDate", "badTimezone", "missingSpaceBeforeEmail"];

/// A repository fetched from elsewhere, not in its place yet. Dropped, it is removed again.
#[derive(Debug)]
pub struct Fetched {
    pub(crate) folder: PathBuf,
}

impl Drop for Fetched {
    fn drop(&mut self) {
        // Gone already if it was put into its place.
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

impl Fetched {
    /// Which of `ids` are commits of it.
    pub async fn commits(&self, ids: Vec<String>) -> Result<HashSet<String>, GitError> {
        let folder = self.folder.clone();
        tokio::task::spawn_blocking(move || {
            let mut check = std_git();
            check.arg("-C").arg(&folder).args(["cat-file", "--batch-check=%(objectname) %(objecttype)"]);
            let mut child = check.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
            let mut stdin = child.stdin.take().expect("a pipe");
            let writer = std::thread::spawn(move || {
                let ids = ids.iter().filter(|id| id.bytes().all(|b| b.is_ascii_hexdigit()));
                ids.map(|id| format!("{id}\n")).try_for_each(|line| stdin.write_all(line.as_bytes()))
            });
            let output = child.wait_with_output()?;
            let _ = writer.join();
            let text = String::from_utf8_lossy(&output.stdout).into_owned();
            Ok(text.lines().filter_map(|line| line.strip_suffix(" commit")).map(str::to_owned).collect())
        })
        .await
        .map_err(|e| GitError::Git(format!("a task failed: {e}")))?
    }

    /// The commit a ref names, if there is one.
    pub async fn commit(&self, reference: &str) -> Result<Option<String>, GitError> {
        let found = format!("{reference}^{{commit}}");
        let output = self.git().args(["rev-parse", "--verify", "--quiet", "--end-of-options", &found]).output().await?;
        Ok(output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned()))
    }

    /// Makes the branch `name` at `commit`.
    pub async fn branch(&self, name: &str, commit: &str) -> Result<(), GitError> {
        self.run(&["update-ref", &format!("refs/heads/{name}"), commit]).await
    }

    /// The files kept in Git LFS that a pointer anywhere in the history stands for, each once.
    pub async fn lfs_pointers(&self) -> Result<Vec<Pointer>, GitError> {
        let folder = self.folder.clone();
        let read = tokio::task::spawn_blocking(move || match object_len(&folder)? {
            40 => pointers::<20>(&folder),
            _ => pointers::<32>(&folder),
        });
        read.await.map_err(|e| GitError::Git(format!("a task failed: {e}")))?
    }

    /// A place for a file on its way, in the repository's folder: it must be gone before [`Repositories::place`].
    pub fn spare_file(&self) -> PathBuf {
        self.folder.join("plektaro-incoming")
    }

    /// Whether its objects have SHA-1 ids.
    pub async fn is_sha1(&self) -> Result<bool, GitError> {
        let output = self.git().args(["rev-parse", "--show-object-format"]).output().await?;
        Ok(output.stdout.trim_ascii() == b"sha1")
    }

    pub(crate) fn git(&self) -> tokio::process::Command {
        let mut command = git();
        command.arg("-C").arg(&self.folder);
        command
    }

    pub(crate) async fn run(&self, args: &[&str]) -> Result<(), GitError> {
        run(self.git().args(args)).await
    }
}

/// A pointer of Git LFS (its specification, v1): what the file it stands for hashes to, and its size.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pointer {
    /// The SHA-256 of the file, in lower-case hexadecimal.
    pub oid: String,
    /// Its size in bytes.
    pub size: u64,
}

impl Pointer {
    /// The pointer that a file is, if it is one.
    pub fn read(text: &str) -> Option<Pointer> {
        if text.len() > POINTER_MAX || !text.starts_with("version https://git-lfs.github.com/spec/v1\n") {
            return None;
        }
        let oid = text.lines().find_map(|line| line.strip_prefix("oid sha256:"))?;
        let size = text.lines().find_map(|line| line.strip_prefix("size "))?.parse().ok()?;
        id::<32>(oid.as_bytes()).map(|_| Pointer { oid: oid.to_owned(), size })
    }
}

/// The most bytes a pointer has.
const POINTER_MAX: usize = 1024;

/// How many digits the ids of a repository have.
fn object_len(folder: &Path) -> Result<usize, GitError> {
    let output = std_git().arg("-C").arg(folder).args(["rev-parse", "--show-object-format"]).output()?;
    Ok(if output.stdout.trim_ascii() == b"sha1" { 40 } else { 64 })
}

fn pointers<const N: usize>(folder: &Path) -> Result<Vec<Pointer>, GitError> {
    let mut list = std_git();
    list.arg("-C").arg(folder).args(["cat-file", "--batch-all-objects", "--unordered"]);
    let output = list.arg("--batch-check=%(objecttype) %(objectsize) %(objectname)").output()?;
    if !output.status.success() {
        return Err(GitError::Git(String::from_utf8_lossy(&output.stderr).trim().to_owned()));
    }
    let small = |line: &str| {
        let (size, name) = line.strip_prefix("blob ")?.split_once(' ')?;
        // Shorter than its first two lines it is none.
        (100..=POINTER_MAX).contains(&size.parse().ok()?).then(|| id::<N>(name.as_bytes())).flatten()
    };
    let small: Vec<[u8; N]> = String::from_utf8_lossy(&output.stdout).lines().filter_map(small).collect();
    let mut source = Source::open(folder)?;
    let asked = source.ask_all(small.clone());
    let mut found = std::collections::BTreeSet::new();
    for id in &small {
        found.extend(std::str::from_utf8(&source.whole(id, Kind::Blob)?).ok().and_then(Pointer::read));
    }
    asked.join().map_err(|_| GitError::Git("a task failed".into()))??;
    Ok(found.into_iter().collect())
}

async fn run(command: &mut tokio::process::Command) -> Result<(), GitError> {
    let output = command.stdin(Stdio::null()).output().await?;
    match output.status.success() {
        true => Ok(()),
        false => Err(GitError::Git(String::from_utf8_lossy(&output.stderr).trim().to_owned())),
    }
}

impl Repositories {
    /// An empty repository beside the others, on the same file system, so that putting it into its place is one rename.
    pub(crate) async fn beside(&self, what: &str, format: &str) -> Result<Fetched, GitError> {
        let folder = self.root.join(".plektaro").join(format!("import-{}-{what}", std::process::id()));
        std::fs::create_dir_all(self.root.join(".plektaro"))?;
        std::fs::create_dir(&folder)?;
        let new = Fetched { folder };
        run(git()
            .args(["init", "--bare", "--quiet", "--initial-branch=main"])
            .arg(format!("--object-format={format}"))
            .arg(&new.folder))
        .await?;
        Ok(new)
    }

    /// Fetches the repository at `url` – over HTTPS, or plain HTTP as the caller allows – with `authorization` as the
    /// header of that name, for that host only. `default` becomes its default branch.
    pub async fn fetch(
        &self,
        url: &str,
        authorization: Option<&str>,
        default: Option<&str>,
    ) -> Result<Fetched, GitError> {
        let remote = |command: &mut tokio::process::Command| {
            // In the environment, not among the arguments, which every user of the machine sees. No redirects: they
            // could lead elsewhere with the header.
            let mut config = vec![("http.followRedirects".to_owned(), "false".to_owned())];
            config.extend(authorization.map(|a| (format!("http.{url}.extraHeader"), format!("Authorization: {a}"))));
            config.push(("fetch.fsckObjects".into(), "true".into()));
            config.extend(OLD_FLAWS.map(|flaw| (format!("fetch.fsck.{flaw}"), "warn".to_owned())));
            command.env("GIT_CONFIG_COUNT", config.len().to_string());
            for (index, (key, value)) in config.into_iter().enumerate() {
                command.env(format!("GIT_CONFIG_KEY_{index}"), key).env(format!("GIT_CONFIG_VALUE_{index}"), value);
            }
            command.env("GIT_TERMINAL_PROMPT", "0").env("GIT_ALLOW_PROTOCOL", "https:http").env_remove("GIT_ASKPASS");
        };
        let mut list = git();
        remote(&mut list);
        let output = list.args(["ls-remote", "--quiet", "--", url]).stdin(Stdio::null()).output().await?;
        if !output.status.success() {
            return Err(GitError::Git(String::from_utf8_lossy(&output.stderr).trim().to_owned()));
        }
        let listed = String::from_utf8_lossy(&output.stdout);
        let format = match listed.split_whitespace().next().map(str::len) {
            Some(40) => "sha1",
            _ => "sha256",
        };
        let fetched = self.beside("import", format).await?;
        let mut fetch = fetched.git();
        remote(&mut fetch);
        run(fetch.args(["fetch", "--quiet", "--no-tags", "--no-write-fetch-head", "--", url]).args(REFS)).await?;
        if let Some(default) = default {
            let head = format!("refs/heads/{default}");
            run(fetched.git().args(["check-ref-format", &head])).await?;
            fetched.run(&["symbolic-ref", "HEAD", &head]).await?;
        }
        Ok(fetched)
    }

    /// Puts a fetched repository into its place, unless there is one.
    pub fn place(&self, repo: &Repo, fetched: Fetched) -> Result<(), GitError> {
        let path = self.path(repo);
        std::fs::create_dir_all(path.parent().expect("an owner's folder"))?;
        self.install_hook(&fetched.folder)?;
        // Making the folder is the lock, as in `create`; a rename replaces an empty one only.
        std::fs::create_dir(&path).map_err(|error| match error.kind() {
            std::io::ErrorKind::AlreadyExists => GitError::Exists(repo.owner.clone(), repo.name.clone()),
            _ => error.into(),
        })?;
        if let Err(error) = replace(&fetched.folder, &path) {
            let _ = std::fs::remove_dir(&path);
            return Err(error.into());
        }
        Ok(())
    }
}

fn replace(from: &Path, to: &Path) -> std::io::Result<()> {
    if cfg!(windows) {
        std::fs::remove_dir(to)?;
    }
    std::fs::rename(from, to)
}
