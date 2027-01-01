// SPDX-License-Identifier: AGPL-3.0-or-later
//! Jobs: what a push starts (`.plektaro/ci.toml`, [`crate::ci`]), which of them may run, and the secrets of environments
//! (RFC 0002).
//!
//! What may run goes to kernoid's queue (KPR 0018), which hands it to runners – `plektaro runner` or `kernoid-runner` –,
//! keeps their leases and logs, and tries again. Here is what it does not know: what a job needs, its approval, its
//! secrets. A job that is `ready` in this table has one in the queue ([`JobRow::seen`] says how it stands).
//!
//! A job that deploys waits: the server signs a `deployment_request` for it into the work's log, and hands it – with
//! the environment's secrets – to a runner only if the verifier says at that moment that the deployment may go ahead
//! (RFC 0001, 9). Nothing else decides that, and nothing else gives secrets out. How it ended is signed as `deployed`.
//! The files other jobs built for it are named in the request, so an approval is of these.
//!
//! Who may do what is the caller's to check.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use kernoid_codec::base64::STANDARD;
use kernoid_crypt::{
    seal::{self, Key},
    secret,
};
use kernoid_platform::jobs::{
    Claimed, JobView, Queue, QueueError,
    kernoid_jobs::{Backoff, NewJob, State},
    runner::{Handed, Registration},
};
use plektaro_core::Repo;
use plektaro_core::events::{Outcome as DeployOutcome, Payload, Run as CiRun};
use plektaro_git::{
    GitError,
    browse::Content,
    log::{log_head, ref_value},
};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    AppError, Git, Moved, StorageLimits,
    accounts::now,
    blobs::BlobError,
    blocking,
    ci::{self, CI_FILE, Event, JobSpec, SHARED_FILE, Shared, SharedFiles, job_of},
    database::{Database, with_pool},
    keep_merged, load_device, pushes, with_jobs_file,
    work::{LocalWork, RefChange, record_noted, sign_taken},
};

/// What a runner's token starts with.
pub const RUNNER_TOKEN: &str = "plr_";
/// What the token of a running job starts with, with which it reads its repository.
pub const JOB_TOKEN: &str = "plj_";
/// How long a job is a runner's without a sign of life.
pub const LEASE: Duration = Duration::from_secs(30);
/// How often a job without an environment is handed out at most, if its runners stop.
const ATTEMPTS: u32 = 3;
/// The largest secret, in bytes.
const SECRET_MAX: usize = 48 << 10;
/// How long a job waits for its approval, in milliseconds: 30 days.
const WAIT_MAX: i64 = 30 * 24 * 3600 * 1000;

/// How often the server looks for pushes that were left undone.
const CATCH_UP_EVERY: Duration = Duration::from_secs(60);
/// After what time a push whose hooks are not through counts as left undone.
const LEFT_UNDONE: Duration = Duration::from_secs(120);

/// Why something about jobs did not happen.
#[derive(Debug, thiserror::Error)]
pub enum JobError {
    /// There is no such thing.
    #[error("no {0}")]
    NotFound(String),
    /// What was given is not valid.
    #[error("{0}")]
    Invalid(String),
    /// As many runs of an owner are not over as the server allows.
    #[error("{0} has {1} runs that are not over, as many as the server allows: let some end, or stop them")]
    Full(String, u64),
    /// The key that seals the secrets.
    #[error("the server's key for secrets: {0}")]
    Key(String),
    /// The database.
    #[error("the database: {0}")]
    Database(#[from] sqlx::Error),
    /// The queue's tables.
    #[error("the queue: {0}")]
    Queue(QueueError),
    /// The store of the results.
    #[error("the store of results: {0}")]
    Blob(BlobError),
}

fn failed(error: sqlx::Error) -> AppError {
    JobError::from(error).into()
}

fn queue_failed(error: QueueError) -> AppError {
    match error {
        QueueError::Invalid(why) => JobError::Invalid(why),
        QueueError::NotFound => JobError::NotFound("such runner".into()),
        error => JobError::Queue(error),
    }
    .into()
}

/// Where a job stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    /// Jobs it needs are not done yet.
    Blocked,
    /// Its deployment is not approved yet.
    Waiting,
    /// It waits for a runner.
    Ready,
    /// A runner runs it.
    Running,
    /// It ended well.
    Done,
    /// It did not.
    Failed,
    /// Someone stopped it.
    Cancelled,
    /// A job it needs did not end well.
    Skipped,
}

impl JobState {
    const ALL: [(JobState, &'static str); 8] = [
        (JobState::Blocked, "blocked"),
        (JobState::Waiting, "waiting"),
        (JobState::Ready, "ready"),
        (JobState::Running, "running"),
        (JobState::Done, "done"),
        (JobState::Failed, "failed"),
        (JobState::Cancelled, "cancelled"),
        (JobState::Skipped, "skipped"),
    ];

    /// How the database and the API write it.
    pub fn as_str(self) -> &'static str {
        Self::ALL.iter().find(|(state, _)| *state == self).expect("every state has a name").1
    }

    fn parse(text: &str) -> Result<Self, sqlx::Error> {
        let found = Self::ALL.iter().find(|(_, name)| *name == text);
        found.map(|(state, _)| *state).ok_or_else(|| sqlx::Error::Decode(format!("not a state: {text}").into()))
    }

    /// Whether it is over.
    pub fn over(self) -> bool {
        matches!(self, JobState::Done | JobState::Failed | JobState::Cancelled | JobState::Skipped)
    }
}

/// A job of a run.
#[derive(Debug, Clone)]
pub struct Job {
    /// Its id.
    pub id: String,
    /// Its name in the file.
    pub title: String,
    /// The environment it deploys to.
    pub environment: Option<String>,
    /// Where it stands.
    pub state: JobState,
    /// Its `deployment_request` in the work's log.
    pub request: Option<String>,
    /// Why it did not end well.
    pub error: Option<String>,
    /// When a runner took it, and when it ended, in milliseconds since 1970.
    pub started: Option<i64>,
    pub finished: Option<i64>,
    /// The files it built, if it ended well.
    pub results: Vec<JobResult>,
    /// The job of another repository that says what it runs.
    pub shared: Option<Shared>,
}

/// What started a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Started {
    /// A push. It moved the ref from this commit, if there was one.
    Push { before: Option<String> },
    /// A pull request.
    Pull(PullOf),
    /// The time of a cron expression.
    Schedule(String),
    /// A person, who started this job.
    Manual(String),
}

impl Started {
    fn as_str(&self) -> &'static str {
        match self {
            Started::Push { .. } => "push",
            Started::Pull(_) => "pull",
            Started::Schedule(_) => "schedule",
            Started::Manual(_) => "manual",
        }
    }

    fn event<'a>(&'a self, reference: &'a str) -> Event<'a> {
        match self {
            Started::Push { .. } => Event::Push(reference),
            Started::Pull(pull) => Event::Pull(&pull.base),
            Started::Schedule(cron) => Event::Schedule(cron),
            Started::Manual(job) => Event::Manual { job, reference },
        }
    }
}

/// The pull request a run is of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullOf {
    /// Its number.
    pub number: i64,
    /// The full name of the ref it is to be brought into.
    pub base: String,
}

/// The jobs something started.
#[derive(Debug, Clone)]
pub struct JobRun {
    /// Its number in the repository.
    pub number: i64,
    /// The ref that was pushed; the branch of a pull request.
    pub reference: String,
    /// What started it.
    pub started: Started,
    /// Whether it was stopped as its branch had moved on.
    pub superseded: bool,
    /// The commit.
    pub commit: String,
    /// Who pushed or started it; of a schedule, whose push brought the commit.
    pub by: Option<String>,
    /// Why it has no jobs, if the file is wrong.
    pub error: Option<String>,
    /// When, in milliseconds since 1970.
    pub created: i64,
    /// Its jobs, each after those it needs.
    pub jobs: Vec<Job>,
}

/// A line of a job's log.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct JobLine {
    /// Its place: it grows, over the attempts of the job too.
    pub seq: i64,
    /// When the server got it, in milliseconds since 1970.
    pub at: i64,
    /// `stdout`, `stderr`, or `event` for what the runner says itself.
    pub stream: String,
    /// The line.
    pub line: String,
}

/// What lets runners in, and those that use it.
#[derive(Debug, Clone)]
pub struct RunnerToken {
    /// Its id.
    pub id: String,
    /// What it is called.
    pub title: String,
    /// Whether it gets only jobs that deploy.
    pub deployments: bool,
    /// When it was made, in milliseconds since 1970.
    pub created: i64,
    /// The runners that registered with it.
    pub runners: Vec<RunnerInfo>,
}

/// A runner.
#[derive(Debug, Clone)]
pub struct RunnerInfo {
    /// Its name.
    pub name: String,
    /// What it offers.
    pub capabilities: Vec<String>,
    /// How it runs jobs: `process`, `container`.
    pub kinds: Vec<String>,
    /// When it last asked for a job, in milliseconds since 1970.
    pub last_seen: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct JobRow {
    id: String,
    owner: String,
    name: String,
    run: i64,
    title: String,
    spec: String,
    environment: Option<String>,
    state: String,
    request: Option<String>,
    error: Option<String>,
    attempts: i64,
    queue_job: Option<String>,
    said_done: i64,
    created: i64,
    started: Option<i64>,
    finished: Option<i64>,
}

impl JobRow {
    fn repo(&self) -> Result<Repo, AppError> {
        Ok(Repo::new(&self.owner, &self.name)?)
    }

    fn state(&self) -> Result<JobState, AppError> {
        JobState::parse(&self.state).map_err(failed)
    }

    fn spec(&self) -> Result<JobSpec, AppError> {
        serde_json::from_str(&self.spec).map_err(|e| JobError::Invalid(format!("the job {}: {e}", self.id)).into())
    }

    /// Its job in the queue, if it is there.
    fn queued(&self) -> Option<Uuid> {
        self.queue_job.as_ref().and_then(|id| id.parse().ok())
    }

    /// The row as its job in the queue stands.
    fn seen(mut self, job: Option<&JobView>) -> Self {
        let Some(job) = job else {
            return JobRow { state: "failed".into(), error: Some("the queue no longer has it".into()), ..self };
        };
        // Counted from 1: 0 is none.
        let attempt = |number: i64| number > 0 && number == i64::from(job.attempts);
        let state = match job.state {
            // Claimed, but not handed out yet: it may still go back to waiting.
            State::Running if attempt(self.attempts) => JobState::Running,
            State::Ready | State::Running => JobState::Ready,
            State::Done => JobState::Done,
            State::Failed => JobState::Failed,
            // Someone stopped it as it ended well: that it did counts.
            State::Cancelled if attempt(self.said_done) => JobState::Done,
            State::Cancelled => JobState::Cancelled,
        };
        if state == JobState::Ready {
            self.started = None;
        }
        self.error = job.last_error.clone().filter(|_| state == JobState::Failed);
        self.finished = job.finished_at.map(|at| at.as_millisecond());
        self.state = state.as_str().into();
        self
    }

    fn job(self, results: Vec<JobResult>) -> Result<Job, AppError> {
        Ok(Job {
            shared: self.spec()?.shared,
            state: self.state()?,
            id: self.id,
            title: self.title,
            environment: self.environment,
            request: self.request,
            error: self.error,
            started: self.started,
            finished: self.finished,
            results,
        })
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct RunRow {
    number: i64,
    reference: String,
    commit_id: String,
    by_handle: Option<String>,
    error: Option<String>,
    created: i64,
    pull: Option<i64>,
    base: Option<String>,
    superseded: bool,
    event: String,
    selected: Option<String>,
    before: Option<String>,
}

impl RunRow {
    fn started(&self) -> Started {
        let selected = || self.selected.clone().unwrap_or_default();
        match (self.pull, &self.base) {
            (Some(number), Some(base)) => Started::Pull(PullOf { number, base: base.clone() }),
            _ if self.event == "schedule" => Started::Schedule(selected()),
            _ if self.event == "manual" => Started::Manual(selected()),
            _ => Started::Push { before: self.before.clone() },
        }
    }
}

/// The columns of a [`RunRow`], before the rest of a query.
macro_rules! select_runs {
    ($rest:literal) => {
        concat!(
            "SELECT number, reference, commit_id, by_handle, error, created, pull, base, superseded, event, selected, ",
            "before FROM plektaro_runs ",
            $rest
        )
    };
}

/// The columns of a [`JobRow`], before the rest of a query.
macro_rules! select_jobs {
    ($rest:literal) => {
        concat!(
            "SELECT id, owner, name, run, title, spec, environment, state, request, error, attempts, queue_job, ",
            "said_done, created, started, finished FROM plektaro_jobs ",
            $rest
        )
    };
}

/// Runs a statement and gives the number of rows it changed.
macro_rules! change {
    ($database:expr, $sql:expr $(, $value:expr)* $(,)?) => {
        with_pool!($database, pool => sqlx::query($sql)$(.bind($value))*.execute(pool).await
            .map(|done| done.rows_affected()).map_err(failed))
    };
}

mod logs;
mod pulls;
mod results;
mod schedules;
use pulls::DuePull;
pub use results::JobResult;
use results::Kept;
use schedules::Due;

/// What a run is started for that was noted before: of several instances of the server, one starts it.
enum Claim<'a> {
    Schedule(&'a Due),
    Pull(&'a DuePull),
}

/// How many tokens an owner has that are for approved deployments only.
const APART: &str = "SELECT COUNT(*) FROM plektaro_runner_tokens WHERE owner = $1 AND deployments = $2";

/// Whether a runner was given a job.
#[derive(Debug, PartialEq)]
enum Given {
    Yes,
    /// Someone stopped it, or it has another job of the queue.
    Over,
    /// It is for a runner for deployments alone.
    Apart,
}

fn hash(token: &str) -> String {
    secret::lookup_hash(token).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn new_token(prefix: &str) -> Result<String, AppError> {
    let token = secret::token().map_err(|_| JobError::Key("no randomness".into()))?;
    Ok(format!("{prefix}{token}"))
}

/// The key that seals secrets, in the server's folder: `.plektaro/secrets.key`, made the first time. It is not in the
/// database, so that a copy of that alone gives no secret away.
fn sealing_key(data: &Path) -> Result<Key, AppError> {
    let file = data.join(".plektaro").join("secrets.key");
    if !file.exists() {
        // Written as a device's key is: whole or not at all, never over one that is there – and another instance's, if
        // that was first.
        let made = crate::new_device(&file);
        if !file.exists() {
            made?;
        }
    }
    let text = std::fs::read_to_string(&file).map_err(|e| JobError::Key(format!("{}: {e}", file.display())))?;
    Ok(Key::from_hex(&text).map_err(|_| JobError::Key(format!("{} holds no key", file.display())))?)
}

/// The jobs of a server's repositories, cheap to clone.
#[derive(Clone)]
pub struct Jobs {
    git: Git,
    database: Database,
    queue: Queue,
    sealing: Arc<Key>,
    /// Where runners and people reach the server.
    url: Arc<OnceLock<String>>,
    /// The log's head when a repository's waiting jobs were last checked: an approval moves it.
    checked: Arc<Mutex<HashMap<Repo, Option<String>>>>,
    /// Told when there is something to look after.
    news: Arc<tokio::sync::Notify>,
    stopping: CancellationToken,
    /// Where the results of jobs are; none if this one is not for that, as in a hook.
    results: Option<Kept>,
    limits: StorageLimits,
}

impl std::fmt::Debug for Jobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jobs").field("url", &self.url).finish_non_exhaustive()
    }
}

impl Jobs {
    /// The jobs of the repositories of `git`, a server with the folder `data`, in `database`.
    pub fn open(git: Git, database: Database, data: &Path) -> Result<Self, AppError> {
        // A job its runner gave back is another's soon.
        let backoff = Backoff { base: Duration::from_secs(1), ..Backoff::default() };
        Ok(Jobs {
            git,
            queue: Queue::new(database.db()).with_backoff(backoff),
            database,
            sealing: Arc::new(sealing_key(data)?),
            url: Arc::default(),
            checked: Arc::default(),
            news: Arc::default(),
            stopping: CancellationToken::new(),
            results: None,
            limits: StorageLimits::default(),
        })
    }

    /// With limits for the runs and logs of each owner.
    pub fn with_limits(self, limits: StorageLimits) -> Self {
        Jobs { limits, ..self }
    }

    /// How many runs of an owner may be not over, for the database: without a limit more than there can be.
    fn most_runs(&self) -> i64 {
        match self.limits.runs {
            0 => i64::MAX,
            most => i64::try_from(most).unwrap_or(i64::MAX),
        }
    }

    /// Whether as many runs of `owner` are not over as may be.
    async fn is_full(&self, owner: &str) -> Result<bool, AppError> {
        if self.open_runs(owner).await? < self.most_runs() {
            return Ok(false);
        }
        // A job is over, and everyone is told so, as soon as the queue says it: its run takes no place any more, also if
        // that is not noted here yet.
        self.settle_ended(owner).await?;
        Ok(self.open_runs(owner).await? >= self.most_runs())
    }

    async fn open_runs(&self, owner: &str) -> Result<i64, AppError> {
        with_pool!(&self.database, pool => {
            sqlx::query_scalar("SELECT COUNT(*) FROM plektaro_open_runs WHERE owner = $1")
                .bind(owner).fetch_one(pool).await.map_err(failed)
        })
    }

    /// Ends the jobs of `owner` that are over in the queue.
    async fn settle_ended(&self, owner: &str) -> Result<(), AppError> {
        let ended: Vec<JobRow> = with_pool!(&self.database, pool => {
            sqlx::query_as(select_jobs!(
                "WHERE owner = $1 AND state = 'ready' AND queue_job IS NOT NULL AND queue_job NOT IN
                     (SELECT CAST(id AS TEXT) FROM queue_jobs WHERE state IN ('ready', 'running'))
                 ORDER BY created, run, position"
            ))
            .bind(owner).fetch_all(pool).await.map_err(failed)?
        });
        for job in ended {
            // What goes wrong with one job keeps no other from its end.
            if let Err(error) = self.settle(job).await {
                eprintln!("plektaro: jobs: {error}");
            }
        }
        Ok(())
    }

    /// Where runners and people reach the server – once; what it was told first stays.
    pub fn set_url(&self, url: &str) {
        let _ = self.url.set(url.trim_end_matches('/').to_owned());
    }

    fn url(&self) -> &str {
        self.url.get().map_or("", String::as_str)
    }

    /// The queue the runners' routes serve ([`Self::hand_over`] completes its jobs).
    pub fn queue(&self) -> &Queue {
        &self.queue
    }

    /// The server stops: runners that wait for a job are sent away.
    pub fn stop(&self) {
        self.stopping.cancel();
    }

    /// Cancelled when the server stops.
    pub fn stopping(&self) -> CancellationToken {
        self.stopping.clone()
    }

    /// Starts the jobs of a commit that `reference` was moved to by `by`. The run's number, if the commit has a file
    /// with jobs for that ref – or one that is wrong, which the run then says.
    pub async fn start(
        &self,
        repo: &Repo,
        reference: &str,
        commit: &str,
        by: Option<&str>,
        before: Option<&str>,
    ) -> Result<Option<i64>, AppError> {
        let started = Started::Push { before: before.map(str::to_owned) };
        self.start_for(repo, reference, commit, by, &started, None).await
    }

    /// Starts a job – all its variants, or one – at the branch or tag `reference`, the default branch if there is none,
    /// for `by`. With it runs what it needs.
    pub async fn start_job(
        &self,
        repo: &Repo,
        job: &str,
        reference: Option<&str>,
        by: Option<&str>,
    ) -> Result<i64, AppError> {
        let (reference, commit) = self.at(repo, reference).await?;
        let started = self.start_for(repo, &reference, &commit, by, &Started::Manual(job.into()), None).await?;
        let none = || format!("no job {job} that a person may start at {reference}: its `on` names \"manual\"");
        started.ok_or_else(|| JobError::Invalid(none()).into())
    }

    /// The full name of a branch or tag – the default branch, if none is given –, its commit, and the jobs a person may
    /// start there.
    pub async fn startable(
        &self,
        repo: &Repo,
        reference: Option<&str>,
    ) -> Result<(String, String, Vec<String>), AppError> {
        let (reference, commit) = self.at(repo, reference).await?;
        let jobs = self.jobs_file(repo, &commit).await?.and_then(Result::ok).unwrap_or_default();
        let jobs = ci::startable(&jobs, &reference);
        Ok((reference, commit, jobs))
    }

    /// A branch or tag by its name or full name, and its commit.
    async fn at(&self, repo: &Repo, reference: Option<&str>) -> Result<(String, String), AppError> {
        let found = self.git.references(repo).await?;
        let name = match reference.map(str::to_owned).or(found.default) {
            Some(name) => name,
            None => return Err(JobError::NotFound("default branch".into()).into()),
        };
        let of = |full: &str, of: &[plektaro_git::browse::Reference]| {
            let short = name.strip_prefix(full).unwrap_or(&name);
            of.iter().find(|r| r.name == short).map(|r| (format!("{full}{}", r.name), r.commit.clone()))
        };
        let (heads, tags) = ("refs/heads/", "refs/tags/");
        let branch = if name.starts_with(tags) { None } else { of(heads, &found.branches) };
        let tag = if name.starts_with(heads) { None } else { of(tags, &found.tags) };
        branch.or(tag).ok_or_else(|| JobError::NotFound(format!("branch or tag {name}")).into())
    }

    /// The file with the jobs at a commit, if it has one; an error, if it is none that can be read.
    async fn jobs_file(&self, repo: &Repo, commit: &str) -> Result<Option<Result<String, String>>, AppError> {
        Ok(match self.git.content(repo, commit, CI_FILE).await? {
            Some(Content::Blob(blob)) => {
                let text = blob.content.and_then(|bytes| String::from_utf8(bytes).ok());
                Some(text.ok_or_else(|| format!("{CI_FILE} is too large or no text")))
            }
            _ => None,
        })
    }

    /// The jobs of other repositories that a file of `repo` uses. One that is private is there only for those of the same
    /// owner – and for others as if it were not.
    async fn shared(&self, repo: &Repo, text: &str) -> Result<SharedFiles, AppError> {
        let mut files = SharedFiles::new();
        for (repository, commit) in ci::uses(text) {
            let found = self.shared_file(repo, &repository, &commit).await?;
            files.insert((repository, commit), found);
        }
        Ok(files)
    }

    async fn shared_file(&self, repo: &Repo, of: &str, commit: &str) -> Result<Result<String, String>, AppError> {
        if commit.len() != 64 || !commit.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Ok(Err(
                "commit is the full id of one in a repository with SHA-256: 64 digits, no branch or tag".into()
            ));
        }
        let none = || Ok(Err("there is no such commit here in a repository that may be used".to_owned()));
        let Some(other) = of.split_once('/').and_then(|(owner, name)| Repo::new(owner, name).ok()) else {
            return none();
        };
        if self.git.repositories.find(&other).is_err() {
            return none();
        }
        let private: Option<bool> = with_pool!(&self.database, pool => {
            sqlx::query_scalar("SELECT private FROM plektaro_repos WHERE owner = $1 AND name = $2")
                .bind(&other.owner).bind(&other.name).fetch_optional(pool).await.map_err(failed)?
        });
        if private == Some(true) && other.owner != repo.owner {
            return none();
        }
        if self.git.resolve(&other, commit).await?.as_deref() != Some(commit) {
            return none();
        }
        Ok(match self.git.content(&other, commit, SHARED_FILE).await? {
            Some(Content::Blob(blob)) => {
                let text = blob.content.and_then(|bytes| String::from_utf8(bytes).ok());
                text.ok_or_else(|| format!("{SHARED_FILE} is too large or no text"))
            }
            _ => Err(format!("it has no {SHARED_FILE}")),
        })
    }

    /// Stops the runs of a branch that are of a commit it no longer stands at. Not those of a push that deploy, nor of
    /// a push to the default branch or one the rules protect: what was there stays worth knowing. Nothing is signed of
    /// their jobs, as the same commit may be on another branch, where its result counts.
    pub async fn supersede(&self, repo: &Repo, reference: &str) -> Result<(), AppError> {
        let Some(branch) = reference.strip_prefix("refs/heads/") else { return Ok(()) };
        // As it stands now, not as this push left it: of two pushes, the earlier may come here last.
        let Some(tip) = self.git.branch(repo, branch).await? else { return Ok(()) };
        let old: Vec<(i64, Option<i64>)> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT r.number, r.pull FROM plektaro_runs r
                 WHERE r.owner = $1 AND r.name = $2 AND r.reference = $3 AND r.commit_id <> $4
                 AND EXISTS (SELECT 1 FROM plektaro_jobs j WHERE j.owner = r.owner AND j.name = r.name
                     AND j.run = r.number AND j.state NOT IN ('done', 'failed', 'cancelled', 'skipped'))
                 AND NOT EXISTS (SELECT 1 FROM plektaro_jobs j WHERE j.owner = r.owner AND j.name = r.name
                     AND j.run = r.number AND j.environment IS NOT NULL)
                 ORDER BY r.number",
            )
            .bind(&repo.owner).bind(&repo.name).bind(reference).bind(&tip).fetch_all(pool).await.map_err(failed)?
        });
        if old.is_empty() {
            return Ok(());
        }
        let kept = self.git.references(repo).await?.default.as_deref() == Some(branch)
            || self.git.work(repo).await?.verifier().rules().is_some_and(|(_, r)| r.protection(reference).is_some());
        for (number, pull) in old {
            if kept && pull.is_none() {
                continue;
            }
            // First, so that no round signs how they ended.
            change!(
                &self.database,
                "UPDATE plektaro_jobs SET checked = $4 WHERE owner = $1 AND name = $2 AND run = $3
                 AND state NOT IN ('done', 'failed', 'cancelled', 'skipped')",
                &repo.owner,
                &repo.name,
                number,
                true
            )?;
            change!(
                &self.database,
                "UPDATE plektaro_runs SET superseded = $4 WHERE owner = $1 AND name = $2 AND number = $3",
                &repo.owner,
                &repo.name,
                number,
                true
            )?;
            self.cancel(repo, number).await?;
        }
        Ok(())
    }

    /// After a push: starts the jobs of each branch or tag and the commit it now names, those of the pull requests that
    /// bring it, and stops what the push made pointless. What it did, to tell the pusher.
    pub(crate) async fn start_pushed(
        &self,
        repo: &Repo,
        moved: Vec<Moved>,
        pusher: Option<&str>,
    ) -> Result<Vec<String>, AppError> {
        let last = self.last_run(repo).await?;
        // First of all: whatever happens here, the server's rounds start what is noted.
        for head in moved.iter().filter_map(|moved| moved.reference.strip_prefix("refs/heads/")) {
            self.note_pulls(repo, head, pusher).await?;
        }
        self.start_noted(repo, moved, pusher, last).await
    }

    /// The rest of [`Self::start_pushed`], once the pull requests are noted; `last` was the last run before. From here on
    /// a round of the server may start some of them first: the pusher is told of these, too.
    async fn start_noted(
        &self,
        repo: &Repo,
        mut moved: Vec<Moved>,
        pusher: Option<&str>,
        last: i64,
    ) -> Result<Vec<String>, AppError> {
        let mut done = Vec::new();
        if moved.len() > 20 {
            done.push("jobs start for the first 20 refs of a push only, and those of all its pull requests".into());
            moved.truncate(20);
        }
        for Moved { reference, commit, before } in moved {
            // First, so that the runs of the commit before leave room for the new ones.
            self.supersede(repo, &reference).await?;
            let mut started = Vec::new();
            if let Some(run) = self.start(repo, &reference, &commit, pusher, before.as_deref()).await? {
                started.push((run, reference.clone()));
            }
            let mut left = 0;
            if let Some(head) = reference.strip_prefix("refs/heads/") {
                self.start_due_pulls_of(repo, head).await?;
                left = self.pulls_left(repo, head).await?;
                for (pull, run) in self.pull_runs_since(repo, &reference, &commit, last).await? {
                    started.push((run, format!("pull request #{pull}")));
                }
            }
            for (run, of) in started {
                done.push(match self.run(repo, run).await?.error {
                    Some(why) => format!("NO JOBS for {of}, see run {run}: {}", why.trim()),
                    None => format!("run {run} of the jobs for {of}"),
                });
            }
            if left > 0 {
                done.push(format!("{left} more pull requests of {reference} get their runs as others are over"));
            }
        }
        Ok(done)
    }

    /// Finishes what pushes left undone more than `after` ago, as the server or the machine stopped before their
    /// post-receive hook was through ([`crate::pushes`]): records their moves in the work's log, and starts the jobs of
    /// the branches and tags that still stand where such a push brought them.
    pub async fn catch_up(&self, after: Duration) -> Result<(), AppError> {
        for repo in self.git.repos()? {
            // What goes wrong with one repository keeps no other waiting.
            if let Err(error) = self.catch_up_in(&repo, after).await {
                eprintln!("plektaro: pushes of {}/{}: {error}", repo.owner, repo.name);
            }
        }
        Ok(())
    }

    async fn catch_up_in(&self, repo: &Repo, after: Duration) -> Result<(), AppError> {
        let path = self.git.repositories.find(repo)?;
        let mut left = pushes::noted(&path).map_err(GitError::from)?;
        left.retain(|noted| noted.age >= after);
        if left.is_empty() {
            return Ok(());
        }
        let key = self.git.repositories.server_key().map(Path::to_owned);
        let changes: Vec<RefChange> = left.iter().flat_map(|n| n.push.changes.clone()).collect();
        let at = path.clone();
        blocking(move || {
            if let Some(key) = key {
                record_noted(&at, &mut load_device(&key)?)?;
            }
            keep_merged(&at, &changes)
        })
        .await?;
        for noted in left {
            let mut stands = Vec::new();
            for change in &noted.push.changes {
                let now = ref_value(&path, &change.reference)?;
                if now.as_deref().and_then(|now| now.strip_prefix("git:")) == Some(change.new.as_str()) {
                    stands.push(change.clone());
                }
            }
            self.plan(repo, &stands, noted.push.by.pusher.as_deref()).await?;
            let mut moved = Vec::new();
            for of in with_jobs_file(&self.git, repo, &stands).await? {
                // Its hook may have come that far.
                let had: i64 = with_pool!(&self.database, pool => {
                    sqlx::query_scalar(
                        "SELECT COUNT(*) FROM plektaro_runs WHERE owner = $1 AND name = $2 AND reference = $3
                         AND commit_id = $4 AND event = 'push' AND created >= $5",
                    )
                    .bind(&repo.owner).bind(&repo.name).bind(&of.reference).bind(&of.commit).bind(noted.at)
                    .fetch_one(pool).await.map_err(failed)?
                });
                if had == 0 {
                    moved.push(of);
                }
            }
            self.start_pushed(repo, moved, noted.push.by.pusher.as_deref()).await?;
            std::fs::remove_file(&noted.file).map_err(GitError::from)?;
            eprintln!("plektaro: finished a push to {}/{} that was left undone", repo.owner, repo.name);
        }
        Ok(())
    }

    async fn start_for(
        &self,
        repo: &Repo,
        reference: &str,
        commit: &str,
        by: Option<&str>,
        started: &Started,
        claim: Option<Claim<'_>>,
    ) -> Result<Option<i64>, AppError> {
        let Some(text) = self.jobs_file(repo, commit).await? else { return Ok(None) };
        let shared = match &text {
            Ok(text) => self.shared(repo, text).await?,
            Err(_) => SharedFiles::new(),
        };
        let jobs = |event| text.as_ref().map_err(Clone::clone).and_then(|text| ci::jobs(text, event, &shared));
        // The run of the push says already what is wrong with the file.
        if matches!(started, Started::Pull(_)) && jobs(Event::Push(reference)).is_err() {
            return Ok(None);
        }
        let (jobs, error) = match jobs(started.event(reference)) {
            Ok(jobs) if jobs.is_empty() => return Ok(None),
            Ok(jobs) => (jobs, None),
            Err(why) if matches!(started, Started::Manual(_) | Started::Schedule(_)) => {
                return Err(JobError::Invalid(why).into());
            }
            Err(why) => (Vec::new(), Some(why)),
        };
        let (jobs, error) = match jobs.is_empty() || !self.is_full(&repo.owner).await? {
            true => (jobs, error),
            false => {
                let full = JobError::Full(repo.owner.clone(), self.limits.runs);
                // Of a push, the run says so, and can be started again; the others are still to start, or a person is told.
                match started {
                    Started::Push { .. } => (Vec::new(), Some(full.to_string())),
                    _ => return Err(full.into()),
                }
            }
        };
        let (pull, selected, before) = match started {
            Started::Push { before } => (None, None, before.as_ref()),
            Started::Pull(pull) => (Some(pull), None, None),
            Started::Schedule(of) | Started::Manual(of) => (None, Some(of), None),
        };
        let at = now();
        let mut rows = Vec::new();
        for (title, spec) in jobs {
            let state = match (&spec.needs[..], &spec.environment) {
                ([], None) => JobState::Ready,
                ([], Some(_)) => JobState::Waiting,
                _ => JobState::Blocked,
            };
            let text = serde_json::to_string(&spec).map_err(|e| JobError::Invalid(e.to_string()))?;
            rows.push((uuid::Uuid::now_v7().to_string(), title, text, spec.environment, state.as_str()));
        }
        let made: Result<Option<i64>, sqlx::Error> = with_pool!(&self.database, pool => {
            async {
                let mut tx = pool.begin().await?;
                // Of several instances of the server, one starts what is due – and if it stops before the run is
                // there, it is still due.
                let mine = match &claim {
                    Some(Claim::Schedule(due)) => sqlx::query(
                        "UPDATE plektaro_schedules SET next = $5 WHERE owner = $1 AND name = $2 AND cron = $3 AND next = $4",
                    )
                    .bind(&repo.owner).bind(&repo.name).bind(&due.cron).bind(due.at).bind(due.next)
                    .execute(&mut *tx).await?.rows_affected(),
                    Some(Claim::Pull(due)) => sqlx::query(
                        "UPDATE plektaro_pulls SET run_due = NULL
                         WHERE owner = $1 AND name = $2 AND number = $3 AND run_due = $4",
                    )
                    .bind(&repo.owner).bind(&repo.name).bind(due.number).bind(due.run_due)
                    .execute(&mut *tx).await?.rows_affected(),
                    None => 1,
                };
                if mine == 0 {
                    tx.rollback().await?;
                    return Ok(None);
                }
                // A server that ran open has repositories that are not in the database yet: they are public.
                sqlx::query(
                    "INSERT INTO plektaro_repos (owner, name, private, created) VALUES ($1, $2, $3, $4)
                     ON CONFLICT (owner, name) DO NOTHING",
                )
                .bind(&repo.owner).bind(&repo.name).bind(false).bind(at).execute(&mut *tx).await?;
                let number: i64 = sqlx::query_scalar(
                    "UPDATE plektaro_repos SET next_run = next_run + 1 WHERE owner = $1 AND name = $2
                     RETURNING next_run - 1",
                )
                .bind(&repo.owner).bind(&repo.name).fetch_one(&mut *tx).await?;
                sqlx::query(
                    "INSERT INTO plektaro_runs (owner, name, number, reference, commit_id, by_handle, error, created, pull, base,
                         event, selected, before)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
                )
                .bind(&repo.owner).bind(&repo.name).bind(number).bind(reference).bind(commit).bind(by)
                .bind(&error).bind(at).bind(pull.map(|p| p.number)).bind(pull.map(|p| &p.base))
                .bind(started.as_str()).bind(selected).bind(before).execute(&mut *tx).await?;
                for (position, (id, title, spec, environment, state)) in rows.iter().enumerate() {
                    sqlx::query(
                        "INSERT INTO plektaro_jobs (id, owner, name, run, position, title, spec, environment, state, created,
                             log_size)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 0)",
                    )
                    .bind(id).bind(&repo.owner).bind(&repo.name).bind(number).bind(position as i64).bind(title)
                    .bind(spec).bind(environment).bind(*state).bind(at).execute(&mut *tx).await?;
                }
                tx.commit().await?;
                Ok(Some(number))
            }.await
        });
        let Some(number) = made.map_err(failed)? else { return Ok(None) };
        self.queue_up(self.jobs_of(repo, number).await?).await?;
        Ok(Some(number))
    }

    /// Adds those of the jobs to the queue that are ready and not there yet.
    async fn queue_up(&self, jobs: Vec<JobRow>) -> Result<(), AppError> {
        for job in jobs {
            if job.state()? != JobState::Ready || job.queue_job.is_some() {
                continue;
            }
            let spec = job.spec()?;
            let accounts = self.takers(&job).await?;
            // What it runs is said as it is handed out. How far a deployment got no one knows: it has one attempt.
            let new = NewJob::new(spec.kind(), json!({"job": &job.id}))
                .requires(&spec.requires)
                .accounts(accounts)
                .max_attempts(if job.environment.is_some() { 1 } else { ATTEMPTS });
            let added: Result<(), QueueError> = with_pool!(&self.database, pool => {
                async {
                    let mut tx = pool.begin().await?;
                    let added = self.queue.add(&mut tx, new).await?;
                    // Of several instances that see it ready, one adds it.
                    let mine = sqlx::query(
                        "UPDATE plektaro_jobs SET queue_job = $2, attempts = 0, said_done = 0
                         WHERE id = $1 AND state = 'ready' AND queue_job IS NULL",
                    )
                    .bind(&job.id).bind(added.id.to_string()).execute(&mut *tx).await?;
                    match mine.rows_affected() {
                        0 => tx.rollback().await?,
                        _ => tx.commit().await?,
                    }
                    Ok(())
                }.await
            });
            added.map_err(queue_failed)?;
        }
        Ok(())
    }

    /// The accounts whose runners may take a job. An owner with a token for deployments alone keeps them apart: every
    /// job on another runner can read that runner's token, and must not get them with it.
    async fn takers(&self, job: &JobRow) -> Result<Vec<String>, AppError> {
        let apart = job.environment.is_some() && self.deploys_apart(&job.owner).await?;
        let mut accounts = if apart { Vec::new() } else { vec![account(&job.owner, false)] };
        if job.environment.is_some() {
            accounts.push(account(&job.owner, true));
        }
        Ok(accounts)
    }

    /// A deployment that waits for other runners than those that may take it now – the owner's first token for
    /// deployments alone was made since, or the last one removed – waits for these instead.
    async fn bind_anew(&self, job: JobRow) -> Result<(), AppError> {
        let (Some(_), Some(id)) = (&job.environment, job.queued()) else { return Ok(()) };
        let Some(found) = self.queue.job(id).await.map_err(queue_failed)? else { return Ok(()) };
        if found.state != State::Ready || found.accounts.as_ref() == Some(&self.takers(&job).await?) {
            return Ok(());
        }
        self.queue_again(job, id).await
    }

    /// Puts another job into the queue in place of `queued`, for those that may take it now – unless a runner has it
    /// already, or someone stopped it.
    async fn queue_again(&self, job: JobRow, queued: Uuid) -> Result<(), AppError> {
        // From here on `queued` is nobody's: a runner that takes it is refused.
        let free = change!(
            &self.database,
            "UPDATE plektaro_jobs SET queue_job = NULL
             WHERE id = $1 AND queue_job = $2 AND state = 'ready' AND token_hash IS NULL",
            &job.id,
            queued.to_string()
        )?;
        if free == 0 {
            return Ok(());
        }
        self.queue.cancel(queued).await.map_err(queue_failed)?;
        self.queue_up(vec![JobRow { queue_job: None, ..job }]).await
    }

    /// The runs of a repository, newest first, at most 50; only those of `commit`, if given.
    pub async fn runs(&self, repo: &Repo, commit: Option<&str>) -> Result<Vec<JobRun>, AppError> {
        let rows: Vec<RunRow> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                select_runs!(
                "WHERE owner = $1 AND name = $2 AND ($3 IS NULL OR commit_id = $3) ORDER BY number DESC LIMIT 50"
            ))
            .bind(&repo.owner).bind(&repo.name).bind(commit).fetch_all(pool).await.map_err(failed)?
        });
        let mut runs = Vec::new();
        for row in rows {
            runs.push(self.with_jobs(repo, row).await?);
        }
        Ok(runs)
    }

    /// A run.
    pub async fn run(&self, repo: &Repo, number: i64) -> Result<JobRun, AppError> {
        let row: Option<RunRow> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                select_runs!("WHERE owner = $1 AND name = $2 AND number = $3"))
            .bind(&repo.owner).bind(&repo.name).bind(number).fetch_optional(pool).await.map_err(failed)?
        });
        let row = row.ok_or_else(|| JobError::NotFound(format!("run {number}")))?;
        self.with_jobs(repo, row).await
    }

    async fn with_jobs(&self, repo: &Repo, row: RunRow) -> Result<JobRun, AppError> {
        let mut jobs = Vec::new();
        for job in self.jobs_of(repo, row.number).await? {
            jobs.push(self.look(job).await?);
        }
        let mut results = self.results_of(repo, row.number).await?;
        let jobs = jobs.into_iter().map(|job| {
            let built = results.remove(&job.id).unwrap_or_default();
            job.job(built)
        });
        Ok(JobRun {
            started: row.started(),
            number: row.number,
            reference: row.reference,
            superseded: row.superseded,
            commit: row.commit_id,
            by: row.by_handle,
            error: row.error,
            created: row.created,
            jobs: jobs.collect::<Result<_, _>>()?,
        })
    }

    /// A job as it stands, in the queue too.
    async fn look(&self, job: JobRow) -> Result<JobRow, AppError> {
        match job.queued() {
            Some(id) if job.state()? == JobState::Ready => {
                let found = self.queue.job(id).await.map_err(queue_failed)?;
                Ok(job.seen(found.as_ref()))
            }
            _ => Ok(job),
        }
    }

    async fn jobs_of(&self, repo: &Repo, run: i64) -> Result<Vec<JobRow>, AppError> {
        with_pool!(&self.database, pool => {
            sqlx::query_as(select_jobs!("WHERE owner = $1 AND name = $2 AND run = $3 ORDER BY position"))
                .bind(&repo.owner).bind(&repo.name).bind(run).fetch_all(pool).await.map_err(failed)
        })
    }

    /// The lines of a job's log after the line `after`, at most 2000.
    pub async fn log(&self, repo: &Repo, run: i64, title: &str, after: i64) -> Result<Vec<JobLine>, AppError> {
        let of: Option<(Option<String>, bool, Option<i64>)> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT queue_job, log_removed, finished FROM plektaro_jobs WHERE owner = $1 AND name = $2 AND run = $3 AND title = $4",
            )
            .bind(&repo.owner).bind(&repo.name).bind(run).bind(title).fetch_optional(pool).await.map_err(failed)?
        });
        if let Some((_, true, finished)) = of {
            return Ok(if after < 1 { vec![logs::removed(finished.unwrap_or_default())] } else { Vec::new() });
        }
        if let Some(id) = of.and_then(|(id, ..)| id).and_then(|id| id.parse().ok()) {
            let lines = self.queue.logs(id, after, 2000).await.map_err(queue_failed)?;
            let line = |line: kernoid_platform::jobs::runner::LogView| JobLine {
                seq: line.seq,
                at: line.at.as_millisecond(),
                stream: line.stream,
                line: line.text,
            };
            return Ok(lines.into_iter().map(line).collect());
        }
        // One from before the queue was kernoid's.
        with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT l.seq, l.at, l.stream, l.line FROM plektaro_job_logs l JOIN plektaro_jobs j ON j.id = l.job
                 WHERE j.owner = $1 AND j.name = $2 AND j.run = $3 AND j.title = $4 AND l.seq > $5
                 ORDER BY l.seq LIMIT 2000",
            )
            .bind(&repo.owner).bind(&repo.name).bind(run).bind(title).bind(after).fetch_all(pool).await.map_err(failed)
        })
    }

    /// Starts the jobs of a run's commit again, as a new run of `by`'s: a deployment needs its approval anew.
    pub async fn again(&self, repo: &Repo, number: i64, by: Option<&str>) -> Result<i64, AppError> {
        let run = self.run(repo, number).await?;
        if run.jobs.iter().any(|job| !job.state.over()) {
            return Err(JobError::Invalid(format!("run {number} is not over")).into());
        }
        let started = self.start_for(repo, &run.reference, &run.commit, by, &run.started, None).await?;
        started.ok_or_else(|| JobError::Invalid("the commit starts no jobs".into()).into())
    }

    /// The jobs of other repositories that ran, or will, in the runs that asked for deployments, by the
    /// `deployment_request` of each.
    pub async fn shared_of(&self, repo: &Repo) -> Result<HashMap<String, BTreeSet<Shared>>, AppError> {
        let rows: Vec<(String, String)> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT j.request, o.spec FROM plektaro_jobs j
                 JOIN plektaro_jobs o ON o.owner = j.owner AND o.name = j.name AND o.run = j.run
                 WHERE j.owner = $1 AND j.name = $2 AND j.request IS NOT NULL AND o.spec LIKE '%\"use\":%'",
            )
            .bind(&repo.owner).bind(&repo.name).fetch_all(pool).await.map_err(failed)?
        });
        let mut found: HashMap<String, BTreeSet<Shared>> = HashMap::new();
        for (request, spec) in rows {
            let spec: JobSpec = serde_json::from_str(&spec).map_err(|e| JobError::Invalid(e.to_string()))?;
            found.entry(request).or_default().extend(spec.shared);
        }
        Ok(found)
    }

    /// Stops a run: what waits is cancelled, what runs is told to stop.
    pub async fn cancel(&self, repo: &Repo, number: i64) -> Result<JobRun, AppError> {
        self.run(repo, number).await?;
        // What no runner was given ends here, whichever job of the queue it has at the moment.
        change!(
            &self.database,
            "UPDATE plektaro_jobs SET state = 'cancelled', finished = $4 WHERE owner = $1 AND name = $2 AND run = $3
             AND (state IN ('blocked', 'waiting') OR (state = 'ready' AND token_hash IS NULL))",
            &repo.owner,
            &repo.name,
            number,
            now()
        )?;
        for job in self.jobs_of(repo, number).await? {
            if let (JobState::Ready | JobState::Cancelled, Some(id)) = (job.state()?, job.queued()) {
                self.queue.cancel(id).await.map_err(queue_failed)?;
                self.settle(job).await?;
            }
        }
        self.news.notify_one();
        self.run(repo, number).await
    }

    // The secrets of environments.

    fn sealed_for(repo: &Repo, environment: &str, title: &str) -> String {
        format!("plektaro secret\0{}\0{}\0{environment}\0{title}", repo.owner, repo.name)
    }

    /// The names of the secrets of a repository, by environment, and when each was set.
    pub async fn secrets(&self, repo: &Repo) -> Result<Vec<(String, String, i64)>, AppError> {
        with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT environment, title, updated FROM plektaro_secrets WHERE owner = $1 AND name = $2
                 ORDER BY environment, title",
            )
            .bind(&repo.owner).bind(&repo.name).fetch_all(pool).await.map_err(failed)
        })
    }

    /// Sets a secret of an environment of the rules in force; no one can read it back.
    pub async fn set_secret(&self, repo: &Repo, environment: &str, title: &str, value: &str) -> Result<(), AppError> {
        if !ci::variable(title) {
            return Err(JobError::Invalid(format!("{title:?} may not name a secret")).into());
        }
        if value.is_empty() || value.len() > SECRET_MAX || value.contains('\0') {
            return Err(JobError::Invalid("a secret has 1 to 49152 bytes, none of them NUL".into()).into());
        }
        let work = self.git.work(repo).await?;
        if !work.verifier().rules().is_some_and(|(_, rules)| rules.environment(environment).is_some()) {
            let why = format!("environment {environment:?} in the rules in force: only one with approvals has secrets");
            return Err(JobError::NotFound(why).into());
        }
        let bound = Self::sealed_for(repo, environment, title);
        let sealed = seal::seal(&self.sealing, bound.as_bytes(), value.as_bytes())
            .map_err(|_| JobError::Key("it could not be sealed".into()))?;
        change!(
            &self.database,
            "INSERT INTO plektaro_secrets (owner, name, environment, title, sealed, updated)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (owner, name, environment, title)
             DO UPDATE SET sealed = excluded.sealed, updated = excluded.updated",
            &repo.owner,
            &repo.name,
            environment,
            title,
            &sealed,
            now()
        )?;
        Ok(())
    }

    /// Forgets a secret.
    pub async fn remove_secret(&self, repo: &Repo, environment: &str, title: &str) -> Result<(), AppError> {
        let removed = change!(
            &self.database,
            "DELETE FROM plektaro_secrets WHERE owner = $1 AND name = $2 AND environment = $3 AND title = $4",
            &repo.owner,
            &repo.name,
            environment,
            title
        )?;
        match removed {
            0 => Err(JobError::NotFound(format!("secret {title} of {environment}")).into()),
            _ => Ok(()),
        }
    }

    /// The secrets a job names, opened. Only for one whose deployment the verifier has just let through.
    async fn open_secrets(&self, job: &JobRow, spec: &JobSpec) -> Result<BTreeMap<String, String>, AppError> {
        let (Some(environment), repo) = (&job.environment, job.repo()?) else { return Ok(BTreeMap::new()) };
        let mut open = BTreeMap::new();
        for title in &spec.secrets {
            let sealed: Option<Vec<u8>> = with_pool!(&self.database, pool => {
                sqlx::query_scalar(
                    "SELECT sealed FROM plektaro_secrets
                     WHERE owner = $1 AND name = $2 AND environment = $3 AND title = $4",
                )
                .bind(&repo.owner).bind(&repo.name).bind(environment).bind(title)
                .fetch_optional(pool).await.map_err(failed)?
            });
            let sealed = sealed.ok_or_else(|| JobError::NotFound(format!("secret {title} of {environment}")))?;
            let bound = Self::sealed_for(&repo, environment, title);
            let value = seal::open(&self.sealing, bound.as_bytes(), &sealed)
                .map_err(|_| JobError::Key(format!("it does not open the secret {title} of {environment}")))?;
            let value = std::str::from_utf8(&value).map_err(|_| JobError::Key("a secret is no text".into()))?;
            open.insert(title.clone(), value.to_owned());
        }
        Ok(open)
    }

    /// `text` of a job in the queue without the secrets it was given – as they were then: one may have been changed since.
    pub async fn masked(&self, job: Uuid, text: Vec<String>) -> Result<Vec<String>, AppError> {
        let found: Option<(String, Option<Vec<u8>>)> = with_pool!(&self.database, pool => {
            sqlx::query_as("SELECT id, masks FROM plektaro_jobs WHERE queue_job = $1")
                .bind(job.to_string()).fetch_optional(pool).await.map_err(failed)?
        });
        let Some((id, Some(sealed))) = found else { return Ok(text) };
        let open = seal::open(&self.sealing, masks_of(&id).as_bytes(), &sealed)
            .map_err(|_| JobError::Key("it does not open a job's secrets".into()))?;
        let secrets: Vec<String> = serde_json::from_slice(&open).map_err(|e| JobError::Key(e.to_string()))?;
        Ok(text.iter().map(|text| masked(text, &secrets)).collect())
    }

    // The runners.

    /// Makes a token for runners of the jobs of `owner`'s repositories, and gives it – the one time it is shown. With
    /// `deployments`, they get only jobs that deploy to an environment, once approved: what no one looked at never
    /// runs beside the secrets there.
    pub async fn add_runner_token(
        &self,
        owner: &str,
        title: &str,
        deployments: bool,
    ) -> Result<(RunnerToken, String), AppError> {
        let title = title.trim();
        if !(1..=100).contains(&title.chars().count()) || title.chars().any(char::is_control) {
            return Err(JobError::Invalid("a title is one line of 1 to 100 characters".into()).into());
        }
        let (id, token, created) = (uuid::Uuid::now_v7().to_string(), new_token(RUNNER_TOKEN)?, now());
        change!(
            &self.database,
            "INSERT INTO plektaro_runner_tokens (id, owner, title, hash, deployments, created)
             VALUES ($1, $2, $3, $4, $5, $6)",
            &id,
            owner,
            title,
            hash(&token),
            deployments,
            created
        )?;
        // Deployments that wait may be for its runners alone now.
        self.news.notify_one();
        Ok((RunnerToken { id, title: title.to_owned(), deployments, created, runners: Vec::new() }, token))
    }

    /// Whether `owner` has a token that is for approved deployments only.
    async fn deploys_apart(&self, owner: &str) -> Result<bool, AppError> {
        let tokens: i64 = with_pool!(&self.database, pool => {
            sqlx::query_scalar(APART).bind(owner).bind(true).fetch_one(pool).await.map_err(failed)?
        });
        Ok(tokens > 0)
    }

    /// The tokens for runners of `owner`, and the runners.
    pub async fn runner_tokens(&self, owner: &str) -> Result<Vec<RunnerToken>, AppError> {
        let tokens: Vec<(String, String, bool, i64)> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT id, title, deployments, created FROM plektaro_runner_tokens WHERE owner = $1 ORDER BY created, id",
            )
            .bind(owner).fetch_all(pool).await.map_err(failed)?
        });
        let theirs: Vec<(String, String)> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT r.id, r.token FROM plektaro_runners r JOIN plektaro_runner_tokens t ON t.id = r.token
                 WHERE t.owner = $1",
            )
            .bind(owner).fetch_all(pool).await.map_err(failed)?
        });
        let theirs: HashMap<String, String> = theirs.into_iter().collect();
        // Seen last first.
        let runners = self.queue.runners().await.map_err(queue_failed)?;
        let of = |token: &str| {
            let own = runners.iter().filter(|runner| theirs.get(&runner.id.to_string()).is_some_and(|of| of == token));
            own.map(|runner| RunnerInfo {
                name: runner.name.clone(),
                capabilities: runner.capabilities.clone(),
                kinds: runner.kinds.clone(),
                last_seen: runner.last_seen.as_millisecond(),
            })
            .collect()
        };
        Ok(tokens
            .into_iter()
            .map(|(id, title, deployments, created)| RunnerToken { runners: of(&id), id, title, deployments, created })
            .collect())
    }

    /// Removes a token of `owner`'s and its runners; what they run is lost to them.
    pub async fn remove_runner_token(&self, owner: &str, id: &str) -> Result<(), AppError> {
        let runners = self.runners_of(id).await?;
        let sql = "DELETE FROM plektaro_runner_tokens WHERE owner = $1 AND id = $2";
        if change!(&self.database, sql, owner, id)? == 0 {
            return Err(JobError::NotFound(format!("runner token {id}")).into());
        }
        for runner in runners {
            self.queue.remove_runner(runner).await.map_err(queue_failed)?;
        }
        // Deployments that waited for its runners may be for the owner's others now.
        self.news.notify_one();
        Ok(())
    }

    /// The runners that registered with a token.
    async fn runners_of(&self, token: &str) -> Result<Vec<Uuid>, AppError> {
        let ids: Vec<String> = with_pool!(&self.database, pool => {
            sqlx::query_scalar("SELECT id FROM plektaro_runners WHERE token = $1")
                .bind(token).fetch_all(pool).await.map_err(failed)?
        });
        Ok(ids.iter().filter_map(|id| id.parse().ok()).collect())
    }

    /// The id of a runner's token, if it is one, and the account it stands for in the queue: jobs are bound to it.
    pub async fn runner_token(&self, token: &str) -> Result<Option<(String, String)>, AppError> {
        if !token.starts_with(RUNNER_TOKEN) {
            return Ok(None);
        }
        let found: Option<(String, String, bool)> = with_pool!(&self.database, pool => {
            sqlx::query_as("SELECT id, owner, deployments FROM plektaro_runner_tokens WHERE hash = $1
                 AND owner NOT IN (SELECT handle FROM plektaro_blocked)")
                .bind(hash(token)).fetch_optional(pool).await.map_err(failed)?
        });
        Ok(found.map(|(id, owner, deployments)| (id, account(&owner, deployments))))
    }

    /// A runner registers with the token `token` of `account`: its id.
    pub async fn register(&self, token: &str, account: &str, runner: &Registration) -> Result<Uuid, AppError> {
        let words = |list: &[String]| list.len() <= 50 && list.iter().all(|w| (1..=100).contains(&w.len()));
        let named = (1..=100).contains(&runner.name.chars().count()) && !runner.name.chars().any(char::is_control);
        if !named || runner.version.len() > 100 || !words(&runner.capabilities) || !words(&runner.kinds) {
            return Err(JobError::Invalid("a runner has a name and short capabilities and kinds".into()).into());
        }
        // Runners started again would pile up.
        let (own, old) = (self.runners_of(token).await?, now() - 24 * 3600 * 1000);
        for before in self.queue.runners().await.map_err(queue_failed)? {
            if own.contains(&before.id) && before.last_seen.as_millisecond() < old {
                self.queue.remove_runner(before.id).await.map_err(queue_failed)?;
                change!(&self.database, "DELETE FROM plektaro_runners WHERE id = $1", before.id.to_string())?;
            }
        }
        let id = self.queue.register_runner(account, runner).await.map_err(queue_failed)?;
        change!(&self.database, "INSERT INTO plektaro_runners (id, token) VALUES ($1, $2)", id.to_string(), token)?;
        Ok(id)
    }

    /// Completes a job of the queue as a runner of the account `to` takes it: with what it runs, and the secrets of its
    /// environment. If it deploys, and the verifier does not let the deployment through now, it waits for another
    /// approval instead; if the owner keeps deployments apart now, for a runner that is for them alone.
    pub async fn hand_over(&self, claimed: &Claimed, to: &str) -> Handed {
        match self.complete(claimed, to).await {
            Ok(handed) => handed,
            Err(error) => Handed::Refuse { reason: public(&error) },
        }
    }

    async fn complete(&self, claimed: &Claimed, to: &str) -> Result<Handed, AppError> {
        let queue_job = claimed.id.to_string();
        let job = self.of_queue(claimed.id).await?;
        let refuse = |reason: &str| Ok(Handed::Refuse { reason: reason.into() });
        let Some(job) = job else { return refuse("no job of a run has it") };
        let token = new_token(JOB_TOKEN)?;
        let Some((payload, masks)) = self.hand_out(&job, &job.spec()?, &token).await? else {
            // The approval no longer holds. This job of the queue ends here; the next approval adds another.
            change!(
                &self.database,
                "UPDATE plektaro_jobs SET state = 'waiting', queue_job = NULL WHERE queue_job = $1 AND state = 'ready'",
                &queue_job
            )?;
            return refuse("its deployment is no longer approved");
        };
        match self.give(&job, claimed, to, &token, masks).await? {
            Given::Yes => Ok(Handed::With(payload)),
            Given::Over => refuse("it is over"),
            Given::Apart => {
                self.queue_again(job, claimed.id).await?;
                refuse("it is for a runner for deployments alone")
            }
        }
    }

    /// Notes that a runner of the account `to` has the job now, before it has: nothing it says is kept without looking
    /// for `masks`. A deployment is not for it if the owner has a token for deployments alone at this moment.
    async fn give(
        &self,
        job: &JobRow,
        claimed: &Claimed,
        to: &str,
        token: &str,
        masks: Option<Vec<u8>>,
    ) -> Result<Given, AppError> {
        let any = job.environment.is_none() || to == account(&job.owner, true);
        with_pool!(&self.database, pool => {
            async {
                let mut tx = pool.begin().await?;
                let given = sqlx::query(
                    "UPDATE plektaro_jobs SET token_hash = $2, masks = $3, attempts = $4, started = $5
                     WHERE queue_job = $1 AND state = 'ready'",
                )
                .bind(claimed.id.to_string()).bind(hash(token)).bind(masks).bind(i64::from(claimed.attempt))
                .bind(now()).execute(&mut *tx).await?;
                if given.rows_affected() == 0 {
                    return Ok(Given::Over);
                }
                // Asked last, and after the change, which may have waited for another: a token made meanwhile counts.
                if !any {
                    let apart: i64 = sqlx::query_scalar(APART).bind(&job.owner).bind(true).fetch_one(&mut *tx).await?;
                    if apart > 0 {
                        tx.rollback().await?;
                        return Ok(Given::Apart);
                    }
                }
                tx.commit().await?;
                Ok(Given::Yes)
            }.await
        })
        .map_err(failed)
    }

    /// What a runner is told to run – with the secrets, if the job has some, which it also gives sealed, for
    /// [`Self::masked`]. None if it deploys and the verifier does not let the deployment through, now.
    async fn hand_out(
        &self,
        job: &JobRow,
        spec: &JobSpec,
        token: &str,
    ) -> Result<Option<(serde_json::Value, Option<Vec<u8>>)>, AppError> {
        let repo = job.repo()?;
        let run = self.run(&repo, job.run).await?;
        let inputs = self.inputs(job, spec).await?;
        if let Some(environment) = &job.environment {
            let Some(request) = job.request.clone() else { return Ok(None) };
            let work = self.git.work(&repo).await?;
            // The request in the log is of this environment, commit and files: the approval is of nothing else.
            let asked = request.parse().ok().and_then(|id| work.verifier().deployment(&id));
            let same = asked.is_some_and(|d| {
                d.environment == *environment
                    && d.commit == format!("git:{}", run.commit)
                    && d.results.iter().eq(inputs.iter().map(|input| &input.built))
                    && d.result.is_none()
            });
            if !same {
                return Err(JobError::Invalid("the request in the log is not this job's".into()).into());
            }
            if !work.may_deploy(&request, now() as u64)? {
                return Ok(None);
            }
        }
        self.still_there(&inputs).await?;
        let mut env = spec.env.clone();
        let secrets = self.open_secrets(job, spec).await?;
        let mut masks = None;
        if !secrets.is_empty() {
            let values = json!(secrets.values().collect::<Vec<_>>()).to_string();
            let sealed = seal::seal(&self.sealing, masks_of(&job.id).as_bytes(), values.as_bytes())
                .map_err(|_| JobError::Key("the secrets could not be sealed".into()))?;
            masks = Some(sealed);
        }
        env.extend(secrets);
        let url = self.url();
        let basic = STANDARD.encode(format!("job:{token}"));
        for (name, value) in [
            ("PLEKTARO_REPOSITORY", format!("{}/{}", repo.owner, repo.name)),
            ("PLEKTARO_REPOSITORY_URL", format!("{url}/{}/{}.git", repo.owner, repo.name)),
            ("PLEKTARO_COMMIT", run.commit.clone()),
            ("PLEKTARO_REF", run.reference.clone()),
            ("PLEKTARO_RUN", run.number.to_string()),
            ("PLEKTARO_JOB", job.title.clone()),
            ("PLEKTARO_ENVIRONMENT", job.environment.clone().unwrap_or_default()),
            ("GIT_TERMINAL_PROMPT", "0".into()),
            // The job's token goes to this server only, and is in no file: git takes it from here. A container's
            // folder is not its user's.
            ("GIT_CONFIG_COUNT", "2".into()),
            ("GIT_CONFIG_KEY_0", format!("http.{url}/.extraHeader")),
            ("GIT_CONFIG_VALUE_0", format!("Authorization: Basic {basic}")),
            ("GIT_CONFIG_KEY_1", "safe.directory".into()),
            ("GIT_CONFIG_VALUE_1", "*".into()),
        ] {
            env.insert(name.into(), value);
        }
        if let Started::Push { before } = &run.started {
            env.insert("PLEKTARO_BEFORE".into(), before.clone().unwrap_or_default());
        }
        if let Started::Pull(pull) = &run.started {
            env.insert("PLEKTARO_PULL".into(), pull.number.to_string());
            env.insert("PLEKTARO_BASE".into(), pull.base.clone());
        }
        // Without one from its runner the job has an empty one, where git does not see it.
        let mut cache = "";
        if let Some(name) = &spec.cache {
            env.insert("PLEKTARO_CACHE_NAME".into(), name.clone());
            cache =
                "export PLEKTARO_CACHE=\"${PLEKTARO_CACHE:-$PWD/.git/plektaro-cache}\"; mkdir -p \"$PLEKTARO_CACHE\"\n";
        }
        // An imported repository may be SHA-1: the commit's id tells.
        let checkout = "format=sha256; if [ ${#PLEKTARO_COMMIT} = 40 ]; then format=sha1; fi; \
                        git init -q --object-format=$format . && git remote add origin \"$PLEKTARO_REPOSITORY_URL\" \
                        && git fetch -q --depth 1 origin \"$PLEKTARO_COMMIT\" && git checkout -q --detach FETCH_HEAD";
        let mut payload = json!({
            "command": ["sh", "-ec", format!("{checkout}\n{cache}{}", spec.run)],
            "env": env,
            "timeout_seconds": spec.timeout_seconds(),
            "results": spec.results,
        });
        if !inputs.is_empty() {
            // For `plektaro runner`, which takes it out; any other runner refuses a job with a member it does not know.
            payload["inputs"] = results::told(&inputs, token);
        }
        if let Some(image) = &spec.image {
            payload["image"] = json!(image);
            // The checkout comes over the network.
            payload["network"] = json!(true);
            payload["memory"] = json!(spec.memory);
            payload["cpus"] = json!(spec.cpus);
        }
        Ok(Some((payload, masks)))
    }

    /// A runner of `account` says that `attempt` of a job of the queue ended well – kept, as the queue calls one
    /// cancelled that someone stopped meanwhile.
    pub async fn said_done(&self, job: Uuid, account: &str, attempt: Option<u32>) -> Result<(), AppError> {
        if self.queue.runner_holding(job, account).await.map_err(queue_failed)?.is_none() {
            return Ok(());
        }
        // Only for the attempt that was handed out last.
        change!(
            &self.database,
            "UPDATE plektaro_jobs SET said_done = attempts WHERE queue_job = $1 AND state = 'ready'
             AND ($2 IS NULL OR attempts = $2)",
            job.to_string(),
            attempt.map(i64::from)
        )?;
        Ok(())
    }

    /// Looks how a job of the queue ended, once a runner said it did.
    pub async fn ended(&self, job: Uuid) -> Result<(), AppError> {
        match self.of_queue(job).await? {
            Some(row) => self.settle(row).await,
            None => Ok(()),
        }
    }

    /// The job that has a job of the queue, unless it is over.
    async fn of_queue(&self, job: Uuid) -> Result<Option<JobRow>, AppError> {
        with_pool!(&self.database, pool => {
            sqlx::query_as(select_jobs!("WHERE queue_job = $1 AND state = 'ready'"))
                .bind(job.to_string()).fetch_optional(pool).await.map_err(failed)
        })
    }

    /// Ends a job that is over in the queue, and moves on those that need it.
    async fn settle(&self, job: JobRow) -> Result<(), AppError> {
        let job = self.look(job).await?;
        if !job.state()?.over() {
            return Ok(());
        }
        // Unless it went back to waiting since, or another instance was first.
        let ended = change!(
            &self.database,
            "UPDATE plektaro_jobs SET state = $3, error = $4, finished = $5, token_hash = NULL, masks = NULL
             WHERE id = $1 AND queue_job = $2 AND state = 'ready'",
            &job.id,
            &job.queue_job,
            &job.state,
            &job.error,
            job.finished.unwrap_or_else(now)
        )?;
        if ended > 0 {
            self.advance(&job.repo()?, job.run).await?;
            self.news.notify_one();
        }
        Ok(())
    }

    /// Ends a job that is not over, and moves on those that need it.
    async fn end(&self, job: &JobRow, state: JobState, error: Option<&str>) -> Result<(), AppError> {
        change!(
            &self.database,
            "UPDATE plektaro_jobs SET state = $2, error = $3, finished = $4, token_hash = NULL, masks = NULL
             WHERE id = $1 AND state NOT IN ('done', 'failed', 'cancelled', 'skipped')",
            &job.id,
            state.as_str(),
            error,
            now()
        )?;
        self.advance(&job.repo()?, job.run).await?;
        self.news.notify_one();
        Ok(())
    }

    /// Moves on the jobs of a run whose needs are over.
    async fn advance(&self, repo: &Repo, run: i64) -> Result<(), AppError> {
        let jobs = self.jobs_of(repo, run).await?;
        let mut states: HashMap<String, JobState> = HashMap::new();
        // Each comes after those it needs.
        for job in jobs {
            let (mut state, spec) = (job.state()?, job.spec()?);
            if state == JobState::Blocked {
                let of: Vec<_> = spec.needs.iter().filter_map(|title| states.get(title)).collect();
                let next = match () {
                    _ if of.iter().all(|s| **s == JobState::Done) => match job.environment {
                        Some(_) => JobState::Waiting,
                        None => JobState::Ready,
                    },
                    _ if of.iter().any(|s| s.over() && **s != JobState::Done) => JobState::Skipped,
                    _ => JobState::Blocked,
                };
                if next != state {
                    change!(
                        &self.database,
                        "UPDATE plektaro_jobs SET state = $2, finished = $3 WHERE id = $1 AND state = 'blocked'",
                        &job.id,
                        next.as_str(),
                        next.over().then(now)
                    )?;
                    state = next;
                }
            }
            states.insert(job.title, state);
        }
        self.queue_up(self.jobs_of(repo, run).await?).await
    }

    /// The running job a token is of: the repository it may read.
    pub async fn job_token(&self, token: &str) -> Result<Option<Repo>, AppError> {
        self.running(token).await?.map(|job| job.repo()).transpose()
    }

    async fn running(&self, token: &str) -> Result<Option<JobRow>, AppError> {
        if !token.starts_with(JOB_TOKEN) {
            return Ok(None);
        }
        let job: Option<JobRow> = with_pool!(&self.database, pool => {
            sqlx::query_as(select_jobs!("WHERE token_hash = $1 AND state = 'ready'"))
                .bind(hash(token)).fetch_optional(pool).await.map_err(failed)?
        });
        let Some(job) = job else { return Ok(None) };
        let job = self.look(job).await?;
        Ok(if job.state()? == JobState::Running { Some(job) } else { None })
    }

    // What the server does by itself.

    /// Looks after the jobs until the server stops: every other second, and when there are news.
    pub async fn look_after(self) {
        let mut caught_up: Option<std::time::Instant> = None;
        while !self.stopping.is_cancelled() {
            if caught_up.is_none_or(|at| at.elapsed() >= CATCH_UP_EVERY) {
                if let Err(error) = self.catch_up(LEFT_UNDONE).await {
                    eprintln!("plektaro: pushes: {error}");
                }
                if let Err(error) = self.tidy_results().await {
                    eprintln!("plektaro: results: {error}");
                }
                if let Err(error) = self.measure_logs().await {
                    eprintln!("plektaro: logs: {error}");
                }
                caught_up = Some(std::time::Instant::now());
            }
            if let Err(error) = self.start_due().await {
                eprintln!("plektaro: schedules: {error}");
            }
            if let Err(error) = self.start_due_pulls().await {
                eprintln!("plektaro: pull requests: {error}");
            }
            if let Err(error) = self.round().await {
                eprintln!("plektaro: jobs: {error}");
            }
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(2)) => {}
                () = self.news.notified() => {}
                () = self.stopping.cancelled() => {}
            }
        }
    }

    async fn in_state(&self, state: JobState) -> Result<Vec<JobRow>, AppError> {
        with_pool!(&self.database, pool => {
            // The oldest of each owner first: many of one do not keep the others' from their turn.
            sqlx::query_as(select_jobs!(
                "WHERE id IN (SELECT id FROM (SELECT id, created,
                     ROW_NUMBER() OVER (PARTITION BY owner ORDER BY created, run, position) AS place
                     FROM plektaro_jobs WHERE state = $1) AS placed ORDER BY place, created LIMIT 1000)
                 ORDER BY created, run, position"
            ))
                .bind(state.as_str()).fetch_all(pool).await.map_err(failed)
        })
    }

    /// One round: takes back jobs of runners that went silent, moves on what waits for other jobs, asks for
    /// deployments, looks for their approvals and reports how they ended. Several instances of a server may do it at
    /// once.
    pub async fn round(&self) -> Result<(), AppError> {
        // What goes wrong with one job keeps no other waiting.
        let said = |result: Result<(), AppError>| {
            if let Err(error) = result {
                eprintln!("plektaro: jobs: {error}");
            }
        };
        self.queue.reclaim().await.map_err(queue_failed)?;
        // Usually done as a runner says so; this is for those that went silent.
        for job in self.in_state(JobState::Ready).await? {
            said(match job.queue_job {
                Some(_) => match self.settle(job.clone()).await {
                    Ok(()) => self.bind_anew(job).await,
                    failed => failed,
                },
                None => self.queue_up(vec![job]).await,
            });
        }
        // Usually done when a job ends; this is for a server that stopped in between.
        let mut blocked: Vec<_> = Vec::new();
        for job in self.in_state(JobState::Blocked).await? {
            let run = (job.repo()?, job.run);
            if !blocked.contains(&run) {
                blocked.push(run);
            }
        }
        for (repo, run) in blocked {
            said(self.advance(&repo, run).await);
        }
        let mut waiting: HashMap<Repo, Vec<JobRow>> = HashMap::new();
        for job in self.in_state(JobState::Waiting).await? {
            match &job.request {
                _ if job.created + WAIT_MAX < now() => {
                    said(self.end(&job, JobState::Failed, Some("no approval within 30 days")).await);
                }
                None => said(self.ask(&job).await),
                Some(_) => waiting.entry(job.repo()?).or_default().push(job),
            }
        }
        for (repo, jobs) in waiting {
            said(self.look_for_approvals(&repo, jobs).await);
        }
        let ended: Vec<JobRow> = with_pool!(&self.database, pool => {
            sqlx::query_as(select_jobs!(
                "WHERE request IS NOT NULL AND reported = $1 AND state IN ('done', 'failed', 'cancelled') LIMIT 100"
            ))
            .bind(false).fetch_all(pool).await.map_err(failed)?
        });
        for job in ended {
            said(self.report(&job).await);
        }
        // In the order they ended: of two results of a check, the later one counts. What could not be signed for a day,
        // as its repository is gone, is not tried any more.
        let ended: Vec<JobRow> = with_pool!(&self.database, pool => {
            sqlx::query_as(select_jobs!(
                "WHERE checked = $1 AND state IN ('done', 'failed', 'cancelled', 'skipped') AND finished > $2
                 ORDER BY finished LIMIT 100"
            ))
            .bind(false).bind(now() - 24 * 3600 * 1000).fetch_all(pool).await.map_err(failed)?
        });
        let mut asked: HashMap<Repo, BTreeSet<String>> = HashMap::new();
        for job in ended {
            said(self.report_check(&job, &mut asked).await);
        }
        Ok(())
    }

    /// Signs an event with the server's key into a work's log.
    async fn sign(
        &self,
        repo: &Repo,
        payload: Payload,
        check: impl Fn(&plektaro_core::verify::Verifier) -> Result<(), String> + Send + 'static,
    ) -> Result<String, AppError> {
        let path = self.git.repositories.find(repo)?;
        let Some(key) = self.git.repositories.server_key().map(Path::to_owned) else {
            return Err(AppError::Record("this server has no key, so it signs nothing".into()));
        };
        blocking(move || sign_taken(&path, &mut load_device(&key)?, &payload, "Record a job", |v, _| check(v))).await
    }

    /// Asks for the deployment of a job in the work's log, for the person whose push started it.
    async fn ask(&self, job: &JobRow) -> Result<(), AppError> {
        // One that lacks the repository cannot ask, and must not keep the others from it.
        self.git.repositories.find(&job.repo()?)?;
        // Of several instances, one asks; if it stops over it, another does after a while.
        let mine = change!(
            &self.database,
            "UPDATE plektaro_jobs SET asking_until = $2 WHERE id = $1 AND state = 'waiting' AND request IS NULL
             AND (asking_until IS NULL OR asking_until < $3)",
            &job.id,
            now() + LEASE.as_millis() as i64,
            now()
        )?;
        if mine == 0 {
            return Ok(());
        }
        let (repo, environment) = (job.repo()?, job.environment.clone().unwrap_or_default());
        let run = self.run(&repo, job.run).await?;
        // Whoever brought the commit asks for it, and may not approve it alone: without a name, that could not be told.
        if matches!(run.started, Started::Schedule(_)) && run.by.is_none() {
            let why = "no one is on record as having brought the default branch here: start the job by hand";
            return self.end(job, JobState::Failed, Some(why)).await;
        }
        let commit = format!("git:{}", run.commit);
        let url = format!("{}/{}/{}/runs/{}", self.url(), repo.owner, repo.name, run.number);
        let payload = Payload::DeploymentRequest {
            environment: environment.clone(),
            commit: commit.clone(),
            run: Some(CiRun { id: format!("{} {}", run.number, job.title), url }),
            by: run.by,
            results: self.inputs(job, &job.spec()?).await?.into_iter().map(|input| input.built).collect(),
        };
        match self.sign(&repo, payload, move |verifier| verifier.deployable(&environment, &commit)).await {
            Ok(id) => {
                change!(
                    &self.database,
                    "UPDATE plektaro_jobs SET request = $2, asking_until = NULL WHERE id = $1",
                    &job.id,
                    id
                )?;
                Ok(())
            }
            // The rules do not know the environment, do not let this commit go there, or the work did not take the
            // server's key: waiting would not help.
            Err(error @ (AppError::Record(_) | AppError::NoWork)) => {
                self.end(job, JobState::Failed, Some(&public(&error))).await
            }
            Err(error) => Err(error),
        }
    }

    /// Lets the jobs go ahead whose deployment is approved. The verifier is asked again when a runner takes one.
    async fn look_for_approvals(&self, repo: &Repo, jobs: Vec<JobRow>) -> Result<(), AppError> {
        let path = self.git.repositories.find(repo)?;
        let head = {
            let path = path.clone();
            blocking(move || Ok(log_head(&path)?)).await?
        };
        // Time only takes approvals away; a new one moves the log. A job that began to wait since had its request
        // signed, which moves it too.
        if self.checked.lock().expect("the heads").get(repo) == Some(&head) {
            return Ok(());
        }
        let work = blocking(move || LocalWork::open(path)).await?;
        for job in jobs {
            let Some(request) = &job.request else { continue };
            if work.may_deploy(request, now() as u64)? {
                change!(
                    &self.database,
                    "UPDATE plektaro_jobs SET state = 'ready' WHERE id = $1 AND state = 'waiting'",
                    &job.id
                )?;
                self.queue_up(self.jobs_of(repo, job.run).await?).await?;
            }
        }
        self.checked.lock().expect("the heads").insert(repo.clone(), head);
        Ok(())
    }

    /// Signs into the work's log how the deployment of a job ended; one that never ran failed.
    async fn report(&self, job: &JobRow) -> Result<(), AppError> {
        self.git.repositories.find(&job.repo()?)?;
        let sql = "UPDATE plektaro_jobs SET reported = $2 WHERE id = $1 AND reported <> $2";
        if change!(&self.database, sql, &job.id, true)? == 0 {
            return Ok(());
        }
        let result = match job.state()? {
            JobState::Done => DeployOutcome::Done,
            _ => DeployOutcome::Failed,
        };
        let payload = Payload::Deployed { request: job.request.clone().unwrap_or_default(), result };
        match self.sign(&job.repo()?, payload, |_| Ok(())).await {
            Ok(_) => Ok(()),
            // The work no longer takes it from this server.
            Err(error @ (AppError::Record(_) | AppError::NoWork)) => {
                eprintln!("plektaro: how job {} ended is not in the log: {error}", job.id);
                Ok(())
            }
            Err(error) => {
                change!(&self.database, sql, &job.id, false)?;
                Err(error)
            }
        }
    }
}

impl Jobs {
    /// Signs into the work's log how a job ended, if a rule asks for it as a check; one that never ran, or was stopped,
    /// failed. Of a job with variants there is one check, signed as the last of them is over: `done` if all are. Only
    /// what a push or a pull request started counts. `asked`: the checks the rules of a repository ask for, as far as
    /// they were read.
    async fn report_check(&self, job: &JobRow, asked: &mut HashMap<Repo, BTreeSet<String>>) -> Result<(), AppError> {
        let repo = job.repo()?;
        if !asked.contains_key(&repo) {
            let work = self.git.work(&repo).await?;
            let rules = work.verifier().rules().map(|(_, rules)| rules);
            let names = rules.into_iter().flat_map(|r| &r.protect).flat_map(|p| &p.checks).cloned().collect();
            asked.insert(repo.clone(), names);
        }
        let sql = "UPDATE plektaro_jobs SET checked = $2 WHERE id = $1 AND checked <> $2";
        let name = job_of(&job.title);
        if change!(&self.database, sql, &job.id, true)? == 0 || !asked[&repo].contains(name) {
            return Ok(());
        }
        let signed = async {
            let run = self.run(&repo, job.run).await?;
            if matches!(run.started, Started::Schedule(_) | Started::Manual(_)) {
                return Ok(None);
            }
            // As the table has them: one that is over there is looked at here, and the last one sees that all are.
            let of: Vec<JobState> = self
                .jobs_of(&repo, job.run)
                .await?
                .iter()
                .filter(|j| job_of(&j.title) == name)
                .map(JobRow::state)
                .collect::<Result<_, _>>()?;
            let done = of.iter().all(|state| *state == JobState::Done);
            if of.iter().any(|state| !state.over()) || (of.len() > 1 && run.superseded && !done) {
                return Ok(None);
            }
            let result = if done { DeployOutcome::Done } else { DeployOutcome::Failed };
            let url = format!("{}/{}/{}/runs/{}", self.url(), repo.owner, repo.name, run.number);
            let payload = Payload::Check {
                commit: format!("git:{}", run.commit),
                name: name.to_owned(),
                result,
                run: Some(CiRun { id: format!("{} {name}", run.number), url }),
                into: match run.started {
                    Started::Pull(pull) => Some(pull.base),
                    _ => None,
                },
            };
            self.sign(&repo, payload, |_| Ok(())).await.map(Some)
        };
        match signed.await {
            Ok(_) => Ok(()),
            // The work does not take it from this server.
            Err(error @ (AppError::Record(_) | AppError::NoWork)) => {
                eprintln!("plektaro: how job {} ended is not in the log: {error}", job.id);
                Ok(())
            }
            Err(error) => {
                change!(&self.database, sql, &job.id, false)?;
                Err(error)
            }
        }
    }
}

/// What a job's page says of an error: what the database says stays in the server's log.
fn public(error: &AppError) -> String {
    match error {
        AppError::Jobs(JobError::Database(_) | JobError::Queue(_)) => {
            eprintln!("plektaro: {error}");
            "the server's database failed".into()
        }
        AppError::Jobs(JobError::Blob(_)) => {
            eprintln!("plektaro: {error}");
            "the server's store of results failed".into()
        }
        other => other.to_string(),
    }
}

/// The account runners of `owner`'s repositories have in the queue – those of tokens for `deployments` only another one,
/// which no other job is bound to. No name of an owner has a `#`.
fn account(owner: &str, deployments: bool) -> String {
    format!("{owner}{}", if deployments { "#deployments" } else { "" })
}

/// What the secrets a job was given are sealed for.
fn masks_of(job: &str) -> String {
    format!("plektaro job\0{job}")
}

/// `text` without the secrets: each line of one that is long enough not to be found everywhere. What a job encodes or
/// splits is not found – a job that prints its secrets gives them away.
fn masked(text: &str, secrets: &[String]) -> String {
    let mut lines: Vec<&str> = secrets.iter().flat_map(|s| s.lines()).map(str::trim).filter(|l| l.len() >= 4).collect();
    lines.sort_by_key(|line| std::cmp::Reverse(line.len()));
    lines.iter().fold(text.to_owned(), |text, secret| text.replace(secret, "***"))
}

#[cfg(test)]
mod tests {
    use kernoid_platform::jobs::{
        End,
        runner::{LogLine, Stream},
    };

    use super::*;
    use crate::Blobs;

    #[test]
    fn a_log_hides_secrets() {
        let secrets = ["abc".to_owned(), "hunter22".to_owned(), "hunter22-long\n  second line\n".to_owned()];
        let hidden = masked("x hunter22-long y hunter22 z second line abc", &secrets);
        assert_eq!(hidden, "x *** y *** z *** abc");
    }

    const FILE: &str =
        "[job.a]\nrun = 'true'\n[job.b]\nrun = 'true'\nneeds = ['a']\nimage = 'alpine'\nrequires = ['gpu']";

    fn run_git(work: &Path, args: &[&str]) -> String {
        let mut command = std::process::Command::new("git");
        command.args(["-c", "user.name=T", "-c", "user.email=t@example.org"]).args(args).current_dir(work);
        let output = command.env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null").output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// Runners that stop, go silent or are not made for a job.
    async fn exercise(database: Database, root: &Path) {
        let git = crate::Workspace::open(root).unwrap().git().unwrap();
        // A PostgreSQL database outlives the test, so the owner is a new one.
        let owner = format!("o{}", now());
        let repo = git.create_repo(&owner, "r").await.unwrap();
        let work = root.join("work");
        std::fs::create_dir_all(work.join(".plektaro")).unwrap();
        std::fs::write(work.join(CI_FILE), FILE).unwrap();
        let run_git = |args: &[&str]| run_git(&work, args);
        run_git(&["init", "-q", "--object-format=sha256"]);
        run_git(&["add", "."]);
        run_git(&["commit", "-q", "-m", "Jobs"]);
        let served = git.repositories.find(&repo).unwrap().to_str().unwrap().to_owned();
        run_git(&["push", "-q", &served, "HEAD:refs/heads/main"]);
        let commit = run_git(&["rev-parse", "HEAD"]);

        let jobs = Jobs::open(git, database.clone(), root).unwrap();
        jobs.set_url("https://code.example.org/");
        assert_eq!(jobs.start(&repo, "refs/tags/v1", &commit, None, None).await.unwrap(), None);
        assert_eq!(jobs.start(&repo, "refs/heads/main", &commit, Some("ada"), None).await.unwrap(), Some(1));
        let state = async |title: &str| {
            let run = jobs.run(&repo, 1).await.unwrap();
            run.jobs.into_iter().find(|job| job.title == title).unwrap().state
        };

        let (made, token) = jobs.add_runner_token(&owner, "here", false).await.unwrap();
        assert_eq!(jobs.runner_token(&token).await.unwrap(), Some((made.id.clone(), owner.clone())));
        assert_eq!(jobs.runner_token("plr_other").await.unwrap(), None);
        // Once an account is blocked, its runners get in no more.
        let accounts = crate::Accounts::open(database.clone(), root).await.unwrap();
        let blocked = format!("b{}", now());
        accounts.create(&blocked, None, None).await.unwrap();
        let (_, its) = jobs.add_runner_token(&blocked, "its", false).await.unwrap();
        assert!(jobs.runner_token(&its).await.unwrap().is_some());
        accounts.set_blocked(&blocked, true).await.unwrap();
        assert_eq!(jobs.runner_token(&its).await.unwrap(), None);
        let runner = async |capabilities: &[&str], kinds: &[&str]| {
            let words = |list: &[&str]| list.iter().map(|w| (*w).to_owned()).collect();
            let new = Registration {
                name: "r".into(),
                capabilities: words(capabilities),
                kinds: words(kinds),
                version: String::new(),
            };
            jobs.register(&made.id, &owner, &new).await.unwrap()
        };
        let queue = jobs.queue();
        // As kernoid's routes do it, for a lease of `lease`.
        let claim_for = async |runner: Uuid, lease: Duration| {
            let claimed = queue.claim_for_runner(runner, &owner, lease).await.unwrap()?;
            let Handed::With(payload) = jobs.hand_over(&claimed, &owner).await else { panic!("not handed over") };
            Some((claimed, payload))
        };
        let claim = async |runner: Uuid| claim_for(runner, LEASE).await;
        let finish = async |runner: Uuid, job: Uuid, end: End| {
            assert!(queue.finish(job, &format!("runner:{runner}"), &end).await.unwrap());
            jobs.ended(job).await.unwrap();
        };
        let plain = runner(&[], &["process"]).await;
        assert_eq!(jobs.runner_tokens(&owner).await.unwrap()[0].runners.len(), 1);
        // Another owner's runner gets nothing here, and no one asks in the name of another's.
        assert!(queue.claim_for_runner(plain, "another", LEASE).await.is_err());
        let foreign =
            Registration { name: "f".into(), capabilities: vec![], kinds: vec!["process".into()], version: "".into() };
        let foreign = queue.register_runner("another", &foreign).await.unwrap();
        assert!(queue.claim_for_runner(foreign, "another", LEASE).await.unwrap().is_none());

        // One runner gets it, once. It stops, and gives the job back; the next goes silent; the third is the last.
        let (job, payload) = claim(plain).await.unwrap();
        assert!(claim(plain).await.is_none());
        assert_eq!(state("a").await, JobState::Running);
        assert_eq!(payload["env"]["PLEKTARO_REPOSITORY_URL"], format!("https://code.example.org/{owner}/r.git"));
        // Its token reads the repository, as long as it runs.
        let header = payload["env"]["GIT_CONFIG_VALUE_0"].as_str().unwrap().rsplit_once(' ').unwrap().1;
        let read = String::from_utf8(STANDARD.decode(header).unwrap()).unwrap();
        let read = read.strip_prefix("job:").unwrap();
        assert_eq!(jobs.job_token(read).await.unwrap(), Some(repo.clone()));
        let line = LogLine { seq: 1, stream: Stream::Stdout, text: "hello\0".into() };
        for _ in 0..2 {
            queue.append_logs(job.id, std::slice::from_ref(&line)).await.unwrap();
        }
        assert_eq!(jobs.log(&repo, 1, "a", 0).await.unwrap().len(), 1);
        finish(plain, job.id, End::Retry { after: Duration::ZERO, error: "stopped".into() }).await;
        assert_eq!(jobs.job_token(read).await.unwrap(), None);
        for attempt in 2..=3 {
            assert_eq!(claim_for(plain, Duration::from_secs(5)).await.unwrap().0.attempt, attempt);
            queue.append_logs(job.id, std::slice::from_ref(&line)).await.unwrap();
            jobs.round().await.unwrap();
            assert_eq!(state("a").await, JobState::Running);
            tokio::time::sleep(Duration::from_millis(5100)).await;
            jobs.round().await.unwrap();
            assert_eq!(state("a").await, if attempt == 2 { JobState::Ready } else { JobState::Failed });
        }
        // Every attempt's lines are there, one after the other.
        let lines = jobs.log(&repo, 1, "a", 0).await.unwrap();
        assert!(lines.len() == 3 && lines.is_sorted_by_key(|line| line.seq));
        assert_eq!(jobs.log(&repo, 1, "a", lines[1].seq).await.unwrap().len(), 1);
        assert_eq!(state("b").await, JobState::Skipped);

        // Again: only a runner with containers and a GPU gets the second job, which needs the first.
        assert_eq!(jobs.again(&repo, 1, None).await.unwrap(), 2);
        assert!(claim(runner(&["gpu"], &["container"]).await).await.is_none());
        let (job, _) = claim(plain).await.unwrap();
        finish(plain, job.id, End::Done).await;
        for (capabilities, kinds) in [(&["gpu"][..], &["process"][..]), (&[], &["container"])] {
            assert!(claim(runner(capabilities, kinds).await).await.is_none());
        }
        let able = runner(&["gpu", "more"], &["process", "container"]).await;
        let (job, payload) = claim(able).await.unwrap();
        assert_eq!((job.kind.as_str(), payload["image"].as_str()), ("container", Some("alpine")));

        // Someone stops the run as the job ends well: that it did counts – if its runner said so.
        jobs.cancel(&repo, 2).await.unwrap();
        jobs.said_done(job.id, "another", None).await.unwrap();
        jobs.said_done(job.id, &owner, Some(2)).await.unwrap();
        let said = async || jobs.jobs_of(&repo, 2).await.unwrap()[1].said_done;
        assert_eq!(said().await, 0);
        jobs.said_done(job.id, &owner, Some(1)).await.unwrap();
        finish(able, job.id, End::Done).await;
        assert_eq!(jobs.run(&repo, 2).await.unwrap().jobs[1].state, JobState::Done);

        // One that waits is stopped at once. Without its token, a runner loses what it runs.
        jobs.again(&repo, 2, None).await.unwrap();
        let run = jobs.cancel(&repo, 3).await.unwrap();
        assert!(run.jobs.iter().all(|job| job.state == JobState::Cancelled));
        jobs.again(&repo, 3, None).await.unwrap();
        let (job, _) = claim(plain).await.unwrap();
        jobs.remove_runner_token(&owner, &made.id).await.unwrap();
        assert_eq!(queue.runner_holding(job.id, &owner).await.unwrap(), None);
        assert!(queue.claim_for_runner(plain, &owner, LEASE).await.is_err());

        // As a branch moves on, its runs stop – not those that deploy, and none of the default branch.
        let plain_job = "[job.e]\nrun = 'true'\nrequires = ['nothing-has-it']";
        let deploys = format!("{plain_job}\n[job.f]\nrun = 'true'\nneeds = ['e']\nenvironment = 'production'");
        for (branch, file, stopped) in
            [("main", plain_job, false), ("topic", plain_job, true), ("release", &deploys, false)]
        {
            let reference = format!("refs/heads/{branch}");
            std::fs::write(work.join(CI_FILE), file).unwrap();
            let mut started = Vec::new();
            for _ in 0..2 {
                run_git(&["commit", "-q", "-a", "--allow-empty", "-m", branch]);
                run_git(&["push", "-q", &served, &format!("HEAD:{reference}")]);
                let commit = run_git(&["rev-parse", "HEAD"]);
                started.push(jobs.start(&repo, &reference, &commit, None, None).await.unwrap().unwrap());
                jobs.supersede(&repo, &reference).await.unwrap();
            }
            let [before, last] =
                [jobs.run(&repo, started[0]).await.unwrap(), jobs.run(&repo, started[1]).await.unwrap()];
            assert_eq!((before.superseded, last.superseded), (stopped, false), "{branch}");
            assert_eq!(before.jobs[0].state == JobState::Cancelled, stopped, "{branch}");
            assert_eq!(last.jobs[0].state, JobState::Ready, "{branch}");
        }

        // Results: only what the file names is kept, only a runner that hands them over gets the job that needs them, and
        // they go when their time is over, but not before the run is.
        let jobs = jobs.clone().keep_results(Blobs::open_results(root, None).unwrap(), Duration::from_secs(3600));
        let file = "[job.g]\nrun = 'true'\nresults = ['out/g']\n[job.h]\nrun = 'true'\nneeds = ['g']";
        std::fs::write(work.join(CI_FILE), file).unwrap();
        run_git(&["commit", "-q", "-a", "-m", "Results"]);
        run_git(&["push", "-q", &served, "HEAD:refs/heads/results"]);
        let commit = run_git(&["rev-parse", "HEAD"]);
        let (made, _) = jobs.add_runner_token(&owner, "results", false).await.unwrap();
        let register = async |capabilities: Vec<String>| {
            let new =
                Registration { name: "r".into(), capabilities, kinds: vec!["process".into()], version: "".into() };
            jobs.register(&made.id, &owner, &new).await.unwrap()
        };
        let (plain, able) = (register(vec![]).await, register(vec![ci::RESULTS.into()]).await);
        let run = jobs.start(&repo, "refs/heads/results", &commit, None, None).await.unwrap().unwrap();
        // What waits from before is not of interest here.
        let of_run = async |runner: Uuid| loop {
            let claimed = queue.claim_for_runner(runner, &owner, LEASE).await.unwrap()?;
            let row = jobs.of_queue(claimed.id).await.unwrap().unwrap();
            let Handed::With(payload) = jobs.hand_over(&claimed, &owner).await else { panic!("not handed over") };
            if row.run == run {
                return Some((claimed.id, payload));
            }
        };
        let (job, payload) = of_run(plain).await.unwrap();
        assert_eq!((&payload["results"], &payload["inputs"]), (&json!(["out/g"]), &json!(null)));
        assert!(jobs.put_result(job, "other", "x".into()).await.is_err());
        // Sent twice, the later one counts – once the job ended well.
        for content in ["first", "later"] {
            jobs.put_result(job, "out_g", content.into()).await.unwrap();
        }
        assert!(jobs.result(&repo, run, "g", "out_g").await.is_err());
        finish(plain, job, End::Done).await;
        assert!(of_run(plain).await.is_none());
        let (job, payload) = of_run(able).await.unwrap();
        let handed = &payload["inputs"]["files"][0];
        assert_eq!((&handed["job"], &handed["name"], &handed["size"]), (&json!("g"), &json!("out_g"), &json!(5)));
        let token = payload["inputs"]["token"].as_str().unwrap();
        assert_eq!(jobs.input(token, "g", "out_g").await.unwrap().unwrap().0, 5);
        assert!(jobs.input(token, "h", "out_g").await.is_err());
        let late = now() + 1000;
        jobs.remove_results(late).await.unwrap();
        assert_eq!(jobs.result(&repo, run, "g", "out_g").await.unwrap().0, 5);
        finish(able, job, End::Done).await;
        assert!(jobs.input(token, "g", "out_g").await.unwrap().is_none());
        jobs.tidy_results().await.unwrap();
        assert_eq!(jobs.result(&repo, run, "g", "out_g").await.unwrap().0, 5);
        jobs.remove_results(late).await.unwrap();
        let gone = jobs.result(&repo, run, "g", "out_g").await.err().unwrap().to_string();
        assert!(gone.contains("its time was over"), "{gone}");
        assert!(jobs.run(&repo, run).await.unwrap().jobs[0].results[0].removed);
        let left = std::fs::read_dir(root.join(".plektaro/blobs/results")).unwrap().map(|e| e.unwrap().file_name());
        assert_eq!(left.collect::<Vec<_>>(), ["sha256"], "more than the empty store itself");

        // A job of another repository runs as it stands at its commit – if that is public, or of the same owner.
        let push = async |of: &Repo, at: &str, file: &str, text: &str| {
            let served = jobs.git.repositories.find(of).unwrap().to_str().unwrap().to_owned();
            std::fs::write(work.join(CI_FILE), "").unwrap();
            std::fs::write(work.join(file), text).unwrap();
            run_git(&["add", "."]);
            run_git(&["commit", "-q", "--allow-empty", "-m", at]);
            run_git(&["push", "-q", &served, &format!("HEAD:{at}")]);
            run_git(&["rev-parse", "HEAD"])
        };
        let blocks = jobs.git.create_repo(&format!("{owner}x"), "blocks").await.unwrap();
        let at = push(&blocks, "refs/heads/main", SHARED_FILE, "[job.look]\nrun = 'look closely'").await;
        let uses = |commit: &str| {
            let of = format!("{owner}x/blocks");
            format!("[job.s]\nuse = {{ repository = '{of}', commit = '{commit}', job = 'look' }}")
        };
        let run_of = async |text: &str| {
            let commit = push(&repo, "refs/heads/shared", CI_FILE, text).await;
            let run = jobs.start(&repo, "refs/heads/shared", &commit, None, None).await.unwrap().unwrap();
            jobs.run(&repo, run).await.unwrap()
        };
        let run = run_of(&uses(&at)).await;
        assert_eq!((run.error, run.jobs[0].shared.as_ref().map(|s| &s.commit)), (None, Some(&at)));
        assert_eq!(jobs.jobs_of(&repo, run.number).await.unwrap()[0].spec().unwrap().run, "look closely");
        for (commit, why) in [("main", "full id"), (&at[..40], "full id"), (&"0".repeat(64)[..], "no such commit")] {
            let error = run_of(&uses(commit)).await.error.unwrap();
            assert!(error.contains(why), "{error}");
        }
        for (private, says) in [(true, Some("no such commit")), (false, None)] {
            change!(
                &jobs.database,
                "INSERT INTO plektaro_repos (owner, name, private, created) VALUES ($1, 'blocks', $2, 0)
                 ON CONFLICT (owner, name) DO UPDATE SET private = excluded.private",
                &blocks.owner,
                private
            )
            .unwrap();
            let error = run_of(&uses(&at)).await.error;
            assert_eq!(error.is_some(), says.is_some(), "{error:?}");
            assert!(error.unwrap_or_default().contains(says.unwrap_or_default()));
        }

        // The default branch says when jobs run by themselves; each time starts one run, however late and however many
        // servers look.
        let planned = async || -> Vec<(String, i64, Option<String>)> {
            with_pool!(&jobs.database, pool => {
                sqlx::query_as("SELECT cron, next, by_handle FROM plektaro_schedules WHERE owner = $1 ORDER BY cron")
                    .bind(&owner).fetch_all(pool).await.unwrap()
            })
        };
        let timed = "[job.t]\nrun = 'true'\non = ['schedule', 'manual']\nschedule = '41 4 * * 1'\n\
                     [job.u]\nrun = 'true'\non = ['schedule']\nschedule = '0 0 1 * *'";
        push(&repo, "refs/heads/main", CI_FILE, timed).await;
        jobs.plan_as_it_stands(&repo, Some(Some("lin"))).await.unwrap();
        let first = planned().await;
        assert_eq!(first.iter().map(|(cron, ..)| &cron[..]).collect::<Vec<_>>(), ["0 0 1 * *", "41 4 * * 1"]);
        let weekly = first[1].1;
        assert!(weekly > now() && first[1].2.as_deref() == Some("lin"));
        let newest = async || jobs.runs(&repo, None).await.unwrap().remove(0);
        let before = newest().await.number;
        jobs.start_due_at(weekly - 1).await.unwrap();
        // Three weeks later, two servers at once.
        let late = weekly + 21 * 24 * 3600 * 1000 + 1;
        let twin = jobs.clone();
        let (one, two) = tokio::join!(jobs.start_due_at(late), twin.start_due_at(late));
        one.and(two).unwrap();
        let timed_runs = |cron: &'static str| {
            let of = jobs.clone();
            let repo = repo.clone();
            async move {
                let runs = of.runs(&repo, None).await.unwrap();
                runs.into_iter().filter(|r| r.started == Started::Schedule(cron.into())).collect::<Vec<_>>()
            }
        };
        let runs = timed_runs("41 4 * * 1").await;
        assert!(runs.len() == 1 && runs[0].number > before, "{runs:?}");
        assert_eq!((runs[0].reference.as_str(), runs[0].by.as_deref()), ("refs/heads/main", Some("lin")));
        assert_eq!(runs[0].jobs.iter().map(|job| &job.title[..]).collect::<Vec<_>>(), ["t"]);
        assert_eq!(planned().await[1].1, weekly + 28 * 24 * 3600 * 1000);
        // While that run goes on, its next time is left out; once it is over, the one after it is not.
        let week = 7 * 24 * 3600 * 1000;
        jobs.start_due_at(weekly + 4 * week).await.unwrap();
        assert_eq!(timed_runs("41 4 * * 1").await.len(), 1);
        assert_eq!(planned().await[1].1, weekly + 5 * week);
        let over = async || {
            change!(&jobs.database, "UPDATE plektaro_jobs SET state = 'done' WHERE owner = $1", &owner).unwrap();
        };
        over().await;
        // Not for an owner who is blocked, though.
        accounts.create(&owner, None, None).await.unwrap();
        accounts.set_blocked(&owner, true).await.unwrap();
        jobs.start_due_at(weekly + 5 * week).await.unwrap();
        assert_eq!(timed_runs("41 4 * * 1").await.len(), 1);
        accounts.set_blocked(&owner, false).await.unwrap();
        jobs.start_due_at(weekly + 5 * week).await.unwrap();
        assert_eq!(timed_runs("41 4 * * 1").await.len(), 2);
        over().await;
        // Once the file no longer says so, nothing starts, and nothing stays noted.
        push(&repo, "refs/heads/main", CI_FILE, "[job.t]\nrun = 'true'\non = ['manual']").await;
        jobs.start_due_at(late + 40 * 24 * 3600 * 1000).await.unwrap();
        assert_eq!(timed_runs("41 4 * * 1").await.len(), 2);
        assert!(planned().await.is_empty());

        // Also of a repository that an open server has not noted yet.
        let unlisted = jobs.git.create_repo(&owner, "unlisted").await.unwrap();
        let commit = push(&unlisted, "refs/heads/main", CI_FILE, timed).await;
        let change = RefChange { old: "0".repeat(64), new: commit, reference: "refs/heads/main".into() };
        jobs.plan(&unlisted, &[change], None).await.unwrap();
        assert_eq!(planned().await.len(), 2);

        // Many jobs of one owner that wait keep no other's from being looked at.
        let mut waiting = Vec::new();
        for (of, count) in [(format!("{owner}many"), 1200), (format!("{owner}one"), 1)] {
            let other = jobs.git.create_repo(&of, "r").await.unwrap();
            let commit = push(&other, "refs/heads/main", CI_FILE, plain_job).await;
            let run = jobs.start(&other, "refs/heads/main", &commit, None, None).await.unwrap().unwrap();
            let job = jobs.jobs_of(&other, run).await.unwrap().remove(0);
            for n in 1..i64::from(count) {
                change!(
                    &jobs.database,
                    "INSERT INTO plektaro_jobs (id, owner, name, run, position, title, spec, state, created)
                     SELECT $1, owner, name, run, $2, $3, spec, 'waiting', created FROM plektaro_jobs WHERE id = $4",
                    &format!("{}-{n}", job.id),
                    n,
                    &format!("e{n}"),
                    &job.id
                )
                .unwrap();
            }
            change!(&jobs.database, "UPDATE plektaro_jobs SET state = 'waiting' WHERE id = $1", &job.id).unwrap();
            waiting.push(of);
        }
        let looked_at = jobs.in_state(JobState::Waiting).await.unwrap();
        assert!(looked_at.iter().any(|job| job.owner == waiting[1]), "{} looked at", looked_at.len());
        change!(&jobs.database, "DELETE FROM plektaro_jobs WHERE owner = $1 OR owner = $2", &waiting[0], &waiting[1])
            .unwrap();

        // By hand: only what says so, where it says so.
        assert_eq!(jobs.startable(&repo, None).await.unwrap().2, ["t"]);
        let run = jobs.start_job(&repo, "t", Some("main"), Some("ada")).await.unwrap();
        assert_eq!(jobs.run(&repo, run).await.unwrap().started, Started::Manual("t".into()));
        assert!(jobs.start_job(&repo, "u", None, None).await.is_err());
        assert!(jobs.start_job(&repo, "t", Some("nowhere"), None).await.is_err());

        // As a branch moves, every pull request that brings it gets its run: so many at once, the others as those are over.
        over().await;
        let many = pulls::AT_ONCE + 3;
        push(&repo, "refs/heads/many", CI_FILE, "[job.p]\nrun = 'true'\non = ['pull']").await;
        for number in 1..=many {
            change!(
                &jobs.database,
                "INSERT INTO plektaro_pulls (owner, name, number, title, body, base, head, state, created, updated)
                 VALUES ($1, 'r', $2, 'One', '', $3, 'many', 'open', 0, 0)",
                &owner,
                number,
                &format!("base{number}")
            )
            .unwrap();
        }
        let of_pulls = async |commit: &str| -> Vec<i64> {
            with_pool!(&jobs.database, pool => {
                sqlx::query_scalar(
                    "SELECT pull FROM plektaro_runs WHERE owner = $1 AND commit_id = $2 AND pull IS NOT NULL ORDER BY number",
                )
                .bind(&owner).bind(commit).fetch_all(pool).await.unwrap()
            })
        };
        let mut commits = Vec::new();
        for _ in 0..2 {
            let commit = push(&repo, "refs/heads/many", CI_FILE, "[job.p]\nrun = 'true'\non = ['pull']").await;
            let moved = Moved { reference: "refs/heads/many".into(), commit: commit.clone(), before: None };
            // The runs of the commit before leave their room.
            let said = jobs.start_pushed(&repo, vec![moved], Some("ada")).await.unwrap();
            assert!(said.last().unwrap().starts_with("3 more pull requests of refs/heads/many"), "{said:?}");
            commits.push(commit);
        }
        jobs.start_due_pulls().await.unwrap();
        assert_eq!(of_pulls(&commits[1]).await, (1..=pulls::AT_ONCE).collect::<Vec<_>>());
        assert!(jobs.pull_waits(&repo, many).await.unwrap() && !jobs.pull_waits(&repo, 1).await.unwrap());
        // One is over, so there is room for one – once, however many servers look.
        change!(
            &jobs.database,
            "UPDATE plektaro_jobs SET state = 'done' WHERE owner = $1 AND run =
                 (SELECT number FROM plektaro_runs WHERE owner = $1 AND commit_id = $2 AND pull = 5)",
            &owner,
            &commits[1]
        )
        .unwrap();
        let twin = jobs.clone();
        let (one, two) = tokio::join!(jobs.start_due_pulls(), twin.start_due_pulls());
        one.and(two).unwrap();
        assert_eq!(of_pulls(&commits[1]).await.len() as i64, pulls::AT_ONCE + 1);
        over().await;
        jobs.start_due_pulls().await.unwrap();
        assert_eq!(of_pulls(&commits[1]).await, (1..=many).collect::<Vec<_>>());
        assert_eq!(of_pulls(&commits[0]).await.len() as i64, pulls::AT_ONCE);
        assert_eq!(jobs.pulls_left(&repo, "many").await.unwrap(), 0);
        // The server's round may come between the note of a push and its hook: the pusher is told of these runs, too.
        let commit = push(&repo, "refs/heads/many", CI_FILE, "[job.p]\nrun = 'true'\non = ['pull']").await;
        let moved = Moved { reference: "refs/heads/many".into(), commit: commit.clone(), before: None };
        let last = jobs.last_run(&repo).await.unwrap();
        jobs.note_pulls(&repo, "many", None).await.unwrap();
        jobs.start_due_pulls().await.unwrap();
        let said = jobs.start_noted(&repo, vec![moved], None, last).await.unwrap();
        let told = (1..=pulls::AT_ONCE).map(|pull| format!("run {} of the jobs for pull request #{pull}", last + pull));
        assert_eq!(said[..said.len() - 1], told.collect::<Vec<_>>());
        over().await;
        jobs.start_due_pulls().await.unwrap();
        commits.push(commit);
        // Opened again at a commit it had a run of, it gets none.
        jobs.pull_opened(&repo, 7, None).await.unwrap();
        assert!(!jobs.pull_waits(&repo, 7).await.unwrap() && of_pulls(&commits[2]).await.len() as i64 == many);

        // No more runs of an owner than may be: a push says why it starts none, a person is told, and what was to start by
        // itself does so once there is room.
        change!(&jobs.database, "DELETE FROM plektaro_pulls WHERE owner = $1 AND number > 2", &owner).unwrap();
        let few = jobs.clone().with_limits(StorageLimits { runs: 2, ..Default::default() });
        let both = "[job.p]\nrun = 'true'\non = ['push', 'pull', 'manual', 'schedule']\nschedule = '41 4 * * 1'";
        push(&repo, "refs/heads/main", CI_FILE, both).await;
        jobs.plan_as_it_stands(&repo, None).await.unwrap();
        let commit = push(&repo, "refs/heads/many", CI_FILE, both).await;
        let moved = || vec![Moved { reference: "refs/heads/many".into(), commit: commit.clone(), before: None }];
        let said = few.start_pushed(&repo, moved(), None).await.unwrap();
        assert!(said.last().unwrap().starts_with("1 more pull requests"), "{said:?}");
        assert_eq!(of_pulls(&commit).await, [1]);
        let refused = few.start_job(&repo, "p", None, None).await.unwrap_err().to_string();
        assert!(refused.contains("has 2 runs that are not over"), "{refused}");
        let run = few.start(&repo, "refs/heads/many", &commit, None, None).await.unwrap().unwrap();
        let run = few.run(&repo, run).await.unwrap();
        assert!(run.jobs.is_empty() && run.error.unwrap().contains("has 2 runs that are not over"));
        change!(&jobs.database, "DELETE FROM plektaro_schedules WHERE owner = $1 AND name = 'unlisted'", &owner)
            .unwrap();
        assert_eq!(planned().await.len(), 1);
        let due = planned().await[0].1;
        // The newest: only so many are listed.
        let scheduled = async || timed_runs("41 4 * * 1").await.first().map(|run| run.number);
        let before = scheduled().await;
        few.start_due_at(due).await.unwrap();
        few.start_due_pulls().await.unwrap();
        assert_eq!((planned().await[0].1, scheduled().await), (due, before));
        assert!(few.pull_waits(&repo, 2).await.unwrap());
        over().await;
        few.start_due_at(due).await.unwrap();
        few.start_due_pulls().await.unwrap();
        assert!(scheduled().await > before && planned().await[0].1 > due);
        assert_eq!(of_pulls(&commit).await, [1, 2]);
        assert!(few.is_full(&owner).await.unwrap() && !jobs.is_full(&owner).await.unwrap());
        over().await;
        // A run of the job `p`, and the job of the queue a runner has of it.
        let taken = async |of: &Jobs| {
            let run = of.start_job(&repo, "p", None, None).await.unwrap();
            loop {
                let claimed = queue.claim_for_runner(plain, &owner, LEASE).await.unwrap().unwrap();
                if of.of_queue(claimed.id).await.unwrap().is_some_and(|row| row.run == run) {
                    let Handed::With(_) = of.hand_over(&claimed, &owner).await else { panic!("not handed over") };
                    return (run, claimed.id);
                }
            }
        };
        // A run is over once the queue says so of its jobs, before the server noted it: there is room for the next.
        let one = jobs.clone().with_limits(StorageLimits { runs: 1, ..Default::default() });
        let (run, job) = taken(&one).await;
        assert!(one.is_full(&owner).await.unwrap());
        assert!(queue.finish(job, &format!("runner:{plain}"), &End::Done).await.unwrap());
        assert_eq!(one.run(&repo, run).await.unwrap().jobs[0].state, JobState::Done);
        let next = one.again(&repo, run, None).await.unwrap();
        assert!(one.is_full(&owner).await.unwrap() && !one.run(&repo, next).await.unwrap().jobs.is_empty());
        over().await;

        // The logs of an owner take no more than they may: the oldest go, and one that has no room left says so.
        let noted = async |job: Uuid, text: &str, seq: u64, of: &Jobs| {
            let mut lines = vec![LogLine { seq, stream: Stream::Stdout, text: text.into() }];
            of.make_room(job, &owner, &mut lines).await.unwrap();
            queue.append_logs(job, &lines).await.unwrap();
            of.measure_log(job).await.unwrap();
        };
        let logs = async |run: i64| -> Vec<String> {
            jobs.log(&repo, run, "p", 0).await.unwrap().into_iter().map(|line| line.line).collect()
        };
        // As one from before the server measured them.
        change!(&jobs.database, "UPDATE plektaro_jobs SET log_size = NULL WHERE owner = $1 AND run = 1", &owner)
            .unwrap();
        jobs.measure_logs().await.unwrap();
        let before = jobs.logs_of(&owner).await.unwrap();
        assert!(before > 0);
        let kib = "x".repeat(1024);
        let small = jobs.clone().with_limits(StorageLimits { logs: before as u64 + 3000, ..Default::default() });
        let mut runs = Vec::new();
        for _ in 0..2 {
            runs.push(taken(&jobs).await);
        }
        let [(first, its), (second, others)] = runs[..] else { unreachable!() };
        noted(its, &kib, 1, &small).await;
        noted(its, &kib, 2, &small).await;
        assert_eq!(jobs.logs_of(&owner).await.unwrap(), before + 2 * (1024 + 64));
        finish(plain, its, End::Done).await;
        // Those from before went first, then that of the first run.
        let tight = jobs.clone().with_limits(StorageLimits { logs: 3000, ..Default::default() });
        noted(others, &kib, 1, &tight).await;
        assert_eq!(jobs.logs_of(&owner).await.unwrap(), 1024 + 64);
        assert_eq!(logs(first).await, ["plektaro: this log was removed to make room for later ones"]);
        assert!(jobs.log(&repo, first, "p", 1).await.unwrap().is_empty());
        assert_eq!(jobs.run(&repo, first).await.unwrap().jobs[0].state, JobState::Done);
        noted(others, &kib, 2, &tight).await;
        // Another's runner changes nothing here.
        let mut foreign = vec![LogLine { seq: 3, stream: Stream::Stdout, text: kib.clone() }];
        tight.make_room(others, "another", &mut foreign).await.unwrap();
        assert_eq!(foreign[0].text, kib);
        for seq in 3..6 {
            noted(others, &kib, seq, &tight).await;
        }
        let lines = logs(second).await;
        assert!(lines.len() == 3 && lines[2].contains("the rest of this log is not kept"), "{lines:?}");
        finish(plain, others, End::Done).await;
        // The log of a job the queue has ended makes room for another's, before the server noted that end.
        let ((first, its), (second, others)) = (taken(&jobs).await, taken(&jobs).await);
        noted(its, &kib, 1, &tight).await;
        noted(its, &kib, 2, &tight).await;
        assert!(queue.finish(its, &format!("runner:{plain}"), &End::Done).await.unwrap());
        noted(others, &kib, 1, &tight).await;
        assert_eq!(logs(second).await, [&kib[..]]);
        assert_eq!(logs(first).await, ["plektaro: this log was removed to make room for later ones"]);
        assert_eq!(jobs.run(&repo, first).await.unwrap().jobs[0].state, JobState::Done);
        finish(plain, others, End::Done).await;

        // A server on the same database that lacks the repository does not hold up the one that has it.
        std::fs::write(work.join(CI_FILE), "[job.d]\nrun = 'true'\nenvironment = 'production'").unwrap();
        run_git(&["commit", "-q", "-a", "-m", "Deploy"]);
        run_git(&["push", "-q", &served, "HEAD:refs/heads/main"]);
        let commit = run_git(&["rev-parse", "HEAD"]);
        let started = jobs.start(&repo, "refs/heads/main", &commit, None, None).await.unwrap().unwrap();
        let elsewhere = root.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let other =
            Jobs::open(crate::Workspace::open(&elsewhere).unwrap().git().unwrap(), database, &elsewhere).unwrap();
        other.round().await.unwrap();
        jobs.round().await.unwrap();
        // It was asked for: the repository has no work, so it fails at once.
        assert_eq!(jobs.run(&repo, started).await.unwrap().jobs[0].state, JobState::Failed);
    }

    /// A deployment goes to the runners that may take it when one does, not when it entered the queue.
    async fn follow_the_tokens(database: &Database, root: &Path) {
        let git = crate::Workspace::open(root).unwrap().git().unwrap();
        let owner = format!("k{}", now());
        let repo = git.create_repo(&owner, "r").await.unwrap();
        let work = root.join("work");
        std::fs::create_dir_all(work.join(".plektaro")).unwrap();
        let file = "[job.k]\nrun = 'true'\nenvironment = 'production'";
        std::fs::write(work.join(CI_FILE), file).unwrap();
        run_git(&work, &["init", "-q", "--object-format=sha256"]);
        run_git(&work, &["add", "."]);
        run_git(&work, &["commit", "-q", "-m", "Jobs"]);
        let served = git.repositories.find(&repo).unwrap().to_str().unwrap().to_owned();
        run_git(&work, &["push", "-q", &served, "HEAD:refs/heads/main"]);
        let commit = run_git(&work, &["rev-parse", "HEAD"]);
        let jobs = Jobs::open(git, database.clone(), root).unwrap();
        let queue = jobs.queue();
        let (plain, _) = jobs.add_runner_token(&owner, "plain", false).await.unwrap();
        let register = async |token: &str, account: &str| {
            let new = Registration {
                name: "k".into(),
                capabilities: vec![],
                kinds: vec!["process".into()],
                version: "".into(),
            };
            jobs.register(token, account, &new).await.unwrap()
        };
        let taker = register(&plain.id, &owner).await;
        let apart = account(&owner, true);
        // Approved by hand; what the log says of it is for the tests of the whole server.
        let approved = async || {
            let run = jobs.start(&repo, "refs/heads/main", &commit, None, None).await.unwrap().unwrap();
            let sql = "UPDATE plektaro_jobs SET state = 'ready' WHERE owner = $1 AND run = $2";
            assert_eq!(change!(database, sql, &owner, run).unwrap(), 1);
            jobs.queue_up(jobs.jobs_of(&repo, run).await.unwrap()).await.unwrap();
            run
        };
        let row = async |run: i64| jobs.jobs_of(&repo, run).await.unwrap().remove(0);
        let bound = async |run: i64| {
            let queued = row(run).await.queued().unwrap();
            queue.job(queued).await.unwrap().unwrap().accounts.unwrap()
        };
        let both = vec![owner.clone(), apart.clone()];
        let take = async || queue.claim_for_runner(taker, &owner, LEASE).await.unwrap();

        // The first such token is made in the middle of the hand-over, which waits for the job's row.
        let run = approved().await;
        assert_eq!(bound(run).await, both);
        let (claimed, job) = (take().await.unwrap(), row(run).await);
        let meanwhile = async {
            let made: Result<(), sqlx::Error> = with_pool!(database, pool => {
                async {
                    let mut tx = pool.begin().await?;
                    sqlx::query("UPDATE plektaro_jobs SET started = NULL WHERE id = $1")
                        .bind(&job.id).execute(&mut *tx).await?;
                    tokio::time::sleep(Duration::from_millis(700)).await;
                    sqlx::query(
                        "INSERT INTO plektaro_runner_tokens (id, owner, title, hash, deployments, created)
                         VALUES ($1, $2, 'apart', $1, $3, 0)",
                    )
                    .bind(format!("apart-{owner}")).bind(&owner).bind(true).execute(&mut *tx).await?;
                    tx.commit().await
                }.await
            });
            made.unwrap();
        };
        let giving = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            jobs.give(&job, &claimed, &owner, "token", Some(vec![1])).await.unwrap()
        };
        let ((), given) = tokio::join!(meanwhile, giving);
        assert_eq!(given, Given::Apart);
        let kept: (Option<String>, Option<Vec<u8>>) = with_pool!(database, pool => {
            sqlx::query_as("SELECT token_hash, masks FROM plektaro_jobs WHERE id = $1")
                .bind(&job.id).fetch_one(pool).await.unwrap()
        });
        assert_eq!(kept, (None, None));
        jobs.queue_again(job.clone(), claimed.id).await.unwrap();
        assert_eq!(bound(run).await, std::slice::from_ref(&apart));
        assert!(take().await.is_none());
        // The job of the queue from before is nobody's.
        assert_eq!(jobs.give(&job, &claimed, &apart, "token", None).await.unwrap(), Given::Over);

        // The last one is removed: its deployments do not wait for ever, and it is given to whoever takes it now.
        jobs.remove_runner_token(&owner, &format!("apart-{owner}")).await.unwrap();
        jobs.round().await.unwrap();
        assert_eq!(bound(run).await, both);
        let (claimed, job) = (take().await.unwrap(), row(run).await);
        assert_eq!(jobs.give(&job, &claimed, &owner, "first", None).await.unwrap(), Given::Yes);
        // What a runner has is not put into the queue again.
        jobs.queue_again(job, claimed.id).await.unwrap();
        assert_eq!(row(run).await.queued(), Some(claimed.id));

        // A round binds what waits; a runner for deployments alone gets it.
        let run = approved().await;
        let (made, _) = jobs.add_runner_token(&owner, "apart", true).await.unwrap();
        jobs.round().await.unwrap();
        assert_eq!(bound(run).await, std::slice::from_ref(&apart));
        let queued = row(run).await.queued();
        jobs.round().await.unwrap();
        assert_eq!(row(run).await.queued(), queued, "once is enough");
        let alone = register(&made.id, &apart).await;
        let claimed = queue.claim_for_runner(alone, &apart, LEASE).await.unwrap().unwrap();
        assert_eq!(jobs.give(&row(run).await, &claimed, &apart, "second", None).await.unwrap(), Given::Yes);
        jobs.remove_runner_token(&owner, &made.id).await.unwrap();

        // Stopped by a person between the claim and the hand-over, it stays so.
        let run = approved().await;
        let (claimed, job) = (take().await.unwrap(), row(run).await);
        jobs.cancel(&repo, run).await.unwrap();
        assert_eq!(jobs.give(&job, &claimed, &owner, "token", None).await.unwrap(), Given::Over);
        jobs.queue_again(job, claimed.id).await.unwrap();
        jobs.round().await.unwrap();
        assert_eq!(jobs.run(&repo, run).await.unwrap().jobs[0].state, JobState::Cancelled);
    }

    fn folder(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("plektaro-jobs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[tokio::test]
    async fn jobs_in_sqlite() {
        let root = folder("sqlite");
        exercise(Database::open(&root, None).await.unwrap(), &root).await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn deployments_follow_the_tokens_in_sqlite() {
        let root = folder("follow-sqlite");
        follow_the_tokens(&Database::open(&root, None).await.unwrap(), &root).await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Against PostgreSQL, if `PLEKTARO_TEST_DATABASE_URL` names one.
    #[tokio::test]
    async fn deployments_follow_the_tokens_in_postgres() {
        let Ok(url) = std::env::var("PLEKTARO_TEST_DATABASE_URL") else {
            eprintln!("skipped: PLEKTARO_TEST_DATABASE_URL is not set");
            return;
        };
        let root = folder("follow-postgres");
        let _one = crate::database::POSTGRES_TESTS.lock().await;
        follow_the_tokens(&Database::open(&root, Some(&url)).await.unwrap(), &root).await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Against PostgreSQL, if `PLEKTARO_TEST_DATABASE_URL` names one.
    #[tokio::test]
    async fn jobs_in_postgres() {
        let Ok(url) = std::env::var("PLEKTARO_TEST_DATABASE_URL") else {
            eprintln!("skipped: PLEKTARO_TEST_DATABASE_URL is not set");
            return;
        };
        let root = folder("postgres");
        let _one = crate::database::POSTGRES_TESTS.lock().await;
        exercise(Database::open(&root, Some(&url)).await.unwrap(), &root).await;
        let _ = std::fs::remove_dir_all(&root);
    }
}
