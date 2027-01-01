// SPDX-License-Identifier: AGPL-3.0-or-later
//! The workspace of plektaro: every command and query. The terminal interface, the API and the command line work
//! through it only – never with the repositories or the domain on their own.

use std::path::{Path, PathBuf};

pub use access::{Collaborator, Member, Org, Permission, RepoInfo, Role, Team};
pub use accounts::{Account, AccountError, Accounts, Login, SshKey, TOKEN_PREFIX, Token};
pub use adopt::{
    Adoption, Known, Standing, Unconfirmed, Waiting, adopt, approve_baseline, pending_baseline, to_adopt, unconfirmed,
};
pub use backup::{Backup, BackupError, backup, restore};
pub use backup_watch::{BackupWatch, backup_copied};
pub use blobs::{BlobError, Blobs, MAX_DIRECT_UPLOAD, ObjectStream, UploadLink, valid_oid, while_sent};
pub use ci::RESULTS;
pub use ci::Shared;
pub use convert::{Conversion, convert};
pub use database::{Database, DatabaseError, database_file, database_url, database_url_file};
pub use deploy::{DeployRequest, report_deployment, request_deployment, wait_for_approval};
pub use former::FormerIds;
pub use import::{GITHUB_API, Import, ImportError, Imported, import};
pub use in_use::{InUse, alone, in_use};
pub use issues::{
    ISSUES_PAGE, Issue, IssueChange, IssueComment, IssueError, IssueFilter, IssueState, Issues, Label, closed_by_text,
};
pub use jobs::{
    JOB_TOKEN, Job, JobError, JobLine, JobResult, JobRun, JobState, Jobs, LEASE, PullOf, RunnerInfo, RunnerToken,
    Started,
};
pub use lfs::{Lfs, LfsError};
pub use people::{People, Person, PersonError, Wanted};
use plektaro_core::NameError;
#[cfg(test)]
use plektaro_core::log::WorkLog;
pub use plektaro_core::{
    Repo,
    events::{Outcome as DeployOutcome, Payload, Run},
    log::Device,
    rules::{Environment, RuleSet},
    verify::{Answer, Deployment, GivenApproval, KnownKey, Outcome, Proposal, Verifier},
};
use plektaro_git::Repositories;
pub use plektaro_git::{GitError, Output, Service, TRANSFER, browse, import::Pointer, merge};
pub use pulls::{Comment, Place, Pull, PullError, PullState, Pulls, Review, Side, Signature, TEXT_MAX, Verdict};
pub use releases::{
    NewRelease, RELEASES_PAGE, Release, ReleaseChange, ReleaseError, ReleaseFile, Releases, is_file_name,
};
pub use remote::{Access, Remote, day, printable, segment};
pub use ssh::{SshRequest, authorized_key, ssh_command};
pub use storage::{Storage, StorageLimits};
pub use work::{
    LocalWork, RefChange, ServerPush, Taken, default_key_file, keep_merged, load_device, merge_remote_log, new_device,
    note_push, post_receive, pre_receive, push_done, server_key_file,
};

mod access;
mod accounts;
mod adopt;
mod backup;
mod backup_watch;
mod blobs;
mod checked;
mod ci;
mod convert;
mod database;
mod deploy;
mod former;
mod import;
mod in_use;
mod issues;
mod jobs;
mod lfs;
mod people;
mod pulls;
mod pushes;
mod releases;
mod remote;
mod ssh;
mod storage;
mod work;
use tokio::io::AsyncRead;

/// Why a command did not happen.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// An owner has as much as the server keeps for one.
    #[error("{0} has no room left: this server keeps {1} MiB for each owner")]
    Full(String, u64),
    /// A name that is not valid.
    #[error(transparent)]
    Name(#[from] NameError),
    /// A repository.
    #[error(transparent)]
    Git(#[from] GitError),
    /// Not the id of an event, `sha256:` and 64 hexadecimal digits.
    #[error("not an event id: {0:?}")]
    Id(String),
    /// An account.
    #[error(transparent)]
    Account(#[from] AccountError),
    /// A pull request.
    #[error(transparent)]
    Pull(#[from] PullError),
    /// An issue.
    #[error(transparent)]
    Issue(#[from] IssueError),
    /// Jobs, runners and secrets.
    #[error(transparent)]
    Jobs(#[from] JobError),
    /// A release.
    #[error(transparent)]
    Release(#[from] ReleaseError),
    /// The repository has no work: no log with a genesis.
    #[error("this repository has no work (refs/plektaro/log)")]
    NoWork,
    /// The work does not take a signed record.
    #[error("the work does not take it: {0}")]
    Record(String),
    /// A work's log could not be read or written.
    #[error("{0}")]
    Work(String),
    /// This workspace keeps no repositories.
    #[error("this workspace has no folder for repositories")]
    NoRepositories,
}

/// One workspace: its repositories and what can be done with them.
#[derive(Debug, Default)]
pub struct Workspace {
    git: Option<Git>,
    /// The folder of the repositories, which also keeps the accounts.
    folder: Option<PathBuf>,
    /// How old its backups may get; without it nobody watches.
    backups: Option<BackupWatch>,
}

impl Workspace {
    /// A new, empty workspace without repositories.
    pub fn new() -> Self {
        Self::default()
    }

    /// A workspace whose repositories live in `folder`, which is made if it is missing.
    pub fn open(folder: impl Into<PathBuf>) -> Result<Self, AppError> {
        let folder = folder.into();
        let repositories = Repositories::open(&folder)?;
        Ok(Workspace { git: Some(Git { repositories, storage: None }), folder: Some(folder), backups: None })
    }

    /// A workspace whose repositories live in `folder` and whose every push is checked by `program`
    /// (`<program> hook pre-receive`) against the work's rules.
    /// The server keeps a key of its own (`.plektaro/server.key`, made the first time), with which it signs a
    /// `ref_update` for every push it accepts – in the works that added it as a key of theirs (RFC 0001, 7.3).
    pub fn open_enforcing(folder: impl Into<PathBuf>, program: impl Into<PathBuf>) -> Result<Self, AppError> {
        let folder = folder.into();
        let key = server_key_file(&folder);
        // Another instance of the server on the same folder may make it at the same time: then its key is the key.
        if !key.exists()
            && let Err(error) = new_device(&key)
            && !key.exists()
        {
            return Err(error);
        }
        let repositories = Repositories::open(&folder)?.with_hook(program)?.with_server_key(key);
        Ok(Workspace { git: Some(Git { repositories, storage: None }), folder: Some(folder), backups: None })
    }

    /// A workspace for the operator's commands on a server's `folder`: what they make there is checked by `program` as
    /// the server's own repositories are, if it checks them – it keeps a key then.
    pub fn open_beside(folder: impl Into<PathBuf>, program: impl Into<PathBuf>) -> Result<Self, AppError> {
        let folder = folder.into();
        let mut repositories = Repositories::open(&folder)?;
        if server_key_file(&folder).exists() {
            repositories = repositories.with_hook_for_new(program);
        }
        Ok(Workspace { git: Some(Git { repositories, storage: None }), folder: Some(folder), backups: None })
    }

    /// Tells the hooks which database the server's is – `url`, if it is PostgreSQL –, so that a push starts jobs.
    pub fn with_jobs(mut self, url: Option<&str>) -> Result<Self, AppError> {
        if let (Some(git), Some(folder)) = (self.git.take(), &self.folder) {
            self.git = Some(Git { repositories: git.repositories.with_hook_env(hook_env(folder, url)?), ..git });
        }
        Ok(self)
    }

    /// Holds owners to what `storage` lets them have. The operator's own commands are not held to it.
    pub fn with_storage(mut self, storage: Storage) -> Self {
        self.git = self.git.map(|git| Git { storage: Some(storage), ..git });
        self
    }

    /// The server's key, if it has one: what a work adds as a key of its own (`key_added` with the handle `work`).
    pub fn server_device(&self) -> Option<Device> {
        let file = server_key_file(self.folder.as_deref()?);
        file.exists().then(|| load_device(&file).ok()).flatten()
    }

    /// With an eye on the server's backups.
    pub fn with_backup_watch(self, backups: Option<BackupWatch>) -> Self {
        Workspace { backups, ..self }
    }

    /// Whether somebody wants to know about the backups, and then what is wrong with them.
    pub fn backup_problem(&self) -> Option<Option<String>> {
        Some(self.backups?.problem(self.folder.as_deref()?))
    }

    /// The folder of the repositories, if the workspace has one.
    pub fn folder(&self) -> Option<&Path> {
        self.folder.as_deref()
    }

    /// The repositories of this workspace – a handle that may be kept and used without the workspace, since working
    /// with Git takes time and must not hold it.
    pub fn git(&self) -> Result<Git, AppError> {
        self.git.clone().ok_or(AppError::NoRepositories)
    }
}

/// What the hooks of a server with the folder `data` are told to start jobs: the folder, and the database if it is not
/// the folder's own.
fn hook_env(data: &Path, url: Option<&str>) -> Result<Vec<(&'static str, String)>, AppError> {
    let data = std::path::absolute(data).map_err(GitError::from)?;
    let data = data.to_str().ok_or_else(|| AppError::Work("the server's folder is not UTF-8".into()))?.to_owned();
    let mut env = vec![("PLEKTARO_DATA", data)];
    env.extend(url.map(|url| ("PLEKTARO_DATABASE_URL", url.to_owned())));
    Ok(env)
}

/// After a push, as a server's post-receive hook in `repo`: starts the jobs of the commits it brought, if the server
/// told its folder. What it did, to tell the pusher.
pub async fn start_jobs(repo: &Path, changes: &[RefChange], pusher: Option<&str>) -> Result<Vec<String>, AppError> {
    let Some(data) = std::env::var_os("PLEKTARO_DATA").map(PathBuf::from) else { return Ok(Vec::new()) };
    let git = Git { repositories: Repositories::open(&data)?, storage: None };
    // `<owner>/<name>.git` in the folder.
    let part = |path: Option<&Path>| path.and_then(|p| p.file_name()).and_then(|n| n.to_str()).map(str::to_owned);
    let (Some(owner), Some(name)) = (part(repo.parent()), part(Some(repo))) else { return Ok(Vec::new()) };
    let repo = Repo::new(&owner, name.strip_suffix(".git").unwrap_or(&name))?;
    let with_file = with_jobs_file(&git, &repo, changes).await?;
    // The default branch says when jobs run by themselves – and that none does any more, once the file is gone.
    let default = git.references(&repo).await?.default.map(|branch| format!("refs/heads/{branch}"));
    let plans = changes.iter().any(|change| Some(&change.reference) == default.as_ref());
    if with_file.is_empty() && !plans {
        return Ok(Vec::new());
    }
    let url =
        database_url(&data, std::env::var("PLEKTARO_DATABASE_URL").ok()).map_err(|e| AppError::Account(e.into()))?;
    let database = Database::open(&data, url.as_deref()).await.map_err(|e| AppError::Account(e.into()))?;
    let jobs = Jobs::open(git, database, &data)?.with_limits(StorageLimits::told(&data).map_err(GitError::from)?);
    if plans {
        jobs.plan(&repo, changes, pusher).await?;
    }
    jobs.start_pushed(&repo, with_file, pusher).await
}

/// A branch or tag that a push moved, the commit it now names, and the one it named before.
#[derive(Debug, Clone)]
struct Moved {
    reference: String,
    commit: String,
    before: Option<String>,
}

/// The branches and tags a push moved to a commit that names jobs.
async fn with_jobs_file(git: &Git, repo: &Repo, changes: &[RefChange]) -> Result<Vec<Moved>, AppError> {
    let moved = |c: &&RefChange| {
        (c.reference.starts_with("refs/heads/") || c.reference.starts_with("refs/tags/"))
            && !c.new.bytes().all(|b| b == b'0')
    };
    let mut with_file = Vec::new();
    for change in changes.iter().filter(moved) {
        // A tag may be an object of its own; what it names is the commit.
        let Some(commit) = git.resolve(repo, &change.new).await? else { continue };
        if git.content(repo, &commit, ci::CI_FILE).await?.is_some() {
            let before = Some(change.old.clone()).filter(|old| !old.bytes().all(|b| b == b'0'));
            with_file.push(Moved { reference: change.reference.clone(), commit, before });
        }
    }
    Ok(with_file)
}

/// Runs work on files and `git` that blocks, beside the server's tasks.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, AppError> + Send + 'static,
) -> Result<T, AppError> {
    tokio::task::spawn_blocking(work).await.map_err(|e| AppError::Work(format!("a task failed: {e}")))?
}

/// The repositories of a workspace: making and listing them, and serving Git's protocol.
#[derive(Debug, Clone)]
pub struct Git {
    repositories: Repositories,
    /// What the owners may have; without it, anything.
    storage: Option<Storage>,
}

impl Git {
    /// How many bytes `owner` may still have; none: any number.
    pub async fn room(&self, owner: &str) -> Result<Option<u64>, AppError> {
        match &self.storage {
            Some(storage) => storage.room(owner).await,
            None => Ok(None),
        }
    }

    /// Refuses `size` more bytes for `owner` if that is more than they may have.
    pub async fn room_for(&self, owner: &str, size: u64) -> Result<(), AppError> {
        match &self.storage {
            Some(storage) => storage.check(owner, size).await,
            None => Ok(()),
        }
    }

    /// Makes an empty repository.
    pub async fn create_repo(&self, owner: &str, name: &str) -> Result<Repo, AppError> {
        let repo = Repo::new(owner, name)?;
        self.room_for(owner, 0).await?;
        self.repositories.create(&repo).await?;
        Ok(repo)
    }

    /// Every repository, ordered by owner and name.
    pub fn repos(&self) -> Result<Vec<Repo>, AppError> {
        let mut repos = self.repositories.list().map_err(GitError::from)?;
        repos.retain(|repo| !self.repositories.unsettled(repo));
        Ok(repos)
    }

    /// The references and capabilities of a service, for a client's first request.
    pub async fn advertise(
        &self,
        owner: &str,
        name: &str,
        service: Service,
        protocol: Option<&str>,
    ) -> Result<Vec<u8>, AppError> {
        Ok(self.repositories.advertise(&Repo::new(owner, name)?, service, protocol).await?)
    }

    /// Runs a service on a client's request and gives its answer as it comes. Who may ask is the caller's to check
    /// ([`may`]); `pusher` is the account that asks, for the server's `ref_update`s.
    #[allow(clippy::too_many_arguments, reason = "each is one part of the request")]
    pub async fn serve(
        &self,
        owner: &str,
        name: &str,
        service: Service,
        protocol: Option<&str>,
        pusher: Option<&str>,
        request: impl AsyncRead + Send + Unpin + 'static,
        gzip: bool,
    ) -> Result<plektaro_git::Answer, AppError> {
        let mut repositories = self.repositories.clone();
        if let (Service::ReceivePack, Some(storage)) = (service, &self.storage) {
            repositories = repositories.with_push_max(storage.push(owner).await?);
        }
        Ok(repositories.serve(&Repo::new(owner, name)?, service, protocol, pusher, request, gzip).await?)
    }

    /// The branches and tags of a repository. Who may read it is the caller's to check, here and below.
    pub async fn references(&self, repo: &Repo) -> Result<browse::References, AppError> {
        Ok(self.repositories.references(repo).await?)
    }

    /// The commit a branch, a tag or a full object id names, if any.
    pub async fn resolve(&self, repo: &Repo, revision: &str) -> Result<Option<String>, AppError> {
        Ok(self.repositories.resolve(repo, revision).await?)
    }

    /// The folder or file at `path` of a commit, if there is one.
    pub async fn content(&self, repo: &Repo, commit: &str, path: &str) -> Result<Option<browse::Content>, AppError> {
        Ok(self.repositories.content(repo, commit, path).await?)
    }

    /// A file of a commit as it comes, and its size.
    pub async fn raw(&self, repo: &Repo, commit: &str, path: &str) -> Result<Option<(u64, Output)>, AppError> {
        Ok(self.repositories.raw(repo, commit, path).await?)
    }

    /// The files at a commit as a `.tar.gz`, as it comes, all below the folder `folder`.
    pub async fn archive(&self, repo: &Repo, commit: &str, folder: &str) -> Result<Output, AppError> {
        Ok(self.repositories.archive(repo, commit, folder).await?)
    }

    /// A page of the history from a commit, of the whole tree or of a path.
    pub async fn commits(
        &self,
        repo: &Repo,
        commit: &str,
        path: &str,
        skip: usize,
        limit: usize,
    ) -> Result<Vec<browse::Commit>, AppError> {
        Ok(self.repositories.commits(repo, commit, path, skip, limit).await?)
    }

    /// The commits whose ids begin with `short`, 7 digits or more.
    pub async fn commits_called(&self, repo: &Repo, short: &str) -> Result<Vec<String>, AppError> {
        Ok(self.repositories.commits_called(repo, short).await?)
    }

    /// One commit, if the repository has it.
    pub async fn commit(&self, repo: &Repo, id: &str) -> Result<Option<browse::Commit>, AppError> {
        Ok(self.repositories.commit(repo, id).await?)
    }

    /// The commit a branch stands at, if there is such a branch.
    pub async fn branch(&self, repo: &Repo, name: &str) -> Result<Option<String>, AppError> {
        Ok(self.repositories.branch(repo, name).await?)
    }

    /// The log of a repository's work as it is now, replayed against its rules.
    pub async fn work(&self, repo: &Repo) -> Result<LocalWork, AppError> {
        let path = self.repositories.find(repo)?;
        blocking(move || LocalWork::open(path)).await
    }

    /// The refs of a repository the rules of its work care for and its log does not account for ([`unconfirmed`]), and
    /// whether it uses SHA-1, so that nothing in it can be verified. Neither without a work.
    pub async fn unconfirmed(&self, repo: &Repo) -> Result<(Vec<Unconfirmed>, bool), AppError> {
        let path = self.repositories.find(repo)?;
        blocking(move || {
            let work = LocalWork::open(path)?;
            if work.work().is_none() {
                return Ok((Vec::new(), false));
            }
            Ok((unconfirmed(&work)?, !plektaro_git::log::is_sha256(work.repo())?))
        })
        .await
    }

    /// Adds a record signed elsewhere – a person's device, such as a browser's key – to a repository's log, if the
    /// work takes it and `check` agrees ([`work::add_record`]).
    pub async fn add_record(
        &self,
        repo: &Repo,
        record: Vec<u8>,
        check: impl Fn(&Verifier, &str, &Payload) -> Result<(), String> + Send + 'static,
    ) -> Result<Taken, AppError> {
        let path = self.repositories.find(repo)?;
        blocking(move || work::add_record(&path, &record, check)).await
    }

    /// The works whose logs have events dated ahead of the clock here, each with what that means. Reads all logs.
    pub fn dated_ahead(&self) -> Result<Vec<String>, AppError> {
        work::dated_ahead(&self.repositories)
    }

    /// Signs an event with the server's key into a repository's log, if the work takes it from the server. Its id.
    pub async fn server_sign(&self, repo: &Repo, payload: Payload) -> Result<String, AppError> {
        let path = self.repositories.find(repo)?;
        let Some(key) = self.repositories.server_key().map(Path::to_owned) else {
            return Err(AppError::Record("this server has no key".into()));
        };
        blocking(move || work::server_sign(&path, &mut load_device(&key)?, &payload)).await
    }

    /// The best common ancestor of two commits.
    pub async fn merge_base(&self, repo: &Repo, a: &str, b: &str) -> Result<Option<String>, AppError> {
        Ok(self.repositories.merge_base(repo, a, b).await?)
    }

    /// The commits of `head` that `base` lacks (at most a page), and how many in all.
    pub async fn between(&self, repo: &Repo, base: &str, head: &str) -> Result<(Vec<browse::Commit>, usize), AppError> {
        Ok(self.repositories.between(repo, base, head).await?)
    }

    /// Whether `head` merges into `base` without conflicts.
    pub async fn mergeable(&self, repo: &Repo, base: &str, head: &str) -> Result<merge::Mergeable, AppError> {
        Ok(self.repositories.mergeable(repo, base, head).await?)
    }

    /// Brings `head` into the branch `branch` (at `base`) and moves it by a push that the work's rules check as one
    /// of `pusher` – with `proposal`, as the merge of that proposal of the log. The branch's new commit.
    #[allow(clippy::too_many_arguments, reason = "each is one part of the merge")]
    pub async fn merge(
        &self,
        repo: &Repo,
        branch: &str,
        base: &str,
        head: &str,
        method: merge::Method,
        message: &str,
        who: &merge::Identity,
        pusher: Option<&str>,
        proposal: Option<&str>,
    ) -> Result<String, AppError> {
        Ok(self.repositories.merge(repo, branch, base, head, method, message, who, pusher, proposal).await?)
    }

    /// What changed from one commit to another (from nothing, if `from` is none).
    pub async fn diff(&self, repo: &Repo, from: Option<&str>, to: &str) -> Result<browse::Diff, AppError> {
        Ok(self.repositories.diff(repo, from, to).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn repositories_need_a_folder_and_valid_names() {
        assert!(matches!(Workspace::new().git(), Err(AppError::NoRepositories)));
        let folder = std::env::temp_dir().join(format!("plektaro-service-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let git = Workspace::open(&folder).unwrap().git().unwrap();
        assert!(matches!(git.create_repo("Ada", "notes").await, Err(AppError::Name(_))));
        let repo = git.create_repo("ada", "notes").await.unwrap();
        assert_eq!(git.repos().unwrap(), vec![repo]);
        assert!(matches!(git.create_repo("ada", "notes").await, Err(AppError::Git(GitError::Exists(..)))));
    }
    /// Runs git in `dir` without the user's configuration.
    fn git(dir: &Path, args: &[&str], input: Option<&[u8]>) -> String {
        use std::io::Write;
        let mut child = std::process::Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.org"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input.unwrap_or_default()).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn a_work_is_verified_from_its_git_repository() {
        use plektaro_core::{
            events::{Founder, Payload, Verdict},
            log::Device,
        };
        use plektaro_git::log::{LOG_REF, append_log};

        let repo = std::env::temp_dir().join(format!("plektaro-service-work-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "--object-format=sha256"], None);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "Release"], None);
        let commit = format!("git:{}", git(&repo, &["rev-parse", "HEAD"], None));

        let rules = serde_json::json!({
            "rules": {"group": "maintainers", "threshold": 2},
            "members": {"group": "maintainers"},
            "groups": {"maintainers": ["ada", "lin"], "release": ["ada", "lin", "sam"], "ops": ["kim", "lin"]},
            "protect": [{"refs": "refs/tags/v*", "push": {"group": "release", "threshold": 2}}],
            "environment": [{"name": "production", "commits": "refs/tags/v*",
                             "approvals": {"group": "ops"}, "valid_for": "PT1H"}]
        });
        let (mut ada, lin) = (Device::from_seed([1; 32]), Device::from_seed([2; 32]));
        let (mut sam, mut kim, mut runner) =
            (Device::from_seed([3; 32]), Device::from_seed([4; 32]), Device::from_seed([5; 32]));
        let founder =
            |handle: &str, d: &Device| Founder { handle: handle.into(), device: "laptop".into(), public: d.public() };
        let mut log = WorkLog::new();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        let mut at = now - 60_000;
        let mut write = |device: &mut Device, log: &mut WorkLog, payload: Payload| {
            at += 1_000;
            device.write(log, at, &payload).unwrap()
        };
        let genesis = Payload::Work {
            name: "notes".into(),
            founders: vec![founder("ada", &ada), founder("lin", &lin)],
            rules: serde_json::from_value(rules).unwrap(),
        };
        write(&mut ada, &mut log, genesis);
        for handle in ["sam", "kim"] {
            write(&mut ada, &mut log, Payload::Person { handle: handle.into(), name: None, groups: None });
        }
        for (handle, public) in [("sam", sam.public()), ("kim", kim.public()), ("work", runner.public())] {
            write(&mut ada, &mut log, Payload::KeyAdded { handle: handle.into(), device: "d".into(), public });
        }
        // The first half of the log in one commit, the rest in a second.
        let files: Vec<_> = log.files().collect();
        let first = append_log(&repo, None, &files[..3], "First").unwrap();
        assert!(first.is_some());
        let review = Payload::Review { proposal: None, head: commit.clone(), verdict: Verdict::Approve, text: None };
        write(&mut ada, &mut log, review);
        let tag = Payload::RefUpdate {
            reference: "refs/tags/v1.0.0".into(),
            from: None,
            to: Some(commit.clone()),
            by: None,
            proposal: None,
        };
        write(&mut sam, &mut log, tag);
        let request = Payload::DeploymentRequest {
            environment: "production".into(),
            commit: commit.clone(),
            run: None,
            by: Some("sam".into()),
            results: Vec::new(),
        };
        let request = write(&mut runner, &mut log, request);
        write(&mut kim, &mut log, Payload::Approval { request: request.to_string(), expires: None });
        let files: Vec<_> = log.files().collect();
        let second = append_log(&repo, first.as_deref(), &files, "Second").unwrap();
        assert!(second.is_some());
        assert!(append_log(&repo, second.as_deref(), &files, "Nothing new").unwrap().is_none());
        // What was made on top of an older log is not added to a newer one.
        assert!(append_log(&repo, first.as_deref(), &files, "Too late").is_err());
        git(&repo, &["tag", "v1.0.0", "HEAD"], None);

        let work = LocalWork::open(&repo).unwrap();
        assert_eq!(work.work().unwrap().1, "notes");
        assert_eq!(work.verify_log().outcome, Outcome::Valid, "{:?}", work.verify_log().reasons);
        assert_eq!(work.verify_ref("refs/tags/v1.0.0").unwrap().outcome, Outcome::Valid);
        let deploy = work.verify_deploy(&request.to_string(), now).unwrap();
        assert_eq!(deploy.outcome, Outcome::Valid, "{:?}", deploy.reasons);
        assert!(matches!(work.verify_deploy("x", now), Err(AppError::Id(_))));

        // The tag moved by hand: no allowed move put it there.
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "Later"], None);
        git(&repo, &["tag", "-f", "v1.0.0", "HEAD"], None);
        assert_eq!(LocalWork::open(&repo).unwrap().verify_ref("refs/tags/v1.0.0").unwrap().outcome, Outcome::Invalid);

        // A commit of the log that changes a file is refused, even if the file is changed back to valid bytes later.
        let (path, _) = &files[0];
        let index = repo.join(".git/test-index");
        let index = index.to_str().unwrap();
        let blob = git(&repo, &["hash-object", "-w", "--stdin"], Some(b"{}"));
        let with_index = |args: &[&str]| {
            let mut full = vec!["-c", "core.quotepath=off"];
            full.extend_from_slice(args);
            full.iter().map(|a| a.to_string()).collect::<Vec<_>>()
        };
        let run = |args: Vec<String>| {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let output = std::process::Command::new("git")
                .args(&args)
                .current_dir(&repo)
                .env("GIT_INDEX_FILE", index)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_AUTHOR_NAME", "x")
                .env("GIT_AUTHOR_EMAIL", "x@x")
                .env("GIT_COMMITTER_NAME", "x")
                .env("GIT_COMMITTER_EMAIL", "x@x")
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        run(with_index(&["read-tree", LOG_REF]));
        run(with_index(&["update-index", "--cacheinfo", &format!("100644,{blob},{path}")]));
        let tree = run(with_index(&["write-tree"]));
        let head = git(&repo, &["rev-parse", LOG_REF], None);
        let rewrite = run(with_index(&["commit-tree", &tree, "-p", &head, "-m", "Rewrite"]));
        git(&repo, &["update-ref", LOG_REF, &rewrite], None);
        let answer = LocalWork::open(&repo).unwrap().verify_log();
        assert_eq!(answer.outcome, Outcome::Invalid);
        assert!(
            answer.reasons.iter().any(|r| r.contains(path.as_str()) && r.contains("changed or removed")),
            "{:?}",
            answer.reasons
        );
    }
}
