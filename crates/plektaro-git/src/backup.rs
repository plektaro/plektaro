// SPDX-License-Identifier: AGPL-3.0-or-later
//! A repository as one file and back: a Git bundle of every reference it has – branches, tags, the heads of pull
//! requests, the work's log. git reads the references once, so a bundle is whole even while people push. What no
//! reference names any more is not in it.

use std::{path::Path, process::Command};

use plektaro_core::Repo;

use crate::{GitError, Repositories, std_git};

/// What a bundle does not say about its repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bundled {
    /// `sha256`, or `sha1` for an imported one.
    pub format: String,
    /// The branch `HEAD` names, `refs/heads/…`.
    pub head: String,
    /// How many references the bundle has; none, and there is no bundle: git makes none of an empty repository.
    pub refs: usize,
}

fn run(command: &mut Command) -> Result<String, GitError> {
    let output = command.output()?;
    match output.status.success() {
        true => Ok(String::from_utf8_lossy(&output.stdout).trim_end().to_owned()),
        false => Err(GitError::Git(String::from_utf8_lossy(&output.stderr).trim().to_owned())),
    }
}

fn at(path: &Path) -> Command {
    let mut command = std_git();
    command.arg("-C").arg(path);
    command
}

/// The references a bundle has, `<id> <name>`, sorted, without `HEAD`.
fn listed(repository: &Path, bundle: &Path) -> Result<Vec<String>, GitError> {
    let text = run(at(repository).args(["bundle", "list-heads"]).arg(bundle))?;
    let mut refs: Vec<_> = text.lines().filter(|line| !line.ends_with(" HEAD")).map(str::to_owned).collect();
    refs.sort();
    Ok(refs)
}

impl Repositories {
    /// Writes a repository's references and all they reach into `file` (an absolute path) – unless it has none.
    pub fn bundle(&self, repo: &Repo, file: &Path) -> Result<Bundled, GitError> {
        let path = self.find(repo)?;
        let format = run(at(&path).args(["rev-parse", "--show-object-format"]))?;
        let head = run(at(&path).args(["symbolic-ref", "HEAD"]))?;
        let refs = match run(at(&path).args(["for-each-ref", "--count=1"]))?.is_empty() {
            true => 0,
            false => {
                run(at(&path).args(["bundle", "create", "--quiet"]).arg(file).arg("--all"))?;
                listed(&path, file)?.len()
            }
        };
        Ok(Bundled { format, head, refs })
    }

    /// Makes a repository that does not exist from its bundle, and checks that it has every reference of it. git
    /// checks every object against its id as it takes it.
    pub fn unbundle(&self, repo: &Repo, file: &Path, what: &Bundled) -> Result<(), GitError> {
        if !matches!(what.format.as_str(), "sha1" | "sha256") {
            return Err(GitError::Invalid("the object format"));
        }
        if !what.head.starts_with("refs/heads/") {
            return Err(GitError::Invalid("the default branch"));
        }
        let path = self.path(repo);
        std::fs::create_dir_all(path.parent().expect("an owner's folder"))?;
        std::fs::create_dir(&path).map_err(|error| match error.kind() {
            std::io::ErrorKind::AlreadyExists => GitError::Exists(repo.owner.clone(), repo.name.clone()),
            _ => error.into(),
        })?;
        let format = format!("--object-format={}", what.format);
        run(std_git().args(["init", "--bare", "--quiet", "--initial-branch=main", &format]).arg(&path))?;
        run(at(&path).args(["symbolic-ref", "HEAD", &what.head]))?;
        if what.refs > 0 {
            run(at(&path)
                .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
                .args(["fetch", "--quiet", "--no-tags", "--no-write-fetch-head", "--"])
                .arg(file)
                .arg("+refs/*:refs/*"))?;
            let there = run(at(&path).args(["for-each-ref", "--format=%(objectname) %(refname)"]))?;
            let mut there: Vec<_> = there.lines().map(str::to_owned).collect();
            there.sort();
            if there.len() != what.refs || there != listed(&path, file)? {
                return Err(GitError::Git(format!("{}/{} came back with other references", repo.owner, repo.name)));
            }
        }
        self.install_hook(&path)
    }
}
