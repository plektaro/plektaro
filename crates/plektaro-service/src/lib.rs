// SPDX-License-Identifier: AGPL-3.0-or-later
//! The workspace of plektaro: every command and query. The terminal interface, the API and the command line work
//! through it only – never with the store, the repositories or the domain on their own.

use std::path::{Path, PathBuf};

use plektaro_core::{DomainError, Item, NameError, Repo, title};
use plektaro_git::Repositories;
pub use plektaro_git::{GitError, Service};
pub use plektaro_sdk::verify::{Answer, Outcome};
use plektaro_sdk::{
    log::{WorkLog, id_of_path},
    verify::Verifier,
};
use plektaro_store::{Store, StoreError};
use tokio::{io::AsyncRead, process::ChildStdout};

/// Why a command did not happen.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// What was asked is not valid.
    #[error(transparent)]
    Invalid(#[from] DomainError),
    /// A name that is not valid.
    #[error(transparent)]
    Name(#[from] NameError),
    /// The store.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// A repository.
    #[error(transparent)]
    Git(#[from] GitError),
    /// Not the id of an event, `sha256:` and 64 hexadecimal digits.
    #[error("not an event id: {0:?}")]
    Id(String),
    /// This workspace keeps no repositories.
    #[error("this workspace has no folder for repositories")]
    NoRepositories,
}

/// One workspace: the data and what can be done with it.
#[derive(Debug, Default)]
pub struct Workspace {
    store: Store,
    git: Option<Git>,
}

impl Workspace {
    /// A new, empty workspace without repositories.
    pub fn new() -> Self {
        Self::default()
    }

    /// A workspace whose repositories live in `folder`, which is made if it is missing.
    pub fn open(folder: impl Into<PathBuf>) -> Result<Self, AppError> {
        let repositories = Repositories::open(folder)?;
        Ok(Workspace { store: Store::new(), git: Some(Git { repositories }) })
    }

    /// Adds an item.
    pub fn add_item(&mut self, text: &str) -> Result<Item, AppError> {
        Ok(self.store.insert(title(text)?))
    }

    /// Removes an item.
    pub fn remove_item(&mut self, id: u64) -> Result<Item, AppError> {
        Ok(self.store.remove(id)?)
    }

    /// Every item.
    pub fn items(&self) -> &[Item] {
        self.store.items()
    }

    /// The repositories of this workspace – a handle that may be kept and used without the workspace, since working
    /// with Git takes time and must not hold it.
    pub fn git(&self) -> Result<Git, AppError> {
        self.git.clone().ok_or(AppError::NoRepositories)
    }
}

/// The repositories of a workspace: making and listing them, and serving Git's protocol.
#[derive(Debug, Clone)]
pub struct Git {
    repositories: Repositories,
}

impl Git {
    /// Makes an empty repository.
    pub async fn create_repo(&self, owner: &str, name: &str) -> Result<Repo, AppError> {
        let repo = Repo::new(owner, name)?;
        self.repositories.create(&repo).await?;
        Ok(repo)
    }

    /// Every repository, ordered by owner and name.
    pub fn repos(&self) -> Result<Vec<Repo>, AppError> {
        Ok(self.repositories.list().map_err(GitError::from)?)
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

    /// Runs a service on a client's request and gives its answer as it comes. OPEN: who may push – until there is a
    /// login, the API listens on the device itself only.
    pub async fn serve(
        &self,
        owner: &str,
        name: &str,
        service: Service,
        protocol: Option<&str>,
        request: impl AsyncRead + Send + Unpin + 'static,
        gzip: bool,
    ) -> Result<ChildStdout, AppError> {
        Ok(self.repositories.serve(&Repo::new(owner, name)?, service, protocol, request, gzip).await?)
    }
}

/// The log of a work in a Git repository on this device (`refs/plektaro/log`), replayed against its rules – what
/// `plk verify` answers from.
#[derive(Debug)]
pub struct LocalWork {
    repo: PathBuf,
    verifier: Verifier,
    /// Files of the log that are not records, or not the record their name says.
    unreadable: Vec<String>,
    /// Files a commit of the log changed or removed.
    rewritten: Vec<String>,
}

impl LocalWork {
    /// Reads the log of the repository at `repo` (a work tree or a bare repository).
    pub fn open(repo: impl Into<PathBuf>) -> Result<Self, AppError> {
        let repo = repo.into();
        let mut log = WorkLog::new();
        let mut unreadable = Vec::new();
        for (path, content) in plektaro_git::log::log_files(&repo)? {
            match (id_of_path(&path), log.insert(&content)) {
                (Some(expected), Ok((id, _))) if expected == id => {}
                (_, Err(error)) => unreadable.push(format!("{path}: {error}")),
                (_, Ok(_)) => unreadable.push(format!("{path}: not where the record's id puts it")),
            }
        }
        let rewritten = plektaro_git::log::log_rewrites(&repo)?;
        Ok(LocalWork { verifier: Verifier::new(&log), repo, unreadable, rewritten })
    }

    /// The work's id and name, if the log has its genesis.
    pub fn work(&self) -> Option<(String, String)> {
        self.verifier.work().map(|(id, name)| (id.to_string(), name.to_owned()))
    }

    /// What the verifier does not check yet.
    pub fn unchecked(&self) -> &'static [&'static str] {
        self.verifier.unchecked()
    }

    /// `plk verify log`.
    pub fn verify_log(&self) -> Answer {
        let mut answer = self.verifier.log();
        let broken: Vec<String> = self
            .unreadable
            .iter()
            .cloned()
            .chain(self.rewritten.iter().map(|path| format!("{path}: changed or removed by a commit of the log")))
            .collect();
        if !broken.is_empty() {
            answer.outcome = Outcome::Invalid;
            answer.reasons.splice(0..0, broken);
        }
        answer
    }

    /// `plk verify ref <ref>`, against where the ref stands in the repository.
    pub fn verify_ref(&self, reference: &str) -> Result<Answer, AppError> {
        let current = plektaro_git::log::ref_value(&self.repo, reference)?;
        Ok(self.verifier.reference(reference, current.as_deref()))
    }

    /// `plk verify deploy --request <id>`, at `now_ms` – milliseconds since 1970-01-01 UTC.
    pub fn verify_deploy(&self, request: &str, now_ms: u64) -> Result<Answer, AppError> {
        let id = request.parse().map_err(|_| AppError::Id(request.to_owned()))?;
        Ok(self.verifier.deploy(&id, now_ms))
    }

    /// Where the repository is.
    pub fn repo(&self) -> &Path {
        &self.repo
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_are_added_and_removed() {
        let mut workspace = Workspace::new();
        let item = workspace.add_item(" bread ").unwrap();
        assert_eq!(item.title, "bread");
        assert!(matches!(workspace.add_item(""), Err(AppError::Invalid(DomainError::EmptyTitle))));
        assert_eq!(workspace.remove_item(item.id).unwrap(), item);
        assert!(matches!(workspace.remove_item(item.id), Err(AppError::Store(StoreError::NotFound(_)))));
        assert!(workspace.items().is_empty());
    }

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
        use plektaro_git::log::{LOG_REF, append_log};
        use plektaro_sdk::{
            events::{Founder, Payload, Verdict},
            log::Device,
        };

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
        assert!(append_log(&repo, &files[..3], "First").unwrap().is_some());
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
        };
        let request = write(&mut runner, &mut log, request);
        write(&mut kim, &mut log, Payload::Approval { request: request.to_string(), expires: None });
        let files: Vec<_> = log.files().collect();
        assert!(append_log(&repo, &files, "Second").unwrap().is_some());
        assert!(append_log(&repo, &files, "Nothing new").unwrap().is_none());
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
