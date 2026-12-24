// SPDX-License-Identifier: AGPL-3.0-or-later
//! Jobs: what a push starts (`.plektaro/ci.toml`, [`crate::ci`]), the queue runners take them from, and the secrets of
//! environments (RFC 0002).
//!
//! A runner is `plektaro runner` or `kernoid-runner`: the queue speaks its protocol (kernoid's KPR 0018, 4), but is
//! plektaro's own, as kernoid's needs PostgreSQL and a server here may have SQLite only.
//!
//! A job that deploys waits: the server signs a `deployment_request` for it into the work's log, and hands it – with
//! the environment's secrets – to a runner only if the verifier says at that moment that the deployment may go ahead
//! (RFC 0001, 9). Nothing else decides that, and nothing else gives secrets out. How it ended is signed as `deployed`.
//!
//! Who may do what is the caller's to check.

use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use kernoid_crypt::{
    seal::{self, Key},
    secret,
};
use plektaro_core::Repo;
use plektaro_git::{browse::Content, log::log_head};
use plektaro_sdk::{
    events::{Outcome as DeployOutcome, Payload, Run as CiRun},
    verify::Outcome,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    AppError, Git,
    accounts::now,
    blocking,
    ci::{self, CI_FILE, JobSpec},
    database::{Database, with_pool},
    load_device,
    work::{LocalWork, sign_taken},
};

/// What a runner's token starts with.
pub const RUNNER_TOKEN: &str = "plr_";
/// What the token of a running job starts with, with which it reads its repository.
pub const JOB_TOKEN: &str = "plj_";
/// How long a job is a runner's without a sign of life, in seconds.
const LEASE: i64 = 30;
/// How often a job without an environment is handed out at most, if its runners stop.
const ATTEMPTS: i64 = 3;
/// The longest line of a job's log and the most of one log kept, in bytes.
const LINE_MAX: usize = 16 << 10;
const LOG_MAX: i64 = 32 << 20;
/// The largest secret, in bytes.
const SECRET_MAX: usize = 48 << 10;
/// How long a job waits for its approval, in milliseconds: 30 days.
const WAIT_MAX: i64 = 30 * 24 * 3600 * 1000;

/// Why something about jobs did not happen.
#[derive(Debug, thiserror::Error)]
pub enum JobError {
    /// There is no such thing.
    #[error("no {0}")]
    NotFound(String),
    /// What was given is not valid.
    #[error("{0}")]
    Invalid(String),
    /// The job is not this runner's, or not any more.
    #[error("the job is not this runner's")]
    NotHolder,
    /// The key that seals the secrets.
    #[error("the server's key for secrets: {0}")]
    Key(String),
    /// The database.
    #[error("the database: {0}")]
    Database(#[from] sqlx::Error),
}

fn failed(error: sqlx::Error) -> AppError {
    JobError::from(error).into()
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
}

/// What a push started.
#[derive(Debug, Clone)]
pub struct JobRun {
    /// Its number in the repository.
    pub number: i64,
    /// The ref that was pushed.
    pub reference: String,
    /// The commit.
    pub commit: String,
    /// Who pushed, or started it again.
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
    /// Its number, from 1.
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

/// What a runner says when it registers (KPR 0018, 4.2).
#[derive(Debug, Clone, Deserialize)]
pub struct Registration {
    pub name: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    pub kinds: Vec<String>,
    #[serde(default)]
    pub version: String,
}

/// A job as a runner gets it (KPR 0018, 4.2). Its payload may hold secrets.
#[derive(Clone, Serialize)]
pub struct RunnerJob {
    pub id: String,
    pub kind: &'static str,
    pub payload: serde_json::Value,
    pub attempt: i64,
    pub max_attempts: i64,
    pub lease_seconds: i64,
}

impl std::fmt::Debug for RunnerJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunnerJob").field("id", &self.id).field("kind", &self.kind).finish_non_exhaustive()
    }
}

/// A line of output as a runner sends it.
#[derive(Debug, Clone, Deserialize)]
pub struct NewLine {
    pub seq: i64,
    pub stream: String,
    pub text: String,
}

/// How a runner says a job ended.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case", tag = "end")]
pub enum Finish {
    Done,
    Retry { reason: String },
    Failed { error: String },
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
    lease_until: Option<i64>,
    cancelling: bool,
    log_size: i64,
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

    fn job(self) -> Result<Job, AppError> {
        Ok(Job {
            state: self.state()?,
            id: self.id,
            title: self.title,
            environment: self.environment,
            request: self.request,
            error: self.error,
            started: self.started,
            finished: self.finished,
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
}

/// The columns of a [`JobRow`], before the rest of a query.
macro_rules! select_jobs {
    ($rest:literal) => {
        concat!(
            "SELECT id, owner, name, run, title, spec, environment, state, request, error, attempts, lease_until, ",
            "cancelling, log_size, created, started, finished FROM plektaro_jobs ",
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
    sealing: Arc<Key>,
    /// Where runners and people reach the server.
    url: Arc<OnceLock<String>>,
    /// The log's head when a repository's waiting jobs were last checked: an approval moves it.
    checked: Arc<Mutex<HashMap<Repo, Option<String>>>>,
    /// Told when a job may be ready.
    news: Arc<tokio::sync::Notify>,
    stopping: Arc<AtomicBool>,
}

impl std::fmt::Debug for Jobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jobs").field("url", &self.url).finish_non_exhaustive()
    }
}

impl Jobs {
    /// The jobs of the repositories of `git`, a server with the folder `data`, in `database`.
    pub fn open(git: Git, database: Database, data: &Path) -> Result<Self, AppError> {
        Ok(Jobs {
            git,
            database,
            sealing: Arc::new(sealing_key(data)?),
            url: Arc::default(),
            checked: Arc::default(),
            news: Arc::default(),
            stopping: Arc::default(),
        })
    }

    /// Where runners and people reach the server – once; what it was told first stays.
    pub fn set_url(&self, url: &str) {
        let _ = self.url.set(url.trim_end_matches('/').to_owned());
    }

    fn url(&self) -> &str {
        self.url.get().map_or("", String::as_str)
    }

    /// The server stops: runners that wait for a job are sent away.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Relaxed);
        self.news.notify_waiters();
    }

    /// Starts the jobs of a commit that `reference` was moved to by `by`. The run's number, if the commit has a file
    /// with jobs for that ref – or one that is wrong, which the run then says.
    pub async fn start(
        &self,
        repo: &Repo,
        reference: &str,
        commit: &str,
        by: Option<&str>,
    ) -> Result<Option<i64>, AppError> {
        let text = match self.git.content(repo, commit, CI_FILE).await? {
            Some(Content::Blob(blob)) => blob.content.and_then(|bytes| String::from_utf8(bytes).ok()),
            _ => return Ok(None),
        };
        let found = match text {
            Some(text) => ci::jobs(&text, reference),
            None => Err(format!("{CI_FILE} is too large or no text")),
        };
        let (jobs, error) = match found {
            Ok(jobs) if jobs.is_empty() => return Ok(None),
            Ok(jobs) => (jobs, None),
            Err(why) => (Vec::new(), Some(why)),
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
        let made: Result<i64, sqlx::Error> = with_pool!(&self.database, pool => {
            async {
                let mut tx = pool.begin().await?;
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
                    "INSERT INTO plektaro_runs (owner, name, number, reference, commit_id, by_handle, error, created)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
                )
                .bind(&repo.owner).bind(&repo.name).bind(number).bind(reference).bind(commit).bind(by)
                .bind(&error).bind(at).execute(&mut *tx).await?;
                for (position, (id, title, spec, environment, state)) in rows.iter().enumerate() {
                    sqlx::query(
                        "INSERT INTO plektaro_jobs (id, owner, name, run, position, title, spec, environment, state, created)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
                    )
                    .bind(id).bind(&repo.owner).bind(&repo.name).bind(number).bind(position as i64).bind(title)
                    .bind(spec).bind(environment).bind(*state).bind(at).execute(&mut *tx).await?;
                }
                tx.commit().await?;
                Ok(number)
            }.await
        });
        let number = made.map_err(failed)?;
        self.news.notify_waiters();
        Ok(Some(number))
    }

    /// The runs of a repository, newest first, at most 50; only those of `commit`, if given.
    pub async fn runs(&self, repo: &Repo, commit: Option<&str>) -> Result<Vec<JobRun>, AppError> {
        let rows: Vec<RunRow> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT number, reference, commit_id, by_handle, error, created FROM plektaro_runs
                 WHERE owner = $1 AND name = $2 AND ($3 IS NULL OR commit_id = $3) ORDER BY number DESC LIMIT 50",
            )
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
                "SELECT number, reference, commit_id, by_handle, error, created FROM plektaro_runs
                 WHERE owner = $1 AND name = $2 AND number = $3",
            )
            .bind(&repo.owner).bind(&repo.name).bind(number).fetch_optional(pool).await.map_err(failed)?
        });
        let row = row.ok_or_else(|| JobError::NotFound(format!("run {number}")))?;
        self.with_jobs(repo, row).await
    }

    async fn with_jobs(&self, repo: &Repo, row: RunRow) -> Result<JobRun, AppError> {
        let jobs = self.jobs_of(repo, row.number).await?;
        Ok(JobRun {
            number: row.number,
            reference: row.reference,
            commit: row.commit_id,
            by: row.by_handle,
            error: row.error,
            created: row.created,
            jobs: jobs.into_iter().map(JobRow::job).collect::<Result<_, _>>()?,
        })
    }

    async fn jobs_of(&self, repo: &Repo, run: i64) -> Result<Vec<JobRow>, AppError> {
        with_pool!(&self.database, pool => {
            sqlx::query_as(select_jobs!("WHERE owner = $1 AND name = $2 AND run = $3 ORDER BY position"))
                .bind(&repo.owner).bind(&repo.name).bind(run).fetch_all(pool).await.map_err(failed)
        })
    }

    /// The lines of a job's log after the line `after`, at most 2000.
    pub async fn log(&self, repo: &Repo, run: i64, title: &str, after: i64) -> Result<Vec<JobLine>, AppError> {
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
        let started = self.start(repo, &run.reference, &run.commit, by).await?;
        started.ok_or_else(|| JobError::Invalid("the commit starts no jobs".into()).into())
    }

    /// Stops a run: what waits is cancelled, what runs is told to stop.
    pub async fn cancel(&self, repo: &Repo, number: i64) -> Result<JobRun, AppError> {
        self.run(repo, number).await?;
        change!(
            &self.database,
            "UPDATE plektaro_jobs SET state = 'cancelled', finished = $4
             WHERE owner = $1 AND name = $2 AND run = $3 AND state IN ('blocked', 'waiting', 'ready')",
            &repo.owner,
            &repo.name,
            number,
            now()
        )?;
        change!(
            &self.database,
            "UPDATE plektaro_jobs SET cancelling = $4 WHERE owner = $1 AND name = $2 AND run = $3 AND state = 'running'",
            &repo.owner,
            &repo.name,
            number,
            true
        )?;
        self.news.notify_waiters();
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

    /// The secrets a running job was given, to take them out of what it prints – as they were then: one may have been
    /// changed since.
    async fn masks(&self, job: &JobRow) -> Result<Vec<String>, AppError> {
        let sealed: Option<Vec<u8>> = with_pool!(&self.database, pool => {
            sqlx::query_scalar("SELECT masks FROM plektaro_jobs WHERE id = $1")
                .bind(&job.id).fetch_one(pool).await.map_err(failed)?
        });
        let Some(sealed) = sealed else { return Ok(Vec::new()) };
        let open = seal::open(&self.sealing, masks_of(&job.id).as_bytes(), &sealed)
            .map_err(|_| JobError::Key("it does not open a job's secrets".into()))?;
        Ok(serde_json::from_slice(&open).map_err(|e| JobError::Key(e.to_string()))?)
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
        Ok((RunnerToken { id, title: title.to_owned(), deployments, created, runners: Vec::new() }, token))
    }

    /// The tokens for runners of `owner`, and the runners.
    pub async fn runner_tokens(&self, owner: &str) -> Result<Vec<RunnerToken>, AppError> {
        let tokens: Vec<(String, String, bool, i64)> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT id, title, deployments, created FROM plektaro_runner_tokens WHERE owner = $1 ORDER BY created, id",
            )
            .bind(owner).fetch_all(pool).await.map_err(failed)?
        });
        let runners: Vec<(String, String, String, String, i64)> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT r.token, r.name, r.capabilities, r.kinds, r.last_seen
                 FROM plektaro_runners r JOIN plektaro_runner_tokens t ON t.id = r.token
                 WHERE t.owner = $1 ORDER BY r.last_seen DESC",
            )
            .bind(owner).fetch_all(pool).await.map_err(failed)?
        });
        let list = |text: &str| serde_json::from_str(text).unwrap_or_default();
        let of = |token: &str| {
            let own = runners.iter().filter(|(of, ..)| of == token);
            own.map(|(_, name, capabilities, kinds, last_seen)| RunnerInfo {
                name: name.clone(),
                capabilities: list(capabilities),
                kinds: list(kinds),
                last_seen: *last_seen,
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
        let sql = "DELETE FROM plektaro_runner_tokens WHERE owner = $1 AND id = $2";
        match change!(&self.database, sql, owner, id)? {
            0 => Err(JobError::NotFound(format!("runner token {id}")).into()),
            _ => Ok(()),
        }
    }

    /// The id of a runner's token, if it is one.
    pub async fn runner_token(&self, token: &str) -> Result<Option<String>, AppError> {
        if !token.starts_with(RUNNER_TOKEN) {
            return Ok(None);
        }
        with_pool!(&self.database, pool => {
            sqlx::query_scalar("SELECT id FROM plektaro_runner_tokens WHERE hash = $1")
                .bind(hash(token)).fetch_optional(pool).await.map_err(failed)
        })
    }

    /// A runner registers with a token: its id. One of the same name takes the place of the one before.
    pub async fn register(&self, token: &str, runner: &Registration) -> Result<String, AppError> {
        let words = |list: &[String]| list.len() <= 50 && list.iter().all(|w| (1..=100).contains(&w.len()));
        let named = (1..=100).contains(&runner.name.chars().count()) && !runner.name.chars().any(char::is_control);
        if !named || runner.version.len() > 100 || !words(&runner.capabilities) || !words(&runner.kinds) {
            return Err(JobError::Invalid("a runner has a name and short capabilities and kinds".into()).into());
        }
        // Runners started again would pile up; one that still runs under this name keeps its own entry.
        change!(
            &self.database,
            "DELETE FROM plektaro_runners WHERE token = $1 AND last_seen < $2",
            token,
            now() - 24 * 3600 * 1000
        )?;
        let id = uuid::Uuid::now_v7().to_string();
        change!(
            &self.database,
            "INSERT INTO plektaro_runners (id, token, name, capabilities, kinds, version, last_seen)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
            &id,
            token,
            &runner.name,
            json!(runner.capabilities).to_string(),
            json!(runner.kinds).to_string(),
            &runner.version,
            now()
        )?;
        Ok(id)
    }

    /// A job for a runner of the token `token`, waiting for one up to `wait`.
    pub async fn claim(&self, token: &str, runner: &str, wait: Duration) -> Result<Option<RunnerJob>, AppError> {
        let until = tokio::time::Instant::now() + wait;
        loop {
            if let Some(job) = self.claim_now(token, runner).await? {
                return Ok(Some(job));
            }
            if self.stopping.load(Ordering::Relaxed) || tokio::time::Instant::now() >= until {
                return Ok(None);
            }
            // Another instance's news are not heard here, so it looks again every second.
            let _ = tokio::time::timeout(Duration::from_secs(1), self.news.notified()).await;
        }
    }

    async fn claim_now(&self, token: &str, runner: &str) -> Result<Option<RunnerJob>, AppError> {
        let found: Option<(String, bool, String, String)> = with_pool!(&self.database, pool => {
            sqlx::query_as(
                "SELECT t.owner, t.deployments, r.capabilities, r.kinds
                 FROM plektaro_runners r JOIN plektaro_runner_tokens t ON t.id = r.token WHERE r.id = $1 AND t.id = $2",
            )
            .bind(runner).bind(token).fetch_optional(pool).await.map_err(failed)?
        });
        let Some((owner, deployments, capabilities, kinds)) = found else {
            return Err(JobError::NotFound("such runner".into()).into());
        };
        change!(&self.database, "UPDATE plektaro_runners SET last_seen = $2 WHERE id = $1", runner, now())?;
        let list = |text: &str| -> Vec<String> { serde_json::from_str(text).unwrap_or_default() };
        let (capabilities, kinds) = (list(&capabilities), list(&kinds));
        let ready: Vec<JobRow> = with_pool!(&self.database, pool => {
            sqlx::query_as(select_jobs!("WHERE owner = $1 AND state = 'ready' ORDER BY created, run, position LIMIT 500"))
                .bind(&owner).fetch_all(pool).await.map_err(failed)?
        });
        for job in ready {
            let spec = job.spec()?;
            if (deployments && job.environment.is_none())
                || !kinds.iter().any(|kind| kind == spec.kind())
                || !spec.requires.iter().all(|needed| capabilities.contains(needed))
            {
                continue;
            }
            // Of two that see it ready, one changes the row.
            let job_token = new_token(JOB_TOKEN)?;
            let taken = change!(
                &self.database,
                "UPDATE plektaro_jobs SET state = 'running', runner = $2, token_hash = $3, lease_until = $4,
                 attempts = attempts + 1, started = $5, error = NULL WHERE id = $1 AND state = 'ready'",
                &job.id,
                runner,
                hash(&job_token),
                now() + LEASE * 1000,
                now()
            )?;
            if taken == 0 {
                continue;
            }
            match self.hand_out(&job, &spec, &job_token).await {
                Ok(Some(payload)) => {
                    return Ok(Some(RunnerJob {
                        kind: spec.kind(),
                        payload,
                        attempt: job.attempts + 1,
                        max_attempts: if job.environment.is_some() { 1 } else { ATTEMPTS },
                        lease_seconds: LEASE,
                        id: job.id,
                    }));
                }
                // The approval no longer holds: it waits for another.
                Ok(None) => {
                    change!(
                        &self.database,
                        "UPDATE plektaro_jobs SET state = 'waiting', runner = NULL, token_hash = NULL, masks = NULL,
                         lease_until = NULL, started = NULL, attempts = attempts - 1
                         WHERE id = $1 AND state = 'running' AND runner = $2",
                        &job.id,
                        runner
                    )?;
                }
                Err(error) => self.end(&job, JobState::Failed, Some(&public(&error))).await?,
            }
        }
        Ok(None)
    }

    /// What a runner is told to run – with the secrets, if the job has some. None if it deploys and the verifier does
    /// not let the deployment through, now.
    async fn hand_out(&self, job: &JobRow, spec: &JobSpec, token: &str) -> Result<Option<serde_json::Value>, AppError> {
        let repo = job.repo()?;
        let run = self.run(&repo, job.run).await?;
        if let Some(environment) = &job.environment {
            let Some(request) = job.request.clone() else { return Ok(None) };
            let work = self.git.work(&repo).await?;
            // The request in the log is this environment's and this commit's: the approval is of nothing else.
            let asked = request.parse().ok().and_then(|id| work.verifier().deployment(&id));
            let same = asked.is_some_and(|d| {
                d.environment == *environment && d.commit == format!("git:{}", run.commit) && d.result.is_none()
            });
            if !same {
                return Err(JobError::Invalid("the request in the log is not this job's".into()).into());
            }
            if work.verify_deploy(&request, now() as u64)?.outcome != Outcome::Valid {
                return Ok(None);
            }
        }
        let mut env = spec.env.clone();
        let secrets = self.open_secrets(job, spec).await?;
        if !secrets.is_empty() {
            let values = json!(secrets.values().collect::<Vec<_>>()).to_string();
            let sealed = seal::seal(&self.sealing, masks_of(&job.id).as_bytes(), values.as_bytes())
                .map_err(|_| JobError::Key("the secrets could not be sealed".into()))?;
            change!(&self.database, "UPDATE plektaro_jobs SET masks = $2 WHERE id = $1", &job.id, sealed)?;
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
        // An imported repository may be SHA-1: the commit's id tells.
        let checkout = "format=sha256; if [ ${#PLEKTARO_COMMIT} = 40 ]; then format=sha1; fi; \
                        git init -q --object-format=$format . && git remote add origin \"$PLEKTARO_REPOSITORY_URL\" \
                        && git fetch -q --depth 1 origin \"$PLEKTARO_COMMIT\" && git checkout -q --detach FETCH_HEAD";
        let mut payload = json!({
            "command": ["sh", "-ec", format!("{checkout}\n{}", spec.run)],
            "env": env,
            "timeout_seconds": spec.timeout_seconds(),
        });
        if let Some(image) = &spec.image {
            payload["image"] = json!(image);
            // The checkout comes over the network.
            payload["network"] = json!(true);
            payload["memory"] = json!(spec.memory);
            payload["cpus"] = json!(spec.cpus);
        }
        Ok(Some(payload))
    }

    /// The running job `id`, if a runner of the token `token` holds it.
    async fn held(&self, token: &str, id: &str) -> Result<JobRow, AppError> {
        let row: Option<JobRow> = with_pool!(&self.database, pool => {
            sqlx::query_as(select_jobs!(
                "WHERE id = $1 AND state = 'running' AND runner IN (SELECT r.id FROM plektaro_runners r WHERE r.token = $2)"
            ))
            .bind(id).bind(token).fetch_optional(pool).await.map_err(failed)?
        });
        row.ok_or_else(|| JobError::NotHolder.into())
    }

    /// A runner still runs a job: whether it is to stop.
    pub async fn heartbeat(&self, token: &str, id: &str) -> Result<bool, AppError> {
        let job = self.held(token, id).await?;
        change!(
            &self.database,
            "UPDATE plektaro_jobs SET lease_until = $2 WHERE id = $1 AND state = 'running'",
            id,
            now() + LEASE * 1000
        )?;
        Ok(job.cancelling)
    }

    /// Keeps lines of a job's output, without its secrets.
    pub async fn append(&self, token: &str, id: &str, lines: &[NewLine]) -> Result<(), AppError> {
        let job = self.held(token, id).await?;
        let secrets = self.masks(&job).await?;
        let (mut size, at) = (job.log_size, now());
        let mut kept = Vec::new();
        for line in lines {
            let text = cut(&masked(&line.text, &secrets), LINE_MAX);
            size += text.len() as i64 + 1;
            if size > LOG_MAX {
                break;
            }
            let stream = match line.stream.as_str() {
                "stdout" | "stderr" => line.stream.as_str(),
                _ => "event",
            };
            kept.push((line.seq, stream, text));
        }
        let done: Result<(), sqlx::Error> = with_pool!(&self.database, pool => {
            async {
                let mut tx = pool.begin().await?;
                // Sent again, a line is there already.
                for (seq, stream, text) in &kept {
                    sqlx::query(
                        "INSERT INTO plektaro_job_logs (job, seq, at, stream, line) VALUES ($1, $2, $3, $4, $5)
                         ON CONFLICT (job, seq) DO NOTHING",
                    )
                    .bind(id).bind(*seq).bind(at).bind(*stream).bind(text).execute(&mut *tx).await?;
                }
                sqlx::query("UPDATE plektaro_jobs SET log_size = $2 WHERE id = $1").bind(id).bind(size)
                    .execute(&mut *tx).await?;
                tx.commit().await
            }.await
        });
        done.map_err(failed)
    }

    /// A runner says how a job ended.
    pub async fn finish(&self, token: &str, id: &str, finish: &Finish) -> Result<(), AppError> {
        let job = self.held(token, id).await?;
        let (state, error) = match finish {
            _ if job.cancelling && !matches!(finish, Finish::Done) => (JobState::Cancelled, None),
            Finish::Done => (JobState::Done, None),
            Finish::Failed { error } => (JobState::Failed, Some(error.clone())),
            Finish::Retry { reason } => return self.give_back(&job, reason).await,
        };
        let error = match error {
            Some(error) => Some(cut(&masked(&error, &self.masks(&job).await?), 4096)),
            None => None,
        };
        self.end(&job, state, error.as_deref()).await
    }

    /// A job whose runner stopped goes to another one – unless it deploys: how far that got no one knows, so a person
    /// starts it again.
    async fn give_back(&self, job: &JobRow, reason: &str) -> Result<(), AppError> {
        if job.cancelling {
            return self.end(job, JobState::Cancelled, None).await;
        }
        if job.environment.is_some() || job.attempts >= ATTEMPTS {
            return self.end(job, JobState::Failed, Some(&cut(&masked(reason, &[]), 4096))).await;
        }
        change!(
            &self.database,
            "UPDATE plektaro_jobs SET state = 'ready', runner = NULL, token_hash = NULL, masks = NULL, lease_until = NULL
             WHERE id = $1 AND state = 'running' AND attempts = $2",
            &job.id,
            job.attempts
        )?;
        self.news.notify_waiters();
        Ok(())
    }

    /// Ends a job that is not over, and moves on those that need it.
    async fn end(&self, job: &JobRow, state: JobState, error: Option<&str>) -> Result<(), AppError> {
        change!(
            &self.database,
            "UPDATE plektaro_jobs SET state = $2, error = $3, finished = $4, token_hash = NULL, masks = NULL, lease_until = NULL
             WHERE id = $1 AND state NOT IN ('done', 'failed', 'cancelled', 'skipped')",
            &job.id,
            state.as_str(),
            error,
            now()
        )?;
        self.advance(&job.repo()?, job.run).await?;
        self.news.notify_waiters();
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
        Ok(())
    }

    /// The running job a token is of: the repository it may read.
    pub async fn job_token(&self, token: &str) -> Result<Option<Repo>, AppError> {
        if !token.starts_with(JOB_TOKEN) {
            return Ok(None);
        }
        let found: Option<(String, String)> = with_pool!(&self.database, pool => {
            sqlx::query_as("SELECT owner, name FROM plektaro_jobs WHERE token_hash = $1 AND state = 'running'")
                .bind(hash(token)).fetch_optional(pool).await.map_err(failed)?
        });
        Ok(found.map(|(owner, name)| Repo::new(&owner, &name)).transpose()?)
    }

    // What the server does by itself.

    /// Looks after the jobs until the server stops: every other second, and when there are news.
    pub async fn look_after(self) {
        while !self.stopping.load(Ordering::Relaxed) {
            if let Err(error) = self.round().await {
                eprintln!("plektaro: jobs: {error}");
            }
            let _ = tokio::time::timeout(Duration::from_secs(2), self.news.notified()).await;
        }
    }

    async fn in_state(&self, state: JobState) -> Result<Vec<JobRow>, AppError> {
        with_pool!(&self.database, pool => {
            sqlx::query_as(select_jobs!("WHERE state = $1 ORDER BY created, run, position LIMIT 1000"))
                .bind(state.as_str()).fetch_all(pool).await.map_err(failed)
        })
    }

    /// One round: takes back jobs of runners that went silent, moves on what waits for other jobs, asks for
    /// deployments, looks for their approvals and reports how they ended. Several instances of a server may do it at
    /// once.
    pub async fn round(&self) -> Result<(), AppError> {
        for job in self.in_state(JobState::Running).await? {
            if job.lease_until.is_some_and(|until| until >= now()) {
                continue;
            }
            // Unless a sign of life came in between.
            let silent = change!(
                &self.database,
                "UPDATE plektaro_jobs SET lease_until = NULL WHERE id = $1 AND state = 'running' AND attempts = $2
                 AND (lease_until IS NULL OR lease_until < $3)",
                &job.id,
                job.attempts,
                now()
            )?;
            if silent > 0 {
                self.give_back(&job, "its runner went silent").await?;
            }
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
            self.advance(&repo, run).await?;
        }
        let mut waiting: HashMap<Repo, Vec<JobRow>> = HashMap::new();
        for job in self.in_state(JobState::Waiting).await? {
            match &job.request {
                _ if job.created + WAIT_MAX < now() => {
                    self.end(&job, JobState::Failed, Some("no approval within 30 days")).await?;
                }
                None => self.ask(&job).await?,
                Some(_) => waiting.entry(job.repo()?).or_default().push(job),
            }
        }
        for (repo, jobs) in waiting {
            self.look_for_approvals(&repo, jobs).await?;
        }
        let ended: Vec<JobRow> = with_pool!(&self.database, pool => {
            sqlx::query_as(select_jobs!(
                "WHERE request IS NOT NULL AND reported = $1 AND state IN ('done', 'failed', 'cancelled') LIMIT 100"
            ))
            .bind(false).fetch_all(pool).await.map_err(failed)?
        });
        for job in ended {
            self.report(&job).await?;
        }
        Ok(())
    }

    /// Signs an event with the server's key into a work's log.
    async fn sign(
        &self,
        repo: &Repo,
        payload: Payload,
        check: impl Fn(&plektaro_sdk::verify::Verifier) -> Result<(), String> + Send + 'static,
    ) -> Result<String, AppError> {
        let path = self.git.repositories.find(repo)?;
        let Some(key) = self.git.repositories.server_key().map(Path::to_owned) else {
            return Err(AppError::Record("this server has no key, so it cannot ask for deployments".into()));
        };
        blocking(move || sign_taken(&path, &mut load_device(&key)?, &payload, "Record a job", |v, _| check(v))).await
    }

    /// Asks for the deployment of a job in the work's log, for the person whose push started it.
    async fn ask(&self, job: &JobRow) -> Result<(), AppError> {
        // Of several instances, one asks; if it stops over it, another does after a while.
        let mine = change!(
            &self.database,
            "UPDATE plektaro_jobs SET lease_until = $2 WHERE id = $1 AND state = 'waiting' AND request IS NULL
             AND (lease_until IS NULL OR lease_until < $3)",
            &job.id,
            now() + LEASE * 1000,
            now()
        )?;
        if mine == 0 {
            return Ok(());
        }
        let (repo, environment) = (job.repo()?, job.environment.clone().unwrap_or_default());
        let run = self.run(&repo, job.run).await?;
        let commit = format!("git:{}", run.commit);
        let url = format!("{}/{}/{}/runs/{}", self.url(), repo.owner, repo.name, run.number);
        let payload = Payload::DeploymentRequest {
            environment: environment.clone(),
            commit: commit.clone(),
            run: Some(CiRun { id: format!("{} {}", run.number, job.title), url }),
            by: run.by,
        };
        match self.sign(&repo, payload, move |verifier| verifier.deployable(&environment, &commit)).await {
            Ok(id) => {
                change!(
                    &self.database,
                    "UPDATE plektaro_jobs SET request = $2, lease_until = NULL WHERE id = $1",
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
            if work.verify_deploy(request, now() as u64)?.outcome == Outcome::Valid {
                change!(
                    &self.database,
                    "UPDATE plektaro_jobs SET state = 'ready' WHERE id = $1 AND state = 'waiting'",
                    &job.id
                )?;
                self.news.notify_waiters();
            }
        }
        self.checked.lock().expect("the heads").insert(repo.clone(), head);
        Ok(())
    }

    /// Signs into the work's log how the deployment of a job ended; one that never ran failed.
    async fn report(&self, job: &JobRow) -> Result<(), AppError> {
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

/// What a job's page says of an error: what the database says stays in the server's log.
fn public(error: &AppError) -> String {
    match error {
        AppError::Jobs(JobError::Database(_)) => {
            eprintln!("plektaro: {error}");
            "the server's database failed".into()
        }
        other => other.to_string(),
    }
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
    // PostgreSQL keeps no NUL.
    let text = text.replace('\0', "\u{fffd}");
    lines.iter().fold(text, |text, secret| text.replace(secret, "***"))
}

fn cut(text: &str, max: usize) -> String {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_hides_secrets() {
        let secrets = ["abc".to_owned(), "hunter22".to_owned(), "hunter22-long\n  second line\n".to_owned()];
        let hidden = masked("x hunter22-long y hunter22 z second line abc\0", &secrets);
        assert_eq!(hidden, "x *** y *** z *** abc\u{fffd}");
        assert_eq!(cut("aé", 2), "a");
    }

    const FILE: &str =
        "[job.a]\nrun = 'true'\n[job.b]\nrun = 'true'\nneeds = ['a']\nimage = 'alpine'\nrequires = ['gpu']";

    /// Runners that stop, go silent or are not made for a job.
    async fn exercise(database: Database, root: &Path) {
        let git = crate::Workspace::open(root).unwrap().git().unwrap();
        // A PostgreSQL database outlives the test, so the owner is a new one.
        let owner = format!("o{}", now());
        let repo = git.create_repo(&owner, "r").await.unwrap();
        let work = root.join("work");
        std::fs::create_dir_all(work.join(".plektaro")).unwrap();
        std::fs::write(work.join(CI_FILE), FILE).unwrap();
        let run = |args: &[&str]| {
            let mut command = std::process::Command::new("git");
            command.args(["-c", "user.name=T", "-c", "user.email=t@example.org"]).args(args).current_dir(&work);
            let output = command.env("GIT_CONFIG_GLOBAL", "/dev/null").output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        run(&["init", "-q", "--object-format=sha256"]);
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "Jobs"]);
        run(&["push", "-q", git.repositories.find(&repo).unwrap().to_str().unwrap(), "HEAD:refs/heads/main"]);
        let commit = run(&["rev-parse", "HEAD"]);

        let jobs = Jobs::open(git, database, root).unwrap();
        jobs.set_url("https://code.example.org/");
        assert_eq!(jobs.start(&repo, "refs/tags/v1", &commit, None).await.unwrap(), None);
        assert_eq!(jobs.start(&repo, "refs/heads/main", &commit, Some("ada")).await.unwrap(), Some(1));
        let state = async |title: &str| {
            let run = jobs.run(&repo, 1).await.unwrap();
            run.jobs.into_iter().find(|job| job.title == title).unwrap().state
        };

        let (made, token) = jobs.add_runner_token(&owner, "here", false).await.unwrap();
        assert_eq!(jobs.runner_token(&token).await.unwrap(), Some(made.id.clone()));
        assert_eq!(jobs.runner_token("plr_other").await.unwrap(), None);
        let token = made.id;
        let runner = async |capabilities: &[&str], kinds: &[&str]| {
            let words = |list: &[&str]| list.iter().map(|w| (*w).to_owned()).collect();
            let new = Registration {
                name: "r".into(),
                capabilities: words(capabilities),
                kinds: words(kinds),
                version: String::new(),
            };
            jobs.register(&token, &new).await.unwrap()
        };
        let plain = runner(&[], &["process"]).await;
        let claim = async |runner: &str| jobs.claim(&token, runner, Duration::ZERO).await.unwrap();
        assert!(matches!(
            jobs.claim("another", &plain, Duration::ZERO).await,
            Err(AppError::Jobs(JobError::NotFound(_)))
        ));

        // One runner gets it, once. It stops, and gives the job back; the next goes silent; the third is the last.
        let job = claim(&plain).await.unwrap();
        assert!(claim(&plain).await.is_none());
        assert_eq!(job.payload["env"]["PLEKTARO_REPOSITORY_URL"], format!("https://code.example.org/{owner}/r.git"));
        let lines = [NewLine { seq: 1, stream: "stdout".into(), text: "hello\0".into() }];
        for _ in 0..2 {
            jobs.append(&token, &job.id, &lines).await.unwrap();
        }
        assert_eq!(jobs.log(&repo, 1, "a", 0).await.unwrap().len(), 1);
        jobs.finish(&token, &job.id, &Finish::Retry { reason: "stopped".into() }).await.unwrap();
        assert!(matches!(jobs.heartbeat(&token, &job.id).await, Err(AppError::Jobs(JobError::NotHolder))));
        for attempt in 2..=3 {
            assert_eq!(claim(&plain).await.unwrap().attempt, attempt);
            assert!(!jobs.heartbeat(&token, &job.id).await.unwrap());
            jobs.round().await.unwrap();
            assert_eq!(state("a").await, JobState::Running);
            let sql = "UPDATE plektaro_jobs SET lease_until = 1 WHERE id = $1";
            change!(&jobs.database, sql, &job.id).unwrap();
            jobs.round().await.unwrap();
            assert_eq!(state("a").await, if attempt == 2 { JobState::Ready } else { JobState::Failed });
        }
        assert_eq!(state("b").await, JobState::Skipped);

        // Again: only a runner with containers and a GPU gets the second job, which needs the first.
        assert_eq!(jobs.again(&repo, 1, None).await.unwrap(), 2);
        assert!(claim(&runner(&["gpu"], &["container"]).await).await.is_none());
        let job = claim(&plain).await.unwrap();
        jobs.finish(&token, &job.id, &Finish::Done).await.unwrap();
        for (capabilities, kinds) in [(&["gpu"][..], &["process"][..]), (&[], &["container"])] {
            assert!(claim(&runner(capabilities, kinds).await).await.is_none());
        }
        let job = claim(&runner(&["gpu", "more"], &["process", "container"]).await).await.unwrap();
        assert_eq!((job.kind, job.payload["image"].as_str()), ("container", Some("alpine")));

        // Without its token, a runner loses what it runs.
        jobs.remove_runner_token(&owner, &token).await.unwrap();
        assert!(matches!(jobs.heartbeat(&token, &job.id).await, Err(AppError::Jobs(JobError::NotHolder))));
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
